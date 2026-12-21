//! The unplayed parts of a recording keep their original pictures and
//! clock. Opening a decoder and hardware encoder every ten seconds can cost
//! more than the repairs. Feed consecutive untouched chunks through one
//! session, forcing a new keyframe at each cache boundary. Require a complete
//! zero-based index in every part before publishing any. An unsupported
//! segmenter or imprecise boundary falls back to independent encodes.

use super::{
    hw_decode_args, is_cancelled, is_cuda_oom, stderr_tail, unique_tmp_path, valid_chunk,
    ChunkEncoder, PlannedChunk, TempFileGuard, TRACK_TIMESCALE,
};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct Encoder<'a> {
    pub input: &'a Path,
    pub size: (u32, u32),
    pub exact_src_size: bool,
    pub fps: f64,
    pub profile: ChunkEncoder,
    pub use_hw_decode: bool,
    pub can_pass_cuda: bool,
    pub cancel: Option<&'a AtomicBool>,
    pub separate: AtomicBool,
}

impl Encoder<'_> {
    pub fn jobs<'a>(&self, chunks: &'a [PlannedChunk], workers: usize) -> Vec<&'a [PlannedChunk]> {
        // Never combine a cache hit or repair with other work. Keep the
        // existing parallelism on short recordings and bound the cost of
        // retrying a group to about one minute of material.
        let eligible = |c: &PlannedChunk| {
            !c.cached
                && !c.has_work
                && (c.f_end - c.f_start) as f64 <= self.fps * 10.1
                && !c.chunk_path.to_string_lossy().contains('%')
        };
        let copies = chunks.iter().filter(|c| eligible(c)).count();
        let size = copies.div_ceil(workers).clamp(1, 6);
        let together = !self.separate.load(Ordering::Relaxed)
            && (self.can_pass_cuda
                || (self.profile == ChunkEncoder::VideoToolbox && self.use_hw_decode));
        chunks
            .chunk_by(|a, b| {
                together
                    && eligible(a)
                    && eligible(b)
                    && a.f_end == b.f_start
                    && a.f_end - a.f_start == b.f_end - b.f_start
            })
            .flat_map(|run| run.chunks(size))
            .collect()
    }

    pub fn encode(&self, chunks: &[PlannedChunk]) -> Result<(), String> {
        if chunks.len() > 1 && !self.separate.load(Ordering::Relaxed) {
            match self.run(chunks, self.use_hw_decode) {
                Ok(()) => return Ok(()),
                Err(_) if is_cancelled(self.cancel) => return Err("cancelled".into()),
                Err(err) if is_cuda_oom(&err) => return Err(err),
                Err(err) => {
                    self.separate.store(true, Ordering::Relaxed);
                    crate::log::info("clean", format!("Encoding copies separately: {err}"));
                }
            }
        }
        for c in chunks {
            // A worker retry can start with a fully published prefix.
            if chunks.len() > 1 && valid_chunk(&c.chunk_path, c.f_end - c.f_start) {
                continue;
            }
            let part = std::slice::from_ref(c);
            if self.use_hw_decode {
                match self.run(part, true) {
                    Ok(()) => continue,
                    Err(_) if is_cancelled(self.cancel) => return Err("cancelled".into()),
                    Err(err) if is_cuda_oom(&err) => return Err(err),
                    Err(_) => {}
                }
            }
            self.run(part, false)?;
        }
        Ok(())
    }

    fn run(&self, chunks: &[PlannedChunk], hw_dec: bool) -> Result<(), String> {
        if is_cancelled(self.cancel) {
            return Err("cancelled".into());
        }
        let first = chunks.first().ok_or("No chunks to encode")?;
        let frames = first.f_end - first.f_start;
        let multiple = chunks.len() > 1;
        let fps = self.fps;
        let c_start = first.f_start as f64 / fps;
        let (w, h) = self.size;
        let vf = if self.exact_src_size {
            format!("fps={fps:.6}")
        } else {
            format!("fps={fps:.6},scale={w}:{h}")
        };
        let cuda_direct = hw_dec && self.can_pass_cuda;
        let mut cmd = crate::util::ffmpeg_command();
        cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
        if cuda_direct {
            cmd.args(["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"]);
        } else {
            cmd.args(hw_decode_args(hw_dec));
        }
        cmd.args(["-ss", &format!("{c_start:.6}"), "-i"])
            .arg(self.input)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-vf",
                &vf,
                "-frames:v",
                &(frames * chunks.len()).to_string(),
            ]);
        cmd.args(self.profile.codec_args())
            .args(["-g", &crate::master_encode::key_interval(fps)]);
        if !cuda_direct {
            cmd.args(["-pix_fmt", "yuv420p"]);
        }
        let tmp = unique_tmp_path(
            &first.chunk_path,
            if multiple { "parts" } else { "tmp.mp4" },
        );
        let mut files = Vec::with_capacity(chunks.len());
        if multiple {
            let cuts = (1..chunks.len())
                .map(|i| (i * frames).to_string())
                .collect::<Vec<_>>()
                .join(",");
            if self.profile != ChunkEncoder::VideoToolbox {
                cmd.args(["-forced-idr", "1"]);
            }
            // A segment with B frames may have negative decode timestamps.
            // Shifting them to zero would delay the first displayed picture.
            cmd.args([
                "-force_key_frames",
                &format!("expr:gte(n,n_forced*{frames})"),
                "-f",
                "segment",
                "-segment_format",
                "mp4",
                "-avoid_negative_ts",
                "disabled",
                "-segment_format_options",
                &format!("video_track_timescale={TRACK_TIMESCALE}"),
                "-reset_timestamps",
                "1",
                "-segment_frames",
                &cuts,
            ])
            .arg(tmp.with_extension("%d.tmp.mp4"));
            for i in 0..chunks.len() {
                files.push(TempFileGuard::new(
                    tmp.with_extension(format!("{i}.tmp.mp4")),
                ));
            }
        } else {
            cmd.args(["-video_track_timescale", TRACK_TIMESCALE, "-f", "mp4"])
                .arg(&tmp);
            files.push(TempFileGuard::new(tmp));
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = crate::util::Watched::new(
            cmd.spawn()
                .map_err(|e| format!("untouched chunk encode spawn failed: {e}"))?,
        );
        let errors = stderr_tail(child.child.stderr.take());
        let status = child
            .wait()
            .map_err(|e| format!("untouched chunk encode failed: {e}"))?;
        if is_cancelled(self.cancel) {
            return Err("cancelled".into());
        }
        if !status.success() {
            return Err(format!(
                "untouched chunk encode failed: {}",
                errors.join().unwrap_or_default()
            ));
        }
        for (part, c) in files.iter().zip(chunks) {
            let ok = if multiple {
                valid_segment(part.path(), frames, fps)
            } else {
                valid_chunk(part.path(), frames)
            };
            if !ok {
                return Err(format!(
                    "Invalid picture index for untouched chunk at frame {}",
                    c.f_start
                ));
            }
        }
        for (part, c) in files.iter_mut().zip(chunks) {
            std::fs::rename(part.path(), &c.chunk_path)
                .map_err(|e| format!("rename chunk {}: {e}", c.chunk_path.display()))?;
            part.disarm();
        }
        Ok(())
    }
}

