//! Cut at most four stretches concurrently. Measure decoded samples so
//! encoder padding and short source tails never shift subsequent stretches.
use super::*;
use std::io::Write;

const RATE: u64 = 32_000; // bytes/sec of mono 16 kHz s16le
static QUIET: [u8; RATE as usize] = [0; RATE as usize];

fn cut(source: &str, [from, to]: [f64; 2], out: &Path) -> Result<(), String> {
    let path = Path::new(source);
    let mut args = vec![edit_engine::util::ffmpeg().to_string_lossy().into_owned()];
    args.extend(
        [
            "-v",
            "error",
            "-nostdin",
            "-y",
            "-protocol_whitelist",
            edit_engine::util::protocols(path),
        ]
        .map(String::from),
    );
    args.extend(
        edit_engine::util::url_args(path)
            .iter()
            .map(|x| (*x).to_owned()),
    );
    args.extend(
        [
            "-ss",
            &fixed3(from),
            "-t",
            &fixed3(to - from),
            "-i",
            source,
            "-map",
            "0:a:0",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "s16le",
            &out.to_string_lossy(),
        ]
        .map(String::from),
    );
    let done =
        crate::process::run(&args, Duration::from_secs(6 * 3600)).map_err(|e| e.to_string())?;
    if !done.status.success() || file_size(out) == 0 {
        return Err(crate::process::last_line(
            &done.stderr_text(),
            "Could not cut the sound",
        ));
    }
    Ok(())
}

fn recording(source: &str, spans: &[[f64; 2]], dir: &Path) -> Result<Vec<f64>, String> {
    let mut raw = std::fs::File::create(dir.join("joined.raw")).map_err(|e| e.to_string())?;
    let mut lengths = Vec::new();
    for batch in spans.chunks(4) {
        let cuts = std::thread::scope(|scope| {
            let jobs: Vec<_> = batch
                .iter()
                .enumerate()
                .map(|(i, &span)| {
                    let file = dir.join(format!("{i}.raw"));
                    scope.spawn(move || cut(source, span, &file).map(|()| file))
                })
                .collect();
            jobs.into_iter()
                .map(|job| job.join().map_err(|_| "Audio cutter stopped")?)
                .collect::<Result<Vec<_>, String>>()
        })?;
        for path in cuts {
            if !lengths.is_empty() {
                raw.write_all(&QUIET).map_err(|e| e.to_string())?
            }
            let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
            let bytes = std::io::copy(&mut file, &mut raw).map_err(|e| e.to_string())?;
            lengths.push(bytes as f64 / RATE as f64);
        }
    }
    Ok(lengths)
}

pub(crate) async fn hear(
    app: &App,
    source: &str,
    spans: &[[f64; 2]],
    work: &Path,
    keyterms: &[String],
) -> Result<(Transcript, Vec<f64>), String> {
    let target = work.join("joined.json");
    let lengths_file = work.join("lengths.json");
    // The work directory is keyed by both source ranges and names. Reuse
    // the exact sample lengths that belong to the paid answer on retry.
    if let Some(lengths) = std::fs::read(&lengths_file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<f64>>(&bytes).ok())
        .filter(|v| v.len() == spans.len())
    {
        if let Some(words) = Transcript::read(&target) {
            return Ok((words, lengths));
        }
    }
    let (input, cuts, folder) = (source.to_owned(), spans.to_vec(), work.to_owned());
    let (dir, lengths) = tokio::task::spawn_blocking(move || {
        let dir = tempfile::tempdir_in(folder).map_err(|e| e.to_string())?;
        let lengths = recording(&input, &cuts, dir.path())?;
        Ok::<_, String>((dir, lengths))
    })
    .await
    .map_err(|e| e.to_string())??;
    let audio = dir.path().join("joined.ogg");
    encode_async(
        vec![
            "-f".into(),
            "s16le".into(),
            "-ar".into(),
            "16000".into(),
            "-ac".into(),
            "1".into(),
            "-i".into(),
            dir.path().join("joined.raw").to_string_lossy().into_owned(),
        ],
        audio.clone(),
        "could not encode the kept sound",
        KBPS,
    )
    .await
    .map_err(|e| e.to_string())?;
    let duration = lengths.iter().sum::<f64>() + lengths.len().saturating_sub(1) as f64;
    crate::files::write_atomic(&lengths_file, json!(lengths).to_string().as_bytes())
        .map_err(|e| e.to_string())?;
    let heard = hear_file(
        app,
        &app.hearing.timing(),
        source,
        &audio,
        duration,
        &target,
        keyterms,
        false,
    )
    .await
    .map_err(|e| e.to_string())?;
    crate::files::write_atomic(&target, heard.serialize().as_bytes()).map_err(|e| e.to_string())?;
    Ok((heard, lengths))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_only_the_samples_kept_with_one_second_of_quiet() {
        let folder = tempfile::tempdir().unwrap();
        let input = folder.path().join("tone.wav");
        let Ok(status) = std::process::Command::new(edit_engine::util::ffmpeg())
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=12",
                "-ar",
                "16000",
            ])
            .arg(&input)
            .status()
        else {
            return;
        };
        assert!(status.success());
        let lengths = recording(
            &input.to_string_lossy(),
            &[[1., 3.5], [8., 10.5]],
            folder.path(),
        )
        .unwrap();
        assert_eq!(lengths, [2.5, 2.5]);
        let raw = std::fs::read(folder.path().join("joined.raw")).unwrap();
        assert_eq!(raw.len(), 192_000);
        assert_eq!(raw[80_000..112_000], QUIET);
        assert!(raw[..80_000].iter().any(|sample| *sample != 0));
        assert!(raw[112_000..].iter().any(|sample| *sample != 0));
    }
}
