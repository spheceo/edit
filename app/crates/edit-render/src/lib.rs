//! Edit's compositor. One code path renders the browser preview (WebGPU via
//! WASM) and the export (Metal/Vulkan/DX12 natively), so effects match exactly.

#[cfg(not(target_arch = "wasm32"))]
pub mod frame;
pub mod text;

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use edit_core::{Grade, Layer, Scene, Transform};
use text::{FontBook, GlyphCache, LabelSpec, TextSpec};

pub use wgpu;

/// Composite precision: half floats keep glows and grades free of banding.
const ACCUM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Decoded video and rasterized text.
pub const SOURCE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const UNIFORM_SLOT: u64 = 256;
const UNIFORM_SLOTS: u64 = 512;
/// Text/glow textures unused for this many frames are freed.
const TEXT_TTL: u64 = 240;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LayerUniforms {
    center: [f32; 2],
    size: [f32; 2],
    half_canvas: [f32; 2],
    rotation: f32,
    opacity: f32,
    tint: [f32; 4],
    mode: u32,
    /// The Gaussian's sigma in pixels, for a box shadow.
    blur: f32,
    corner_radius: f32,
    _pad: u32,
    /// The part of the texture drawn (x0, y0, x1, y1; all of it 0, 0, 1, 1);
    /// for a gradient, where it starts and ends (x0 clear, y0 full).
    uv: [f32; 4],
}

const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GradeUniforms {
    exposure: f32,
    contrast: f32,
    saturation: f32,
    temperature: f32,
    vignette: f32,
    opacity: f32,
    aspect: f32,
    _pad: f32,
    /// Shake now: offset (in frame heights), tilt (radians clockwise), zoom.
    shake_x: f32,
    shake_y: f32,
    shake_turn: f32,
    shake_zoom: f32,
    /// Where it was a shutter earlier (blurred along the way), and 1 to mirror past the edges.
    from_x: f32,
    from_y: f32,
    from_turn: f32,
    mirror: f32,
    /// The vignette's centre (frame heights from the frame centre), reach and width over height.
    vignette_x: f32,
    vignette_y: f32,
    vignette_size: f32,
    vignette_aspect: f32,
    /// The glitch: band slide (frame widths), band count, colour split, pattern.
    glitch: f32,
    glitch_slices: f32,
    glitch_rgb: f32,
    glitch_seed: f32,
    focus_exposure: f32,
    vignette_saturation: f32,
    /// The light leak: strength, and where it comes from (-1 left .. 1 right).
    leak: f32,
    leak_x: f32,
    /// Film grain, scan lines, a faded print; the frame's height in pixels.
    grain: f32,
    scanlines: f32,
    fade: f32,
    height: f32,
    /// Chromatic aberration and an unsharp mask (0..1 each).
    chromatic: f32,
    sharpen: f32,
    lens: f32,
    _pad2: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BlurUniforms {
    dir: [f32; 2],
    texel: [f32; 2],
    sigma: f32,
    taps: f32,
    _pad: [f32; 2],
}

/// An adjustment's blur, second pass (see `region_blur.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct RegionBlurUniforms {
    dir: [f32; 2],
    texel: [f32; 2],
    sigma: f32,
    taps: f32,
    /// 0 ellipse, 1 rounded rectangle, 2 the whole frame.
    shape: f32,
    feather: f32,
    /// Target px from the top-left.
    center: [f32; 2],
    half: [f32; 2],
    size: [f32; 2],
    amount: f32,
    /// Block size (target px) when the region is pixelated, else 0.
    mosaic: f32,
}

/// Taps each side of a blur pass: about one every 1.5 px over 3 sigma, at most 48.
fn blur_taps(sigma: f32) -> f32 {
    (3.0 * sigma / 1.5).ceil().clamp(1.0, 48.0)
}

const MODE_STRAIGHT: u32 = 0;
const MODE_SOLID: u32 = 1;
const MODE_GLOW: u32 = 2;
const MODE_PREMULTIPLIED: u32 = 3;
const MODE_SHADOW: u32 = 4;
const MODE_BOX_SHADOW: u32 = 5;
const MODE_GRADIENT: u32 = 6;
/// A video whose file is its picture (colour premultiplied) over its alpha as grey.
const MODE_STACKED: u32 = 7;

struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl Target {
    fn new(
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        extra: wgpu::TextureUsages,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | extra,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture,
            view,
            width: width.max(1),
            height: height.max(1),
            format,
        }
    }
}

struct TextSlot {
    key: u64,
    glow_key: u64,
    image: Target,
    /// Blurred copies of the text, each (scratch, result): the glow's close
    /// and wide layers first (`glow_layers` of them), then the shadow if any.
    glows: Vec<(Target, Target)>,
    glow_layers: usize,
    shadow_layer: Option<usize>,
    /// Output pixels the text image covers (equal to its texel size).
    size: [f32; 2],
    /// The lines' box inside the image (for a callout's line).
    block: [f32; 2],
    /// The box around the glyphs shown: centre offset from the image's, size
    /// (for the background, which grows with the words).
    shown_box: [f32; 4],
    /// The label's line box (width, height) and how far its centre sits above the image's.
    label: Option<[f32; 3]>,
    last_used: u64,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    width: u32,
    height: u32,
    accum: [Target; 2],
    /// The picture beneath a blurring adjustment, blurred across (made on first use).
    blur_scratch: Option<Target>,
    /// Whether a region's blur draws only its box (off: the whole frame, as
    /// before Nov 3; for comparing the two).
    blur_bounds: bool,
    output: Target,
    #[cfg(not(target_arch = "wasm32"))]
    readback: Option<wgpu::Buffer>,
    /// The output as an export's 4:2:0 (made on first use, for this output).
    #[cfg(not(target_arch = "wasm32"))]
    yuv420: Option<Yuv420>,
    /// An export's other size or shape (`set_framing`): what's read back.
    #[cfg(not(target_arch = "wasm32"))]
    framer: Option<frame::Framer>,
    layer_layout: wgpu::BindGroupLayout,
    over_pipeline: wgpu::RenderPipeline,
    multiply_pipeline: wgpu::RenderPipeline,
    screen_pipeline: wgpu::RenderPipeline,
    adjust_pipeline: wgpu::RenderPipeline,
    blur_pipeline: wgpu::RenderPipeline,
    /// The blur's first pass into `blur_scratch`, then its second over the picture.
    blur_accum_pipeline: wgpu::RenderPipeline,
    region_layout: wgpu::BindGroupLayout,
    region_blur_pipeline: wgpu::RenderPipeline,
    /// The same region blur written to an 8-bit source texture: media masks
    /// hide the source before a clip's crop, zoom or reframe scales it (#182).
    region_blur_source_pipeline: wgpu::RenderPipeline,
    present_pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    present_shader: wgpu::ShaderModule,
    /// Frames drawn over nothing, their alpha kept (`set_see_through`): the
    /// final pass that keeps it.
    see_through: Option<wgpu::RenderPipeline>,
    pipeline_layout: wgpu::PipelineLayout,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,
    blank: Target,
    videos: HashMap<String, Target>,
    /// Masked copies of video textures, by the same key (`render`'s media
    /// masks are made once a source frame, not once a layer).
    masked_videos: HashMap<String, MaskedVideo>,
    /// A 4:2:0 video's planes as uploaded (`upload_video_yuv420`), by the
    /// same key as its picture in `videos`, and their conversion.
    video_planes: HashMap<String, VideoPlanes>,
    yuv420_in: Option<wgpu::RenderPipeline>,
    texts: HashMap<String, TextSlot>,
    fonts: FontBook,
    glyphs: GlyphCache,
    /// Sound levels by media id: one byte (peak, 0..255) per 1/PEAKS_PER_SECOND s.
    peaks: HashMap<String, Vec<u8>>,
    frame_counter: u64,
    /// Bind groups by the texture view they bind, kept while it's drawn
    /// (a frame binds the same few views dozens of times: the accumulators,
    /// the blank, each video's and text's texture) and made again for a new
    /// uniform buffer. With the frame each was last used in.
    binds: RefCell<HashMap<wgpu::TextureView, (wgpu::BindGroup, u64)>>,
}

/// The conversion of the output to 4:2:0 and the planes it writes.
#[cfg(not(target_arch = "wasm32"))]
struct Yuv420 {
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    planes: wgpu::Buffer,
}

/// A 4:2:0 video's Y, U and V textures and the bind group converting them.
struct VideoPlanes {
    size: (u32, u32),
    textures: [wgpu::Texture; 3],
    group: wgpu::BindGroup,
}

/// A source frame with its media masks applied: the first pass's scratch,
/// two outputs the masks ping-pong between, and what they were made from.
struct MaskedVideo {
    scratch: Target,
    outputs: [Target; 2],
    /// Which output holds the finished picture.
    last: usize,
    key: u64,
    /// A new frame was written to its source since it was made (`video_texture_in`): made again when next drawn,
    /// even at the same source time (a pending decode's stand-in, a proxy swapped for the original).
    stale: bool,
}

/// What a masked source texture was made from: its decoded size and source
/// time, and every active mask's bits. The same time decoded again uses the
/// copy already made; a new frame or mask makes it again.
fn media_masks_key(
    width: u32,
    height: u32,
    source_time: f64,
    masks: &[edit_core::MediaMask],
    stacked: bool,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    width.hash(&mut hasher);
    height.hash(&mut hasher);
    source_time.to_bits().hash(&mut hasher);
    stacked.hash(&mut hasher);
    for mask in masks {
        for value in [
            mask.x,
            mask.y,
            mask.width,
            mask.height,
            mask.radius,
            mask.feather,
            mask.mosaic,
        ] {
            value.to_bits().hash(&mut hasher);
        }
        (mask.shape == edit_core::BlurShape::Rect).hash(&mut hasher);
        (mask.style == edit_core::BlurStyle::Smooth).hash(&mut hasher);
        mask.purpose.map(|purpose| purpose as u8).hash(&mut hasher);
    }
    hasher.finish()
}

/// One separable region blur (`shaders/blur.wgsl` across into `scratch_view`,
/// `shaders/region_blur.wgsl` down over `sharp` into `output_view`), shared by
/// adjustment layers and media masks. `width`/`height` are the target's pixels;
/// `Blur`'s coordinates are measured in them. `bounded` draws the first pass
/// only where the second can read it.
#[allow(clippy::too_many_arguments)]
fn blur_region_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    uniforms: &wgpu::Buffer,
    sampler: &wgpu::Sampler,
    region_layout: &wgpu::BindGroupLayout,
    first_pipeline: &wgpu::RenderPipeline,
    second_pipeline: &wgpu::RenderPipeline,
    first_group: &wgpu::BindGroup,
    encoder: &mut wgpu::CommandEncoder,
    slots: &mut SlotWriter,
    width: u32,
    height: u32,
    sharp: &wgpu::TextureView,
    scratch_view: &wgpu::TextureView,
    output_view: &wgpu::TextureView,
    blur: &edit_core::Blur,
    opacity: f32,
    bounded: bool,
) {
    let (width, height) = (width as f32, height as f32);
    let texel = [1.0 / width, 1.0 / height];
    let is_smooth = blur.style == edit_core::BlurStyle::Smooth && !blur.is_whole_frame();
    // A mosaic's block is one colour: about its average, from a blur a third its size.
    // A smooth fill only pre-blurs the clean outer border ring slightly (matching edit-clean).
    let sigma = if is_smooth {
        (height / 540.0 * 3.0).clamp(2.0, 8.0)
    } else if blur.mosaic > 0.0 {
        (blur.mosaic * 0.35).max(0.5)
    } else {
        blur.radius.max(0.5)
    };
    let feather = if is_smooth && blur.feather <= 0.0 {
        (height / 540.0 * 16.0).max(8.0)
    } else {
        blur.feather.max(0.0)
    };
    let taps = blur_taps(sigma);
    let across = BlurUniforms {
        dir: [1.0, 0.0],
        texel,
        sigma,
        taps,
        _pad: [0.0; 2],
    };
    let offset = slots.push(queue, uniforms, bytemuck::bytes_of(&across));
    // The first pass only where the second reads it: the region's box
    // grown by where its feather still covers and the second pass's
    // reach (3σ, a texel for the filtering). The second pass leaves
    // everything outside its feather sharp without a tap. Kroger's blurs
    // are bands a fifth of the frame high; both passes ran over all of
    // it, half of its render (Nov 3).
    let bounds = (bounded && !blur.is_whole_frame()).then(|| {
        let grow = 2.0 * feather.max(1.0) + 3.0 * sigma + 8.0;
        let (cx, cy) = (width / 2.0 + blur.x, height / 2.0 + blur.y);
        let (hw, hh) = (blur.width / 2.0 + grow, blur.height / 2.0 + grow);
        let x0 = (cx - hw).floor().clamp(0.0, width);
        let y0 = (cy - hh).floor().clamp(0.0, height);
        let x1 = (cx + hw).ceil().clamp(0.0, width);
        let y1 = (cy + hh).ceil().clamp(0.0, height);
        let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
        // Off the frame: one pixel drawn (a scissor can't be empty), the
        // second pass still copies the picture across.
        if w == 0 || h == 0 {
            [0, 0, 1, 1]
        } else {
            [x0 as u32, y0 as u32, w, h]
        }
    });
    draw_within(
        encoder,
        first_pipeline,
        scratch_view,
        first_group,
        offset,
        3,
        Some(wgpu::Color::TRANSPARENT),
        bounds,
    );
    let down = RegionBlurUniforms {
        dir: [0.0, 1.0],
        texel,
        sigma,
        taps,
        shape: if blur.is_whole_frame() {
            2.0
        } else if is_smooth {
            match blur.shape {
                edit_core::BlurShape::Ellipse => 3.0,
                edit_core::BlurShape::Rect => 4.0,
            }
        } else {
            match blur.shape {
                edit_core::BlurShape::Ellipse => 0.0,
                edit_core::BlurShape::Rect => 1.0,
            }
        },
        feather,
        center: [width / 2.0 + blur.x, height / 2.0 + blur.y],
        half: [blur.width / 2.0, blur.height / 2.0],
        size: [width, height],
        amount: opacity.clamp(0.0, 1.0),
        mosaic: blur.mosaic.max(0.0),
    };
    let offset = slots.push(queue, uniforms, bytemuck::bytes_of(&down));
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: region_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniforms,
                    offset: 0,
                    size: wgpu::BufferSize::new(UNIFORM_SLOT),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(scratch_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(sharp),
            },
        ],
    });
    draw(
        encoder,
        second_pipeline,
        output_view,
        &group,
        offset,
        3,
        Some(wgpu::Color::TRANSPARENT),
    );
}

