//! Standalone working copies survive quit/restart at each minute boundary.
//! Only join stretches from the same source bytes, dimensions and encoder.
//! A directory left by Bun without per-stretch hashes is left untouched.
use super::{inspect, needs_master, rate_for, run_encode, verify, working_size, Rate};
use crate::{
    cloud_media::{local_first::room, sha256_file},
    App,
};
use sha1::{Digest, Sha1};
use std::{
    fs,
    path::{Path, PathBuf},
};

const SECONDS: f64 = 60.;

fn bounds(length: f64, rate: Rate, n: u64) -> (u64, u64) {
    let all = (length * rate.fps()).round().max(1.) as u64;
    let at = |part: u64| ((part as f64 * SECONDS * rate.fps()).round() as u64).min(all);
    (
        at(n),
        if (n + 1) as f64 * SECONDS >= length {
            all
        } else {
            at(n + 1)
        },
    )
}

fn directory(app: &App, key: &str, hash: &str) -> Result<PathBuf, String> {
    let id = format!("{:x}", Sha1::digest(key.as_bytes()));
    let mut at = app.store.cache_dir();
    for part in [
        "cloud",
        "making",
        id.get(..20).ok_or("bad working key")?,
        &format!("cpu-v1-{hash}"),
    ] {
        at.push(part);
        match fs::create_dir(&at) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.to_string()),
            _ => {}
        }
        if !at.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err("unsafe working copy directory".into());
        }
    }
    Ok(at)
}

