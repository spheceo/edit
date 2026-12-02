//! GPU compute runner for `edit-clean`'s temporal patch-inpainter (`a1-lumen` U-Net)
//! built on `wgpu` compute shaders (Vulkan on Linux, Metal on macOS).
//!
//! Model weights (~5.6 MB f32 for `a1-lumen`) are uploaded once to immutable GPU storage
//! buffers and shared across chunk workers via `Arc<GpuInpainter>`. Each forward call accepts
//! a batch of `B` crops `(B, in_channels, H, W)` and executes the entire U-Net in a single
//! command buffer submission with one readback, reusing cached activation buffers across calls.
//!
//! Callers in `edit-engine` pass Edit's shared `(wgpu::Device, wgpu::Queue)` (avoiding
//! duplicate Vulkan devices on NVIDIA Linux drivers) and skip GPU mode automatically when
//! only a software CPU adapter (`wgpu::DeviceType::Cpu`, e.g. headless farm VMs) is present.

use std::sync::mpsc;

use bytemuck::{Pod, Zeroable};
use parking_lot::Mutex;
use wgpu::util::DeviceExt;

use crate::inpaint::{Conv, Error, Inpainter, ResBlock};

const SHADER_SRC: &str = include_str!("shaders/inpaint.wgsl");

/// Maximum spatial pixels (`B * H * W`) submitted in one GPU batch so VRAM stays bounded
/// (~180–220 MB peak) even on 8 GB Apple Silicon Macs and 8 GB GPUs.
const MAX_BATCH_PIXELS: usize = 800_000;
/// Maximum number of frames batched into a single GPU forward pass.
const MAX_BATCH_SIZE: usize = 16;

/// Uniform alignment required by WebGPU/wgpu dynamic uniform offsets (256 bytes).
const UNIFORM_STRIDE: usize = 256;
/// Maximum compute dispatches in a single U-Net forward pass (a1-lumen uses ~30).
const MAX_DISPATCHES: usize = 48;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ConvParams {
    batch: u32,
    cin: u32,
    cout: u32,
    hin: u32,
    win: u32,
    ho: u32,
    wo: u32,
    k_size: u32,
    stride: u32,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct OpParams {
    batch: u32,
    c0: u32,
    c1: u32,
    h: u32,
    w: u32,
    mode: u32,
    extra0: u32,
    extra1: u32,
}

struct GpuConv {
    w: wgpu::Buffer,
    b: wgpu::Buffer,
    cin: u32,
    cout: u32,
    k: u32,
    stride: u32,
}

struct GpuResBlock {
    conv1: GpuConv,
    conv2: GpuConv,
    skip: Option<GpuConv>,
}

/// Reusable intermediate activation + uniform + staging buffers, grown on demand and kept across calls.
struct Workspace {
    params_buf: wgpu::Buffer,
    dummy_buf: wgpu::Buffer,
    input_buf: SizedBuf,
    work_a: SizedBuf,
    work_b: SizedBuf,
    work_c: SizedBuf,
    e0: SizedBuf,
    e1: SizedBuf,
    e2: SizedBuf,
    mid: SizedBuf,
    out_buf: SizedBuf,
    staging_buf: SizedBuf,
    params_staging: Vec<u8>,
}

struct SizedBuf {
    buf: wgpu::Buffer,
    cap_bytes: u64,
}

impl SizedBuf {
    fn new(device: &wgpu::Device, label: &str, min_bytes: u64, usage: wgpu::BufferUsages) -> Self {
        let cap_bytes = min_bytes.max(16);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: cap_bytes,
            usage,
            mapped_at_creation: false,
        });
        Self { buf, cap_bytes }
    }

    fn ensure(
        &mut self,
        device: &wgpu::Device,
        label: &str,
        need_bytes: u64,
        usage: wgpu::BufferUsages,
    ) {
        let need = need_bytes.max(16);
        if need > self.cap_bytes {
            // Round up slightly to avoid repeated reallocs when subtitle widths jitter by 16 px.
            let grown = (need + need / 4).next_multiple_of(256);
            self.buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: grown,
                usage,
                mapped_at_creation: false,
            });
            self.cap_bytes = grown;
        }
    }
}

