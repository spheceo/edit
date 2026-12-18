//! Estimate whether the timeline can start before every cloud preview lands.
//! A file may play several times, or as picture and sound on different tracks.
//! Count each missing source interval only at its first use.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use edit_core::{ClipContent, Media, MediaKind};
use serde_json::{json, Value};

use crate::cloud_blocks::{Priority, BLOCK};
use crate::http::error::ApiResult;
use crate::routes::blocking;
use crate::{cloud_media, media::stream_key, mp4_index, App};

#[derive(Default)]
pub(crate) struct Progress {
    projects: parking_lot::Mutex<HashMap<String, Measure>>,
}

#[derive(Default)]
struct Measure {
    samples: VecDeque<(u64, u64)>,
    kept: Option<(u64, u64)>,
    bps: Option<u64>,
    wait: Option<Wait>,
}

struct Wait {
    signature: (u64, usize),
    since: u64,
    last: u64,
    warned: bool,
}

impl Measure {
    // Only network traffic counts. Assembling a file already here from blocks
    // must never tell the player it can stream several GB per second.
    fn measure(&mut self, home: &std::path::Path, now: u64, bytes: u64) -> Option<u64> {
        self.samples.push_back((now, bytes));
        while self.samples.len() > 2
            && self
                .samples
                .get(1)
                .is_some_and(|&(at, _)| now.saturating_sub(at) >= 30_000)
        {
            self.samples.pop_front();
        }
        if let Some(&(at, was)) = self.samples.front() {
            let ms = now.saturating_sub(at);
            if ms >= 1500 && bytes > was {
                self.bps = Some(((bytes - was).saturating_mul(1000) / ms).max(1));
            }
        }
        let (at, was) = *self.kept.get_or_insert((now, bytes));
        if now.saturating_sub(at) >= 15_000 {
            crate::export_speeds::note_download(
                home,
                bytes.saturating_sub(was),
                now.saturating_sub(at) as f64 / 1000.,
            );
            self.kept = Some((now, bytes));
        }
        self.bps.or_else(|| {
            crate::export_speeds::figure(home, "download_bps").map(|n| (n as u64).max(1))
        })
    }

    fn stalled(&mut self, now: u64, waiting: bool, signature: (u64, usize)) -> bool {
        if !waiting {
            self.wait = None;
            return false;
        }
        if self
            .wait
            .as_ref()
            .is_none_or(|w| w.signature != signature || now.saturating_sub(w.last) > 60_000)
        {
            self.wait = Some(Wait {
                signature,
                since: now,
                last: now,
                warned: false,
            });
            return false;
        }
        let Some(wait) = self.wait.as_mut() else {
            return false;
        };
        wait.last = now;
        if wait.warned || now.saturating_sub(wait.since) < 300_000 {
            return false;
        }
        wait.warned = true;
        true
    }
}

#[derive(Debug)]
struct Need {
    at: f64,
    bytes: f64,
    fresh: bool,
}

// Reads can begin at most 15 seconds ahead. Reserve 40% of the line for
// other work and allow half a second for the first read of each file.
fn smooth(sorted: &[Need], speed: Option<u64>) -> bool {
    let Some(bps) = speed.filter(|n| *n > 0) else {
        return sorted.is_empty();
    };
    let mut finish = 0.0_f64;
    for need in sorted {
        finish = finish.max(need.at - 15.)
            + need.bytes / (0.6 * bps as f64)
            + if need.fresh { 0.5 } else { 0. };
        if finish > need.at + 2. {
            return false;
        }
    }
    true
}