/// Resolution of the sound levels a waveform reads (as the media cache's peaks.bin).
pub const PEAKS_PER_SECOND: f64 = 100.0;

fn fullscreen_source(body: &str) -> String {
    format!("{}\n{}", include_str!("shaders/fullscreen.wgsl"), body)
}

impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, width: u32, height: u32) -> Self {
        let layer_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("edit layer"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("edit"),
            bind_group_layouts: &[Some(&layer_layout)],
            immediate_size: 0,
        });
        // The layer layout plus a second texture: the sharp picture a blur is laid over.
        let region_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("edit region blur"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let region_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("edit region blur"),
                bind_group_layouts: &[Some(&region_layout)],
                immediate_size: 0,
            });
        let shader = |label: &str, source: String| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        let layer_shader = shader("edit layer", include_str!("shaders/layer.wgsl").to_owned());
        let adjust_shader = shader(
            "edit adjust",
            fullscreen_source(include_str!("shaders/adjust.wgsl")),
        );
        let blur_shader = shader(
            "edit blur",
            fullscreen_source(include_str!("shaders/blur.wgsl")),
        );
        let region_blur_shader = shader(
            "edit region blur",
            fullscreen_source(include_str!("shaders/region_blur.wgsl")),
        );
        let present_shader = shader(
            "edit present",
            fullscreen_source(include_str!("shaders/present.wgsl")),
        );

        let premultiplied_over = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let over_pipeline = make_pipeline(
            &device,
            &pipeline_layout,
            &layer_shader,
            ACCUM_FORMAT,
            Some(premultiplied_over),
            "edit over",
        );
        let multiply_pipeline = make_pipeline(
            &device,
            &pipeline_layout,
            &layer_shader,
            ACCUM_FORMAT,
            Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Dst,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: premultiplied_over.alpha,
            }),
            "edit multiply",
        );
        let screen_pipeline = make_pipeline(
            &device,
            &pipeline_layout,
            &layer_shader,
            ACCUM_FORMAT,
            Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrc,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: premultiplied_over.alpha,
            }),
            "edit screen",
        );
        let adjust_pipeline = make_pipeline(
            &device,
            &pipeline_layout,
            &adjust_shader,
            ACCUM_FORMAT,
            None,
            "edit adjust",
        );
        let blur_pipeline = make_pipeline(
            &device,
            &pipeline_layout,
            &blur_shader,
            SOURCE_FORMAT,
            None,
            "edit blur",
        );
        let blur_accum_pipeline = make_pipeline(
            &device,
            &pipeline_layout,
            &blur_shader,
            ACCUM_FORMAT,
            None,
            "edit blur accum",
        );
        let region_blur_pipeline = make_pipeline(
            &device,
            &region_pipeline_layout,
            &region_blur_shader,
            ACCUM_FORMAT,
            None,
            "edit region blur",
        );
        let region_blur_source_pipeline = make_pipeline(
            &device,
            &region_pipeline_layout,
            &region_blur_shader,
            SOURCE_FORMAT,
            None,
            "edit region blur source",
        );

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("edit uniforms"),
            size: UNIFORM_SLOT * UNIFORM_SLOTS,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("edit linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let blank = Target::new(
            &device,
            "edit blank",
            1,
            1,
            SOURCE_FORMAT,
            wgpu::TextureUsages::COPY_DST,
        );
        let accum = [
            Target::new(
                &device,
                "edit accum a",
                width,
                height,
                ACCUM_FORMAT,
                wgpu::TextureUsages::empty(),
            ),
            Target::new(
                &device,
                "edit accum b",
                width,
                height,
                ACCUM_FORMAT,
                wgpu::TextureUsages::empty(),
            ),
        ];
        let output = Target::new(
            &device,
            "edit output",
            width,
            height,
            OUTPUT_FORMAT,
            wgpu::TextureUsages::COPY_SRC,
        );
        Self {
            device,
            queue,
            width: width.max(1),
            height: height.max(1),
            accum,
            blur_scratch: None,
            blur_bounds: true,
            output,
            #[cfg(not(target_arch = "wasm32"))]
            readback: None,
            #[cfg(not(target_arch = "wasm32"))]
            yuv420: None,
            #[cfg(not(target_arch = "wasm32"))]
            framer: None,
            layer_layout,
            over_pipeline,
            multiply_pipeline,
            screen_pipeline,
            adjust_pipeline,
            blur_pipeline,
            blur_accum_pipeline,
            region_layout,
            region_blur_pipeline,
            region_blur_source_pipeline,
            present_pipelines: HashMap::new(),
            present_shader,
            see_through: None,
            pipeline_layout,
            uniforms,
            sampler,
            blank,
            videos: HashMap::new(),
            masked_videos: HashMap::new(),
            video_planes: HashMap::new(),
            yuv420_in: None,
            texts: HashMap::new(),
            fonts: FontBook::default(),
            glyphs: GlyphCache::default(),
            peaks: HashMap::new(),
            frame_counter: 0,
            binds: RefCell::default(),
        }
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn fonts_mut(&mut self) -> &mut FontBook {
        &mut self.fonts
    }

    /// Changes the composite resolution (project settings changed).
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) == (self.width, self.height) {
            return;
        }
        self.width = width;
        self.height = height;
        self.accum = [
            Target::new(
                &self.device,
                "edit accum a",
                width,
                height,
                ACCUM_FORMAT,
                wgpu::TextureUsages::empty(),
            ),
            Target::new(
                &self.device,
                "edit accum b",
                width,
                height,
                ACCUM_FORMAT,
                wgpu::TextureUsages::empty(),
            ),
        ];
        self.blur_scratch = None;
        self.output = Target::new(
            &self.device,
            "edit output",
            width,
            height,
            OUTPUT_FORMAT,
            wgpu::TextureUsages::COPY_SRC,
        );
        self.texts.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.readback = None;
            self.yuv420 = None;
            let framing = self.framer.take().map(|framer| framer.framing);
            self.set_framing(framing);
        }
    }

    /// Frames each render to an export's other size or shape (`frame.rs`):
    /// the readbacks (`copy_output_to`, `copy_output_yuv420_to`,
    /// `read_output`) then give the framed picture, at its size. `None` (or
    /// the render's own size, stretched) reads the render as it is.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_framing(&mut self, framing: Option<frame::Framing>) {
        self.readback = None;
        self.yuv420 = None;
        self.framer = framing
            .filter(|framing| {
                framing.fill != frame::Fill::Stretch
                    || (framing.width, framing.height) != (self.width, self.height)
            })
            .map(|framing| {
                frame::Framer::new(
                    &self.device,
                    &self.output.view,
                    (self.width, self.height),
                    framing,
                )
            });
    }

    /// What the readbacks read: the framed picture, else the output.
    #[cfg(not(target_arch = "wasm32"))]
    fn picture(&self) -> (&wgpu::TextureView, u32, u32) {
        match &self.framer {
            Some(framer) => (&framer.view, framer.framing.width, framer.framing.height),
            None => (&self.output.view, self.width, self.height),
        }
    }

    /// The size the readbacks give (`set_framing`'s, else the render's).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn picture_size(&self) -> (u32, u32) {
        let (_, width, height) = self.picture();
        (width, height)
    }

    /// The texture a media's current frame should be uploaded into, sized
    /// `width`×`height`. Usable as a `copy_external_image_to_texture` target.
    pub fn video_texture(&mut self, media: &str, width: u32, height: u32) -> &wgpu::Texture {
        self.video_texture_in(media, width, height, SOURCE_FORMAT)
    }

    /// As `video_texture`, in `format` (RGBA8 or BGRA8: sampled the same way).
    fn video_texture_in(
        &mut self,
        media: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> &wgpu::Texture {
        if let Some(masked) = self.masked_videos.get_mut(media) {
            masked.stale = true;
        }
        let make = || {
            Target::new(
                &self.device,
                "edit video",
                width,
                height,
                format,
                wgpu::TextureUsages::COPY_DST,
            )
        };
        let target = match self.videos.entry(media.to_owned()) {
            Entry::Occupied(entry) => {
                let target = entry.into_mut();
                if target.width != width.max(1)
                    || target.height != height.max(1)
                    || target.format != format
                {
                    *target = make();
                }
                target
            }
            Entry::Vacant(entry) => entry.insert(make()),
        };
        &target.texture
    }

    /// One of the two composite targets `render` ping-pongs between (0 or 1).
    fn accum(&self, index: usize) -> &Target {
        let [first, second] = &self.accum;
        if index == 0 {
            first
        } else {
            second
        }
    }

    /// Native path: upload a decoded RGBA8 frame.
    pub fn upload_video_rgba(&mut self, media: &str, width: u32, height: u32, rgba: &[u8]) {
        self.upload_video(media, width, height, rgba, false);
    }

    /// Native path: upload a decoded frame, BGRA8 (`bgra`: the order video
    /// decoders produce, so no conversion on the CPU) or RGBA8. The shaders
    /// sample both alike, so compositing is identical.
    pub fn upload_video(
        &mut self,
        media: &str,
        width: u32,
        height: u32,
        pixels: &[u8],
        bgra: bool,
    ) {
        let format = if bgra {
            wgpu::TextureFormat::Bgra8Unorm
        } else {
            SOURCE_FORMAT
        };
        let texture = self.video_texture_in(media, width, height, format).clone();
        let rgba = pixels;
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Whether a `width`-wide RGBA or BGRA frame can be uploaded from a
    /// staging buffer (`upload_video_staged`): its rows a whole multiple of
    /// wgpu's copy alignment (256 bytes: 1920 and 1280 wide, not 1080).
    pub fn staged_fits(width: u32) -> bool {
        (width * 4).is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
    }

    /// `upload_video` from a buffer a decoder wrote the frame into while it
    /// was mapped (MAP_WRITE | COPY_SRC, rows `width * 4` bytes, unmapped
    /// now): copied into the video's texture on the GPU. `write_texture` copied
    /// each frame on the CPU first, a third of a Mac export's busy time
    /// (kenobi, M1, Nov 17: `_platform_memmove` under `Queue::write_texture`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn upload_video_staged(
        &mut self,
        media: &str,
        width: u32,
        height: u32,
        buffer: &wgpu::Buffer,
        bgra: bool,
    ) -> wgpu::SubmissionIndex {
        let format = if bgra {
            wgpu::TextureFormat::Bgra8Unorm
        } else {
            SOURCE_FORMAT
        };
        let texture = self.video_texture_in(media, width, height, format).clone();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit staged upload"),
            });
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(width * 4),
                    rows_per_image: Some(height),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()])
    }

    /// `upload_video` for a frame as BT.709 TV-range 4:2:0 planes (Y, U, V,
    /// tight; an even `width` and `height`): turned into the video's RGBA on
    /// the GPU (`shaders/yuv420_in.wgsl`) as FFmpeg would have on the CPU, so
    /// a decoder pipes 1.5 bytes a pixel and converts nothing. FFmpeg's
    /// conversion halved a 1080p decoder, 161 frames a second against 313
    /// (Nov 8).
    pub fn upload_video_yuv420(&mut self, media: &str, width: u32, height: u32, planes: &[u8]) {
        let (luma, chroma) = (
            width as usize * height as usize,
            (width / 2) as usize * (height / 2) as usize,
        );
        let (Some(y), Some(u), Some(v)) = (
            planes.get(..luma),
            planes.get(luma..luma + chroma),
            planes.get(luma + chroma..luma + 2 * chroma),
        ) else {
            return;
        };
        let pipeline = self
            .yuv420_in
            .get_or_insert_with(|| {
                let module = self
                    .device
                    .create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("edit yuv420 in"),
                        source: wgpu::ShaderSource::Wgsl(
                            include_str!("shaders/yuv420_in.wgsl").into(),
                        ),
                    });
                self.device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some("edit yuv420 in"),
                        layout: None,
                        vertex: wgpu::VertexState {
                            module: &module,
                            entry_point: Some("vs"),
                            buffers: &[],
                            compilation_options: Default::default(),
                        },
                        fragment: Some(wgpu::FragmentState {
                            module: &module,
                            entry_point: Some("fs"),
                            targets: &[Some(SOURCE_FORMAT.into())],
                            compilation_options: Default::default(),
                        }),
                        primitive: Default::default(),
                        depth_stencil: None,
                        multisample: Default::default(),
                        multiview_mask: None,
                        cache: None,
                    })
            })
            .clone();
        let made = self
            .video_planes
            .get(media)
            .is_some_and(|planes| planes.size == (width, height));
        if !made {
            let plane = |label: &str, width: u32, height: u32| {
                self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: width.max(1),
                        height: height.max(1),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            };
            let textures = [
                plane("edit video Y", width, height),
                plane("edit video U", width / 2, height / 2),
                plane("edit video V", width / 2, height / 2),
            ];
            let views = textures
                .each_ref()
                .map(|texture| texture.create_view(&Default::default()));
            let entries: Vec<wgpu::BindGroupEntry> = views
                .iter()
                .enumerate()
                .map(|(binding, view)| wgpu::BindGroupEntry {
                    binding: binding as u32,
                    resource: wgpu::BindingResource::TextureView(view),
                })
                .collect();
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("edit yuv420 in"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            });
            self.video_planes.insert(
                media.to_owned(),
                VideoPlanes {
                    size: (width, height),
                    textures,
                    group,
                },
            );
        }
        let Some(planes) = self.video_planes.get(media) else {
            return;
        };
        for (texture, bytes, row) in [
            (&planes.textures[0], y, width),
            (&planes.textures[1], u, width / 2),
            (&planes.textures[2], v, width / 2),
        ] {
            let size = texture.size();
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(size.height),
                },
                size,
            );
        }
        let group = planes.group.clone();
        self.video_texture_in(media, width, height, SOURCE_FORMAT);
        let Some(target) = self.videos.get(media) else {
            return;
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit yuv420 in"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("edit yuv420 in"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
    }

    pub fn forget_video(&mut self, media: &str) {
        self.videos.remove(media);
        self.masked_videos.remove(media);
        self.video_planes.remove(media);
    }

    /// Sound levels a waveform reads for `media`: peaks.bin from the media cache.
    pub fn set_peaks(&mut self, media: &str, peaks: Vec<u8>) {
        self.peaks.insert(media.to_owned(), peaks);
    }

    pub fn has_peaks(&self, media: &str) -> bool {
        self.peaks.contains_key(media)
    }

    /// Forgets every media's levels (another project's media ids may mean other files).
    pub fn clear_peaks(&mut self) {
        self.peaks.clear();
    }

    /// Lets go of what a render leaves behind (videos' textures and planes,
    /// texts and their glows, the blur's scratch, readbacks, sound levels),
    /// keeping the device and the frame's own targets: a renderer kept waiting
    /// for the next frame holds no more than an empty one. Made again as drawn.
    pub fn release(&mut self) {
        self.videos.clear();
        self.masked_videos.clear();
        self.video_planes.clear();
        self.texts.clear();
        self.peaks.clear();
        self.blur_scratch = None;
        self.binds.borrow_mut().clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.readback = None;
            self.yuv420 = None;
        }
    }

    pub fn has_video(&self, media: &str) -> bool {
        self.videos.contains_key(media)
    }

    /// Composites `scene` into the internal output. Present or read it back afterwards.
    pub fn render(&mut self, scene: &Scene) {
        if (scene.width, scene.height) != (self.width, self.height) {
            self.resize(scene.width, scene.height);
        }
        self.frame_counter += 1;
        // Bind groups of views not drawn last frame go (and the textures they
        // hold with them).
        let previous = self.frame_counter - 1;
        self.binds
            .get_mut()
            .retain(|_, (_, used)| *used >= previous);
        // Text with glow/shadow uses several slots. Reusing the last slot on
        // overflow makes earlier draws read another layer's final uniforms.
        let needed = (scene.layers.len() as u64 * 12 + 1).max(UNIFORM_SLOTS) * UNIFORM_SLOT;
        if self.uniforms.size() < needed {
            self.uniforms = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("edit uniforms"),
                size: needed.next_power_of_two(),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            // Every bind group binds the uniforms: made again for the new buffer.
            self.binds.get_mut().clear();
        }
        let half_canvas = [self.width as f32 / 2.0, self.height as f32 / 2.0];
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit frame"),
            });
        let mut slots = SlotWriter::default();
        let mut current = 0_usize;

        let base = if self.see_through.is_some() {
            wgpu::Color::TRANSPARENT
        } else {
            wgpu::Color::BLACK
        };
        clear(&mut encoder, &self.accum(current).view, base);

        for layer in &scene.layers {
            match layer {
                Layer::Video {
                    clip,
                    media,
                    source_time,
                    transform,
                    opacity,
                    crop,
                    frame,
                    blend,
                    stacked,
                    media_size,
                    masks,
                } => {
                    let key = if self.videos.contains_key(clip) {
                        clip.as_str()
                    } else {
                        media.as_str()
                    };
                    let Some((video_width, video_height, source_view)) = self
                        .videos
                        .get(key)
                        .map(|video| (video.width, video.height, video.view.clone()))
                    else {
                        continue;
                    };
                    if *opacity <= 0.0 {
                        continue;
                    }
                    let texture = if masks.is_empty() {
                        source_view.clone()
                    } else {
                        self.masked_video(
                            &mut encoder,
                            &mut slots,
                            key,
                            &source_view,
                            video_width,
                            video_height,
                            *source_time,
                            masks,
                            *media_size,
                            *stacked,
                        )
                        .unwrap_or_else(|| source_view.clone())
                    };
                    // A stacked file's picture is its top half.
                    let picture_height = if *stacked {
                        video_height as f32 / 2.0
                    } else {
                        video_height as f32
                    };
                    let fit = (self.width as f32 / video_width as f32)
                        .min(self.height as f32 / picture_height);
                    let size = [video_width as f32 * fit, picture_height * fit];
                    // A crop draws less of the picture where it was: a smaller quad,
                    // moved towards the side that's kept, turned and scaled with it.
                    let kept = [
                        (1.0 - crop.left - crop.right).max(0.01),
                        (1.0 - crop.top - crop.bottom).max(0.01),
                    ];
                    let shift = [
                        (crop.left - crop.right) / 2.0 * size[0] * transform.scale,
                        (crop.top - crop.bottom) / 2.0 * size[1] * transform.scale,
                    ];
                    let (sin, cos) = transform.rotation.to_radians().sin_cos();
                    let placed = Transform {
                        x: transform.x + shift[0] * cos - shift[1] * sin,
                        y: transform.y + shift[0] * sin + shift[1] * cos,
                        ..*transform
                    };
                    let shown = [size[0] * kept[0], size[1] * kept[1]];
                    // A printed photo: a soft shadow down and to the right, then
                    // the border, then the picture on it.
                    if let Some(frame) = frame {
                        let scale = transform.scale.max(0.0);
                        let outer = [
                            shown[0] + 2.0 * frame.width.max(0.0),
                            shown[1] + 2.0 * frame.width.max(0.0),
                        ];
                        if frame.shadow > 0.0 && scale > 0.0 {
                            let sigma = (0.012 * self.height as f32 * scale).max(0.01);
                            let distance = 0.008 * self.height as f32 * scale;
                            let (sin, cos) = transform.rotation.to_radians().sin_cos();
                            let (dx, dy) = (distance * 0.5, distance);
                            let moved = Transform {
                                x: placed.x + dx * cos - dy * sin,
                                y: placed.y + dx * sin + dy * cos,
                                ..placed
                            };
                            let reach = 3.0 * sigma / scale;
                            let uniforms = LayerUniforms {
                                blur: sigma,
                                ..quad_uniforms(
                                    &moved,
                                    [outer[0] + 2.0 * reach, outer[1] + 2.0 * reach],
                                    half_canvas,
                                    *opacity,
                                    [0.0, 0.0, 0.0, frame.shadow.clamp(0.0, 1.0)],
                                    MODE_BOX_SHADOW,
                                )
                            };
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&self.blank.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                        if frame.glow > 0.0 && scale > 0.0 {
                            let sigma = 9.0 * self.height as f32 / 1080.0 * scale;
                            let reach = 3.0 * sigma / scale;
                            let uniforms = LayerUniforms {
                                blur: sigma.max(0.01),
                                ..quad_uniforms(
                                    &placed,
                                    [outer[0] + 2.0 * reach, outer[1] + 2.0 * reach],
                                    half_canvas,
                                    *opacity,
                                    [
                                        frame.color.0[0],
                                        frame.color.0[1],
                                        frame.color.0[2],
                                        frame.glow.clamp(0.0, 1.0),
                                    ],
                                    MODE_BOX_SHADOW,
                                )
                            };
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&self.blank.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                        if frame.width > 0.0 {
                            let uniforms = LayerUniforms {
                                corner_radius: (frame.radius + frame.width).max(0.0) * scale,
                                ..quad_uniforms(
                                    &placed,
                                    outer,
                                    half_canvas,
                                    *opacity,
                                    frame.color.0,
                                    MODE_SOLID,
                                )
                            };
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&self.blank.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                    }
                    let uniforms = LayerUniforms {
                        corner_radius: frame
                            .map_or(0.0, |f| f.radius.max(0.0) * transform.scale.max(0.0)),
                        uv: [crop.left, crop.top, 1.0 - crop.right, 1.0 - crop.bottom],
                        ..quad_uniforms(
                            &placed,
                            shown,
                            half_canvas,
                            *opacity,
                            [1.0; 4],
                            if *stacked {
                                MODE_STACKED
                            } else {
                                MODE_STRAIGHT
                            },
                        )
                    };
                    let offset =
                        slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&uniforms));
                    let group = self.bind(&texture);
                    draw(
                        &mut encoder,
                        match blend {
                            edit_core::BlendMode::Normal => &self.over_pipeline,
                            edit_core::BlendMode::Multiply => &self.multiply_pipeline,
                            edit_core::BlendMode::Screen => &self.screen_pipeline,
                        },
                        &self.accum(current).view,
                        &group,
                        offset,
                        4,
                        None,
                    );
                }
                Layer::Solid {
                    color,
                    opacity,
                    gradient,
                } => {
                    if *opacity <= 0.0 {
                        continue;
                    }
                    let uniforms = LayerUniforms {
                        center: [0.0, 0.0],
                        size: [self.width as f32, self.height as f32],
                        half_canvas,
                        rotation: 0.0,
                        opacity: *opacity,
                        tint: color.0,
                        mode: if gradient.is_some() {
                            MODE_GRADIENT
                        } else {
                            MODE_SOLID
                        },
                        blur: 0.0,
                        corner_radius: 0.0,
                        _pad: 0,
                        uv: gradient
                            .map_or(WHOLE, |gradient| [gradient.from, gradient.to, 0.0, 0.0]),
                    };
                    let offset =
                        slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&uniforms));
                    let group = self.bind(&self.blank.view);
                    draw(
                        &mut encoder,
                        &self.over_pipeline,
                        &self.accum(current).view,
                        &group,
                        offset,
                        4,
                        None,
                    );
                }
                Layer::Text {
                    clip,
                    text,
                    style,
                    transform,
                    animation,
                    local_frame,
                    opacity,
                    shown_glyphs,
                } => {
                    if *opacity <= 0.0 || text.is_empty() || self.fonts.is_empty() {
                        continue;
                    }
                    // A callout's line draws first; once it reaches the box, the
                    // box fades in and the words start their animation.
                    let (line_opacity, line_frame) = (*opacity, *local_frame);
                    let (shown, words_frame) =
                        style
                            .leader
                            .as_deref()
                            .map_or((1.0, *local_frame), |leader| {
                                (
                                    ((*local_frame - leader.draw) / leader.fade.max(1e-3))
                                        .clamp(0.0, 1.0),
                                    *local_frame - leader.draw,
                                )
                            });
                    let opacity = &(*opacity * shown);
                    let local_frame = &words_frame;
                    // A fade-in is the words' opacity rather than a new raster
                    // every frame; the box behind them doesn't fade.
                    let words_opacity =
                        *opacity * text_fade(animation, *local_frame, style).unwrap_or(1.0);
                    if !self.prepare_text(
                        &mut encoder,
                        &mut slots,
                        clip,
                        text,
                        style,
                        transform,
                        animation,
                        *local_frame,
                        *shown_glyphs,
                    ) {
                        continue;
                    }
                    let Some(slot) = self.texts.get(clip) else {
                        continue;
                    };
                    let placed = Transform {
                        scale: 1.0,
                        ..*transform
                    };
                    let scale = transform.scale.max(0.0);
                    // 0. A callout's line, drawn in from its point to the box
                    // (under the box, so it ends cleanly at it).
                    if let Some(leader) = style.leader.as_deref() {
                        let pad = style.background.map_or([0.0, 0.0], |background| {
                            [
                                background.pad_x + background.border,
                                background.pad_y + background.border,
                            ]
                        });
                        let half = [
                            slot.block[0] / 2.0 + pad[0] * scale,
                            slot.block[1] / 2.0 + pad[1] * scale,
                        ];
                        let (to_x, to_y) = match leader.attach {
                            // The middle of the side facing the point.
                            edit_core::LeaderAttach::Side => (
                                placed.x + half[0] * if leader.x < placed.x { -1.0 } else { 1.0 },
                                placed.y,
                            ),
                            // Where the way to the centre crosses the edge (box unturned).
                            edit_core::LeaderAttach::Nearest => {
                                let (dx, dy) = (placed.x - leader.x, placed.y - leader.y);
                                let inside = (half[0] / dx.abs().max(1e-3))
                                    .min(half[1] / dy.abs().max(1e-3))
                                    .min(1.0);
                                (placed.x - dx * inside, placed.y - dy * inside)
                            }
                        };
                        let (dx, dy) = (to_x - leader.x, to_y - leader.y);
                        let length = (dx * dx + dy * dy).sqrt();
                        let drawn = length * (line_frame / leader.draw.max(1e-3)).clamp(0.0, 1.0);
                        if drawn > 0.5 {
                            let (ux, uy) = (dx / length, dy / length);
                            let line = Transform {
                                x: leader.x + ux * drawn / 2.0,
                                y: leader.y + uy * drawn / 2.0,
                                rotation: uy.atan2(ux).to_degrees(),
                                ..placed
                            };
                            let uniforms = quad_uniforms(
                                &line,
                                [drawn, leader.width * scale],
                                half_canvas,
                                line_opacity,
                                leader.color.0,
                                MODE_SOLID,
                            );
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&self.blank.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                    }
                    // 1. The box behind the lines, around the words shown so far.
                    if let Some(background) = style
                        .background
                        .filter(|_| slot.shown_box[2] > 0.0 && slot.shown_box[3] > 0.0)
                    {
                        let [dx, dy, w, h] = slot.shown_box;
                        let size = [
                            w + 2.0 * background.pad_x * scale,
                            h + 2.0 * background.pad_y * scale,
                        ];
                        let (sin, cos) = transform.rotation.to_radians().sin_cos();
                        let boxed = Transform {
                            x: placed.x + dx * cos - dy * sin,
                            y: placed.y + dx * sin + dy * cos,
                            ..placed
                        };
                        // A shadow, cast by the box (the text's own would be hidden
                        // behind it): the box grown by `size`, blurred by `blur`,
                        // worked out exactly in the shader (a Gaussian-blurred box).
                        if let Some(shadow) = style.shadow {
                            let angle = shadow.angle.to_radians();
                            // The same falloff as the old stack of copies, which faded
                            // linearly over 2 * blur: a Gaussian of equal slope.
                            let sigma = (2.0 * shadow.blur * scale
                                / (2.0 * std::f32::consts::PI).sqrt())
                            .max(0.01);
                            // The quad reaches 3 sigma past the shape, where it's gone.
                            let reach =
                                shadow.size * scale + background.border * scale + 3.0 * sigma;
                            let moved = Transform {
                                x: boxed.x + shadow.distance * scale * angle.sin(),
                                y: boxed.y - shadow.distance * scale * angle.cos(),
                                ..placed
                            };
                            let mut tint = shadow.color.0;
                            tint[3] *= shadow.opacity;
                            let uniforms = LayerUniforms {
                                blur: sigma,
                                ..quad_uniforms(
                                    &moved,
                                    [size[0] + 2.0 * reach, size[1] + 2.0 * reach],
                                    half_canvas,
                                    *opacity,
                                    tint,
                                    MODE_BOX_SHADOW,
                                )
                            };
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&self.blank.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                        let mut tint = background.color.0;
                        tint[3] *= background.opacity;
                        let uniforms =
                            quad_uniforms(&boxed, size, half_canvas, *opacity, tint, MODE_SOLID);
                        let offset =
                            slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&uniforms));
                        let group = self.bind(&self.blank.view);
                        draw(
                            &mut encoder,
                            &self.over_pipeline,
                            &self.accum(current).view,
                            &group,
                            offset,
                            4,
                            None,
                        );
                        // Its border: four strips just outside it, turned with it.
                        if background.border > 0.0 {
                            let line = background.border * scale;
                            let [w, h] = size;
                            let strips = [
                                ([w + 2.0 * line, line], [0.0, -(h + line) / 2.0]),
                                ([w + 2.0 * line, line], [0.0, (h + line) / 2.0]),
                                ([line, h], [-(w + line) / 2.0, 0.0]),
                                ([line, h], [(w + line) / 2.0, 0.0]),
                            ];
                            for (strip, [dx, dy]) in strips {
                                let edge = Transform {
                                    x: boxed.x + dx * cos - dy * sin,
                                    y: boxed.y + dx * sin + dy * cos,
                                    ..placed
                                };
                                let uniforms = quad_uniforms(
                                    &edge,
                                    strip,
                                    half_canvas,
                                    *opacity,
                                    background.border_color.0,
                                    MODE_SOLID,
                                );
                                let offset = slots.push(
                                    &self.queue,
                                    &self.uniforms,
                                    bytemuck::bytes_of(&uniforms),
                                );
                                draw(
                                    &mut encoder,
                                    &self.over_pipeline,
                                    &self.accum(current).view,
                                    &group,
                                    offset,
                                    4,
                                    None,
                                );
                            }
                        }
                        // The label's own, smaller box above.
                        if let (Some([label_w, label_h, above]), Some(label)) =
                            (slot.label, style.label.as_ref())
                        {
                            let ratio = label.size / style.size.max(1.0);
                            let size = [
                                label_w + 2.0 * background.pad_x * ratio * scale,
                                label_h + 2.0 * background.pad_y * ratio * scale,
                            ];
                            let lifted = Transform {
                                y: placed.y - above,
                                ..placed
                            };
                            let uniforms = quad_uniforms(
                                &lifted,
                                size,
                                half_canvas,
                                *opacity,
                                tint,
                                MODE_SOLID,
                            );
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&self.blank.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                    }
                    // 2. The drop shadow, offset along its angle (clockwise from up).
                    if let (Some(shadow), Some(index)) = (style.shadow, slot.shadow_layer) {
                        if let Some((_, blurred)) = slot.glows.get(index) {
                            let angle = shadow.angle.to_radians();
                            let moved = Transform {
                                x: transform.x + shadow.distance * scale * angle.sin(),
                                y: transform.y - shadow.distance * scale * angle.cos(),
                                ..placed
                            };
                            let mut tint = shadow.color.0;
                            tint[3] *= shadow.opacity;
                            let uniforms = quad_uniforms(
                                &moved,
                                slot.size,
                                half_canvas,
                                words_opacity,
                                tint,
                                MODE_SHADOW,
                            );
                            let offset = slots.push(
                                &self.queue,
                                &self.uniforms,
                                bytemuck::bytes_of(&uniforms),
                            );
                            let group = self.bind(&blurred.view);
                            draw(
                                &mut encoder,
                                &self.over_pipeline,
                                &self.accum(current).view,
                                &group,
                                offset,
                                4,
                                None,
                            );
                        }
                    }
                    // 3. The glow: wide first, then close, under the text (repack's glow). 4. The text.
                    let glow = (style.glow.enabled && style.glow.strength > 0.0).then(|| {
                        let mut tint = style.glow.color.unwrap_or(style.color).0;
                        tint[3] *= style.glow.strength;
                        tint
                    });
                    self.draw_slot(
                        &mut encoder,
                        &mut slots,
                        current,
                        clip,
                        &placed,
                        glow,
                        words_opacity,
                        false,
                    );
                }
                Layer::Waveform {
                    clip,
                    sources,
                    seconds,
                    style,
                    transform,
                    opacity,
                } => {
                    if *opacity <= 0.0 {
                        continue;
                    }
                    let levels =
                        waveform_levels(&self.peaks, sources, style, wave_points(style, transform));
                    // Thin strands spread little light when blurred: lift their glow to a neon haze.
                    let boost = match style.kind {
                        edit_core::WaveformKind::Line => 2.6,
                        edit_core::WaveformKind::Bars => 1.0,
                    };
                    self.prepare_waveform(
                        &mut encoder,
                        &mut slots,
                        clip,
                        &levels,
                        style,
                        transform,
                        *seconds,
                    );
                    let placed = Transform {
                        scale: 1.0,
                        ..*transform
                    };
                    let glow = (style.glow.enabled && style.glow.strength > 0.0).then(|| {
                        let mut tint = style.glow.color.unwrap_or(style.color).0;
                        tint[3] *= style.glow.strength * boost;
                        tint
                    });
                    self.draw_slot(
                        &mut encoder,
                        &mut slots,
                        current,
                        clip,
                        &placed,
                        glow,
                        *opacity,
                        style.kind == edit_core::WaveformKind::Line,
                    );
                }
                Layer::Adjustment {
                    grade,
                    shake,
                    glitch,
                    blur,
                    opacity,
                } => {
                    // The blur first, so the grade and shake treat it as the picture.
                    if !blur.is_off() && *opacity > 0.0 {
                        self.blur_region(&mut encoder, &mut slots, current, blur, *opacity);
                        current = 1 - current;
                    }
                    let still = *shake == edit_core::ShakeOffset::default() && glitch.amount == 0.0;
                    if still && (*opacity <= 0.0 || *grade == Grade::default()) {
                        continue;
                    }
                    let uniforms = GradeUniforms {
                        exposure: grade.exposure,
                        contrast: grade.contrast,
                        saturation: grade.saturation,
                        temperature: grade.temperature,
                        vignette: grade.vignette,
                        opacity: opacity.clamp(0.0, 1.0),
                        aspect: self.width as f32 / self.height as f32,
                        _pad: 0.0,
                        shake_x: shake.x / self.height as f32,
                        shake_y: shake.y / self.height as f32,
                        shake_turn: shake.rotation.to_radians(),
                        shake_zoom: shake.zoom.max(0.01),
                        from_x: shake.from_x / self.height as f32,
                        from_y: shake.from_y / self.height as f32,
                        from_turn: shake.from_rotation.to_radians(),
                        mirror: if shake.mirror { 1.0 } else { 0.0 },
                        vignette_x: grade.vignette_x / self.height as f32,
                        vignette_y: grade.vignette_y / self.height as f32,
                        vignette_size: grade.vignette_size.max(0.01),
                        vignette_aspect: grade.vignette_aspect.max(0.05),
                        glitch: glitch.amount / self.width as f32,
                        glitch_slices: glitch.slices.max(1.0),
                        glitch_rgb: glitch.rgb,
                        glitch_seed: glitch.seed,
                        focus_exposure: grade.focus_exposure,
                        vignette_saturation: grade.vignette_saturation,
                        leak: grade.leak.max(0.0),
                        leak_x: grade.leak_x,
                        grain: grade.grain,
                        scanlines: grade.scanlines,
                        fade: grade.fade,
                        height: self.height as f32,
                        chromatic: grade.chromatic,
                        sharpen: grade.sharpen,
                        lens: grade.lens,
                        _pad2: 0.0,
                    };
                    let offset =
                        slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&uniforms));
                    let group = self.bind(&self.accum(current).view);
                    draw(
                        &mut encoder,
                        &self.adjust_pipeline,
                        &self.accum(1 - current).view,
                        &group,
                        offset,
                        3,
                        Some(wgpu::Color::BLACK),
                    );
                    current = 1 - current;
                }
            }
        }

        let present = match &self.see_through {
            Some(pipeline) => pipeline.clone(),
            None => self.present_pipeline(OUTPUT_FORMAT),
        };
        let group = self.bind(&self.accum(current).view);
        let offset = slots.push(&self.queue, &self.uniforms, &[0; 16]);
        draw(
            &mut encoder,
            &present,
            &self.output.view,
            &group,
            offset,
            3,
            Some(wgpu::Color::BLACK),
        );
        self.queue.submit([encoder.finish()]);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(framer) = &self.framer {
            framer.run(&self.device, &self.queue);
        }

        let frame = self.frame_counter;
        self.texts
            .retain(|_, slot| frame - slot.last_used < TEXT_TTL);
        self.videos.retain(|key, _| scene.layers.iter().any(|layer| matches!(layer, Layer::Video { clip, media, .. } if key == clip || key == media)));
        let videos = &self.videos;
        self.masked_videos.retain(|key, _| videos.contains_key(key));
        self.video_planes.retain(|key, _| videos.contains_key(key));
    }

    /// Draws the last rendered frame into `view` (e.g. a canvas surface),
    /// letterboxed to `viewport` (x, y, width, height in target pixels).
    pub fn present(
        &mut self,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        viewport: [f32; 4],
        background: wgpu::Color,
    ) {
        let pipeline = self.present_pipeline(format);
        let group = self.bind(&self.output.view);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit present"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("edit present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(background),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_viewport(
                viewport[0],
                viewport[1],
                viewport[2].max(1.0),
                viewport[3].max(1.0),
                0.0,
                1.0,
            );
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[0]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
    }

    /// Bytes between rows of the output as `copy_output_to` lays it out
    /// (RGBA8 rows padded to wgpu's copy alignment).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn output_row_bytes(&self) -> u32 {
        (self.picture_size().0 * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
    }

    /// A buffer `copy_output_to` can fill (map it to read the picture).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn output_buffer(&self) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("edit readback"),
            size: u64::from(self.output_row_bytes()) * u64::from(self.picture_size().1),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    }

    /// Queues a copy of the last rendered frame into `buffer` (from
    /// `output_buffer`, unmapped) without waiting for it: exports keep a few
    /// frames in flight and read each once its submission is done.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn copy_output_to(&self, buffer: &wgpu::Buffer) -> wgpu::SubmissionIndex {
        let (width, height) = self.picture_size();
        let texture = match &self.framer {
            Some(framer) => framer.pack(&self.device, &self.queue),
            None => &self.output.texture,
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit readback"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.output_row_bytes()),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([encoder.finish()])
    }

    /// Whether `copy_output_yuv420_to` can convert a `width`×`height` output:
    /// a width of whole 8-pixel blocks and an even height (others are read
    /// back as RGBA and converted by FFmpeg).
    pub fn yuv420_fits(width: u32, height: u32) -> bool {
        width > 0 && height > 0 && width.is_multiple_of(8) && height.is_multiple_of(2)
    }

    /// Bytes of the output as 4:2:0: Y, then U, then V, tightly packed.
    pub fn yuv420_bytes(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        let (width, height) = self.picture_size();
        #[cfg(target_arch = "wasm32")]
        let (width, height) = (self.width, self.height);
        u64::from(width) * u64::from(height) * 3 / 2
    }

    /// A buffer `copy_output_yuv420_to` can fill.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn yuv420_buffer(&self) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("edit yuv420 readback"),
            size: self.yuv420_bytes(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    }

    /// `copy_output_to` for an export's encoder: the last rendered frame as
    /// BT.709 TV-range 4:2:0 planar (`shaders/yuv420.wgsl`), converted on the
    /// GPU. 1.5 bytes a pixel read back instead of 4, and nothing left for
    /// FFmpeg to convert: its conversion on the CPU held a Linux export to
    /// 80–125 frames a second (Nov 8: 8 ms a frame spent writing it to
    /// FFmpeg, 0.007 reading it back). Only for `yuv420_fits` sizes.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn copy_output_yuv420_to(&mut self, buffer: &wgpu::Buffer) -> wgpu::SubmissionIndex {
        let bytes = self.yuv420_bytes();
        let (picture, width, height) = self.picture();
        let picture = picture.clone();
        let yuv420 = self.yuv420.get_or_insert_with(|| {
            let module = self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("edit yuv420"),
                    source: wgpu::ShaderSource::Wgsl(include_str!("shaders/yuv420.wgsl").into()),
                });
            let pipeline = self
                .device
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("edit yuv420"),
                    layout: None,
                    module: &module,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    cache: None,
                });
            let planes = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("edit yuv420 planes"),
                size: bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("edit yuv420"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&picture),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: planes.as_entire_binding(),
                    },
                ],
            });
            Yuv420 {
                pipeline,
                group,
                planes,
            }
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("edit yuv420"),
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("edit yuv420"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&yuv420.pipeline);
            pass.set_bind_group(0, &yuv420.group, &[]);
            pass.dispatch_workgroups((width / 8).div_ceil(8), (height / 2).div_ceil(8), 1);
        }
        encoder.copy_buffer_to_buffer(&yuv420.planes, 0, buffer, 0, bytes);
        self.queue.submit([encoder.finish()])
    }

    /// Frames drawn over nothing rather than black: what no layer covers is
    /// clear, and the output keeps the composite's alpha, its colour
    /// premultiplied (an effect rendered with see-through parts,
    /// edit-engine's fast_effect.rs). For text and solids: an adjustment
    /// layer works on the frame beneath it, which is then opaque.
    pub fn set_see_through(&mut self, on: bool) {
        if !on {
            self.see_through = None;
            return;
        }
        if self.see_through.is_some() {
            return;
        }
        let shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("edit present see-through"),
                source: wgpu::ShaderSource::Wgsl(
                    fullscreen_source(include_str!("shaders/present_alpha.wgsl")).into(),
                ),
            });
        self.see_through = Some(make_pipeline(
            &self.device,
            &self.pipeline_layout,
            &shader,
            OUTPUT_FORMAT,
            None,
            "edit present see-through",
        ));
    }

    /// Whether a region's blur draws only its box (the default) or the
    /// whole frame as before (for comparing the two in tests).
    #[doc(hidden)]
    pub fn set_blur_bounds(&mut self, on: bool) {
        self.blur_bounds = on;
    }

    /// Native path: copy the last rendered frame out as tightly packed RGBA8.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_output(&mut self) -> Result<Vec<u8>, String> {
        let (width, height) = self.picture_size();
        let padded = self.output_row_bytes();
        let buffer = match &self.readback {
            Some(buffer) => buffer.clone(),
            None => {
                let buffer = self.output_buffer();
                self.readback = Some(buffer.clone());
                buffer
            }
        };
        self.copy_output_to(&buffer);
        let slice = buffer.slice(..);
        let (sender, receiver) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| format!("GPU readback failed: {error}"))?;
        receiver
            .recv()
            .map_err(|_| "GPU readback was dropped".to_owned())?
            .map_err(|error| format!("GPU readback failed: {error}"))?;
        let mapped = slice
            .get_mapped_range()
            .map_err(|error| format!("GPU readback failed: {error}"))?;
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for row in mapped.chunks(padded as usize).take(height as usize) {
            let row = row
                .get(..width as usize * 4)
                .ok_or("GPU readback came back short")?;
            pixels.extend_from_slice(row);
        }
        drop(mapped);
        buffer.unmap();
        Ok(pixels)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_text(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        slots: &mut SlotWriter,
        clip: &str,
        text: &str,
        style: &edit_core::TextStyle,
        transform: &Transform,
        animation: &edit_core::TextAnimation,
        local_frame: f32,
        shown_glyphs: Option<usize>,
    ) -> bool {
        let scale = transform.scale.max(0.0);
        let px = style.size * scale;
        let glow_radius = if style.glow.enabled {
            style.glow.radius.max(0.0) * scale
        } else {
            0.0
        };
        // Room around the letters so glow, shadow and animated glyphs never clip.
        let shadow_reach = style.shadow.map_or(0.0, |shadow| {
            (shadow.distance + shadow.size + shadow.blur * 1.5) * scale
        });
        let pad = glow_radius * 2.0 + shadow_reach + px * 0.5 + 2.0;
        // A fade drawn as the words' opacity is rasterized once, whole.
        let local_frame = if text_fade(animation, local_frame, style).is_some() {
            animation.duration.max(1.0)
        } else {
            local_frame
        };
        let animating = text_animating(animation, local_frame, text);
        // Blur passes: glow close & wide (CSS text-shadow radii r/2 and r, i.e.
        // sigma r/4 and r/2), then the shadow (grown by `size`, blurred by `blur`).
        let mut sigmas: Vec<f32> = Vec::new();
        if glow_radius > 0.0 {
            sigmas.extend([glow_radius / 4.0, glow_radius / 2.0]);
        }
        let glow_layers = sigmas.len();
        let shadow_layer = style.shadow.map(|shadow| {
            sigmas.push(((shadow.blur / 2.0 + shadow.size / 2.0) * scale).max(0.5));
            glow_layers
        });

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        style.font.hash(&mut hasher);
        style.align.hash(&mut hasher);
        style.weight.hash(&mut hasher);
        for value in [
            px,
            style.tracking,
            style.line_height,
            pad,
            style.max_width.unwrap_or(0.0) * scale,
        ] {
            value.to_bits().hash(&mut hasher);
        }
        for value in style.color.0 {
            value.to_bits().hash(&mut hasher);
        }
        format!("{animation:?}").hash(&mut hasher);
        shown_glyphs.hash(&mut hasher);
        format!("{:?}", style.label).hash(&mut hasher);
        if animating {
            match animation.preset {
                // Glyphs appear whole one after another: the same picture
                // until the next one does.
                edit_core::TextPreset::Typewriter => {
                    typed_glyphs(animation, local_frame).hash(&mut hasher);
                }
                _ => local_frame.to_bits().hash(&mut hasher),
            }
        }
        let key = hasher.finish();
        let glow_key = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            key.hash(&mut hasher);
            for sigma in &sigmas {
                sigma.to_bits().hash(&mut hasher);
            }
            hasher.finish()
        };

        let fresh = self.texts.get(clip).is_none_or(|slot| slot.key != key);
        if fresh {
            let Some(image) = text::rasterize(
                &self.fonts,
                &mut self.glyphs,
                &TextSpec {
                    text,
                    family: &style.font,
                    weight: style.weight,
                    px,
                    color: style.color,
                    tracking: style.tracking * scale,
                    line_height: style.line_height,
                    animation,
                    local_frame,
                    shown_glyphs,
                    pad,
                    max_width: style.max_width.map(|width| width * scale),
                    align: style.align,
                    label: style.label.as_ref().map(|label| {
                        // In its own box sitting right on the text's box (no gap); a
                        // little air when there's no box.
                        let ratio = label.size / style.size.max(1.0);
                        let above = style.background.map_or(label.size * 0.3, |background| {
                            background.pad_y * (1.0 + ratio)
                        });
                        LabelSpec {
                            text: &label.text,
                            px: label.size * scale,
                            color: label.color,
                            above: above * scale,
                        }
                    }),
                },
            ) else {
                return false;
            };
            self.upload_image(
                clip,
                key,
                &image.pixels,
                image.width,
                image.height,
                image.block,
            );
            if let Some(slot) = self.texts.get_mut(clip) {
                slot.label = image.label;
                slot.shown_box = image.shown_box;
            }
        }
        self.blur_glows(
            encoder,
            slots,
            clip,
            glow_key,
            &sigmas,
            glow_layers,
            shadow_layer,
        );
        true
    }

    /// Puts a rasterized image (premultiplied RGBA) in `clip`'s slot.
    fn upload_image(
        &mut self,
        clip: &str,
        key: u64,
        pixels: &[u8],
        width: u32,
        height: u32,
        block: [f32; 2],
    ) {
        let frame = self.frame_counter;
        let reuse = self
            .texts
            .get(clip)
            .is_some_and(|slot| slot.image.width == width && slot.image.height == height);
        if !reuse {
            let target = Target::new(
                &self.device,
                "edit text",
                width,
                height,
                SOURCE_FORMAT,
                wgpu::TextureUsages::COPY_DST,
            );
            self.texts.insert(
                clip.to_owned(),
                TextSlot {
                    key,
                    glow_key: 0,
                    image: target,
                    glows: Vec::new(),
                    glow_layers: 0,
                    shadow_layer: None,
                    size: [width as f32, height as f32],
                    block,
                    shown_box: [0.0, 0.0, block[0], block[1]],
                    label: None,
                    last_used: frame,
                },
            );
        }
        let Some(slot) = self.texts.get_mut(clip) else {
            return;
        };
        slot.key = key;
        slot.glow_key = 0;
        slot.block = block;
        slot.shown_box = [0.0, 0.0, block[0], block[1]];
        slot.label = None;
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &slot.image.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Blurred copies of `clip`'s image for its glow (and shadow), redone when they change.
    #[allow(clippy::too_many_arguments)]
    fn blur_glows(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        slots: &mut SlotWriter,
        clip: &str,
        glow_key: u64,
        sigmas: &[f32],
        glow_layers: usize,
        shadow_layer: Option<usize>,
    ) {
        let frame = self.frame_counter;
        let Some(slot) = self.texts.get_mut(clip) else {
            return;
        };
        slot.last_used = frame;
        slot.glow_layers = glow_layers;
        slot.shadow_layer = shadow_layer;
        if !sigmas.is_empty() && slot.glow_key != glow_key {
            slot.glow_key = glow_key;
            let (image_w, image_h) = (slot.image.width, slot.image.height);
            let image_view = slot.image.view.clone();
            let mut layers = std::mem::take(&mut slot.glows);
            for (index, sigma) in sigmas.iter().copied().enumerate() {
                let sigma = sigma.max(0.5);
                // Blur wide glows at reduced resolution: same look, fixed cost.
                let shrink = (8.0 / sigma).clamp(0.25, 1.0);
                let gw = ((image_w as f32 * shrink).ceil() as u32).max(1);
                let gh = ((image_h as f32 * shrink).ceil() as u32).max(1);
                let fits = layers
                    .get(index)
                    .is_some_and(|(scratch, _)| scratch.width == gw && scratch.height == gh);
                if !fits {
                    let make = |label| {
                        Target::new(
                            &self.device,
                            label,
                            gw,
                            gh,
                            SOURCE_FORMAT,
                            wgpu::TextureUsages::empty(),
                        )
                    };
                    let pair = (make("edit glow scratch"), make("edit glow"));
                    match layers.get_mut(index) {
                        Some(layer) => *layer = pair,
                        None => layers.push(pair),
                    }
                }
                let horizontal = BlurUniforms {
                    dir: [1.0, 0.0],
                    texel: [1.0 / image_w as f32, 1.0 / image_h as f32],
                    sigma,
                    taps: (3.0 * sigma).ceil().clamp(1.0, 48.0),
                    _pad: [0.0; 2],
                };
                let small_sigma = (sigma * shrink).max(0.5);
                let vertical = BlurUniforms {
                    dir: [0.0, 1.0],
                    texel: [1.0 / gw as f32, 1.0 / gh as f32],
                    sigma: small_sigma,
                    taps: (3.0 * small_sigma).ceil().clamp(1.0, 48.0),
                    _pad: [0.0; 2],
                };
                let h_offset =
                    slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&horizontal));
                let v_offset =
                    slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&vertical));
                let Some((scratch, out)) = layers.get(index) else {
                    continue;
                };
                let first = self.bind(&image_view);
                draw(
                    encoder,
                    &self.blur_pipeline,
                    &scratch.view,
                    &first,
                    h_offset,
                    3,
                    Some(wgpu::Color::TRANSPARENT),
                );
                let second = self.bind(&scratch.view);
                draw(
                    encoder,
                    &self.blur_pipeline,
                    &out.view,
                    &second,
                    v_offset,
                    3,
                    Some(wgpu::Color::TRANSPARENT),
                );
            }
            layers.truncate(sigmas.len());
            if let Some(slot) = self.texts.get_mut(clip) {
                slot.glows = layers;
            }
        }
    }

    /// The waveform as an image with room for the glow, and its glow.
    #[allow(clippy::too_many_arguments)]
    fn prepare_waveform(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        slots: &mut SlotWriter,
        clip: &str,
        levels: &[f32],
        style: &edit_core::WaveformStyle,
        transform: &Transform,
        seconds: f32,
    ) {
        let scale = transform.scale.max(0.0);
        let radius = if style.glow.enabled {
            style.glow.radius.max(0.0) * scale
        } else {
            0.0
        };
        let mut sigmas: Vec<f32> = if radius > 0.0 {
            vec![radius / 4.0, radius / 2.0]
        } else {
            Vec::new()
        };
        let glow_layers = sigmas.len();
        // The line is drawn blurred (after its glow layers): no crisp edges anywhere.
        let soft_layer = (style.kind == edit_core::WaveformKind::Line).then(|| {
            sigmas.push(LINE_SOFTNESS * scale.max(0.05));
            glow_layers
        });
        let pad = radius * 2.0 + 2.0 + LINE_SOFTNESS * 3.0 * scale;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for level in levels {
            ((level * 1024.0) as u32).hash(&mut hasher);
        }
        for value in [style.width, style.height, style.fill, scale, pad] {
            value.to_bits().hash(&mut hasher);
        }
        format!("{:?}", style.kind).hash(&mut hasher);
        style.strands.hash(&mut hasher);
        let tick = line_tick(seconds);
        if style.kind == edit_core::WaveformKind::Line {
            tick.hash(&mut hasher);
        }
        for value in style.color.0 {
            value.to_bits().hash(&mut hasher);
        }
        let key = hasher.finish();
        let glow_key = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            key.hash(&mut hasher);
            for sigma in &sigmas {
                sigma.to_bits().hash(&mut hasher);
            }
            hasher.finish()
        };
        if self.texts.get(clip).is_none_or(|slot| slot.key != key) {
            let image = match style.kind {
                edit_core::WaveformKind::Bars => rasterize_waveform(levels, style, scale, pad),
                edit_core::WaveformKind::Line => rasterize_line(levels, style, scale, pad, tick),
            };
            self.upload_image(
                clip,
                key,
                &image.pixels,
                image.width,
                image.height,
                [0.0, 0.0],
            );
        }
        self.blur_glows(
            encoder,
            slots,
            clip,
            glow_key,
            &sigmas,
            glow_layers,
            soft_layer,
        );
    }

    /// Draws `clip`'s prepared image at `placed`: its glow first (wide, then
    /// close) when tinted, then the image, or its blurred copy when `soft`.
    #[allow(clippy::too_many_arguments)]
    fn draw_slot(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        slots: &mut SlotWriter,
        current: usize,
        clip: &str,
        placed: &Transform,
        glow: Option<[f32; 4]>,
        opacity: f32,
        soft: bool,
    ) {
        let Some(slot) = self.texts.get(clip) else {
            return;
        };
        let half_canvas = [self.width as f32 / 2.0, self.height as f32 / 2.0];
        if let Some(tint) = glow {
            for (_, layer) in slot.glows.iter().take(slot.glow_layers).rev() {
                let uniforms =
                    quad_uniforms(placed, slot.size, half_canvas, opacity, tint, MODE_GLOW);
                let offset = slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&uniforms));
                let group = self.bind(&layer.view);
                draw(
                    encoder,
                    &self.over_pipeline,
                    &self.accum(current).view,
                    &group,
                    offset,
                    4,
                    None,
                );
            }
        }
        let uniforms = quad_uniforms(
            placed,
            slot.size,
            half_canvas,
            opacity,
            [1.0; 4],
            MODE_PREMULTIPLIED,
        );
        let offset = slots.push(&self.queue, &self.uniforms, bytemuck::bytes_of(&uniforms));
        let body = soft
            .then(|| slot.shadow_layer.and_then(|index| slot.glows.get(index)))
            .flatten()
            .map_or(&slot.image.view, |(_, blurred)| &blurred.view);
        let group = self.bind(body);
        draw(
            encoder,
            &self.over_pipeline,
            &self.accum(current).view,
            &group,
            offset,
            4,
            None,
        );
    }

    /// `key`'s video frame with its media masks applied, made once for that
    /// frame and reused while the same source time is drawn. The masks run in
    /// the source texture before the layer's transform, crop or stacked-alpha
    /// split, so they follow every zoom and reframe exactly as the footage does.
    #[allow(clippy::too_many_arguments)]
    fn masked_video(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        slots: &mut SlotWriter,
        key: &str,
        source: &wgpu::TextureView,
        width: u32,
        height: u32,
        source_time: f64,
        masks: &[edit_core::MediaMask],
        media_size: [u32; 2],
        stacked: bool,
    ) -> Option<wgpu::TextureView> {
        let key_hash = media_masks_key(width, height, source_time, masks, stacked);
        let same_size = self.masked_videos.get(key).is_some_and(|masked| {
            (masked.outputs[0].width, masked.outputs[0].height) == (width.max(1), height.max(1))
        });
        let remake = !same_size
            || self
                .masked_videos
                .get(key)
                .is_none_or(|masked| masked.key != key_hash || masked.stale);
        if !remake {
            let masked = self.masked_videos.get(key)?;
            return masked
                .outputs
                .get(masked.last)
                .map(|target| target.view.clone());
        }
        if same_size {
            // Drawn again into the same textures: only what's in them changes.
            if let Some(masked) = self.masked_videos.get_mut(key) {
                masked.key = key_hash;
                masked.stale = false;
            }
        } else {
            let target = |label: &str, format| {
                Target::new(
                    &self.device,
                    label,
                    width,
                    height,
                    format,
                    wgpu::TextureUsages::empty(),
                )
            };
            self.masked_videos.insert(
                key.to_owned(),
                MaskedVideo {
                    scratch: target("edit media mask scratch", SOURCE_FORMAT),
                    outputs: [
                        target("edit media mask a", SOURCE_FORMAT),
                        target("edit media mask b", SOURCE_FORMAT),
                    ],
                    last: 0,
                    key: key_hash,
                    stale: false,
                },
            );
        }
        let masked = self.masked_videos.get(key)?;
        let scratch = masked.scratch.view.clone();
        let outputs = [
            masked.outputs[0].view.clone(),
            masked.outputs[1].view.clone(),
        ];
        let mut sharp = source.clone();
        let picture_height = if stacked {
            height as f32 / 2.0
        } else {
            height as f32
        };
        for (index, mask) in masks.iter().enumerate() {
            // Stacked footage's visible picture is its top half: the mask's
            // coordinates are of that picture, shifted into the whole texture.
            let mut blur = mask.blur(width, picture_height.max(1.0) as u32);
            let scale = if media_size[0] > 0 {
                width as f32 / media_size[0] as f32
            } else {
                1.0
            };
            blur.radius *= scale;
            blur.feather *= scale;
            blur.mosaic *= scale;
            if stacked {
                blur.y += picture_height / 2.0 - height as f32 / 2.0;
            }
            let first_group = self.bind(&sharp);
            let out = index % 2;
            let output = outputs.get(out)?;
            blur_region_pass(
                &self.device,
                &self.queue,
                &self.uniforms,
                &self.sampler,
                &self.region_layout,
                &self.blur_pipeline,
                &self.region_blur_source_pipeline,
                &first_group,
                encoder,
                slots,
                width,
                height,
                &sharp,
                &scratch,
                output,
                &blur,
                1.0,
                true,
            );
            sharp = output.clone();
        }
        let last = (masks.len() - 1) % 2;
        if let Some(masked) = self.masked_videos.get_mut(key) {
            masked.last = last;
        }
        outputs.get(last).cloned()
    }

    /// Blurs `accum(current)` into `accum(1 - current)` inside `blur`'s region:
    /// a Gaussian across into the scratch, then down, laid over the sharp picture.
    fn blur_region(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        slots: &mut SlotWriter,
        current: usize,
        blur: &edit_core::Blur,
        opacity: f32,
    ) {
        if self
            .blur_scratch
            .as_ref()
            .is_none_or(|scratch| (scratch.width, scratch.height) != (self.width, self.height))
        {
            self.blur_scratch = Some(Target::new(
                &self.device,
                "edit blur scratch",
                self.width,
                self.height,
                ACCUM_FORMAT,
                wgpu::TextureUsages::empty(),
            ));
        }
        let Some(scratch) = &self.blur_scratch else {
            return;
        };
        let first_group = self.bind(&self.accum(current).view);
        blur_region_pass(
            &self.device,
            &self.queue,
            &self.uniforms,
            &self.sampler,
            &self.region_layout,
            &self.blur_accum_pipeline,
            &self.region_blur_pipeline,
            &first_group,
            encoder,
            slots,
            self.width,
            self.height,
            &self.accum(current).view,
            &scratch.view,
            &self.accum(1 - current).view,
            blur,
            opacity,
            self.blur_bounds,
        );
    }

    /// The bind group for drawing from `view` (with the uniforms and the
    /// sampler), made once and reused while the view is drawn.
    fn bind(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        let mut binds = self.binds.borrow_mut();
        if let Some((group, used)) = binds.get_mut(view) {
            *used = self.frame_counter;
            return group.clone();
        }
        let group = self.make_bind(view);
        binds.insert(view.clone(), (group.clone(), self.frame_counter));
        group
    }

    fn make_bind(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layer_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniforms,
                        offset: 0,
                        size: wgpu::BufferSize::new(UNIFORM_SLOT),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn present_pipeline(&mut self, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
        if let Some(pipeline) = self.present_pipelines.get(&format) {
            return pipeline.clone();
        }
        let pipeline = make_pipeline(
            &self.device,
            &self.pipeline_layout,
            &self.present_shader,
            format,
            None,
            "edit present",
        );
        self.present_pipelines.insert(format, pipeline.clone());
        pipeline
    }
}

