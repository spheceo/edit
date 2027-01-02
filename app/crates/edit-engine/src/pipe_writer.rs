//! A chunk's video file written by FFmpeg: what `mac_media::Writer`
//! (AVAssetWriter on the media engine) is to a Mac, with the same calls, so a
//! chunked export (`chunks.rs`) runs the same everywhere. Frames go in on
//! FFmpeg's stdin as BT.709 TV-range 4:2:0, converted on the GPU
//! (`Renderer::copy_output_yuv420_to`), or as RGBA that FFmpeg converts as
//! every FFmpeg export does (`export::video_graph`); it encodes them with the
//! export's encoder profile (`export::EncoderProfile`) at the bitrate it asks:
//! NVENC, VideoToolbox through FFmpeg, or the shared libx264 at
//! the export's software preset and two threads, which every machine (a Mac too)
//! makes the same way, so the farm's chunks from any machines join.

use crate::export::EncoderProfile;

use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::{ChildStdin, Stdio};

use crate::render::Order;

#[derive(Clone, Copy, Debug)]
pub struct WriterOptions {
    pub hevc: bool,
    pub bitrate: u64,
    /// The software encoder settings in this export's shared chunk key.
    pub software_args: &'static [&'static str],
    pub key_interval: i32,
    /// A finished export (as on a Mac: kept for the same settings).
    pub finished: bool,
    /// The index at the front of the file; only when nothing remuxes it after.
    pub faststart: bool,
    /// Frames come as the GPU's 4:2:0 planes, not RGBA.
    pub yuv420: bool,
    /// What encodes them.
    pub profile: EncoderProfile,
}

#[cfg(target_os = "macos")]
impl From<WriterOptions> for crate::mac_media::WriterOptions {
    fn from(options: WriterOptions) -> Self {
        Self {
            hevc: options.hevc,
            bitrate: options.bitrate,
            key_interval: options.key_interval,
            finished: options.finished,
            faststart: options.faststart,
            yuv420: options.yuv420,
        }
    }
}

pub struct Writer {
    child: crate::util::Watched,
    /// Its place in the machine's GPU budget while it encodes on NVENC (gpu.rs `hold`), given back as it goes.
    _card: Option<crate::gpu::Slot>,
    stdin: Option<BufWriter<ChildStdin>>,
    stderr: Option<std::thread::JoinHandle<String>>,
    width: u32,
    height: u32,
    yuv420: bool,
    written: i64,
}

/// FFmpeg's `-framerate` for `fps`: NTSC rates as their exact fraction.
pub(crate) fn rate(fps: f64) -> String {
    let ntsc = (fps * 1001.0).round();
    if (fps - fps.round()).abs() > 1e-6 && (ntsc / 1001.0 - fps).abs() < 1e-6 {
        format!("{}/1001", ntsc as i64)
    } else {
        format!("{}", fps.round() as i64)
    }
}

