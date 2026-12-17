//! Cut at most four stretches concurrently. Measure decoded samples so
//! encoder padding and short source tails never shift subsequent stretches.
use super::*;
use tokio::io::AsyncWriteExt;

const RATE: u64 = 32_000; // bytes/sec of mono 16 kHz s16le
static QUIET: [u8; RATE as usize] = [0; RATE as usize];

// Own each FFmpeg child for exactly as long as the hearing. Cancelling a
// request drops all cuts (or the encoder) before the scratch directory.
async fn run(args: &[String], out: &Path) -> Result<(), String> {
    let mut command = tokio::process::Command::new(edit_engine::util::ffmpeg());
    command
        .args(["-v", "error", "-nostdin", "-y"])
        .args(args)
        .arg(out)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let done = tokio::time::timeout(Duration::from_secs(6 * 3600), command.output())
        .await
        .map_err(|_| "Cutting the sound took too long.")?
        .map_err(|e| e.to_string())?;
    if !done.status.success() || file_size(out) == 0 {
        return Err(crate::process::last_line(
            &String::from_utf8_lossy(&done.stderr),
            "Could not cut the sound",
        ));
    }
    Ok(())
}

async fn cut(source: &str, [from, to]: [f64; 2], out: &Path) -> Result<(), String> {
    let path = Path::new(source);
    let mut args = vec![
        "-protocol_whitelist".into(),
        edit_engine::util::protocols(path).into(),
    ];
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
        ]
        .map(String::from),
    );
    run(&args, out).await
}

async fn recording(source: &str, spans: &[[f64; 2]], dir: &Path) -> Result<Vec<f64>, String> {
    let mut raw = tokio::fs::File::create(dir.join("joined.raw"))
        .await
        .map_err(|e| e.to_string())?;
    let mut lengths = Vec::new();
    for batch in spans.chunks(4) {
        let cuts = futures_util::future::try_join_all(batch.iter().copied().enumerate().map(
            |(i, span)| async move {
                let file = dir.join(format!("{i}.raw"));
                cut(source, span, &file).await?;
                Ok::<_, String>(file)
            },
        ))
        .await?;
        for path in cuts {
            if !lengths.is_empty() {
                raw.write_all(&QUIET).await.map_err(|e| e.to_string())?;
            }
            let mut file = tokio::fs::File::open(&path)
                .await
                .map_err(|e| e.to_string())?;
            let bytes = tokio::io::copy(&mut file, &mut raw)
                .await
                .map_err(|e| e.to_string())?;
            lengths.push(bytes as f64 / RATE as f64);
            drop(file);
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
    raw.flush().await.map_err(|e| e.to_string())?;
    Ok(lengths)
}

async fn audio_of(
    source: &str,
    spans: &[[f64; 2]],
    work: &Path,
) -> Result<(tempfile::TempDir, Vec<f64>), String> {
    let dir = tempfile::tempdir_in(work).map_err(|e| e.to_string())?;
    let lengths = recording(source, spans, dir.path()).await?;
    let raw = dir.path().join("joined.raw");
    let rate = format!("{KBPS}k");
    let args = [
        "-f",
        "s16le",
        "-ar",
        "16000",
        "-ac",
        "1",
        "-i",
        &raw.to_string_lossy(),
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "libopus",
        "-b:a",
        &rate,
        "-application",
        "voip",
    ]
    .map(String::from);
    run(&args, &dir.path().join("joined.ogg")).await?;
    Ok((dir, lengths))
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
        .filter(|v| v.len() == spans.len() && v.iter().all(|s| s.is_finite() && *s > 0.))
    {
        if let Some(words) = Transcript::read(&target) {
            return Ok((words, lengths));
        }
    }
    let (dir, lengths) = audio_of(source, spans, work).await?;
    let audio = dir.path().join("joined.ogg");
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

    #[tokio::test]
    async fn joins_only_the_samples_kept_with_one_second_of_quiet() {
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
        .await
        .unwrap();
        assert_eq!(lengths, [2.5, 2.5]);
        let raw = std::fs::read(folder.path().join("joined.raw")).unwrap();
        assert_eq!(raw.len(), 192_000);
        assert_eq!(raw[80_000..112_000], QUIET);
        assert!(raw[..80_000].iter().any(|sample| *sample != 0));
        assert!(raw[112_000..].iter().any(|sample| *sample != 0));
    }
}

#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn cancelling_an_unfinished_stretch_removes_all_scratch_audio() {
    if std::process::Command::new(edit_engine::util::ffmpeg())
        .arg("-version")
        .output()
        .is_err()
    {
        return;
    }
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/blocked.wav", server.local_addr().unwrap());
    let folder = tempfile::tempdir().unwrap();
    let work = folder.path().to_owned();
    let cutting = tokio::spawn(async move { audio_of(&url, &[[0., 2.]], &work).await });
    // Wait for the child to request the sound, but don't supply any bytes.
    let (mut child, _) = tokio::time::timeout(Duration::from_secs(8), server.accept())
        .await
        .unwrap()
        .unwrap();
    cutting.abort();
    assert!(cutting.await.is_err());
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    let closed = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::io::copy(&mut child, &mut tokio::io::sink()),
    )
    .await;
    assert!(closed.is_ok());
}