/// A Fade's progress at `local_frame`, when it's drawn as the words' opacity
/// (the same as fading each glyph: `glyph_reveal`'s Fade is one alpha for all
/// of them, and the glow and the text scale with it), so the text is
/// rasterized once rather than every frame of the fade. Not for a labelled
/// text: its label shares the raster and doesn't fade.
fn text_fade(
    animation: &edit_core::TextAnimation,
    local_frame: f32,
    style: &edit_core::TextStyle,
) -> Option<f32> {
    (animation.preset == edit_core::TextPreset::Fade && style.label.is_none())
        .then(|| glyph_reveal_alpha(animation, local_frame))
}

fn glyph_reveal_alpha(animation: &edit_core::TextAnimation, local_frame: f32) -> f32 {
    edit_core::glyph_reveal(animation, local_frame, 0, 0.0).0
}

/// How many glyphs a Typewriter shows at `local_frame` (`glyph_reveal`'s:
/// glyph i from `stagger * i`), the most there could be past the end.
fn typed_glyphs(animation: &edit_core::TextAnimation, local_frame: f32) -> usize {
    let stagger = animation.stagger.max(0.0);
    if local_frame < 0.0 {
        0
    } else if stagger <= 0.0 {
        usize::MAX
    } else {
        // Glyph i shows once `stagger * i <= local_frame`, worked out the same
        // way here so the count changes on exactly the frames the picture does.
        let shows = |index: usize| stagger * index as f32 <= local_frame;
        // Capped well past any text's length.
        const MOST: usize = 1 << 24;
        let mut last = ((local_frame / stagger).floor().max(0.0) as usize).min(MOST);
        while last < MOST && shows(last + 1) {
            last += 1;
        }
        while last > 0 && !shows(last) {
            last -= 1;
        }
        last + 1
    }
}

