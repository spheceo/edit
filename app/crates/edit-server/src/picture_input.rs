//! FFmpeg inputs for readers that need a continuous movie from a sparse copy.
//! Picture inputs change at coverage edges, while sound has a single source clock.

use std::{ops::Range, path::Path};

use edit_core::{Media, Project};

pub(crate) struct Span<'a> {
    pub media: &'a Media,
    pub time: Range<f64>,
}

pub(crate) fn spans<'a>(
    project: &'a Project,
    media: &'a Media,
    from: f64,
    to: f64,
) -> Result<Vec<Span<'a>>, String> {
    media
        .picture_spans(from, to)
        .into_iter()
        .map(|(id, time)| {
            let media = if id == media.id {
                Some(media)
            } else {
                project.media(id)
            }
            .ok_or_else(|| format!("the original picture ({id}) is missing"))?;
            Ok(Span { media, time })
        })
        .collect()
}

pub(crate) fn input(args: &mut Vec<String>, path: &str, from: f64, duration: f64) {
    let file = Path::new(path);
    args.extend(
        [
            "-threads",
            "2",
            "-protocol_whitelist",
            edit_engine::util::protocols(file),
        ]
        .map(str::to_owned),
    );
    args.extend(
        edit_engine::util::url_args(file)
            .iter()
            .map(|arg| (*arg).to_owned()),
    );
    args.extend([
        "-ss".into(),
        format!("{from:.9}"),
        "-t".into(),
        format!("{duration:.9}"),
        "-i".into(),
        path.to_owned(),
    ]);
}

/// Add cropped input windows and a filter graph. All segments use the same output
/// clock, so rounding at an edge can neither add nor remove an output frame.
pub(crate) fn video(
    args: &mut Vec<String>,
    spans: &[Span<'_>],
    from: f64,
    fps: f64,
    size: (u32, u32),
) -> Result<(usize, String), String> {
    let (w, h) = size;
    let mut filters = Vec::new();
    let mut end = 0.0_f64;
    for span in spans {
        let start = end;
        end = ((span.time.end - from) * fps - 1e-8).ceil().max(start);
        let count = end - start;
        if count == 0.0 {
            continue;
        }
        let path = edit_engine::media::analysis_input(Path::new(&span.media.path));
        input(
            args,
            &path.to_string_lossy(),
            from + start / fps,
            (count + 2.0) / fps,
        );
        let index = filters.len();
        filters.push(format!(
            "[{index}:v]fps={fps:.9}:start_time=0,scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p,tpad=stop_mode=clone:stop_duration=1,trim=end_frame={count:.0},setpts=PTS-STARTPTS[v{index}]"
        ));
    }
    let count = filters.len();
    if count == 0 {
        return Err("the requested stretch has no frames".to_owned());
    }
    let inputs: String = (0..count).map(|index| format!("[v{index}]")).collect();
    filters.push(format!(
        "{inputs}concat=n={count}:v=1:a=0,setpts=N/({fps:.9}*TB)[picture]"
    ));
    Ok((count, filters.join(";")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_picture_reader_keeps_the_clean_middle_of_a_mixed_stretch() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.mp4");
        let copy = dir.path().join("copy.mp4");
        for (color, path) in [("red", &original), ("blue", &copy)] {
            let done = edit_engine::util::ffmpeg_command()
                .args(["-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("color={color}:s=32x32:r=10:d=4"))
                .args(["-c:v", "libx264", "-threads", "1"])
                .arg(path)
                .status()
                .unwrap();
            assert!(done.success());
        }
        let project: Project = serde_json::from_value(json!({
            "version":1,"id":"p","name":"p","settings":{"width":32,"height":32,"fps":30},
            "tracks":[],"clips":[],"media":[
                {"id":"original","name":"original","path":original,"kind":"video","duration":4},
                {"id":"copy","name":"copy","path":copy,"kind":"video","duration":4,"cleaned_from":"original",
                    "cleaned_ranges":{"pictured":[[1.61,2.54]]}}
            ]
        })).unwrap();
        let spans = spans(&project, project.media("copy").unwrap(), 0.2, 3.7).unwrap();
        assert_eq!(
            spans
                .iter()
                .map(|span| span.media.id.as_str())
                .collect::<Vec<_>>(),
            vec!["original", "copy", "original"]
        );
        for fps in [1.0, 10.0, 30.0] {
            let mut args = vec!["-v".to_owned(), "error".to_owned()];
            let (_, graph) = video(&mut args, &spans, 0.2, fps, (32, 32)).unwrap();
            let got = edit_engine::util::ffmpeg_command()
                .args(&args)
                .args([
                    "-filter_complex_threads",
                    "1",
                    "-filter_complex",
                    &graph,
                    "-map",
                    "[picture]",
                    "-pix_fmt",
                    "rgb24",
                    "-f",
                    "rawvideo",
                    "-threads",
                    "1",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(
                got.status.success(),
                "{}",
                String::from_utf8_lossy(&got.stderr)
            );
            assert_eq!(got.stdout.len(), (3.5 * fps).ceil() as usize * 32 * 32 * 3);
            for (index, frame) in got
                .stdout
                .as_chunks::<{ 32 * 32 * 3 }>()
                .0
                .iter()
                .enumerate()
            {
                let source = 0.2 + index as f64 / fps;
                assert_eq!(
                    frame[2] > frame[0],
                    (1.56..2.59).contains(&source),
                    "source second {source} at {fps} fps"
                );
            }
        }
    }
}