/// GPU-accelerated runner for [`Inpainter`] (e.g. `a1-lumen`).
///
/// Immutable weights and pipelines live on the GPU; thread-safe via an internal workspace mutex
/// so multiple chunk workers can share one `Arc<GpuInpainter>` without duplicating VRAM.
pub struct GpuInpainter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    conv_bgl: wgpu::BindGroupLayout,
    op_bgl: wgpu::BindGroupLayout,
    conv_pipeline: wgpu::ComputePipeline,
    unshuffle_pipeline: wgpu::ComputePipeline,
    shuffle_pipeline: wgpu::ComputePipeline,
    upsample_concat_pipeline: wgpu::ComputePipeline,
    refine_pack_pipeline: wgpu::ComputePipeline,
    composite_pipeline: wgpu::ComputePipeline,

    temporal_frames: usize,
    channels: [usize; 4],
    unshuffle: bool,
    mask_all: bool,
    bilinear: bool,
    in_channels: usize,
    size_multiple: usize,

    stem: GpuConv,
    enc0: GpuResBlock,
    down1: GpuConv,
    enc1: GpuResBlock,
    down2: GpuConv,
    enc2: GpuResBlock,
    down3: GpuConv,
    mid1: GpuResBlock,
    mid2: GpuResBlock,
    dec2: GpuResBlock,
    dec1: GpuResBlock,
    dec0: GpuResBlock,
    head: GpuConv,
    refine: Option<(GpuConv, GpuConv)>,

    workspace: Mutex<Workspace>,
}