fn text_animating(animation: &edit_core::TextAnimation, local_frame: f32, text: &str) -> bool {
    use edit_core::TextPreset;
    match animation.preset {
        TextPreset::None => false,
        TextPreset::Fade => local_frame < animation.duration,
        _ => {
            let glyphs = text.chars().filter(|ch| !ch.is_whitespace()).count() as f32;
            local_frame < animation.stagger.max(0.0) * glyphs + animation.duration
        }
    }
}

fn quad_uniforms(
    transform: &Transform,
    size: [f32; 2],
    half_canvas: [f32; 2],
    opacity: f32,
    tint: [f32; 4],
    mode: u32,
) -> LayerUniforms {
    LayerUniforms {
        center: [transform.x, transform.y],
        size: [size[0] * transform.scale, size[1] * transform.scale],
        half_canvas,
        rotation: transform.rotation.to_radians(),
        opacity: opacity.clamp(0.0, 1.0),
        tint,
        mode,
        blur: 0.0,
        corner_radius: 0.0,
        _pad: 0,
        uv: WHOLE,
    }
}

#[derive(Default)]
struct SlotWriter {
    next: u64,
}

impl SlotWriter {
    fn push(&mut self, queue: &wgpu::Queue, buffer: &wgpu::Buffer, bytes: &[u8]) -> u32 {
        let slot = self.next;
        self.next += 1;
        let offset = slot * UNIFORM_SLOT;
        queue.write_buffer(buffer, offset, bytes);
        offset as u32
    }
}