// The HEVC decode order can differ from display order. Check for a keyframe
// at the origin and exactly one packet in every expected display slot.
fn valid_segment(path: &Path, frames: usize, fps: f64) -> bool {
    crate::probe::with_indexed_picture(path, |packets| {
        let mut seen = vec![false; frames];
        for (i, packet) in packets.enumerate() {
            let Some(pts) = packet.pts else {
                return Ok(false);
            };
            let frame = (pts * fps).round() as usize;
            let Some(slot) = seen.get_mut(frame) else {
                return Ok(false);
            };
            if *slot
                || !pts.is_finite()
                || packet.discard
                || (i == 0 && (!packet.key || frame != 0))
                || (pts - frame as f64 / fps).abs() > 0.0001
            {
                return Ok(false);
            }
            *slot = true;
        }
        Ok(seen.into_iter().all(|v| v))
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(dir: &Path, i: usize) -> PlannedChunk {
        PlannedChunk {
            ci: i,
            f_start: i * 60,
            f_end: (i + 1) * 60,
            has_work: false,
            chunk_path: dir.join(format!("chunk-{i}.mp4")),
            cached: false,
            guided: false,
            first_played: usize::MAX,
        }
    }

    fn encoder(input: &Path) -> Encoder<'_> {
        Encoder {
            input,
            size: (128, 72),
            exact_src_size: true,
            fps: 30000. / 1001.,
            profile: ChunkEncoder::Libx265,
            use_hw_decode: false,
            can_pass_cuda: false,
            cancel: None,
            separate: AtomicBool::new(false),
        }
    }

    #[test]
    fn copies_do_not_cross_cache_hits_repairs_gaps_or_short_tails() {
        let dir = Path::new("example");
        let mut chunks = (0..14).map(|i| chunk(dir, i)).collect::<Vec<_>>();
        chunks[2].cached = true;
        chunks[6].has_work = true;
        chunks[13].f_end -= 1;
        chunks.remove(9);
        let mut enc = encoder(dir);
        assert!(enc.jobs(&chunks, 2).iter().all(|g| g.len() == 1));
        enc.profile = ChunkEncoder::Nvenc;
        enc.use_hw_decode = true;
        enc.can_pass_cuda = true;
        let lengths = enc
            .jobs(&chunks, 2)
            .iter()
            .map(|g| g.len())
            .collect::<Vec<_>>();
        assert_eq!(lengths, [2, 1, 3, 1, 2, 3, 1]);
        chunks[4].chunk_path = Path::new("100% cut/clip.mp4").to_owned();
        assert!(enc
            .jobs(&chunks, 2)
            .iter()
            .filter(|g| g.iter().any(|c| c.ci == 4))
            .all(|g| g.len() == 1));
    }

    #[test]
    fn one_session_writes_independent_parts_on_the_right_frames_or_none() {
        let dir = unique_tmp_path(&std::env::temp_dir().join("edit-segments"), "test");
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("input.mp4");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=size=128x72:rate=30000/1001",
                "-vf",
                "geq=lum='32+48*floor(N/60)':cb=128:cr=128",
                "-frames:v",
                "240",
                "-c:v",
                "libx264",
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success());
        let enc = encoder(&input);
        let parts = (1..=4).map(|i| chunk(&dir, i)).collect::<Vec<_>>();
        // The requested tail is past EOF. A truncated batch must not
        // publish its first part or leave a file for a later retry.
        assert!(enc.run(&parts, false).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let parts = &parts[..3];
        enc.run(parts, false).unwrap();
        for part in parts {
            assert!(valid_segment(&part.chunk_path, 60, enc.fps));
            assert!(!valid_segment(&part.chunk_path, 59, enc.fps));
            let decoded = crate::util::ffmpeg_command()
                .args(["-nostdin", "-v", "error", "-xerror", "-i"])
                .arg(&part.chunk_path)
                .args([
                    "-vf",
                    "extractplanes=y",
                    "-fps_mode",
                    "passthrough",
                    "-f",
                    "rawvideo",
                    "-",
                ])
                .output()
                .unwrap();
            assert!(decoded.status.success());
            assert_eq!(decoded.stdout.len(), 128 * 72 * 60);
            for p in decoded.stdout.as_chunks::<{ 128 * 72 }>().0 {
                assert!(p[0].abs_diff(32 + 48 * part.ci as u8) <= 4);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fractional_rate_boundaries_do_not_accumulate_rounding_error() {
        let dir = unique_tmp_path(&std::env::temp_dir().join("edit-rate"), "test");
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("fast.mp4");
        assert!(crate::util::ffmpeg_command()
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=60000/1001:duration=1.5",
                "-c:v",
                "libx264",
            ])
            .arg(&input)
            .status()
            .unwrap()
            .success());
        let mut enc = encoder(&input);
        enc.fps = 60_000. / 1001.;
        let mut part = chunk(&dir, 0);
        part.f_end = 73;
        enc.run(std::slice::from_ref(&part), false).unwrap();
        let parts = vec![part.chunk_path; 40];
        let output = dir.join("joined.mp4");
        let clock = super::super::MasterClock {
            total_frames: parts.len() * part.f_end,
            chunk_frames: part.f_end,
            fps: enc.fps,
        };
        super::super::concat_chunks_with_audio(&parts, &input, &output, &dir, clock, None).unwrap();
        let mut pts = crate::probe::with_indexed_picture(&output, |packets| {
            Ok(packets.filter_map(|packet| packet.pts).collect::<Vec<_>>())
        })
        .unwrap();
        pts.sort_by(f64::total_cmp);
        assert_eq!(pts.len(), parts.len() * part.f_end);
        for (index, pts) in pts.iter().enumerate() {
            assert!(
                (pts - index as f64 / enc.fps).abs() < 0.000001,
                "{index} at {pts}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
