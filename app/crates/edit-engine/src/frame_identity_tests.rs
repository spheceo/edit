//! Each FFmpeg fixture encodes the input frame index in black and white bars.
//! ffprobe supplies the presentation timestamps, independently of Edit's
//! reader. Assertions compare those timestamps' expected picture IDs.

use super::*;
use serde_json::json;

const SIDE: u32 = 160;
const FRAME_BYTES: usize = (SIDE * SIDE * 4) as usize;

struct Fixture {
    name: &'static str,
    rate: &'static str,
    fps: f64,
    encoder: &'static [&'static str],
    pts: Option<&'static str>,
    rotated: bool,
    offset: bool,
}

const H264: &[&str] = &[
    "-c:v",
    "libx264",
    "-preset",
    "fast",
    "-g",
    "24",
    "-bf",
    "3",
    "-x264-params",
    "open-gop=1:b-adapt=0",
];
const fn cfr(name: &'static str, rate: &'static str, fps: f64) -> Fixture {
    Fixture {
        name,
        rate,
        fps,
        encoder: H264,
        pts: None,
        rotated: false,
        offset: false,
    }
}

const FIXTURES: &[Fixture] = &[
    cfr("open-gop-23976", "24000/1001", 24000.0 / 1001.0),
    cfr("open-gop-25", "25", 25.0),
    cfr("open-gop-2997", "30000/1001", 30000.0 / 1001.0),
    cfr("open-gop-60", "60", 60.0),
    Fixture {
        pts: Some("N+floor(N/3)+5*floor(N/29)"),
        ..cfr("irregular", "24", 24.0)
    },
    Fixture {
        pts: Some("N+2*max(N-121,0)"),
        ..cfr("cadence", "2", 2.0)
    },
    Fixture {
        offset: true,
        ..cfr("offset", "25", 25.0)
    },
    Fixture {
        rotated: true,
        ..cfr("rotated", "25", 25.0)
    },
    Fixture {
        encoder: &["-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "30"],
        ..cfr("av1", "25", 25.0)
    },
    Fixture {
        encoder: &["-c:v", "prores_ks", "-profile:v", "0"],
        ..cfr("prores", "25", 25.0)
    },
];

fn fixture_dir() -> PathBuf {
    // Cargo's build script provides its output directory inside target.
    let dir = Path::new(env!("OUT_DIR"))
        .ancestors()
        .nth(4)
        .unwrap()
        .join("frame-identity-v2");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn partial_path(path: &Path) -> PathBuf {
    use std::sync::atomic::AtomicUsize;
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    path.with_extension(format!(
        "{}-{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        path.extension().unwrap().to_str().unwrap()
    ))
}

fn run(cmd: &mut std::process::Command) -> Vec<u8> {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn make(path: &Path, rate: &str, encoder: &[&str], pts: Option<&str>, seconds: u32, offset: bool) {
    if path.is_file() {
        return;
    }
    let partial = partial_path(path);
    let input = format!(
        "color=c=black:s={SIDE}x{SIDE}:r={rate}:d={seconds},geq=lum='if(mod(floor(N/pow(2,floor(X/8))),2),235,16)':cb=128:cr=128"
    );
    let mut cmd = crate::util::ffmpeg_command();
    cmd.args([
        "-v",
        "error",
        "-y",
        "-filter_threads",
        "1",
        "-f",
        "lavfi",
        "-i",
    ])
    .arg(input);
    if let Some(pts) = pts {
        cmd.args(["-vf", &format!("setpts='{pts}'")]);
    }
    if offset {
        cmd.args(["-output_ts_offset", "1.4", "-use_editlist", "1"]);
    }
    run(cmd
        .args(["-fps_mode", "passthrough", "-threads", "2"])
        .args(encoder)
        .arg(&partial));
    std::fs::rename(partial, path).unwrap();
}

impl Fixture {
    fn path(&self) -> PathBuf {
        let dir = fixture_dir();
        let extension = if self.name == "av1" { "mp4" } else { "mov" };
        let path = dir.join(format!("{}.{extension}", self.name));
        if self.rotated {
            let plain = dir.join("unrotated.mov");
            make(&plain, self.rate, self.encoder, None, 4, false);
            if !path.is_file() {
                let partial = partial_path(&path);
                run(crate::util::ffmpeg_command()
                    .args(["-v", "error", "-y", "-display_rotation", "90", "-i"])
                    .arg(plain)
                    .args(["-map", "0:v:0", "-c", "copy"])
                    .arg(&partial));
                std::fs::rename(partial, &path).unwrap();
            }
        } else {
            make(
                &path,
                self.rate,
                self.encoder,
                self.pts,
                if self.name == "cadence" { 64 } else { 4 },
                self.offset,
            );
        }
        path
    }
}

fn picture_id(rgba: &[u8], rotated: bool) -> usize {
    (0..12).fold(0, |id, bit| {
        let pos = 8 * bit + 4;
        let (x, y) = if rotated {
            (SIDE as usize / 2, SIDE as usize - 1 - pos)
        } else {
            (pos, SIDE as usize / 2)
        };
        id | (usize::from(rgba[(y * SIDE as usize + x) * 4] > 128) << bit)
    })
}

fn timestamps(path: &Path) -> (Vec<f64>, f64, f64) {
    let probed = run(crate::util::ffprobe_command()
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=pts:stream=time_base,start_pts,duration_ts",
            "-of",
            "json",
        ])
        .arg(path));
    let probe: serde_json::Value = serde_json::from_slice(&probed).unwrap();
    let stream = &probe["streams"][0];
    let (numerator, denominator) = stream["time_base"]
        .as_str()
        .unwrap()
        .split_once('/')
        .unwrap();
    let base = numerator.parse::<f64>().unwrap() / denominator.parse::<f64>().unwrap();
    let start = stream["start_pts"].as_i64().unwrap();
    let pts = probe["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| (frame["pts"].as_i64().unwrap() - start) as f64 * base)
        .collect();
    (
        pts,
        stream["duration_ts"].as_i64().unwrap() as f64 * base,
        start as f64 * base,
    )
}

fn nearest(pts: &[f64], at: f64) -> usize {
    let later = pts.partition_point(|&pts| pts < at);
    match later {
        0 => 0,
        later if later == pts.len() => later - 1,
        later if at + 1e-10 >= (pts[later - 1] + pts[later]) * 0.5 => later,
        later => later - 1,
    }
}

fn requests(pts: &[f64], end: f64) -> Vec<f64> {
    let middle = (pts[3] + pts[4]) * 0.5;
    let late = pts.len() - 3;
    let late_middle = (pts[late - 1] + pts[late]) * 0.5;
    vec![
        0.0,
        middle - 1e-5,
        middle,
        middle + 1e-5,
        pts[5],
        pts[2],
        late_middle - 1e-5,
        late_middle,
        late_middle + 1e-5,
        pts[late + 1],
        end,
        end + 1.4,
        pts[1],
    ]
}

fn media(path: &Path, duration: f64, fps: f64) -> Media {
    serde_json::from_value(json!({
        "id": "m", "name": "counter", "path": path, "kind": "video",
        "duration": duration, "width": SIDE, "height": SIDE, "fps": fps, "has_audio": false
    }))
    .unwrap()
}

fn ffmpeg_reader(path: &Path, duration: f64, fps: f64) -> VideoReader {
    let source = Source::new(
        &media(path, duration, fps),
        path.to_path_buf(),
        (SIDE, SIDE),
        Order::Rgba,
    );
    #[allow(unused_mut)]
    let mut reader = VideoReader::open(source);
    #[cfg(target_os = "macos")]
    {
        reader.native_failed = true;
    }
    reader
}

#[test]
fn numbered_frames_reach_ffmpeg_readers() {
    let mut mismatches = Vec::new();
    for fixture in FIXTURES {
        let path = fixture.path();
        let (pts, end, start) = timestamps(&path);
        assert_eq!(start > 1.0, fixture.offset, "{}", fixture.name);
        let mut at_reader = ffmpeg_reader(&path, end, fixture.fps);
        let mut into_reader = ffmpeg_reader(&path, end, fixture.fps);
        let mut rgba = vec![0; FRAME_BYTES];
        let mut prior = None;
        for at in requests(&pts, end) {
            let want = nearest(&pts, at);
            let got = at_reader
                .frame_at(at)
                .map(|pixels| picture_id(pixels, fixture.rotated));
            let changed = into_reader.frame_into(at, &mut rgba, prior.is_some());
            let into = picture_id(&rgba, fixture.rotated);
            if got != Ok(want) || into != want || changed != Ok(prior != Some(want)) {
                mismatches.push(format!("{} at {at:.6}: want {want}, frame_at={got:?}, frame_into={into}, changed={changed:?}", fixture.name));
            }
            prior = Some(want);
        }
        let got = ffmpeg_reader(&path, end, fixture.fps)
            .frame_at(end + 2.4)
            .map(|pixels| picture_id(pixels, fixture.rotated));
        if got != Ok(pts.len() - 1) {
            mismatches.push(format!("{} cold seek past end: {got:?}", fixture.name));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn numbered_frames_match_across_irregular_excerpts() {
    let dir = fixture_dir();
    let original = dir.join("excerpt-original.mov");
    make(
        &original,
        "24",
        &["-c:v", "libx264", "-g", "1"],
        Some("N+floor(N/3)+5*floor(N/29)"),
        4,
        false,
    );
    let (pts, end, _) = timestamps(&original);
    let seam = 58;
    let from = pts[seam];
    let cut = |name: &str, start: f64, frames: usize| {
        let path = dir.join(name);
        if !path.exists() {
            let partial = partial_path(&path);
            run(crate::util::ffmpeg_command()
                .args(["-v", "error", "-y", "-ss", &format!("{start:.6}"), "-i"])
                .arg(&original)
                .args([
                    "-map",
                    "0:v:0",
                    "-c",
                    "copy",
                    "-frames:v",
                    &frames.to_string(),
                ])
                .arg(&partial));
            std::fs::rename(partial, &path).unwrap();
        }
        path
    };
    let mut whole = ffmpeg_reader(&original, end, 24.0);
    // The original is deliberately unavailable: a successful read inside
    // these stretches must have used one of the two stream-copy excerpts.
    let object = "https://r2.invalid/edit/originals/drive/frame-identity/excerpts.mov";
    crate::excerpts::add(
        object,
        [
            crate::excerpts::Excerpt {
                from: 0.0,
                to: from,
                path: cut("excerpt-a.mov", 0.0, seam),
            },
            crate::excerpts::Excerpt {
                from,
                to: end,
                path: cut("excerpt-b.mov", from, pts.len() - seam),
            },
        ],
    );
    let mut pieces = ffmpeg_reader(Path::new(object), end, 24.0);
    let mut out = vec![0; FRAME_BYTES];
    let middle = (pts[seam - 1] + from) * 0.5;
    let mut last = None;
    for at in [
        0.0,
        pts[5],
        middle - 1e-5,
        middle,
        middle + 1e-5,
        from,
        pts[seam + 1],
        pts[2],
        end,
    ] {
        let want = nearest(&pts, at);
        assert_eq!(
            picture_id(whole.frame_at(at).unwrap(), false),
            want,
            "whole at {at}"
        );
        assert_eq!(
            pieces.frame_into(at, &mut out, last.is_some()).unwrap(),
            last != Some(want),
            "changed at {at}"
        );
        assert_eq!(picture_id(&out, false), want, "excerpt at {at}");
        last = Some(want);
    }
}

fn timeline(path: &Path, fps: f64, duration: f64, frames: i64) -> Project {
    serde_json::from_value(json!({
        "version": 1, "id": "identity", "name": "identity",
        "settings": {"width": SIDE, "height": SIDE, "fps": 30},
        "media": [media(path, duration, fps)],
        "tracks": [{"id": "v", "kind": "video"}],
        "clips": [
            {"id": "a", "track": "v", "type": "video", "media": "m", "source_in": 0.0, "start": 0, "duration": frames},
            {"id": "b", "track": "v", "type": "video", "media": "m", "source_in": 0.41, "start": frames, "duration": 90}
        ]
    })).unwrap()
}

#[tokio::test]
async fn numbered_24_fps_frames_reach_preview_and_joined_30_fps_export() {
    check_timeline("timeline-cfr", None).await;
    check_timeline("timeline-vfr", Some("N+floor(N/3)+5*floor(N/29)")).await;
}

async fn check_timeline(name: &str, input_pts: Option<&str>) {
    let dir = fixture_dir();
    let path = dir.join(format!("{name}.mov"));
    let encoder = [
        "-c:v",
        "libx264",
        "-preset",
        "fast",
        "-g",
        "24",
        "-bf",
        "3",
        "-x264-params",
        "open-gop=1:b-adapt=0",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
    ];
    make(&path, "24", &encoder, input_pts, 12, false);
    let (pts, end, _) = timestamps(&path);
    let cut = (crate::chunks::MAX_SECONDS * 30.0) as i64;
    let project = timeline(&path, 24.0, end, cut);
    let want = |frame| {
        let at = if frame < cut {
            frame as f64 / 30.0
        } else {
            0.41 + (frame - cut) as f64 / 30.0
        };
        nearest(&pts, at)
    };
    let positions = [0, 2, 3, 7, 4, 115, cut - 1, cut, cut + 1];
    #[cfg(target_os = "macos")]
    {
        let mut preview = PreviewPictures::new();
        let sources = HashMap::new();
        for frame in positions {
            let scene = evaluate_seen(&project, frame);
            let (pictures, stood_in) = preview
                .decode(&project, &scene, (SIDE, SIDE), &sources, None, true)
                .unwrap();
            assert!(!stood_in);
            assert_eq!(
                picture_id(&pictures[0].3, false),
                want(frame),
                "preview frame {frame}"
            );
            preview.recycle(pictures);
        }
    }
    let renderer = FrameRenderer::start(dir.clone());
    let frames = renderer
        .render(project.clone(), positions.to_vec(), SIDE)
        .await
        .unwrap();
    for (frame, image) in positions.into_iter().zip(frames) {
        assert_eq!(
            picture_id(&image.pixels, false),
            want(frame),
            "{name}: still render at {frame}"
        );
    }
    renderer.stop();
    let out = dir.join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    for hardware in [false, true] {
        let options = ExportOptions {
            hardware,
            audio: false,
            quality: if hardware {
                crate::export::Quality::Small
            } else {
                crate::export::Quality::High
            },
            ..Default::default()
        };
        let plan = export_plan(&project, &options).unwrap();
        assert!(crate::chunks::split(&project, &plan, "test", &HashMap::new()).len() > 1);
        let video = out.join(format!("{hardware}.mp4"));
        export_file(
            &project,
            &options,
            &plan,
            &video,
            &out,
            &HashMap::new(),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let rgba = run(crate::util::ffmpeg_command()
            .args(["-v", "error", "-threads", "2", "-i"])
            .arg(video)
            .args([
                "-map",
                "0:v:0",
                "-fps_mode",
                "passthrough",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-threads",
                "1",
                "pipe:1",
            ]));
        assert_eq!(rgba.len(), (cut as usize + 90) * FRAME_BYTES);
        let mismatches: Vec<_> = rgba
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(frame, pixels)| {
                let got = picture_id(pixels, false);
                let expected = want(frame as i64);
                (got != expected).then_some((frame, got, expected))
            })
            .take(12)
            .collect();
        assert!(
            mismatches.is_empty(),
            "{name}: export hardware={hardware}: (timeline, actual, expected) {mismatches:?}"
        );
    }
    std::fs::remove_dir_all(out).unwrap();
}

#[test]
fn a_chunk_switches_files_within_the_same_slowed_clip() {
    let root = fixture_dir().join(format!("sparse-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let original = root.join("original.mp4");
    let copy = root.join("copy.mp4");
    for (color, path) in [("red", &original), ("blue", &copy)] {
        run(crate::util::ffmpeg_command()
            .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg(format!("color={color}:s={SIDE}x{SIDE}:r=30:d=2"))
            .args(["-c:v", "libx264", "-threads", "1"])
            .arg(path));
    }
    let mut project = timeline(&original, 30.0, 2.0, 90);
    project.clips.truncate(1);
    let mut sparse = media(&copy, 2.0, 30.0);
    sparse.id = "copy".into();
    sparse.cleaned_from = Some("m".into());
    sparse.cleaned_ranges = Some(edit_core::CleanedRanges::Sparse {
        pictured: vec![[0.55, 0.95]],
    });
    project.media.push(sparse);
    if let edit_core::ClipContent::Video { media, speed, .. } = &mut project.clips[0].content {
        "copy".clone_into(media);
        *speed = 0.5;
    }
    for hardware in [false, true] {
        let options = ExportOptions {
            hardware,
            audio: false,
            ..Default::default()
        };
        let plan = export_plan(&project, &options).unwrap();
        let chunks = crate::chunks::split(&project, &plan, "test", &HashMap::new());
        assert_eq!(chunks.len(), 1);
        let output = root.join(format!("{hardware}.mp4"));
        export_file(
            &project,
            &options,
            &plan,
            &output,
            &root,
            &HashMap::new(),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let frames = run(crate::util::ffmpeg_command()
            .args(["-v", "error", "-i"])
            .arg(&output)
            .args([
                "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "rgba", "-threads", "1", "pipe:1",
            ]));
        assert_eq!(frames.len(), 90 * FRAME_BYTES);
        for (frame, pixels) in frames.as_chunks::<FRAME_BYTES>().0.iter().enumerate() {
            let clean = (30..60).contains(&frame);
            assert_eq!(
                pixels[2] > pixels[0],
                clean,
                "frame {frame}, hardware={hardware}"
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn numbered_frames_reach_avfoundation_without_fallback() {
    for fixture in FIXTURES
        .iter()
        .filter(|fixture| !fixture.offset && fixture.name != "av1")
    {
        let path = fixture.path();
        let (pts, end, _) = timestamps(&path);
        let mut reader = crate::mac_media::Reader::open(&path, SIDE, SIDE).unwrap();
        let mut pixels = vec![0; FRAME_BYTES];
        for (index, at) in requests(&pts, end).into_iter().enumerate() {
            reader
                .frame(at, &mut pixels, Order::Rgba, index != 0)
                .unwrap();
            let want = nearest(&pts, at);
            assert_eq!(
                picture_id(&pixels, fixture.rotated),
                want,
                "{} at {at}",
                fixture.name
            );
            assert!(!reader.frame(at, &mut pixels, Order::Rgba, true).unwrap());
        }
    }
}

#[test]
fn nut_preserves_small_raw_pictures_that_match_a_header_prefix() {
    let pixels = [0, 0, 1, 182, 15, 16, 17, 18, 20, 21, 22, 23, 25, 26, 27, 28];
    let mut ffmpeg = crate::util::ffmpeg_command()
        .args([
            "-v",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            "bgra",
            "-video_size",
            "2x2",
            "-i",
            "pipe:0",
            "-c:v",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-threads",
            "1",
            "-f",
            "nut",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    ffmpeg.stdin.take().unwrap().write_all(&pixels).unwrap();
    let output = ffmpeg.wait_with_output().unwrap();
    assert!(output.status.success());
    let mut stream = &output.stdout[..];
    let mut nut = crate::nut::Nut::default();
    let mut decoded = [0; 16];
    assert_eq!(nut.picture(&mut stream, &mut decoded).unwrap(), Some(0.0));
    assert_eq!(decoded, pixels);
    assert_eq!(nut.picture(&mut stream, &mut decoded).unwrap(), None);
}