fn clear(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, color: wgpu::Color) {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("edit clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(color),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

fn draw(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    target: &wgpu::TextureView,
    group: &wgpu::BindGroup,
    offset: u32,
    vertices: u32,
    clear: Option<wgpu::Color>,
) {
    draw_within(
        encoder, pipeline, target, group, offset, vertices, clear, None,
    );
}

/// `draw`, only inside `bounds` (x, y, width, height in target px) when given.
#[allow(clippy::too_many_arguments)]
fn draw_within(
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    target: &wgpu::TextureView,
    group: &wgpu::BindGroup,
    offset: u32,
    vertices: u32,
    clear: Option<wgpu::Color>,
    bounds: Option<[u32; 4]>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[offset]);
    if let Some([x, y, width, height]) = bounds {
        pass.set_scissor_rect(x, y, width, height);
    }
    pass.draw(0..vertices, 0..1);
}

fn make_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    label: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Each bar's height (0..1) for a waveform: the loudest moment of the heard
/// sound in its slice of the window around now, eased so speech reads well,
/// and tapered toward the ends.
pub fn waveform_levels(
    peaks: &HashMap<String, Vec<u8>>,
    sources: &[edit_core::WaveSource],
    style: &edit_core::WaveformStyle,
    count: usize,
) -> Vec<f32> {
    let bars = count.clamp(1, 1024);
    let window = f64::from(style.window.max(0.01));
    let slice = window / bars as f64;
    (0..bars)
        .map(|index| {
            let offset = ((index as f64 + 0.5) / bars as f64 - 0.5) * window;
            let loudest = sources
                .iter()
                .filter_map(|source| {
                    let levels = peaks.get(&source.media)?;
                    let from =
                        (source.time + (offset - slice / 2.0) * source.speed).max(source.from);
                    let to = (source.time + (offset + slice / 2.0) * source.speed).min(source.to);
                    if to <= from {
                        return Some(0.0);
                    }
                    let first = (from * PEAKS_PER_SECOND).floor().max(0.0) as usize;
                    let last = ((to * PEAKS_PER_SECOND).ceil() as usize).min(levels.len());
                    let peak = levels
                        .get(first..last.max(first))?
                        .iter()
                        .copied()
                        .max()
                        .unwrap_or(0);
                    Some(f32::from(peak) / 255.0 * source.gain)
                })
                .fold(0.0_f32, f32::max);
            let taper = (std::f32::consts::PI * (index as f32 + 0.5) / bars as f32).sin();
            ((loudest * style.gain).clamp(0.0, 1.0).powf(0.7) * (0.3 + 0.7 * taper)).clamp(0.0, 1.0)
        })
        .collect()
}

/// How many levels a waveform reads across its width: one per bar, or a point every ~24 px of line.
pub fn wave_points(style: &edit_core::WaveformStyle, transform: &Transform) -> usize {
    match style.kind {
        edit_core::WaveformKind::Bars => style.bars.clamp(1, 512) as usize,
        edit_core::WaveformKind::Line => {
            ((style.width * transform.scale.max(0.0) / 24.0).round() as usize).clamp(12, 140)
        }
    }
}

/// The line's blur (sigma, px at scale 1): it's drawn soft, never crisp.
const LINE_SOFTNESS: f32 = 2.8;

/// The line's tangle changes this many times a second (on any frame rate).
const LINE_TICKS: f32 = 24.0;

fn line_tick(seconds: f32) -> u64 {
    (seconds.max(0.0) * LINE_TICKS).floor() as u64
}

/// A repeatable random number in -1..1 for (strand, point, tick).
fn jitter(strand: u32, point: usize, tick: u64, salt: u64) -> f32 {
    let mut x =
        (u64::from(strand) << 48) ^ ((point as u64) << 24) ^ tick.wrapping_mul(0x9E37_79B9) ^ salt;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    (x >> 40) as f32 / (1u64 << 23) as f32 - 1.0
}

/// Tangled strands: each zigzags up and down by the sound's level at each
/// point (a real signal swings both ways), wandering sideways where it's
/// loud, so the strands cross and knot; silence is a flat line.
pub fn rasterize_line(
    levels: &[f32],
    style: &edit_core::WaveformStyle,
    scale: f32,
    pad: f32,
    tick: u64,
) -> WaveImage {
    let span_w = (style.width * scale).max(1.0);
    let span_h = (style.height * scale).max(1.0);
    let width = (span_w + pad * 2.0).ceil() as u32;
    let height = (span_h + pad * 2.0).ceil() as u32;
    let mut pixels = vec![0_u8; (width * height * 4) as usize];
    let count = levels.len().max(2);
    let step = span_w / (count - 1) as f32;
    let middle = height as f32 / 2.0;
    let thickness = (6.0 * scale).max(1.0);
    let strands = style.strands.clamp(1, 8);
    for strand in 0..strands {
        let strength = 1.0 - 0.5 * strand as f32 / strands as f32;
        let points: Vec<(f32, f32)> = levels
            .iter()
            .enumerate()
            .map(|(index, level)| {
                // Below a whisper (room noise, breath) the line lies flat, and
                // quiet sound stays small (an expander): speech and loud sounds spike.
                let level = ((level - 0.24) / 0.76).max(0.0).powf(1.6);
                // Swings mostly alternate, like a signal, but not like clockwork.
                let flip = if jitter(strand, index, tick, 4) > 0.6 {
                    -1.0
                } else {
                    1.0
                };
                let swing = if index % 2 == 0 { flip } else { -flip };
                let amount = 0.25 + 0.75 * jitter(strand, index, tick, 1).abs();
                let y = middle
                    + swing * amount * level * span_h / 2.0
                    + jitter(strand, index, tick, 2) * (0.4 + 1.5 * level) * scale;
                // Loud stretches wander sideways, so strands loop over each other.
                let x =
                    pad + step * index as f32 + jitter(strand, index, tick, 3) * step * 1.2 * level;
                (x, y)
            })
            .collect();
        // Turbulent displace: the whole tangle drifts and buckles where it's loud;
        // in quiet it barely stirs (an almost flat line, just alive).
        let time = tick as f32 / LINE_TICKS;
        let curve: Vec<(f32, f32)> = smooth(&points, 6)
            .into_iter()
            .map(|(x, y)| {
                let loud = ((y - middle).abs() / (span_h / 2.0)).min(1.0);
                let reach = (1.5 + 32.0 * loud) * scale;
                let (u, v) = (x / (70.0 * scale), y / (70.0 * scale));
                // Plus a fine, jittery ripple: kinks all along the strands.
                let (fu, fv) = (x / (18.0 * scale), y / (18.0 * scale));
                let ripple = (0.5 + 6.5 * loud.sqrt()) * scale;
                (
                    x + turbulence(u, v, time, 11) * reach
                        + turbulence(fu, fv, time * 2.0, 21) * ripple * 0.6,
                    y + turbulence(u, v, time, 12) * reach * 1.4
                        + turbulence(fu, fv, time * 2.0, 22) * ripple,
                )
            })
            .collect();
        for pair in curve.windows(2) {
            let &[from, to] = pair else { continue };
            stroke(
                &mut pixels,
                width,
                height,
                from,
                to,
                (thickness, 3.2 * scale),
                style.color,
                strength,
                false,
            );
        }
    }
    WaveImage {
        width,
        height,
        pixels,
    }
}

/// Smooth noise in -1..1 over (u, v), drifting with `time` (two octaves of value noise).
fn turbulence(u: f32, v: f32, time: f32, salt: u64) -> f32 {
    let octave = |u: f32, v: f32, salt: u64| {
        let (x0, y0) = (u.floor(), v.floor());
        let (fx, fy) = (u - x0, v - y0);
        let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
        let corner = |dx: f32, dy: f32| {
            let (cx, cy) = ((x0 + dx) as i64, (y0 + dy) as i64);
            jitter(
                salt as u32,
                cx.rem_euclid(1 << 20) as usize,
                cy.rem_euclid(1 << 20) as u64,
                salt,
            )
        };
        let top = corner(0.0, 0.0) + (corner(1.0, 0.0) - corner(0.0, 0.0)) * sx;
        let bottom = corner(0.0, 1.0) + (corner(1.0, 1.0) - corner(0.0, 1.0)) * sx;
        top + (bottom - top) * sy
    };
    octave(u + time * 0.35, v - time * 0.2, salt) * 0.65
        + octave(u * 2.3 - time * 0.6, v * 2.3 + time * 0.45, salt + 7) * 0.35
}

/// A Catmull–Rom curve through `points`, `steps` segments between each pair.
fn smooth(points: &[(f32, f32)], steps: usize) -> Vec<(f32, f32)> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let Some(&last) = points.last() else {
        return Vec::new();
    };
    // Clamped into range, so `last` is never the fallback.
    let at = |index: isize| {
        points
            .get(index.clamp(0, points.len() as isize - 1) as usize)
            .copied()
            .unwrap_or(last)
    };
    let mut out = Vec::with_capacity(points.len() * steps);
    for index in 0..points.len() as isize - 1 {
        let (p0, p1, p2, p3) = (at(index - 1), at(index), at(index + 1), at(index + 2));
        for step in 0..steps {
            let t = step as f32 / steps as f32;
            let (t2, t3) = (t * t, t * t * t);
            let blend = |a: f32, b: f32, c: f32, d: f32| {
                0.5 * (2.0 * b
                    + (-a + c) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
                    + (-a + 3.0 * b - 3.0 * c + d) * t3)
            };
            out.push((blend(p0.0, p1.0, p2.0, p3.0), blend(p0.1, p1.1, p2.1, p3.1)));
        }
    }
    out.push(last);
    out
}

