//! Pick the stillest moment of each lasting camera state. Compare brightness-
//! corrected thumbnails and discard the least distinct adjacent picks first.
use std::path::Path;
use std::time::Duration;

const SIZE: usize = 64 * 36;
#[allow(clippy::cast_precision_loss)]
fn distance(a: &[u8], b: &[u8]) -> f64 {
    let diff = || a.iter().zip(b).map(|(&x, &y)| f64::from(x) - f64::from(y));
    let mean = diff().sum::<f64>() / SIZE as f64;
    diff().map(|d| (d - mean).abs()).sum::<f64>() / SIZE as f64 / 128.
}

#[allow(clippy::cast_precision_loss, clippy::indexing_slicing)]
fn picks(gray: &[u8], start: f64, most: usize) -> Vec<f64> {
    let frames = gray.as_chunks::<SIZE>().0;
    if frames.is_empty() {
        return vec![];
    }
    let mut motion = vec![0.];
    let mut begin = 0;
    let mut states = Vec::new();
    for i in 1..frames.len() {
        motion.push(distance(&frames[i - 1], &frames[i]));
        if distance(&frames[begin], &frames[i]) > 0.16 {
            states.push(begin..i);
            begin = i;
        }
    }
    states.push(begin..frames.len());
    let lasting = states.iter().any(|s| s.len() >= 2);
    let mut chosen = Vec::new();
    for state in states.into_iter().filter(|s| !lasting || s.len() >= 2) {
        let score = |i: usize| {
            (if i > state.start { motion[i] } else { 0. })
                + (if i + 1 < state.end { motion[i + 1] } else { 0. })
        };
        if let Some(best) = state.clone().min_by(|&a, &b| score(a).total_cmp(&score(b))) {
            chosen.push(best);
        }
    }
    // Only the successor's distance changes when a pick is removed.
    let mut costs = vec![f64::INFINITY];
    costs.extend(
        chosen
            .windows(2)
            .map(|pair| distance(&frames[pair[0]], &frames[pair[1]])),
    );
    while chosen.len() > most.max(1) {
        let Some((at, _)) = costs.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)) else {
            break;
        };
        chosen.remove(at);
        costs.remove(at);
        if at < chosen.len() {
            costs[at] = distance(&frames[chosen[at - 1]], &frames[chosen[at]]);
        }
    }
    chosen.into_iter().map(|i| start + i as f64 / 2.).collect()
}
pub(super) fn scan(source: &str, start: f64, end: f64, count: usize) -> Result<Vec<f64>, String> {
    let path = Path::new(source);
    let mut argv = vec![
        edit_engine::util::ffmpeg().to_string_lossy().into_owned(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
    ];
    if edit_engine::util::is_url(path) {
        argv.extend([
            "-protocol_whitelist".into(),
            edit_engine::util::protocols(path).into(),
        ]);
        argv.extend(
            edit_engine::util::url_args(path)
                .iter()
                .map(|s| (*s).to_owned()),
        );
    }
    argv.extend(
        [
            "-ss",
            &format!("{start:.3}"),
            "-t",
            &format!("{:.3}", (end - start).max(0.5)),
            "-i",
            source,
            "-map",
            "0:v:0",
            "-vf",
            "fps=2,scale=64:36,format=gray",
            "-f",
            "rawvideo",
            "pipe:1",
        ]
        .map(str::to_owned),
    );
    let output = crate::process::run(&argv, Duration::from_secs(300)).map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "couldn't read the footage's frames: {}",
            output.stderr_text()
        ));
    }
    Ok(picks(&output.stdout, start, count))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignores_brightness_changes_and_short_glimpses() {
        let a = [40; SIZE];
        let b = [90; SIZE];
        let c = std::array::from_fn::<_, SIZE, _>(|i| if i < SIZE / 2 { 255 } else { 0 });
        let raw = [a, b, c, a, a, c, c].concat();
        assert_eq!(picks(&raw, 2., 2), vec![2., 4.5]);
        assert_eq!(picks(&raw, 2., 1), vec![2.]);
    }
}