// Shortest start in whole minutes after which the rest can stream.
fn head_for(sorted: &[Need], speed: Option<u64>, length: f64) -> f64 {
    let mut low = 1u64;
    let mut high = (length / 60.).ceil() as u64;
    while low < high {
        let mid = low + (high - low) / 2;
        let start = sorted.partition_point(|n| n.at < mid as f64 * 60.);
        if smooth(sorted.get(start..).unwrap_or_default(), speed) {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    length.min(low as f64 * 60.)
}

type Span = (f64, f64);

struct Preview {
    size: u64,
    done: u64,
    graphic: bool,
    stopped: bool,
    refused: bool,
    here: bool,
    duration: f64,
    blocks: HashSet<u64>,
    spans: Vec<Span>,
    clips: Vec<(f64, f64, f64, f64)>,
}

fn guess_bytes(media: &Media, key: &str) -> u64 {
    let picture = match (media.width, media.height) {
        (0, _) | (_, 0) => 4_000_000.,
        (w, h) => (4_000_000. * f64::from(w) * f64::from(h) / (1920. * 1080.))
            .floor()
            .clamp(800_000., 4_000_000.),
    };
    let guess = (media.duration * (picture + 160_000.) / 8.) as u64;
    match media.cloud.as_ref().filter(|cloud| cloud.size > 0) {
        Some(cloud) if cloud.original == key => cloud.size,
        Some(cloud) => guess.min(cloud.size),
        None => guess,
    }
}

fn preview(app: &App, media: &Media, key: &str) -> Preview {
    let local = cloud_media::local_path(&app.store.cache_dir(), key);
    let (size, done, blocks, here) =
        if let Some(meta) = std::fs::metadata(&local).ok().filter(|m| m.is_file()) {
            (meta.len(), meta.len(), HashSet::new(), true)
        } else if let Some((size, blocks)) = app
            .blocks
            .blocks_here(&cloud_media::block_cache_key(app, key))
        {
            let done = blocks
                .iter()
                .map(|n| size.saturating_sub(n.saturating_mul(BLOCK)).min(BLOCK))
                .sum();
            (size, done, blocks, false)
        } else {
            (guess_bytes(media, key), 0, HashSet::new(), false)
        };
    Preview {
        size,
        done,
        blocks,
        duration: media.duration,
        stopped: cloud_media::preview_stopped(app, key),
        refused: cloud_media::preview_failed(app, key),
        here,
        graphic: media.effect.as_deref().is_some_and(|name| !name.is_empty()),
        spans: vec![],
        clips: vec![],
    }
}

// Only for objects without an MP4 index. Trim half a block at each uncertain
// boundary because the byte rate is only an estimate.
fn even_spans(file: &Preview) -> Vec<Span> {
    let mut ids: Vec<_> = file.blocks.iter().copied().collect();
    ids.sort_unstable();
    let seconds = |n: f64| file.duration * n * BLOCK as f64 / file.size as f64;
    let mut spans = vec![];
    let mut ids = ids.into_iter().peekable();
    while let Some(first) = ids.next() {
        let mut last = first;
        while ids.next_if(|n| *n == last.saturating_add(1)).is_some() {
            last += 1;
        }
        let from = if first == 0 {
            0.
        } else {
            seconds(first as f64 + 0.5)
        };
        let to = if last >= file.size.saturating_sub(1) / BLOCK {
            file.duration
        } else {
            seconds(last as f64 + 0.5)
        };
        if to > from {
            spans.push((from, to));
        }
    }
    spans
}

fn add_needs(file: &mut Preview, needs: &mut Vec<Need>) {
    if file.done == file.size || file.duration <= 0. || file.refused {
        return;
    }
    let mut fresh = file.done == 0;
    file.clips.sort_by(|a, b| a.0.total_cmp(&b.0));
    for &(at, from, to, speed) in &file.clips {
        let mut cursor = from;
        for &(a, b) in file.spans.iter().chain(std::iter::once(&(to, to))) {
            if cursor >= to {
                break;
            }
            let end = a.min(to);
            if end > cursor {
                let bytes = file.size as f64 * (end - cursor) / file.duration;
                let count = ((end - cursor) / speed / 5.).ceil().clamp(1., 86_400.) as usize;
                for n in 0..count {
                    needs.push(Need {
                        at: at + (cursor - from) / speed + n as f64 * 5.,
                        bytes: bytes / count as f64,
                        fresh,
                    });
                    fresh = false;
                }
            }
            cursor = cursor.max(b);
        }
        let slot = file.spans.partition_point(|(a, _)| *a < from);
        file.spans.insert(slot, (from, to));
    }
}

fn inventory(app: &App, project: &edit_core::Project) -> (f64, BTreeMap<String, Preview>) {
    let mut files: BTreeMap<String, Preview> = BTreeMap::new();

    let fps = project.fps();
    if fps <= 0. {
        return (0., files);
    }
    let length = project.duration() as f64 / fps;
    if app.cloud.enabled() && length > 0. {
        for clip in &project.clips {
            let track = project.track(&clip.track);
            let (id, from, speed) = match &clip.content {
                ClipContent::Audio {
                    media,
                    source_in,
                    speed,
                    ..
                } if !track.is_some_and(|t| t.muted) => (media, *source_in, *speed),
                ClipContent::Video {
                    media,
                    source_in,
                    speed,
                    ..
                } if !track.is_some_and(|t| t.hidden) => (media, *source_in, *speed),
                _ => continue,
            };
            let Some(media) = project.media(id) else {
                continue;
            };
            if !matches!(media.kind, MediaKind::Video | MediaKind::Audio)
                || speed <= 0.
                || !crate::drives::present_blocking(std::path::Path::new(&media.path))
                    .is_ok_and(|here| !here)
            {
                continue;
            }
            let Some(key) = cloud_media::playable_key(app, media) else {
                continue;
            };
            let to = (from + clip.duration as f64 / fps * speed).min(media.duration);
            if to <= from {
                continue;
            }
            files
                .entry(key.clone())
                .or_insert_with(|| preview(app, media, &key))
                .clips
                .push((clip.start as f64 / fps, from, to, speed));
        }
    }
    (length, files)
}

/// Home only reports projects already in the queue. Merely viewing a list
/// must never start a fetch or take bandwidth from an active play.
pub(crate) fn coming(
    app: &App,
    project: &edit_core::Project,
    queued: &HashSet<String>,
) -> Option<Value> {
    if queued.is_empty()
        || !project
            .media
            .iter()
            .any(|m| stream_key(m.cloud.as_ref(), "proxy").is_some_and(|key| queued.contains(&key)))
    {
        return None;
    }
    let (_, files) = inventory(app, project);
    let pending = files
        .values()
        .filter(|f| !f.stopped)
        .map(|f| f.size.saturating_sub(f.done))
        .fold(0_u64, u64::saturating_add);
    if pending == 0 {
        return None;
    }
    let speed = app
        .cloud_media
        .readiness
        .projects
        .lock()
        .get(&project.id)
        .and_then(|m| m.bps)
        .or_else(|| {
            crate::export_speeds::figure(app.store.home(), "download_bps")
                .map(|n| (n as u64).max(1))
        });
    Some(json!({
        "files_done":files.values().filter(|f|f.here).count(),"files_total":files.len(),
        "bytes_done":files.values().map(|f|f.done).fold(0_u64,u64::saturating_add),
        "bytes_total":files.values().map(|f|f.size).fold(0_u64,u64::saturating_add),
        "left_s":speed.map(|bps| pending as f64 / bps as f64)
    }))
}

async fn available(app: &Arc<App>, id: &str) -> ApiResult<(f64, f64, BTreeMap<String, Preview>)> {
    let (length, fps, mut files) = {
        let (app, id) = (Arc::clone(app), id.to_owned());
        blocking(move || {
            let Some(live) = app.store.get(&id) else {
                return (0., 0., BTreeMap::new());
            };
            crate::cloud_media::note_open_footage(&app, &live.project);
            let (length, files) = inventory(&app, &live.project);
            (length, live.project.fps(), files)
        })
        .await?
    };
    for (key, file) in &mut files {
        if file.done < file.size && file.blocks.contains(&0) {
            match app
                .blocks
                .index_from(
                    &cloud_media::block_cache_key(app, key),
                    None,
                    Priority::Ahead,
                )
                .await
            {
                Some(Some(index)) => {
                    let blocks = std::mem::take(&mut file.blocks);
                    file.spans = blocking(move || {
                        mp4_index::seconds_here(&index, |n| blocks.contains(&n), BLOCK)
                    })
                    .await?;
                }
                Some(None) => file.spans = even_spans(file),
                None => {}
            }
        }
    }

    Ok((length, fps, files))
}

/// Timeline frames ready to play, the intersection of the picture's and the
/// sound's cached seconds. A repeated clip needs those same seconds again.
pub(crate) async fn playable(app: &Arc<App>, id: &str) -> ApiResult<Vec<[i64; 2]>> {
    let (length, fps, files) = available(app, id).await?;
    let end = (length * fps).round() as i64;
    let mut gaps = vec![];
    for file in files.values().filter(|file| file.done < file.size) {
        for &(at, from, to, speed) in &file.clips {
            let frame = |t: f64| (at + (t - from) / speed) * fps;
            let mut cursor = from;
            for &(a, b) in file.spans.iter().chain(std::iter::once(&(to, to))) {
                if cursor >= to {
                    break;
                }
                if a > cursor {
                    gaps.push((
                        (frame(cursor) + 1e-6).floor() as i64,
                        (frame(a.min(to)) - 1e-6).ceil() as i64,
                    ));
                }
                cursor = cursor.max(b);
            }
        }
    }
    gaps.sort_unstable();
    let mut out = Vec::new();
    let mut at = 0_i64;
    for (a, b) in gaps.into_iter().chain(std::iter::once((end, end))) {
        if a > at {
            out.push([at, a]);
        }
        at = at.max(b);
    }
    Ok(out)
}

/// Read only the blocks a player needs next. The block service coalesces
/// simultaneous reads of a block and gives a held play precedence.
pub(crate) fn warm(app: &Arc<App>, id: String, frame: f64) {
    if !app.cloud.enabled() {
        return;
    }
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let worker = Arc::clone(&app);
        let Ok(mut cuts) = blocking(move || {
            let mut cuts = vec![];
            let Some(live) = worker.store.get(&id) else {
                return cuts;
            };
            let project = &live.project;
            let fps = project.fps();
            for clip in &project.clips {
                let at = clip.start as f64;
                let until = at + clip.duration as f64;
                if fps <= 0. || at >= frame + 20. * fps || until <= frame {
                    continue;
                }
                let track = project.track(&clip.track);
                let (id, source, speed) = match &clip.content {
                    ClipContent::Audio {
                        media,
                        source_in,
                        speed,
                        ..
                    } if !track.is_some_and(|t| t.muted) => (media, *source_in, *speed),
                    ClipContent::Video {
                        media,
                        source_in,
                        speed,
                        ..
                    } if !track.is_some_and(|t| t.hidden) => (media, *source_in, *speed),
                    _ => continue,
                };
                let Some(media) = project.media(id) else {
                    continue;
                };
                let Some(key) = cloud_media::playable_key(&worker, media) else {
                    continue;
                };
                if !crate::drives::present_blocking(std::path::Path::new(&media.path))
                    .is_ok_and(|here| !here)
                    || cloud_media::local_path(&worker.store.cache_dir(), &key).is_file()
                    || cloud_media::preview_failed(&worker, &key)
                {
                    continue;
                }
                for (start, end) in [(0., 4.), (4., 20.)] {
                    let a = (frame + start * fps).max(at);
                    let b = (frame + end * fps).min(until);
                    if b > a {
                        cuts.push((
                            a,
                            key.clone(),
                            source + (a - at) * speed / fps,
                            source + (b - at) * speed / fps,
                            media.duration,
                        ));
                    }
                }
            }
            cuts
        })
        .await
        else {
            return;
        };
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        cuts.dedup();
        for (_, key, from, to, duration) in cuts {
            if let Ok((block_key, source)) = cloud_media::blocks_for(&app, &key).await {
                let _ = app
                    .blocks
                    .warm(&block_key, from, to, duration, &source, Priority::Ahead)
                    .await;
            }
        }
    });
}