/// A soft line from `a` to `b`, (width, feather) px: its edges fade over the
/// feather (a blur, as the house look wants). Kept where it's brightest, or
/// `over` what's there.
#[allow(clippy::too_many_arguments)]
fn stroke(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    a: (f32, f32),
    b: (f32, f32),
    (thickness, feather): (f32, f32),
    color: edit_core::Rgba,
    strength: f32,
    over: bool,
) {
    let half = thickness / 2.0;
    let feather = feather.max(0.5);
    let reach = half + feather;
    let x0 = ((a.0.min(b.0) - reach - 1.0).floor().max(0.0)) as u32;
    let x1 = ((a.0.max(b.0) + reach + 1.0).ceil() as u32).min(width);
    let y0 = ((a.1.min(b.1) - reach - 1.0).floor().max(0.0)) as u32;
    let y1 = ((a.1.max(b.1) + reach + 1.0).ceil() as u32).min(height);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = (dx * dx + dy * dy).max(1e-6);
    let [r, g, bl, alpha] = color.0;
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
            let t = ((px * dx + py * dy) / length).clamp(0.0, 1.0);
            let (ex, ey) = (px - dx * t, py - dy * t);
            let distance = (ex * ex + ey * ey).sqrt();
            // Full inside the line, easing to nothing across the feather.
            let t = ((reach - distance) / (2.0 * feather)).clamp(0.0, 1.0);
            let coverage = t * t * (3.0 - 2.0 * t) * alpha * strength;
            if coverage <= 0.0 {
                continue;
            }
            let at = ((y * width + x) * 4) as usize;
            let Some([pr, pg, pb, pa]) = pixels.get_mut(at..at + 4) else {
                continue;
            };
            let existing = f32::from(*pa) / 255.0;
            if over {
                // Over what's there (the core over its strand).
                let keep = 1.0 - coverage;
                let blend = |channel: f32, old: u8| {
                    (channel * coverage * 255.0 + f32::from(old) * keep).round() as u8
                };
                *pr = blend(r, *pr);
                *pg = blend(g, *pg);
                *pb = blend(bl, *pb);
                *pa = ((coverage + existing * keep) * 255.0).round().min(255.0) as u8;
                continue;
            }
            // Strands keep their brightest: joints between segments don't double up.
            if coverage <= existing {
                continue;
            }
            *pr = (r * coverage * 255.0).round() as u8;
            *pg = (g * coverage * 255.0).round() as u8;
            *pb = (bl * coverage * 255.0).round() as u8;
            *pa = (coverage * 255.0).round() as u8;
        }
    }
}