impl GpuInpainter {
    /// Upload `model`'s weights to `device` and compile the compute pipelines.
    pub fn new(model: &Inpainter, device: wgpu::Device, queue: wgpu::Queue) -> Result<Self, Error> {
        let adapter_name = device.adapter_info().name;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("edit-clean inpaint"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SRC.into()),
        });

        let conv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("edit-clean conv bgl"),
            entries: &[
                uniform_entry(0),
                storage_ro_entry(1),
                storage_ro_entry(2),
                storage_ro_entry(3),
                storage_ro_entry(4),
                storage_rw_entry(5),
            ],
        });
        let op_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("edit-clean op bgl"),
            entries: &[
                uniform_entry(0),
                storage_ro_entry(1),
                storage_ro_entry(2),
                storage_rw_entry(3),
            ],
        });

        let conv_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("edit-clean conv pl"),
            bind_group_layouts: &[Some(&conv_bgl)],
            immediate_size: 0,
        });
        let op_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("edit-clean op pl"),
            bind_group_layouts: &[Some(&op_bgl)],
            immediate_size: 0,
        });

        let make_pipe = |layout: &wgpu::PipelineLayout, entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };

        let conv_pipeline = make_pipe(&conv_pl, "conv2d");
        let unshuffle_pipeline = make_pipe(&op_pl, "pixel_unshuffle");
        let shuffle_pipeline = make_pipe(&op_pl, "pixel_shuffle");
        let upsample_concat_pipeline = make_pipe(&op_pl, "upsample2x_concat");
        let refine_pack_pipeline = make_pipe(&op_pl, "refine_pack");
        let composite_pipeline = make_pipe(&op_pl, "shuffle_composite");

        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("edit-clean params"),
            size: (UNIFORM_STRIDE * MAX_DISPATCHES) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("edit-clean dummy"),
            contents: bytemuck::cast_slice(&[0.0f32; 4]),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let stor = wgpu::BufferUsages::STORAGE;
        let workspace = Workspace {
            params_buf,
            dummy_buf,
            input_buf: SizedBuf::new(
                &device,
                "inpaint_in",
                64,
                stor | wgpu::BufferUsages::COPY_DST,
            ),
            work_a: SizedBuf::new(&device, "inpaint_wa", 64, stor),
            work_b: SizedBuf::new(&device, "inpaint_wb", 64, stor),
            work_c: SizedBuf::new(&device, "inpaint_wc", 64, stor),
            e0: SizedBuf::new(&device, "inpaint_e0", 64, stor),
            e1: SizedBuf::new(&device, "inpaint_e1", 64, stor),
            e2: SizedBuf::new(&device, "inpaint_e2", 64, stor),
            mid: SizedBuf::new(&device, "inpaint_mid", 64, stor),
            out_buf: SizedBuf::new(
                &device,
                "inpaint_out",
                64,
                stor | wgpu::BufferUsages::COPY_SRC,
            ),
            staging_buf: SizedBuf::new(
                &device,
                "inpaint_stage",
                64,
                wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            ),
            params_staging: vec![0u8; UNIFORM_STRIDE * MAX_DISPATCHES],
        };

        let gpu = Self {
            stem: upload_conv(&device, &model.stem, "stem"),
            enc0: upload_block(&device, &model.enc0, "enc0"),
            down1: upload_conv(&device, &model.down1, "down1"),
            enc1: upload_block(&device, &model.enc1, "enc1"),
            down2: upload_conv(&device, &model.down2, "down2"),
            enc2: upload_block(&device, &model.enc2, "enc2"),
            down3: upload_conv(&device, &model.down3, "down3"),
            mid1: upload_block(&device, &model.mid1, "mid1"),
            mid2: upload_block(&device, &model.mid2, "mid2"),
            dec2: upload_block(&device, &model.dec2, "dec2"),
            dec1: upload_block(&device, &model.dec1, "dec1"),
            dec0: upload_block(&device, &model.dec0, "dec0"),
            head: upload_conv(&device, &model.head, "head"),
            refine: model.refine.as_ref().map(|(r1, r2)| {
                (
                    upload_conv(&device, r1, "refine1"),
                    upload_conv(&device, r2, "refine2"),
                )
            }),
            device,
            queue,
            adapter_name,
            conv_bgl,
            op_bgl,
            conv_pipeline,
            unshuffle_pipeline,
            shuffle_pipeline,
            upsample_concat_pipeline,
            refine_pack_pipeline,
            composite_pipeline,
            temporal_frames: model.temporal_frames,
            channels: model.channels,
            unshuffle: model.unshuffle,
            mask_all: model.mask_all,
            bilinear: model.bilinear,
            in_channels: model.in_channels,
            size_multiple: model.size_multiple(),
            workspace: Mutex::new(workspace),
        };
        Ok(gpu)
    }

    /// Try to open a standalone hardware GPU device (for tests / standalone `edit-clean` callers).
    /// Returns `None` if only a software CPU adapter (`lavapipe` / `llvmpipe`) or no adapter exists.
    pub fn try_standalone(model: &Inpainter) -> Option<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::PRIMARY;
        desc.flags.remove(wgpu::InstanceFlags::DEBUG);
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .ok()?;
        if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
            return None;
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("edit-clean standalone"),
            ..Default::default()
        }))
        .ok()?;
        Self::new(model, device, queue).ok()
    }

    /// Name of the GPU adapter executing this model.
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Recommended maximum batch size for a `(h, w)` crop so peak VRAM stays bounded.
    pub fn max_batch_for(&self, h: usize, w: usize) -> usize {
        (MAX_BATCH_PIXELS / (h * w).max(1)).clamp(1, MAX_BATCH_SIZE)
    }

    /// Run a single crop `(in_channels, h, w)` on the GPU.
    pub fn forward(&self, input: &[f32], h: usize, w: usize) -> Result<Vec<f32>, String> {
        self.forward_batch(input, 1, h, w)
    }

    /// Run `batch` crops packed contiguously as `(batch, in_channels, h, w)` on the GPU.
    /// Returns `(batch, 3, h, w)` planar f32, already clamped and composited inside each mask.
    pub fn forward_batch(
        &self,
        input: &[f32],
        batch: usize,
        h: usize,
        w: usize,
    ) -> Result<Vec<f32>, String> {
        if batch == 0 {
            return Ok(Vec::new());
        }
        let per_in = self.in_channels * h * w;
        if input.len() != batch * per_in {
            return Err(format!(
                "gpu inpaint input size mismatch: got {}, expected {}",
                input.len(),
                batch * per_in
            ));
        }
        if !h.is_multiple_of(self.size_multiple) || !w.is_multiple_of(self.size_multiple) {
            return Err(format!(
                "gpu inpaint crop ({w}x{h}) must be a multiple of {}",
                self.size_multiple
            ));
        }

        // Split oversized batches automatically so callers never have to worry about VRAM limits.
        let max_b = self.max_batch_for(h, w);
        if batch > max_b {
            let mut out = Vec::with_capacity(batch * 3 * h * w);
            let mut offset = 0usize;
            while offset < batch {
                let take = (batch - offset).min(max_b);
                let chunk = &input[offset * per_in..(offset + take) * per_in];
                let part = self.forward_batch_inner(chunk, take, h, w)?;
                out.extend_from_slice(&part);
                offset += take;
            }
            return Ok(out);
        }

        self.forward_batch_inner(input, batch, h, w)
    }

    fn forward_batch_inner(
        &self,
        input: &[f32],
        batch: usize,
        h: usize,
        w: usize,
    ) -> Result<Vec<f32>, String> {
        let mut ws = self.workspace.lock();
        let b_u32 = batch as u32;
        let (h0, w0) = if self.unshuffle {
            (h / 2, w / 2)
        } else {
            (h, w)
        };
        let (h1, w1) = (h0 / 2, w0 / 2);
        let (h2, w2) = (h1 / 2, w1 / 2);
        let (h3, w3) = (h2 / 2, w2 / 2);
        let [c0, c1, c2, c3] = self.channels;

        let bytes_f32 = |n: usize| (n * std::mem::size_of::<f32>()) as u64;
        let in_bytes = bytes_f32(input.len());
        let out_floats = batch * 3 * h * w;
        let out_bytes = bytes_f32(out_floats);

        let max_wa = [
            if self.unshuffle {
                batch * self.in_channels * 4 * h0 * w0
            } else {
                0
            },
            batch * (c1 + c0) * h0 * w0,
            batch * (c2 + c1) * h1 * w1,
            batch * (c3 + c2) * h2 * w2,
            batch * c0 * h0 * w0,
            batch * self.head.cout as usize * h0 * w0,
            self.refine
                .as_ref()
                .map_or(0, |(r1, _)| batch * r1.cout as usize * h * w),
        ]
        .into_iter()
        .max()
        .unwrap_or(16);

        let max_wb = [
            batch * c0 * h0 * w0,
            batch * c1 * h1 * w1,
            batch * c2 * h2 * w2,
            batch * c3 * h3 * w3,
            batch * 7 * h * w,
        ]
        .into_iter()
        .max()
        .unwrap_or(16);

        let stor = wgpu::BufferUsages::STORAGE;
        ws.input_buf.ensure(
            &self.device,
            "inpaint_in",
            in_bytes,
            stor | wgpu::BufferUsages::COPY_DST,
        );
        ws.work_a
            .ensure(&self.device, "inpaint_wa", bytes_f32(max_wa), stor);
        ws.work_b
            .ensure(&self.device, "inpaint_wb", bytes_f32(max_wb), stor);
        ws.work_c
            .ensure(&self.device, "inpaint_wc", bytes_f32(max_wb), stor);
        ws.e0.ensure(
            &self.device,
            "inpaint_e0",
            bytes_f32(batch * c0 * h0 * w0),
            stor,
        );
        ws.e1.ensure(
            &self.device,
            "inpaint_e1",
            bytes_f32(batch * c1 * h1 * w1),
            stor,
        );
        ws.e2.ensure(
            &self.device,
            "inpaint_e2",
            bytes_f32(batch * c2 * h2 * w2),
            stor,
        );
        ws.mid.ensure(
            &self.device,
            "inpaint_mid",
            bytes_f32(batch * c3 * h3 * w3),
            stor,
        );
        ws.out_buf.ensure(
            &self.device,
            "inpaint_out",
            out_bytes,
            stor | wgpu::BufferUsages::COPY_SRC,
        );
        ws.staging_buf.ensure(
            &self.device,
            "inpaint_stage",
            out_bytes,
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        );

        let mut slot = 0usize;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit-clean inpaint"),
            });

        // Pre-record all dispatches and fill `params_staging` so we upload uniforms in ONE write.
        #[derive(Clone, Copy)]
        enum BufId {
            Input,
            WorkA,
            WorkB,
            WorkC,
            E0,
            E1,
            E2,
            Mid,
            Out,
            Dummy,
        }

        enum Step<'a> {
            Conv {
                conv: &'a GpuConv,
                x: BufId,
                res: BufId,
                out: BufId,
                slot: u32,
                wg_x: u32,
                wg_y: u32,
            },
            Op {
                kind: OpKind,
                a: BufId,
                b: BufId,
                out: BufId,
                slot: u32,
                wg_x: u32,
                wg_y: u32,
            },
        }
        #[derive(Clone, Copy)]
        enum OpKind {
            Unshuffle,
            Shuffle,
            UpsampleConcat,
            RefinePack,
            Composite,
        }

        let mut steps: Vec<Step<'_>> = Vec::with_capacity(MAX_DISPATCHES);
        let params_staging = &mut ws.params_staging;

        let write_slot = |staging: &mut [u8], slot: &mut usize, bytes: &[u8]| -> u32 {
            let s = *slot;
            let off = s * UNIFORM_STRIDE;
            staging[off..off + bytes.len()].copy_from_slice(bytes);
            *slot = s + 1;
            (off) as u32
        };

        macro_rules! emit_conv {
            ($conv:expr, $x:expr, $res:expr, $out:expr, $hin:expr, $win:expr, $add_res:expr, $silu:expr) => {{
                let c: &GpuConv = $conv;
                let ho = if c.k == 3 {
                    (($hin - 1) / c.stride as usize) + 1
                } else {
                    $hin
                };
                let wo = if c.k == 3 {
                    (($win - 1) / c.stride as usize) + 1
                } else {
                    $win
                };
                let flags =
                    (if $add_res { 1u32 } else { 0u32 }) | (if $silu { 2u32 } else { 0u32 });
                let p = ConvParams {
                    batch: b_u32,
                    cin: c.cin,
                    cout: c.cout,
                    hin: $hin as u32,
                    win: $win as u32,
                    ho: ho as u32,
                    wo: wo as u32,
                    k_size: c.k,
                    stride: c.stride,
                    flags,
                    _pad0: 0,
                    _pad1: 0,
                };
                let dyn_off = write_slot(params_staging, &mut slot, bytemuck::bytes_of(&p));
                let total_n = (batch * ho * wo) as u32;
                steps.push(Step::Conv {
                    conv: c,
                    x: $x,
                    res: $res,
                    out: $out,
                    slot: dyn_off,
                    wg_x: total_n.div_ceil(32),
                    wg_y: c.cout.div_ceil(32),
                });
            }};
        }

        macro_rules! emit_op {
            ($kind:expr, $a:expr, $b:expr, $out:expr, $params:expr, $per_batch:expr) => {{
                let p: OpParams = $params;
                let dyn_off = write_slot(params_staging, &mut slot, bytemuck::bytes_of(&p));
                steps.push(Step::Op {
                    kind: $kind,
                    a: $a,
                    b: $b,
                    out: $out,
                    slot: dyn_off,
                    wg_x: ($per_batch as u32).div_ceil(256),
                    wg_y: b_u32,
                });
            }};
        }

        macro_rules! emit_resblock {
            ($blk:expr, $x:expr, $tmp1:expr, $tmp_skip:expr, $out:expr, $hh:expr, $ww:expr) => {{
                let blk: &GpuResBlock = $blk;
                emit_conv!(&blk.conv1, $x, BufId::Dummy, $tmp1, $hh, $ww, false, true);
                let res_buf = match &blk.skip {
                    Some(sk) => {
                        emit_conv!(sk, $x, BufId::Dummy, $tmp_skip, $hh, $ww, false, false);
                        $tmp_skip
                    }
                    None => $x,
                };
                emit_conv!(&blk.conv2, $tmp1, res_buf, $out, $hh, $ww, true, true);
            }};
        }

        // 1. Optional pixel_unshuffle -> stem -> enc0
        let stem_in = if self.unshuffle {
            emit_op!(
                OpKind::Unshuffle,
                BufId::Input,
                BufId::Dummy,
                BufId::WorkA,
                OpParams {
                    batch: b_u32,
                    c0: self.in_channels as u32,
                    c1: 0,
                    h: h as u32,
                    w: w as u32,
                    mode: 0,
                    extra0: 0,
                    extra1: 0,
                },
                self.in_channels * 4 * h0 * w0
            );
            BufId::WorkA
        } else {
            BufId::Input
        };
        emit_conv!(
            &self.stem,
            stem_in,
            BufId::Dummy,
            BufId::WorkB,
            h0,
            w0,
            false,
            true
        );
        emit_resblock!(
            &self.enc0,
            BufId::WorkB,
            BufId::WorkA,
            BufId::WorkC,
            BufId::E0,
            h0,
            w0
        );

        // 2. Encoder stages 1, 2, 3
        emit_conv!(
            &self.down1,
            BufId::E0,
            BufId::Dummy,
            BufId::WorkB,
            h0,
            w0,
            false,
            true
        );
        emit_resblock!(
            &self.enc1,
            BufId::WorkB,
            BufId::WorkA,
            BufId::WorkC,
            BufId::E1,
            h1,
            w1
        );

        emit_conv!(
            &self.down2,
            BufId::E1,
            BufId::Dummy,
            BufId::WorkB,
            h1,
            w1,
            false,
            true
        );
        emit_resblock!(
            &self.enc2,
            BufId::WorkB,
            BufId::WorkA,
            BufId::WorkC,
            BufId::E2,
            h2,
            w2
        );

        emit_conv!(
            &self.down3,
            BufId::E2,
            BufId::Dummy,
            BufId::WorkB,
            h2,
            w2,
            false,
            true
        );
        emit_resblock!(
            &self.mid1,
            BufId::WorkB,
            BufId::WorkA,
            BufId::WorkC,
            BufId::Mid,
            h3,
            w3
        );
        emit_resblock!(
            &self.mid2,
            BufId::Mid,
            BufId::WorkA,
            BufId::WorkC,
            BufId::WorkB,
            h3,
            w3
        );

        // 3. Decoder stages 2, 1, 0 (e2, e1, e0 are recycled as outputs once consumed by concat)
        let up_mode = u32::from(self.bilinear);
        emit_op!(
            OpKind::UpsampleConcat,
            BufId::WorkB,
            BufId::E2,
            BufId::WorkA,
            OpParams {
                batch: b_u32,
                c0: c3 as u32,
                c1: c2 as u32,
                h: h3 as u32,
                w: w3 as u32,
                mode: up_mode,
                extra0: 0,
                extra1: 0,
            },
            (c3 + c2) * h2 * w2
        );
        emit_resblock!(
            &self.dec2,
            BufId::WorkA,
            BufId::WorkB,
            BufId::WorkC,
            BufId::E2,
            h2,
            w2
        );

        emit_op!(
            OpKind::UpsampleConcat,
            BufId::E2,
            BufId::E1,
            BufId::WorkA,
            OpParams {
                batch: b_u32,
                c0: c2 as u32,
                c1: c1 as u32,
                h: h2 as u32,
                w: w2 as u32,
                mode: up_mode,
                extra0: 0,
                extra1: 0,
            },
            (c2 + c1) * h1 * w1
        );
        emit_resblock!(
            &self.dec1,
            BufId::WorkA,
            BufId::WorkB,
            BufId::WorkC,
            BufId::E1,
            h1,
            w1
        );

        emit_op!(
            OpKind::UpsampleConcat,
            BufId::E1,
            BufId::E0,
            BufId::WorkA,
            OpParams {
                batch: b_u32,
                c0: c1 as u32,
                c1: c0 as u32,
                h: h1 as u32,
                w: w1 as u32,
                mode: up_mode,
                extra0: 0,
                extra1: 0,
            },
            (c1 + c0) * h0 * w0
        );
        emit_resblock!(
            &self.dec0,
            BufId::WorkA,
            BufId::WorkB,
            BufId::WorkC,
            BufId::E0,
            h0,
            w0
        );

        // 4. Head + optional refine + composite
        emit_conv!(
            &self.head,
            BufId::E0,
            BufId::Dummy,
            BufId::WorkA,
            h0,
            w0,
            false,
            false
        );

        let center_c0 = ((self.temporal_frames / 2) * 3) as u32;
        let mask_plane = (self.temporal_frames * 3
            + if self.mask_all {
                self.temporal_frames / 2
            } else {
                0
            }) as u32;

        if let Some((r1, r2)) = &self.refine {
            let delta_buf = if self.unshuffle {
                emit_op!(
                    OpKind::Shuffle,
                    BufId::WorkA,
                    BufId::Dummy,
                    BufId::WorkB,
                    OpParams {
                        batch: b_u32,
                        c0: 3,
                        c1: 0,
                        h: h0 as u32,
                        w: w0 as u32,
                        mode: 0,
                        extra0: 0,
                        extra1: 0,
                    },
                    3 * h * w
                );
                BufId::WorkB
            } else {
                BufId::WorkA
            };
            emit_op!(
                OpKind::RefinePack,
                BufId::Input,
                delta_buf,
                BufId::WorkC,
                OpParams {
                    batch: b_u32,
                    c0: self.in_channels as u32,
                    c1: center_c0,
                    h: h as u32,
                    w: w as u32,
                    mode: 0,
                    extra0: mask_plane,
                    extra1: 0,
                },
                7 * h * w
            );
            emit_conv!(
                r1,
                BufId::WorkC,
                BufId::Dummy,
                BufId::WorkA,
                h,
                w,
                false,
                true
            );
            emit_conv!(r2, BufId::WorkA, delta_buf, BufId::WorkC, h, w, true, false);
            emit_op!(
                OpKind::Composite,
                BufId::Input,
                BufId::WorkC,
                BufId::Out,
                OpParams {
                    batch: b_u32,
                    c0: self.in_channels as u32,
                    c1: center_c0,
                    h: h as u32,
                    w: w as u32,
                    mode: 0,
                    extra0: mask_plane,
                    extra1: 0,
                },
                3 * h * w
            );
        } else {
            emit_op!(
                OpKind::Composite,
                BufId::Input,
                BufId::WorkA,
                BufId::Out,
                OpParams {
                    batch: b_u32,
                    c0: self.in_channels as u32,
                    c1: center_c0,
                    h: h as u32,
                    w: w as u32,
                    mode: u32::from(self.unshuffle),
                    extra0: mask_plane,
                    extra1: 0,
                },
                3 * h * w
            );
        }

        // Upload input tensor and all dispatch uniforms in two queue writes.
        self.queue
            .write_buffer(&ws.input_buf.buf, 0, bytemuck::cast_slice(input));
        let used_param_bytes = slot * UNIFORM_STRIDE;
        self.queue
            .write_buffer(&ws.params_buf, 0, &ws.params_staging[..used_param_bytes]);

        let resolve = |id: BufId| -> &wgpu::Buffer {
            match id {
                BufId::Input => &ws.input_buf.buf,
                BufId::WorkA => &ws.work_a.buf,
                BufId::WorkB => &ws.work_b.buf,
                BufId::WorkC => &ws.work_c.buf,
                BufId::E0 => &ws.e0.buf,
                BufId::E1 => &ws.e1.buf,
                BufId::E2 => &ws.e2.buf,
                BufId::Mid => &ws.mid.buf,
                BufId::Out => &ws.out_buf.buf,
                BufId::Dummy => &ws.dummy_buf,
            }
        };

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("edit-clean inpaint pass"),
                timestamp_writes: None,
            });
            for step in &steps {
                match step {
                    Step::Conv {
                        conv,
                        x,
                        res,
                        out,
                        slot,
                        wg_x,
                        wg_y,
                    } => {
                        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: None,
                            layout: &self.conv_bgl,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                        buffer: &ws.params_buf,
                                        offset: 0,
                                        size: std::num::NonZeroU64::new(std::mem::size_of::<
                                            ConvParams,
                                        >(
                                        )
                                            as u64),
                                    }),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: resolve(*x).as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 2,
                                    resource: conv.w.as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 3,
                                    resource: conv.b.as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 4,
                                    resource: resolve(*res).as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 5,
                                    resource: resolve(*out).as_entire_binding(),
                                },
                            ],
                        });
                        pass.set_pipeline(&self.conv_pipeline);
                        pass.set_bind_group(0, &bg, &[*slot]);
                        pass.dispatch_workgroups(*wg_x, *wg_y, 1);
                    }
                    Step::Op {
                        kind,
                        a,
                        b,
                        out,
                        slot,
                        wg_x,
                        wg_y,
                    } => {
                        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: None,
                            layout: &self.op_bgl,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                        buffer: &ws.params_buf,
                                        offset: 0,
                                        size: std::num::NonZeroU64::new(
                                            std::mem::size_of::<OpParams>() as u64,
                                        ),
                                    }),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: resolve(*a).as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 2,
                                    resource: resolve(*b).as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 3,
                                    resource: resolve(*out).as_entire_binding(),
                                },
                            ],
                        });
                        let pipe = match kind {
                            OpKind::Unshuffle => &self.unshuffle_pipeline,
                            OpKind::Shuffle => &self.shuffle_pipeline,
                            OpKind::UpsampleConcat => &self.upsample_concat_pipeline,
                            OpKind::RefinePack => &self.refine_pack_pipeline,
                            OpKind::Composite => &self.composite_pipeline,
                        };
                        pass.set_pipeline(pipe);
                        pass.set_bind_group(0, &bg, &[*slot]);
                        pass.dispatch_workgroups(*wg_x, *wg_y, 1);
                    }
                }
            }
        }

        encoder.copy_buffer_to_buffer(&ws.out_buf.buf, 0, &ws.staging_buf.buf, 0, out_bytes);
        self.queue.submit(Some(encoder.finish()));

        let slice = ws.staging_buf.buf.slice(..out_bytes);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("gpu inpaint readback failed: {e}")),
            Err(e) => return Err(format!("gpu inpaint readback channel error: {e}")),
        }

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| format!("gpu inpaint map range: {e}"))?;
        let floats: &[f32] = bytemuck::cast_slice(&mapped);
        let result = floats[..out_floats].to_vec();
        drop(mapped);
        ws.staging_buf.buf.unmap();
        Ok(result)
    }
}

fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage_ro_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage_rw_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn upload_conv(device: &wgpu::Device, c: &Conv, name: &str) -> GpuConv {
    let w = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("{name}.w")),
        contents: bytemuck::cast_slice(&c.w),
        usage: wgpu::BufferUsages::STORAGE,
    });
    let b = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(&format!("{name}.b")),
        contents: bytemuck::cast_slice(&c.b),
        usage: wgpu::BufferUsages::STORAGE,
    });
    GpuConv {
        w,
        b,
        cin: c.cin as u32,
        cout: c.cout as u32,
        k: c.k as u32,
        stride: c.stride as u32,
    }
}

fn upload_block(device: &wgpu::Device, b: &ResBlock, name: &str) -> GpuResBlock {
    GpuResBlock {
        conv1: upload_conv(device, &b.conv1, &format!("{name}.conv1")),
        conv2: upload_conv(device, &b.conv2, &format!("{name}.conv2")),
        skip: b
            .skip
            .as_ref()
            .map(|s| upload_conv(device, s, &format!("{name}.skip"))),
    }
}

#[cfg(all(test, feature = "a1-lumen"))]
mod tests {
    use super::*;
    use crate::inpaint::Scratch;

    #[test]
    fn gpu_inpaint_matches_cpu_within_fp32_tolerance() {
        let model = Inpainter::builtin("a1-lumen").unwrap().unwrap();
        let Some(gpu) = GpuInpainter::try_standalone(&model) else {
            eprintln!("no hardware GPU adapter available; skipping GPU parity test");
            return;
        };

        let (h, w) = (64, 192);
        let plane = h * w;
        let per_in = model.in_channels * plane;
        let batch = 4usize;

        // Build 4 distinct textured synthetic inputs with different holes.
        let mut batch_in = vec![0.0f32; batch * per_in];
        let mut cpu_out = Vec::with_capacity(batch * 3 * plane);
        let mut scratch = Scratch::default();

        for b in 0..batch {
            let x = &mut batch_in[b * per_in..(b + 1) * per_in];
            for k in 0..model.temporal_frames {
                for y in 0..h {
                    for xx in 0..w {
                        let pi = y * w + xx;
                        let phase = (b as f32 * 0.13) + (k as f32 * 0.03);
                        let lum = (0.25 + 0.5 * ((xx as f32 * 0.07 + phase).sin() * 0.5 + 0.5))
                            .clamp(0.05, 0.95);
                        let u = (0.45 + 0.1 * ((y as f32 * 0.11 + phase).cos())).clamp(0.1, 0.9);
                        let v = (0.55 - 0.1 * ((xx as f32 * 0.05).sin())).clamp(0.1, 0.9);
                        let in_hole =
                            (20..44).contains(&y) && (40 + b * 8..140 + b * 8).contains(&xx);
                        x[(k * 3) * plane + pi] = if in_hole { 0.5 } else { lum };
                        x[(k * 3 + 1) * plane + pi] = if in_hole { 0.5 } else { u };
                        x[(k * 3 + 2) * plane + pi] = if in_hole { 0.5 } else { v };
                        let mv = if in_hole { 1.0 } else { 0.0 };
                        x[(model.temporal_frames * 3 + k) * plane + pi] = mv;
                        if k == model.temporal_frames / 2 {
                            x[(model.in_channels - 1) * plane + pi] = mv;
                        }
                    }
                }
            }
            let y_cpu = model.forward(x, h, w, &mut scratch);
            cpu_out.extend_from_slice(&y_cpu);
        }

        // Test single-frame B=1 and batched B=4 against CPU reference.
        let y_gpu_1 = gpu.forward(&batch_in[..per_in], h, w).unwrap();
        let y_gpu_4 = gpu.forward_batch(&batch_in, batch, h, w).unwrap();

        let max_diff_1 = y_gpu_1
            .iter()
            .zip(&cpu_out[..3 * plane])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        let max_diff_4 = y_gpu_4
            .iter()
            .zip(&cpu_out)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);

        eprintln!(
            "GPU ({}) vs CPU max_abs_diff: B=1 {:.6}, B=4 {:.6}",
            gpu.adapter_name(),
            max_diff_1,
            max_diff_4
        );
        assert!(
            max_diff_1 < 1e-3,
            "B=1 GPU/CPU drift too large: {max_diff_1}"
        );
        assert!(
            max_diff_4 < 1e-3,
            "B=4 GPU/CPU drift too large: {max_diff_4}"
        );

        // Quick throughput check (B=16 on a realistic 1080p subtitle crop 384x64).
        let (bh, bw, bb) = (64, 384, 16);
        let big_in = vec![0.5f32; bb * model.in_channels * bh * bw];
        let _ = gpu.forward_batch(&big_in, bb, bh, bw).unwrap(); // warm up
        let t0 = std::time::Instant::now();
        let _ = gpu.forward_batch(&big_in, bb, bh, bw).unwrap();
        let dt_ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "GPU ({}) 16x(384x64) batch: {:.2} ms ({:.2} ms/frame)",
            gpu.adapter_name(),
            dt_ms,
            dt_ms / bb as f64
        );
    }
}