fn run(app: &App, options: &[&str], out: &Path) -> Result<(), String> {
    let mut args = vec![crate::config::tool("ffmpeg").to_string_lossy().into_owned()];
    let path = out.to_string_lossy();
    args.extend(
        [
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-threads",
            "2",
            "-protocol_whitelist",
            "file,pipe",
        ]
        .into_iter()
        .chain(options.iter().copied())
        .chain(["-f", "mp4", path.as_ref()])
        .map(str::to_owned),
    );
    run_encode(app, &args, &[out], None)
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut hash = sha2::Sha256::new();
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    std::io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(in crate::cloud_media) fn make(
    app: &App,
    input: &Path,
    key: &str,
    hash: &str,
    job: &str,
    output: &Path,
) -> Result<PathBuf, String> {
    room(app, 0)?;
    let info = inspect(input)?;
    let plain = if info.average.fps() > 30. {
        Rate(30, 1)
    } else {
        info.average
    };
    // One made while its master still is has the master's frames, not the recording's.
    let rate = if needs_master(&info) {
        rate_for(info.rate, info.average)
    } else {
        plain
    };
    let size = working_size(info.shown.0, info.shown.1);
    let (w, h) = size;
    let count = (info.length / SECONDS).ceil() as u64;
    let bytes = input.metadata().map_err(|e| e.to_string())?.len();
    let bps = ((bytes as f64 * 8. / info.length) - 128000.)
        .clamp(400000., 1800000.)
        .round() as u64;
    let dir = if rate == plain {
        directory(app, key, hash)?
    } else {
        directory(app, key, &format!("{hash}-{}-{}", rate.0, rate.1))?
    };
    let _pin = crate::file_pins::pin([&dir]);
    let mut list = String::new();
    let mut total_bytes = 0u64;
    for n in 0..count {
        room(app, 0)?;
        let (first, end) = bounds(info.length, rate, n);
        let frames = end - first;
        if frames == 0 {
            continue;
        }
        let part = dir.join(format!("{n}.mp4"));
        let digest = dir.join(format!("{n}.sha256"));
        let reusable = part
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() > 0)
            && digest
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() == 64)
            && fs::read_to_string(&digest)
                .is_ok_and(|old| hash_file(&part).is_ok_and(|now| old == now));
        if !reusable {
            app.jobs.step(
                job,
                &format!("Making it quick to scrub, {n} of {count} min"),
                Default::default(),
            );
            room(app, (SECONDS * bps as f64 * 1.25 / 8.).ceil() as u64)?;
            let temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
            run(app,&[
                "-ss",&format!("{:.9}", first as f64/rate.fps()),"-i",&input.to_string_lossy(),
                "-map","0:V:0","-an","-sn","-dn","-map_chapters","-1",
                "-vf",&format!("fps={}/{},scale={w}:{h}:out_color_matrix=bt709:out_range=tv,setsar=1,format=yuv420p,tpad=stop_mode=clone:stop_duration=1",rate.0,rate.1),
                "-colorspace","bt709","-color_primaries","bt709","-color_trc","bt709","-color_range","tv",
                "-frames:v",&frames.to_string(), "-c:v","libx264","-preset","veryfast","-threads","2",
                "-b:v",&bps.to_string(),"-maxrate",&(bps*5/4).to_string(),"-bufsize",&(bps*2).to_string(),
                "-g",&rate.fps().round().max(1.).to_string(),"-bf","0","-force_key_frames","expr:gte(t,n_forced*1)"
            ],temp.path())?;
            let got = inspect(temp.path())?;
            if !got.h264
                || got.audio.is_some()
                || got.shown != size
                || got.frames != Some(frames as f64)
            {
                return Err("the working copy stretch did not match the source".into());
            }
            let hex = hash_file(temp.path())?;
            temp.persist(&part).map_err(|e| e.to_string())?;
            crate::files::write_atomic(&digest, hex.as_bytes()).map_err(|e| e.to_string())?;
            app.jobs.progressed(job);
        }
        total_bytes = total_bytes.saturating_add(part.metadata().map_err(|e| e.to_string())?.len());
        // The mp4 container can round a stretch's duration up to a whole
        // millisecond. Give the concat demuxer the actual frame duration.
        list.push_str(&format!(
            "file '{n}.mp4'\nduration {:.9}\n",
            frames as f64 / rate.fps()
        ));
    }
    let index = dir.join("list.txt");
    crate::files::write_atomic(&index, list.as_bytes()).map_err(|e| e.to_string())?;
    app.jobs.step(
        job,
        &format!("Making it quick to scrub, {count} of {count} min"),
        Default::default(),
    );
    room(
        app,
        total_bytes.saturating_add((info.length * 20_000.).ceil() as u64),
    )?;
    run(
        app,
        &[
            "-f",
            "concat",
            "-safe",
            "1",
            "-i",
            &index.to_string_lossy(),
            "-protocol_whitelist",
            "file,pipe",
            "-i",
            &input.to_string_lossy(),
            "-map",
            "0:v:0",
            "-map",
            "1:a:0?",
            "-map_chapters",
            "-1",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-ac",
            "2",
            "-c:v",
            "copy",
            "-movflags",
            "+faststart",
        ],
        output,
    )?;
    verify(&info, output, size, rate, false)?;
    if sha256_file(app, input)? != hash {
        return Err("the source changed during conversion".into());
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    #[test]
    fn fractional_frames_do_not_drift_or_add_a_phantom_last_picture() {
        let rate = Rate(24000, 1001);
        let length = 7200.001;
        let mut at = 0;
        for n in 0..121 {
            let (first, end) = bounds(length, rate, n);
            assert_eq!(at, first);
            at = end;
        }
        assert_eq!(at, (length * rate.fps()).round() as u64);
        assert_eq!(bounds(60.001, Rate(30, 1), 1), (1800, 1800));
    }

    #[test]
    fn checkpoint_reuses_complete_minutes_rebuilds_damaged_parts_and_keeps_sound() {
        use std::os::unix::fs::MetadataExt;
        let home = tempfile::tempdir().unwrap();
        let input = home.path().join("source.mp4");
        let result = edit_engine::util::ffmpeg_command()
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=64x48:r=2:d=62",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=62",
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-c:a",
                "aac",
            ])
            .arg(&input)
            .status();
        let Ok(status) = result else { return };
        assert!(status.success());
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.cloud_media.keep_free.store(0, Ordering::Relaxed);
        let hash = sha256_file(&app, &input).unwrap();
        let run = |name: &str| make(&app, &input, "test", &hash, "test", &home.path().join(name));
        let dir = run("one.mp4").unwrap();
        let first = dir.join("0.mp4");
        let second = dir.join("1.mp4");
        let inode = first.metadata().unwrap().ino();
        let second_hash = hash_file(&second).unwrap();
        fs::write(&second, b"damaged").unwrap();
        app.cloud_media.stopping.store(true, Ordering::Release);
        assert!(run("cancelled.mp4").is_err());
        app.cloud_media.stopping.store(false, Ordering::Release);
        assert_eq!(dir, run("two.mp4").unwrap());
        assert_eq!(first.metadata().unwrap().ino(), inode);
        assert_eq!(hash_file(&second).unwrap(), second_hash);
        let info = inspect(&home.path().join("two.mp4")).unwrap();
        assert_eq!(info.frames, Some(124.));
        assert!(info.audio.is_some());
    }
}