/// A waveform drawn on the CPU: premultiplied RGBA, `pad` px of room around the bars.
pub struct WaveImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Mirrored bars with round ends, anti-aliased; the quietest still shows as a dot.
pub fn rasterize_waveform(
    levels: &[f32],
    style: &edit_core::WaveformStyle,
    scale: f32,
    pad: f32,
) -> WaveImage {
    let span_w = (style.width * scale).max(1.0);
    let span_h = (style.height * scale).max(1.0);
    let width = (span_w + pad * 2.0).ceil() as u32;
    let height = (span_h + pad * 2.0).ceil() as u32;
    let mut pixels = vec![0_u8; (width * height * 4) as usize];
    let slot = span_w / levels.len().max(1) as f32;
    let bar = (slot * style.fill.clamp(0.05, 1.0)).max(1.0);
    let radius = bar / 2.0;
    let middle = height as f32 / 2.0;
    let [r, g, b, a] = style.color.0;
    for (index, level) in levels.iter().enumerate() {
        let center_x = pad + slot * (index as f32 + 0.5);
        // Half the bar's length between the centres of its round ends.
        let half = (level * span_h / 2.0 - radius).max(0.0);
        let x0 = ((center_x - radius - 1.0).floor().max(0.0)) as u32;
        let x1 = ((center_x + radius + 1.0).ceil() as u32).min(width);
        let y0 = ((middle - half - radius - 1.0).floor().max(0.0)) as u32;
        let y1 = ((middle + half + radius + 1.0).ceil() as u32).min(height);
        for y in y0..y1 {
            for x in x0..x1 {
                let px = x as f32 + 0.5 - center_x;
                let py = (y as f32 + 0.5 - middle).abs() - half;
                // Distance to the capsule: a vertical segment grown by the radius.
                let distance = (px * px + py.max(0.0) * py.max(0.0)).sqrt() - radius;
                let coverage = (0.5 - distance).clamp(0.0, 1.0) * a;
                if coverage <= 0.0 {
                    continue;
                }
                let at = ((y * width + x) * 4) as usize;
                let Some([pr, pg, pb, pa]) = pixels.get_mut(at..at + 4) else {
                    continue;
                };
                let existing = f32::from(*pa) / 255.0;
                let alpha = coverage.max(existing);
                *pr = (r * alpha * 255.0).round() as u8;
                *pg = (g * alpha * 255.0).round() as u8;
                *pb = (b * alpha * 255.0).round() as u8;
                *pa = (alpha * 255.0).round() as u8;
            }
        }
    }
    WaveImage {
        width,
        height,
        pixels,
    }
}

