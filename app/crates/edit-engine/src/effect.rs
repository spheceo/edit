//! The video format shared by page effects, compositor effects, cached chunks and prints.
//! The source determines how to read alpha. Both paths produce the same stacked video layout.
use edit_core::Project;

/// The size an effect is drawn at, and its frames a second: the project's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

impl Frame {
    pub fn of(project: &Project) -> Self {
        Self {
            width: project.settings.width,
            height: project.settings.height,
            fps: project.fps(),
        }
    }

    /// As a key has it: `1920x1080@30`, `1920x1080@29.97002997002997` (JavaScript's numbers, which Rust's match).
    pub fn key_text(&self) -> String {
        format!("{}x{}@{}", self.width, self.height, self.fps)
    }

    /// The project's rate as FFmpeg reads it ("30", "30000/1001").
    pub fn rate_arg(project: &Project) -> String {
        let whole = project.settings.fps.max(1);
        if project.settings.ntsc {
            format!("{}/1001", whole * 1000)
        } else {
            whole.to_string()
        }
    }
}

/// A render's bitrate and keyframe interval.
pub fn video_rate(frame: Frame, stacked: bool) -> (u64, u64) {
    let cap = (f64::from(frame.width) * f64::from(frame.height) * frame.fps * 0.14 * 2.0).round();
    let bitrate = if stacked { (cap * 1.5).round() } else { cap };
    (bitrate as u64, (frame.fps / 2.0).round().max(1.0) as u64)
}

fn even(value: f64) -> u32 {
    ((value / 2.0).round() * 2.0).max(2.0) as u32
}

const TO_VIDEO: &str = "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p";
const TAGGED: &str = ",setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709";

#[derive(Clone, Copy)]
pub enum Input {
    Page,
    Compositor,
}

/// FFmpeg options after the input, including the optional hardware encoder.
pub fn encode_args(
    frame: Frame,
    stacked: bool,
    input: Input,
    hardware: Option<&[String]>,
) -> Vec<String> {
    let (rate, gop) = video_rate(frame, stacked);
    let shrink = (4096.0 / (f64::from(frame.height) * 2.0)).min(1.0);
    let mut args: Vec<String> = Vec::new();
    // The compositor already multiplied each colour by its coverage. Multiplying twice
    // would darken antialiased text and shadows. Preserve the page's explicit colour tags.
    let (format, multiply, tags) = match input {
        Input::Page => ("format=rgba,", "premultiply=inplace=1,", TAGGED),
        Input::Compositor => ("", "", ""),
    };
    if stacked {
        let shrunk = if shrink < 1.0 {
            format!(
                ",scale={}:{}",
                even(f64::from(frame.width) * shrink),
                even(f64::from(frame.height) * 2.0 * shrink)
            )
        } else {
            String::new()
        };
        args.push("-filter_complex".into());
        args.push(format!(
            "[0:v]{format}split[c][m];[c]{multiply}{TO_VIDEO}[p];[m]alphaextract,scale=out_range=tv,format=yuv420p[a];[p][a]vstack=inputs=2{shrunk}{tags}"
        ));
    } else {
        args.push("-vf".into());
        args.push(format!("{TO_VIDEO}{tags}"));
    }
    if let Some(options) = hardware {
        args.extend_from_slice(options);
        args.extend(["-b:v".into(), rate.to_string()]);
    } else {
        args.extend(["-c:v", "libx264", "-preset", "veryfast", "-crf", "17"].map(str::to_owned));
    }
    args.extend([
        "-maxrate".into(),
        rate.to_string(),
        "-bufsize".into(),
        (rate * 2).to_string(),
    ]);
    args.extend(["-g".into(), gop.to_string(), "-bf".into(), "0".into()]);
    args.extend(
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ]
        .map(str::to_owned),
    );
    args
}