pub(super) async fn readiness(app: &Arc<App>, id: &str, waiting: bool) -> ApiResult<Value> {
    let (length, fps, mut files) = available(app, id).await?;
    if files.is_empty() {
        app.cloud_media.readiness.projects.lock().remove(id);
        return Ok(
            json!({"ready":true,"done":true,"made_on":null,"head_s":0,"length_s":length,"bytes_done":0,"bytes_total":0,"files_done":0,"files_total":0,"speed_bps":null,"ready_in_s":0,"left_s":0,"steps":[],"room":null,"cant":null}),
        );
    }
    let mut needs = Vec::new();
    for file in files.values_mut() {
        add_needs(file, &mut needs);
    }
    needs.sort_by(|a, b| a.at.total_cmp(&b.at));
    let now = crate::files::now_ms();
    let bps = app
        .cloud_media
        .readiness
        .projects
        .lock()
        .entry(id.to_owned())
        .or_default()
        .measure(app.store.home(), now, app.blocks.received_bytes());
    let head = head_for(&needs, bps, length);
    let head_bytes: f64 = needs
        .iter()
        .take_while(|n| n.at < head)
        .map(|n| n.bytes)
        .sum();
    let total: u64 = files
        .values()
        .map(|f| f.size)
        .fold(0_u64, u64::saturating_add);
    let bytes: u64 = files
        .values()
        .map(|f| f.done)
        .fold(0_u64, u64::saturating_add);
    let left = total.saturating_sub(bytes);
    let count = files.values().filter(|f| f.here).count();
    let pending = files
        .values()
        .filter(|f| !f.stopped)
        .map(|f| f.size.saturating_sub(f.done))
        .fold(0u64, u64::saturating_add);
    let keeping = app.blocks.keeping();
    let ready = !keeping || smooth(&needs, bps);
    let done = files.values().all(|f| f.here || f.stopped) || !keeping;
    let time = |bytes: f64| {
        if bytes <= 0. {
            Some(0.)
        } else {
            bps.map(|rate| bytes / rate as f64)
        }
    };
    let mut current = false;
    let mut step = |kind: &str, bytes: f64, streams: bool| {
        let state = if !keeping || bytes <= 0. {
            "done"
        } else if current {
            "waiting"
        } else {
            current = true;
            "current"
        };
        let mut value = json!({"kind":kind,"state":state,"left_s":time(bytes)});
        if (!keeping && bytes > 0.) || streams {
            if let Some(row) = value.as_object_mut() {
                row.insert("streams".to_owned(), json!(true));
            }
        }
        value
    };
    let mut steps = vec![step("start", head_bytes, false)];
    for (kind, graphic) in [("rest", false), ("graphics", true)] {
        let group = || files.values().filter(|f| f.graphic == graphic);
        if group().next().is_some() {
            let remaining = group()
                .filter(|f| !f.stopped)
                .map(|f| (f.size - f.done) as f64)
                .sum();
            steps.push(step(
                kind,
                remaining,
                remaining == 0. && group().any(|f| f.stopped && f.done < f.size),
            ));
        }
    }
    let room = if !keeping {
        Some("This disk is too full to keep the footage, so it plays from the cloud.".to_owned())
    } else {
        crate::footage_map::pull_floor_warning(app, &app.store.cache_dir(), left)
    };
    let cant = !ready && bps.is_some() && head_bytes > app.blocks.available_room() as f64;
    if app
        .cloud_media
        .readiness
        .projects
        .lock()
        .entry(id.to_owned())
        .or_default()
        .stalled(now, waiting && !ready, (bytes, count))
    {
        crate::diag::warn("footage",&format!("{id}: no progress in the footage dialog for five minutes ({count} of {} files, {bytes} of {total} bytes)",files.len()));
    }
    if waiting && !ready {
        if let Some(need) = needs.first() {
            warm(app, id.to_owned(), need.at * fps);
        }
    }
    if waiting && !done {
        cloud_media::prefetch(app, id, Some(0.), Some(head))
            .await
            .unwrap_or_else(|error| crate::diag::warn("cloud", &error));
    }
    Ok(json!({
        "ready":ready,"done":done,"made_on":crate::cloud_projects::made_on(app,id),
        "head_s":head,"length_s":length,"bytes_done":bytes,"bytes_total":total,"files_done":count,"files_total":files.len(),
        "speed_bps":bps,"ready_in_s":time(if ready {0.} else {head_bytes}),"left_s":time(if done {0.} else {pending as f64}),
        "steps":steps,"room":if cant {None} else {room},
        "cant":cant.then_some("This disk cannot hold enough footage for smooth playback at the current speed. Opening now may pause.")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_play_reads_only_fifteen_seconds_ahead_and_allows_a_startup_grace() {
        let mut needs = vec![
            Need {
                at: 0.,
                bytes: 900.,
                fresh: true,
            },
            Need {
                at: 80.,
                bytes: 10_200.,
                fresh: true,
            },
        ];
        assert!(!smooth(&needs, Some(1000)));
        assert_eq!(head_for(&needs, Some(1000), 200.), 120.);
        needs[1].bytes = 9900.;
        assert!(smooth(&needs, Some(1000)));
        assert_eq!(head_for(&needs, Some(1000), 200.), 60.);
        assert!(!smooth(&needs, None));
        assert!(smooth(&[], None));
    }

    #[test]
    fn waits_restart_after_progress_or_close_and_speed_counts_downloads() {
        let home = tempfile::tempdir().unwrap();
        let mut m = Measure::default();
        assert_eq!(m.measure(home.path(), 0, 0), None);
        assert_eq!(m.measure(home.path(), 1000, 1_000_000), None);
        assert_eq!(m.measure(home.path(), 15_000, 15_000_000), Some(1_000_000));
        assert_eq!(
            Measure::default().measure(home.path(), 100_000, 0),
            Some(1_000_000)
        );
        for n in 0..=6 {
            assert_eq!(m.stalled(n * 60_000, true, (0, 0)), n == 5);
        }
        assert!(!m.stalled(361_000, true, (1, 0)));
        assert!(!m.stalled(500_000, true, (1, 0)));
        assert!(!m.stalled(500_001, false, (1, 0)));
        assert!(m.wait.is_none());
    }

    #[test]
    fn picture_and_sound_pay_for_one_read_and_skip_cached_parts() {
        let mut file = Preview {
            size: 1000,
            done: 100,
            graphic: false,
            stopped: false,
            here: false,
            refused: false,
            duration: 10.,
            blocks: HashSet::new(),
            spans: vec![(1., 2.)],
            clips: vec![(0., 0., 5., 1.), (0., 0., 5., 1.), (10., 3., 7., 2.)],
        };
        let mut needs = vec![];
        add_needs(&mut file, &mut needs);
        assert_eq!(needs.iter().map(|n| n.bytes).sum::<f64>(), 600.);
        assert_eq!(needs.last().unwrap().at, 11.);
        assert!(needs.iter().all(|n| !n.fresh));
    }
}