#[cfg(test)]
mod waveform_tests {
    use super::*;
    use edit_core::{WaveSource, WaveformStyle};

    fn source(time: f64) -> WaveSource {
        WaveSource {
            media: "m".into(),
            time,
            speed: 1.0,
            gain: 1.0,
            from: 0.0,
            to: 10.0,
        }
    }

    #[test]
    fn bars_follow_the_sound_around_now() {
        // Silence for a second, then loud.
        let mut levels = vec![0_u8; 100];
        levels.extend(vec![255_u8; 100]);
        let peaks = HashMap::from([("m".to_owned(), levels)]);
        let style = WaveformStyle {
            bars: 10,
            window: 1.0,
            ..WaveformStyle::default()
        };
        let bars = waveform_levels(&peaks, &[source(1.0)], &style, 10);
        // The past half of the window is quiet, the coming half loud.
        assert!(bars[..5].iter().all(|bar| *bar < 0.05), "{bars:?}");
        assert!(bars[5..].iter().all(|bar| *bar > 0.3), "{bars:?}");
        // Nothing heard, or no levels yet: flat.
        assert!(waveform_levels(&peaks, &[], &style, 10)
            .iter()
            .all(|bar| *bar == 0.0));
        assert!(waveform_levels(&HashMap::new(), &[source(1.0)], &style, 10)
            .iter()
            .all(|bar| *bar == 0.0));
        // Outside the clip's stretch of the media is silence.
        let clipped = WaveSource {
            to: 1.0,
            ..source(1.0)
        };
        assert!(waveform_levels(&peaks, &[clipped], &style, 10)
            .iter()
            .all(|bar| *bar < 0.05));
    }

    #[test]
    fn bars_are_drawn_mirrored_with_room_for_the_glow() {
        let style = WaveformStyle {
            kind: edit_core::WaveformKind::Bars,
            bars: 4,
            width: 100.0,
            height: 50.0,
            color: edit_core::Rgba::WHITE,
            ..WaveformStyle::default()
        };
        let image = rasterize_waveform(&[0.0, 1.0, 0.5, 0.0], &style, 1.0, 10.0);
        assert_eq!((image.width, image.height), (120, 70));
        let alpha = |x: u32, y: u32| image.pixels[((y * image.width + x) * 4 + 3) as usize];
        // The full bar reaches from near the top to near the bottom; the empty one is a dot.
        let tall_x = 10 + 25 + 12;
        assert!(alpha(tall_x, 12) > 200 && alpha(tall_x, 57) > 200);
        let quiet_x = 10 + 12;
        assert!(alpha(quiet_x, 35) > 200 && alpha(quiet_x, 25) == 0);
        // Mirrored about the middle.
        assert_eq!(alpha(tall_x, 20), alpha(tall_x, 49));
    }

    #[test]
    fn a_line_is_flat_in_silence_and_swings_with_sound() {
        let style = WaveformStyle {
            width: 200.0,
            height: 100.0,
            strands: 2,
            ..WaveformStyle::default()
        };
        let lit_rows = |image: &WaveImage| {
            (0..image.height)
                .filter(|y| {
                    (0..image.width)
                        .any(|x| image.pixels[((y * image.width + x) * 4 + 3) as usize] > 0)
                })
                .count()
        };
        let quiet = rasterize_line(&[0.0; 30], &style, 1.0, 10.0, 0);
        let loud = rasterize_line(&[1.0; 30], &style, 1.0, 10.0, 0);
        // Quiet drifts a little with the warp; loud swings across the height.
        assert!(lit_rows(&quiet) < 30, "{}", lit_rows(&quiet));
        assert!(lit_rows(&loud) > 60, "{}", lit_rows(&loud));
        // The same moment draws the same tangle (preview and export agree); the next differs.
        assert!(rasterize_line(&[1.0; 30], &style, 1.0, 10.0, 0).pixels == loud.pixels);
        assert!(rasterize_line(&[1.0; 30], &style, 1.0, 10.0, 1).pixels != loud.pixels);
    }
}