impl Writer {
    /// The encoder its chunks are made with, for the export's log (Nov 22: it named none, "native video").
    pub fn encoder(profile: EncoderProfile, hevc: bool) -> &'static str {
        match (profile, hevc) {
            (EncoderProfile::HwNvenc, false) => "h264_nvenc",
            (EncoderProfile::HwNvenc, true) => "hevc_nvenc",
            (EncoderProfile::HwVideotoolbox, false) => "h264_videotoolbox",
            (EncoderProfile::HwVideotoolbox, true) => "hevc_videotoolbox",
            (EncoderProfile::SwX264, false) => "libx264",
            (EncoderProfile::SwX264, true) => "libx265",
        }
    }

    /// The encoder's arguments for `options`.
    fn codec_args(options: WriterOptions) -> Vec<String> {
        let rate = options.bitrate.to_string();
        let buffer = (options.bitrate * 2).to_string();
        match options.profile {
            EncoderProfile::HwNvenc => crate::export::nvenc_args(options.hevc, options.bitrate),
            EncoderProfile::HwVideotoolbox => [
                "-c:v",
                Self::encoder(options.profile, options.hevc),
                "-b:v",
                &rate,
                "-allow_sw",
                "1",
            ]
            .map(str::to_owned)
            .to_vec(),
            EncoderProfile::SwX264 => {
                let mut args = vec![
                    "-c:v".to_owned(),
                    Self::encoder(options.profile, options.hevc).to_owned(),
                ];
                args.extend(options.software_args.iter().copied().map(str::to_owned));
                args.extend(
                    ["-b:v", &rate, "-maxrate", &rate, "-bufsize", &buffer].map(str::to_owned),
                );
                if options.hevc {
                    args.extend(["-x265-params", "log-level=error"].map(str::to_owned));
                } else {
                    args.extend(["-profile:v", "high"].map(str::to_owned));
                }
                args
            }
        }
    }

    pub fn open(
        path: &Path,
        width: u32,
        height: u32,
        fps: f64,
        options: WriterOptions,
    ) -> Result<Self, String> {
        let mut command = crate::util::quiet_ffmpeg();
        command
            .args([
                "-y",
                "-f",
                "rawvideo",
                "-pix_fmt",
                if options.yuv420 { "yuv420p" } else { "rgba" },
                "-s",
                &format!("{width}x{height}"),
                "-framerate",
                &rate(fps),
                "-i",
                "pipe:0",
                "-vf",
            ])
            // The frames tagged BT.709 themselves (`export::BT709`).
            .arg(if options.yuv420 {
                crate::export::BT709.to_owned()
            } else {
                format!(
                    "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,{}",
                    crate::export::BT709
                )
            })
            .args(Self::codec_args(options))
            .args([
                "-g",
                &options.key_interval.max(1).to_string(),
                "-colorspace",
                "bt709",
                "-color_primaries",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_range",
                "tv",
            ])
            .args(if options.hevc {
                &["-tag:v", "hvc1"][..]
            } else {
                &[]
            })
            .args(if options.faststart {
                &["-movflags", "+faststart"][..]
            } else {
                &[]
            })
            .args(["-threads", "2", "-f", "mp4"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let card = (options.profile == EncoderProfile::HwNvenc)
            .then(|| crate::gpu::hold("an export's chunk"))
            .flatten();
        let mut child = command
            .spawn()
            .map_err(|error| format!("ffmpeg: {error}"))?;
        let stdin = child.stdin.take().ok_or("ffmpeg stdin")?;
        let stderr = crate::util::drain_text(child.stderr.take());
        Ok(Self {
            child: crate::util::Watched::new(child),
            _card: card,
            stdin: Some(BufWriter::with_capacity(1 << 20, stdin)),
            stderr,
            width,
            height,
            yuv420: options.yuv420,
            written: 0,
        })
    }

    /// Frame `index` of the file (rows `stride` bytes apart), in order; with
    /// `yuv420`, the GPU's planes as they're read back (no stride, no order).
    pub fn frame(
        &mut self,
        index: i64,
        pixels: &[u8],
        stride: usize,
        order: Order,
    ) -> Result<(), String> {
        if order != Order::Rgba && !self.yuv420 {
            return Err("the chunk writer takes RGBA".to_owned());
        }
        if index != self.written {
            return Err(format!("frame {index} came after {}", self.written - 1));
        }
        let stdin = self.stdin.as_mut().ok_or("the encoder was finished")?;
        let mut sent = Ok(());
        if self.yuv420 {
            let bytes = self.width as usize * self.height as usize * 3 / 2;
            sent = match pixels.get(..bytes) {
                Some(planes) => stdin
                    .write_all(planes)
                    .map_err(|_| "the encoder stopped early"),
                None => Err("GPU readback came back short"),
            };
        } else {
            let row = self.width as usize * 4;
            for line in pixels.chunks(stride).take(self.height as usize) {
                sent = match line.get(..row) {
                    Some(line) => stdin
                        .write_all(line)
                        .map_err(|_| "the encoder stopped early"),
                    None => Err("GPU readback came back short"),
                };
                if sent.is_err() {
                    break;
                }
            }
        }
        if let Err(what) = sent {
            return Err(self.failed(what));
        }
        self.written += 1;
        Ok(())
    }

    /// Ends the file at `frames` frames; FFmpeg's own error when it failed.
    pub fn finish(&mut self, frames: i64) -> Result<(), String> {
        if frames != self.written {
            return Err(format!("{} frames written, not {frames}", self.written));
        }
        if let Some(mut stdin) = self.stdin.take() {
            stdin
                .flush()
                .map_err(|_| self.failed("the encoder stopped early"))?;
        }
        let status = self.child.wait().map_err(|error| error.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(self.failed("the encoder failed"))
        }
    }

    /// `what`, with what FFmpeg said of why when it has said any (`util::ffmpeg_said`).
    fn failed(&mut self, what: &str) -> String {
        self.stdin = None;
        let _ = self.child.wait();
        let said = crate::util::ffmpeg_said(&crate::util::drained(self.stderr.take()));
        match said {
            Some(line) => format!("{what}: {line}"),
            None => what.to_owned(),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Cut short (cancelled, or the chunk failed): FFmpeg is stopped, its partial file is the caller's to remove.
        self.child.stop();
        self.stdin.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{ExportOptions, Format, Preset};

    /// Two chunks of the shared `sw-x264` profile, encoded by separate
    /// FFmpegs (as two machines of the farm do, with the same bundled FFmpeg)
    /// from different pictures, have the same codec setup and join by stream
    /// copy into a file that decodes whole, every frame there.
    #[test]
    fn two_sw_x264_chunks_encoded_apart_join_by_stream_copy() {
        for (preset, bitrate) in [(Preset::House, 2_000_000), (Preset::Youtube, 8_709_120)] {
            let export = ExportOptions {
                preset,
                ..ExportOptions::default()
            };
            check_join(bitrate, export.software_args(bitrate));
        }
    }

    fn check_join(bitrate: u64, software_args: &'static [&'static str]) {
        let dir = std::env::temp_dir().join(format!("edit-sw-join-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (width, height, frames) = (320_u32, 180_u32, 45_i64);
        let options = WriterOptions {
            hevc: false,
            bitrate,
            software_args,
            key_interval: 60,
            finished: true,
            faststart: false,
            yuv420: false,
            profile: EncoderProfile::SwX264,
        };
        let encode = |name: &str, paint: &dyn Fn(i64, u32, u32) -> [u8; 4]| {
            let path = dir.join(name);
            let mut writer = Writer::open(&path, width, height, 30.0, options).unwrap();
            for index in 0..frames {
                let mut pixels = Vec::with_capacity((width * height * 4) as usize);
                for y in 0..height {
                    for x in 0..width {
                        pixels.extend_from_slice(&paint(index, x, y));
                    }
                }
                writer
                    .frame(
                        index,
                        &pixels,
                        width as usize * 4,
                        crate::render::Order::Rgba,
                    )
                    .unwrap();
            }
            writer.finish(frames).unwrap();
            path
        };
        // A flat red, then moving noise: the encoder's rate control has nothing in common between them.
        let one = encode("one.mp4", &|_, _, _| [200, 30, 30, 255]);
        let two = encode("two.mp4", &|index, x, y| {
            let n = (x.wrapping_mul(7919)
                ^ y.wrapping_mul(104_729)
                ^ (index as u32).wrapping_mul(31)) as u8;
            [n, n.wrapping_mul(3), 255 - n, 255]
        });
        assert_eq!(
            crate::chunks::setup_hash(&one).unwrap(),
            crate::chunks::setup_hash(&two).unwrap()
        );
        let pieces = vec![
            (crate::chunks::Piece::File(one), frames),
            (crate::chunks::Piece::File(two), frames),
        ];
        let list = dir.join("list.txt");
        std::fs::write(
            &list,
            crate::chunks::concat_list(&pieces, 30.0, &crate::chunks::OldFile::default()).unwrap(),
        )
        .unwrap();
        let joined = dir.join("joined.mp4");
        let made = crate::util::ffmpeg_command()
            .args(["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
            .arg(&list)
            .args(["-map", "0:v:0", "-c", "copy", "-f", "mp4"])
            .arg(&joined)
            .output()
            .unwrap();
        assert!(
            made.status.success(),
            "{}",
            String::from_utf8_lossy(&made.stderr)
        );
        assert_eq!(crate::chunks::frames_in(&joined).unwrap(), frames * 2);
        // Decoded whole, with no decoder errors at the join.
        let decoded = crate::util::ffmpeg_command()
            .args(["-v", "error", "-xerror", "-i"])
            .arg(&joined)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(
            decoded.status.success() && decoded.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// The export's log names the encoder its video is made with (Nov 22: "native video", none named).
    #[test]
    fn the_encoder_is_named_as_ffmpeg_knows_it() {
        assert_eq!(
            Writer::encoder(EncoderProfile::HwNvenc, false),
            "h264_nvenc"
        );
        assert_eq!(Writer::encoder(EncoderProfile::SwX264, false), "libx264");
        assert_eq!(Writer::encoder(EncoderProfile::SwX264, true), "libx265");
    }

    #[test]
    fn youtube_software_rate_control_is_in_the_chunk_key() {
        let share = ExportOptions {
            preset: Preset::Youtube,
            ..ExportOptions::default()
        };
        let options = WriterOptions {
            hevc: false,
            bitrate: 8_709_120,
            software_args: share.software_args(8_709_120),
            key_interval: 60,
            finished: true,
            faststart: false,
            yuv420: true,
            profile: EncoderProfile::SwX264,
        };
        let args = Writer::codec_args(options);
        for flag in [
            ["-preset", "superfast"],
            ["-rc-lookahead", "10"],
            ["-mbtree", "1"],
            ["-aq-strength", "0.8"],
            ["-maxrate", "8709120"],
            ["-bufsize", "17418240"],
        ] {
            assert!(args.windows(2).any(|pair| pair == flag), "{args:?}");
        }
        let standard = &["-preset", "veryfast"];
        assert_eq!(share.software_args(7_999_999), standard);
        assert_eq!(share.software_args(8_000_000), options.software_args);
        assert_eq!(
            ExportOptions::default().software_args(options.bitrate),
            standard
        );
        assert_ne!(
            options.profile.key(options.software_args),
            options.profile.key(&["-preset", "superfast"])
        );
        let mut limited = share.clone();
        limited.target_mb = Some(100.);
        assert_eq!(limited.software_args(options.bitrate), standard);
        let hevc_share = ExportOptions {
            format: Format::Hevc,
            ..share
        };
        let hevc = Writer::codec_args(WriterOptions {
            hevc: true,
            software_args: hevc_share.software_args(options.bitrate),
            ..options
        });
        assert!(hevc.windows(2).any(|pair| pair == ["-c:v", "libx265"]));
        assert!(hevc.windows(2).any(|pair| pair == ["-preset", "veryfast"]));
        assert_eq!(hevc_share.software_args(options.bitrate), standard);
    }
}
