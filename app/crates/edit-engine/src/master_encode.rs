//! HEVC settings for import masters and the cleaner's direct encode.
//! Imports use one software recipe for a source-derived cloud key.
//! Cleaned copies are hashed after encoding and can use hardware.

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MasterEncoder {
    VideoToolbox,
    Nvenc,
    Libx265,
}

impl MasterEncoder {
    pub fn codec_args(self) -> &'static [&'static str] {
        match self {
            Self::VideoToolbox => &[
                "-c:v",
                "hevc_videotoolbox",
                "-q:v",
                "65",
                "-prio_speed",
                "1",
                "-tag:v",
                "hvc1",
            ],
            Self::Nvenc => &[
                "-c:v",
                "hevc_nvenc",
                "-preset",
                "p4",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-cq",
                "20",
                "-b:v",
                "0",
                "-spatial-aq",
                "1",
                "-tag:v",
                "hvc1",
            ],
            Self::Libx265 => &[
                "-c:v",
                "libx265",
                "-preset",
                "veryfast",
                "-crf",
                "20",
                "-x265-params",
                "pools=2:frame-threads=2:log-level=error",
                "-tag:v",
                "hvc1",
            ],
        }
    }
}

pub fn key_interval(fps: f64) -> String {
    (fps * 5.).round().max(1.).to_string()
}
