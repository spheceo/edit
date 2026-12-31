//! Space needed before a write, including the bytes claimed by concurrent
//! preview fills. Cleanup always uses the normal project and retention rules.
use super::{measured_free, Limits};
use crate::{
    export_bar::{device_of, room_line},
    files::now_ms,
    App,
};
use std::path::Path;

const GB: u64 = 1_000_000_000;
const ROOM_EVERY_MS: u64 = 300_000;

pub(crate) fn work_floor(memory: u64) -> u64 {
    if memory <= 8 << 30 {
        3 * GB
    } else {
        2 * GB
    }
}

pub(crate) fn cache_floor() -> u64 {
    cache_floor_for(crate::memory::total_memory())
}

fn cache_floor_for(memory: u64) -> u64 {
    work_floor(memory) + GB
}

/// The minimum for this write, and the higher goal for the cleaner.
/// The cleaner sees filesystem free space, before claims are subtracted.
fn targets(bytes: u64, claimed: u64, memory: u64, reserve: u64) -> (u64, u64) {
    let writing = bytes.saturating_add(claimed);
    (
        writing.saturating_add(work_floor(memory)),
        writing.saturating_add(reserve),
    )
}

fn may_fit(free: u64, minimum: u64, reclaimable: Option<u64>) -> bool {
    reclaimable.is_none_or(|bytes| free.saturating_add(bytes) >= minimum)
}

fn reclaimable(app: &App, dir: &Path) -> Option<u64> {
    let disk = device_of(dir)?;
    if device_of(&app.store.cache_dir()) != Some(disk) {
        return Some(0);
    }
    app.platform.cleaner.ledger.may_go(disk)
}

fn clean(app: &App, wanted: u64) {
    let ctx = crate::platform::cache_context(app);
    if measured_free(&ctx.cache).is_none_or(|free| free >= wanted) {
        return;
    }
    app.platform.cleaner.pass(
        &ctx,
        &Limits {
            free_bytes: wanted,
            ..Default::default()
        },
        now_ms(),
    );
}

/// Space a new foreground job can use after unfinished downloads and the swap reserve.
/// The larger cleanup target only governs how much old cache to let go.
pub(crate) fn usable(app: &App, free: u64) -> u64 {
    free.saturating_sub(crate::cloud_media::claimed_bytes(app))
        .saturating_sub(work_floor(crate::memory::total_memory()))
}

pub(crate) fn import_room(app: &App, needed: u64) -> Result<(), String> {
    let free = super::free_bytes(&app.store.cache_dir());
    let claimed = crate::cloud_media::claimed_bytes(app);
    let floor = app
        .cloud_media
        .keep_free
        .load(std::sync::atomic::Ordering::Relaxed);
    let (minimum, wanted) = if floor == app.cloud_media.default_keep_free {
        targets(needed, claimed, crate::memory::total_memory(), floor)
    } else {
        // An explicit limit (also used to simulate a full disk in the integration tests).
        let minimum = needed.saturating_add(claimed).saturating_add(floor);
        (minimum, minimum)
    };
    if free >= minimum {
        return Ok(());
    }
    if floor == app.cloud_media.default_keep_free {
        ask_for_room(app, wanted);
    }
    let mb = |bytes: u64| bytes.div_ceil(1_000_000);
    Err(format!("not enough disk space to keep the source and its working copy (at least {} MB more needed for this file, {} MB free, {} MB for other downloads and the system)", mb(minimum-free), free/1_000_000, mb(minimum.saturating_sub(needed))))
}

/// A video import needs a stable source as well as its preview. The initial
/// batch estimate only knows the previews. Once the blocking import worker
/// knows which sources are already here, try to make room before its final
/// space check. Never scan from the per-block checks or async downloaders.
pub(crate) fn prepare_import(app: &App, bytes: u64) {
    let dir = app.store.cache_dir();
    let (minimum, wanted) = targets(
        bytes,
        crate::cloud_media::claimed_bytes(app),
        crate::memory::total_memory(),
        app.cloud_media.default_keep_free,
    );
    if let Some(free) = measured_free(&dir).filter(|free| *free < wanted) {
        if free >= minimum {
            ask_for_room(app, wanted);
        } else if may_fit(free, minimum, reclaimable(app, &dir)) {
            clean(app, wanted);
        }
    }
}

fn take_turn(last: &mut Option<u64>, now: u64) -> bool {
    if last.is_some_and(|at| now.saturating_sub(at) < ROOM_EVERY_MS) {
        return false;
    }
    *last = Some(now);
    true
}

/// Job recovery and speculative work never block behind a cleanup pass.
pub(crate) fn ask_for_room(app: &App, wanted: u64) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let cleaner = &app.platform.cleaner;
    let Some(weak) = cleaner.owner.get().cloned() else {
        return;
    };
    if !take_turn(&mut cleaner.room_asked.lock(), now_ms()) {
        return;
    }
    handle.spawn_blocking(move || {
        if let Some(app) = weak.upgrade() {
            clean(&app, wanted);
        }
    });
}

/// A waiting job should neither consume the reserve nor evict anything
/// for a request that cannot fit even if every eligible copy were gone.
pub(crate) fn room_to_go_on(app: &App, bytes: u64) -> bool {
    if bytes == 0 {
        return true;
    }
    let dir = app.store.cache_dir();
    let Some(free) = measured_free(&dir) else {
        return true;
    };
    let (minimum, _) = targets(
        bytes,
        crate::cloud_media::claimed_bytes(app),
        crate::memory::total_memory(),
        app.cloud_media.default_keep_free,
    );
    if free >= minimum {
        return true;
    }
    if may_fit(free, minimum, reclaimable(app, &dir)) {
        ask_for_room(app, minimum);
    }
    false
}

/// The bytes a waiting job asks `room_to_go_on` for, to go on once `short` more than now is free.
pub(crate) fn with_room_for(app: &App, short: u64) -> u64 {
    super::free_bytes(&app.store.cache_dir())
        .saturating_add(short)
        .saturating_sub(crate::cloud_media::claimed_bytes(app))
        .saturating_sub(work_floor(crate::memory::total_memory()))
}

/// If the write fits, cleaning towards the disk reserve can run in the background.
/// If it does not, wait for a pass and recheck both claims and free space.
pub(crate) fn admit(
    app: &App,
    dir: &Path,
    bytes: u64,
    what: &str,
    retry: &str,
) -> Result<(), String> {
    check_write(app, dir, bytes, what, retry, true)
}

/// A resumable job must keep the byte count used for this decision. The message
/// rounds both numbers for people and cannot be used to decide when to retry.
pub(crate) fn admit_job(
    app: &App,
    dir: &Path,
    bytes: u64,
    what: &str,
    retry: &str,
) -> Result<(), crate::failure::Failure> {
    admit(app, dir, bytes, what, retry).map_err(|message| crate::failure::Failure {
        message,
        ..crate::failure::Failure::no_room(bytes)
    })
}

/// Don't start a background sweep based on previews alone. It could hold
/// the cleanup lock when the worker asks for the full source a moment later.
pub(crate) fn admit_video_batch(app: &App, bytes: u64) -> Result<(), String> {
    check_write(
        app,
        &app.store.cache_dir(),
        bytes,
        "This import",
        "import it again",
        false,
    )
}

fn check_write(
    app: &App,
    dir: &Path,
    bytes: u64,
    what: &str,
    retry: &str,
    background: bool,
) -> Result<(), String> {
    if bytes == 0 {
        return Ok(());
    }
    let Some((free, capacity)) = super::disk_space(dir) else {
        return Ok(());
    };
    let claimed = crate::cloud_media::claimed_bytes(app);
    let memory = crate::memory::total_memory();
    let (minimum, wanted) = targets(bytes, claimed, memory, super::reserve(capacity));
    if free >= wanted || (!background && free >= minimum) {
        return Ok(());
    }
    let most = reclaimable(app, dir);
    if free >= minimum {
        if most != Some(0) {
            ask_for_room(app, wanted);
        }
        return Ok(());
    }
    if may_fit(free, minimum, most) {
        clean(app, wanted);
    }
    let Some(free) = measured_free(dir) else {
        return Ok(());
    };
    let available = free.saturating_sub(crate::cloud_media::claimed_bytes(app));
    let need = bytes.saturating_add(work_floor(memory));
    if available < need {
        Err(room_line(what, need as f64, available as f64, retry))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{reserve, retention_floor, KEEP_FREE_BYTES};
    use super::*;

    const DISKS: [(&str, u64); 6] = [
        ("JJ", 41 * GB),
        ("Marc", 113 * GB),
        ("Sphe", 17 * GB),
        ("kenobi", 24 * GB),
        ("report 299", 14_900_000_000),
        ("worker", 5_540_000_000),
    ];

    #[test]
    fn growing_indexes_fit_with_two_hours_of_video_and_review() {
        // Both 30 fps files are open together, with a GB claimed by other jobs.
        // The 3 Mbps review and the full export each carry their own AAC.
        let indexes = 2 * edit_engine::render::index_room(216_000, 7_200.0);
        assert!(indexes <= 32_000_000);
        for (machine, free) in DISKS {
            for ram in [8, 16] {
                let fits = [8_000_u64, 16_000].map(|kbps| {
                    let bytes = (kbps + 192 + 3_000 + 128) * 1_000 * 7_200 / 8 + indexes;
                    may_fit(
                        free,
                        targets(bytes, GB, ram << 30, KEEP_FREE_BYTES).0,
                        Some(0),
                    )
                });
                assert_eq!(fits, [free >= 14_900_000_000, free >= 24 * GB], "{machine}");
                eprintln!("{machine} · {ram} GiB · {indexes} index bytes · 8/16 Mbps {fits:?}");
            }
        }
    }

    #[test]
    fn a_map_fits_above_the_active_cache_floor_on_the_disk_profiles() {
        let tiles = crate::map_tiles::MOST_BYTES;
        for (machine, free) in DISKS {
            for (ram, reserve) in [(8, 4 * GB), (16, 3 * GB)] {
                assert_eq!(cache_floor_for(ram << 30), reserve);
                assert!(free - tiles >= reserve, "{machine}");
                eprintln!(
                    "{machine} · {ram} GiB RAM · {free} free · {} above reserve after tiles",
                    free - tiles - reserve
                );
            }
        }
    }

    #[test]
    fn resumable_jobs_keep_their_exact_size_even_when_displayed_gigabytes_are_rounded() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let bytes = 1_000_000_001_234_567;
        let error = admit_job(&app, home.path(), bytes, "This clean", "retry").unwrap_err();
        assert_eq!(error.room_bytes, bytes);
        assert_eq!(error.kind, Some(crate::failure::Kind::Room));
        assert!(error.message.starts_with("This clean"));
    }

    #[test]
    fn a_video_preflight_reclaims_before_returning_and_leaves_the_input_in_place() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let cache = app.store.cache_dir();
        let dir = cache.join("cloud/excerpts/youtube/clip");
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("incoming.mp4");
        let stale = dir.join("old.mp4");
        for file in [&input, &stale] {
            std::fs::write(file, b"video").unwrap();
            std::fs::File::open(file)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(86_400))
                .unwrap();
        }
        let _pin = crate::file_pins::pin([&input]);
        // Only request the space. Never fill the test machine's disk.
        prepare_import(&app, measured_free(&cache).unwrap());
        assert!(input.exists());
        assert!(!stale.exists());
    }

    #[test]
    fn the_cache_reserve_scales_with_disk_capacity() {
        for (capacity, target) in [
            (0, 15 * GB),
            (32, 6_400_000_000),
            (64, 12_800_000_000),
            (75, 15 * GB),
            (128, 15 * GB),
            (245, 24_500_000_000),
            (512, 30 * GB),
            (1000, 30 * GB),
        ] {
            assert_eq!(retention_floor(capacity * GB), target);
            assert_eq!(reserve(capacity * GB), target.min(KEEP_FREE_BYTES));
        }
        assert_eq!(retention_floor(245_100_000_000), 24_510_000_000);
        assert!(24 * GB < retention_floor(245_100_000_000));
    }

    #[test]
    fn small_disk_keeps_the_work_floor_and_scales_background_cleanup() {
        let keep = reserve(32 * GB);
        let media = crate::cloud_media::CloudMedia::with_reserve(keep);
        assert!(media.uses_disk_reserve());
        assert_eq!(
            media.keep_free.load(std::sync::atomic::Ordering::Relaxed),
            6_400_000_000
        );
        media
            .keep_free
            .store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
        assert!(!media.uses_disk_reserve());
        // A foreground write can go below the cleanup goal, never into
        // the swap reserve. Both account for the GB already claimed.
        for (ram, minimum) in [(8, 12 * GB), (16, 11 * GB)] {
            let (need, goal) = targets(8 * GB, GB, ram << 30, keep);
            assert_eq!(need, minimum);
            assert_eq!(goal, 15_400_000_000);
            assert!(!may_fit(need - 1, need, Some(0)));
            assert!(may_fit(need, need, Some(0)));
        }
    }

    #[test]
    fn work_and_footage_reserves_follow_ram_and_claims_not_disk_size() {
        assert_eq!(KEEP_FREE_BYTES, 15 * GB);
        for (ram, floor) in [
            (8 << 30, 3 * GB),
            ((8 << 30) + 1, 2 * GB),
            (24 << 30, 2 * GB),
        ] {
            let (minimum, target) = targets(11 * GB, 3 * GB, ram, KEEP_FREE_BYTES);
            assert_eq!(minimum, 14 * GB + floor);
            assert_eq!(target, 29 * GB);
            assert!(!may_fit(minimum - GB - 1, minimum, Some(GB)));
            assert!(may_fit(minimum - GB, minimum, Some(GB)));
            assert!(may_fit(0, minimum, None));
        }
    }

    /// A clean, its subsequent import and the recovery scheduler must reach
    /// the same decision. The cleanup target is deliberately more conservative.
    #[test]
    fn a_finished_clean_can_be_imported_on_each_mac_without_spending_the_swap_reserve() {
        let one_hour = crate::cloud_media::working_bytes(3600.);
        assert_eq!(one_hour, 1_084_500_000);
        let work = [one_hour, 3 * one_hour, 12 * GB, 22 * GB, 53 * GB];
        // 1 GB already spoken for by another download on each machine.
        for (machine, available, expected) in [
            ("JJ", 41 * GB, [4, 4]),
            ("Marc", 113 * GB, [5, 5]),
            ("Sphe", 17 * GB, [3, 3]),
            ("kenobi", 24 * GB, [3, 3]),
            ("report 299", 14_900_000_000, [2, 2]),
        ] {
            // Include a 4 GiB cloud worker on a larger host and a 32 GiB workstation.
            for (ram, want) in [
                (4, expected[0]),
                (8, expected[0]),
                (16, expected[1]),
                (32, expected[1]),
            ] {
                let memory = ram << 30;
                let claimed = GB;
                let usable = available - targets(0, claimed, memory, KEEP_FREE_BYTES).0;
                let mut accepted = 0;
                for bytes in work {
                    let (minimum, goal) = targets(bytes, claimed, memory, KEEP_FREE_BYTES);
                    assert_eq!(available >= minimum, usable >= bytes, "{machine}");
                    assert!(goal >= minimum);
                    assert_eq!(goal, claimed + bytes + KEEP_FREE_BYTES);
                    if minimum <= available {
                        accepted += 1;
                        for written in [0, bytes / 3, bytes] {
                            assert!(
                                targets(bytes - written, claimed, memory, KEEP_FREE_BYTES).0
                                    <= available - written
                            );
                        }
                    } else {
                        assert!(!may_fit(available, minimum, Some(minimum - available - 1)));
                        assert!(may_fit(available, minimum, Some(minimum - available)));
                    }
                }
                assert_eq!(accepted, want, "{machine}");
                eprintln!(
                    "{machine} · {ram} GiB RAM · {} GB usable · {accepted}/5 fit",
                    crate::export_bar::gb(usable as f64)
                );
            }
        }
    }

    // Rust replacement for apps/server/test/storage_machines.test.ts.
    // Model both RAM floors as well as the separate 15 GB retention target.
    #[test]
    fn historical_disk_profiles_keep_their_recordings_above_the_cache_reserve() {
        let work = [2 * GB, 11 * GB / 2, 12 * GB, 53 * GB];
        for (machine, free, count) in [
            ("JJ", 41, 3),
            ("Marc", 113, 4),
            ("Sphe", 17, 1),
            ("kenobi", 24, 2),
        ] {
            for (memory, floor) in [(8 << 30, 3 * GB), (16 << 30, 2 * GB)] {
                let kept = work
                    .iter()
                    .filter(|&&bytes| {
                        let (minimum, wanted) = targets(bytes, 0, memory, KEEP_FREE_BYTES);
                        assert_eq!(minimum, bytes + floor, "{machine}");
                        assert_eq!(
                            may_fit(free * GB, minimum, Some(0)),
                            free * GB >= bytes + floor,
                            "{machine}"
                        );
                        wanted <= free * GB
                    })
                    .count();
                assert_eq!(kept, count, "{machine}");
            }
        }
        for bytes in work {
            for memory in [8 << 30, 16 << 30] {
                let (minimum, wanted) = targets(bytes, 0, memory, KEEP_FREE_BYTES);
                assert!(minimum <= wanted);
                for free in 0..=80 {
                    assert_eq!(may_fit(free * GB, minimum, Some(0)), free * GB >= minimum);
                }
            }
        }
    }

    // Simulate an edit, its working copy, a piece and finished watermark previews
    // on the historical Mac profiles. Sparse files exercise the real ledger.
    #[test]
    fn historical_disk_profiles_settle_in_two_stages() {
        use super::super::{Cleaner, Context, DAY, IN_WORK_MS, LET_GO_MS};
        use std::time::{Duration, SystemTime};
        assert_eq!((IN_WORK_MS, LET_GO_MS), (5 * DAY, 9 * DAY));
        for (machine, free) in [("JJ", 41), ("Marc", 113), ("Sphe", 17), ("kenobi", 24)] {
            let home = tempfile::tempdir().unwrap();
            let ctx = Context {
                home: home.path().to_owned(),
                cache: home.path().join("cache"),
                free: Some(free * GB),
                ..Context::default()
            };
            let projects = ctx.home.join("projects");
            std::fs::create_dir_all(&projects).unwrap();
            let media = serde_json::json!({"media":[{"id":"v", "kind":"video", "cloud":{
                "original":"edit/originals/youtube/clip/v.mp4", "proxy":"edit/proxies/youtube/clip.mp4",
                "source":"youtube:clip"
            }}]});
            std::fs::write(projects.join("p1.json"), media.to_string()).unwrap();
            let start = now_ms() + 1_000;
            std::fs::write(
                ctx.home.join("opened.json"),
                serde_json::json!({"p1":start}).to_string(),
            )
            .unwrap();
            let proxy = ctx.cache.join("cloud/proxies/youtube/clip.mp4");
            let piece = ctx.cache.join("cloud/pieces/v3/youtube/clip/joined/01.mp4");
            let preview = ctx.cache.join("clean-preview/p1").join(crate::ids::uuid());
            let before = preview.join("before.mp4");
            let after = preview.join("after.mp4");
            for (path, bytes) in [
                (&proxy, 2 * GB),
                (&piece, GB),
                (&before, GB / 2),
                (&after, GB / 2),
            ] {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let file = std::fs::File::create(path).unwrap();
                file.set_len(bytes).unwrap();
                file.set_modified(SystemTime::now() - Duration::from_secs(86_400))
                    .unwrap();
            }
            let cleaner = Cleaner::default();
            let collect = |age| cleaner.pass(&ctx, &Limits::default(), start + age).0.bytes;
            assert_eq!(collect(IN_WORK_MS - 1), 0, "{machine}");
            let first = collect(IN_WORK_MS);
            assert_eq!(first, 2 * GB, "{machine}");
            assert!(proxy.exists() && !piece.exists() && !before.exists() && !after.exists());
            assert_eq!(collect(LET_GO_MS - 1), 0, "{machine}");
            let second = collect(LET_GO_MS);
            assert_eq!(second, 2 * GB, "{machine}");
            assert!(!proxy.exists());
            assert_eq!(collect(LET_GO_MS), 0, "{machine}");
            eprintln!(
                "{machine} · {free} GB free · {} GB after 5 days · {} GB after 9 days",
                free + first / GB,
                free + (first + second) / GB
            );
        }
    }

    // A remote file needs room for the whole import up front. Each part spends that room
    // once, even on a retry, and the completed file moves into place on the same volume.
    #[test]
    fn tunnel_uploads_keep_the_work_reserve_on_each_mac() {
        let part = crate::routes::transfers::PART as u64;
        let files = [2 * GB, 11 * GB / 2, 12 * GB, 53 * GB, crate::uploads::LIMIT];
        for (machine, free, count) in [
            ("JJ", 41, 3),
            ("Marc", 113, 5),
            ("Sphe", 17, 3),
            ("kenobi", 24, 3),
        ] {
            for ram in [8 << 30, 16 << 30] {
                let mut fit = 0;
                for size in files {
                    let available = free * GB;
                    let (minimum, _) = targets(size, 0, ram, KEEP_FREE_BYTES);
                    if !may_fit(available, minimum, Some(0)) {
                        continue;
                    }
                    fit += 1;
                    let last = (size - 1) / part * part;
                    for written in [0, last] {
                        let (next, _) =
                            targets((size - written).min(part), 0, ram, KEEP_FREE_BYTES);
                        assert!(available - written >= next, "{machine}");
                    }
                    assert!(available - size >= work_floor(ram), "{machine}");
                    assert!(
                        !may_fit(
                            available,
                            targets(size, available - minimum + 1, ram, KEEP_FREE_BYTES).0,
                            Some(0)
                        ),
                        "{machine}"
                    );
                }
                assert_eq!(fit, count, "{machine}");
            }
            eprintln!(
                "{machine} · {free} GB free · {count}/5 tunnel uploads fit on 8 and 16 GiB RAM"
            );
        }
    }

    #[test]
    fn background_room_requests_share_a_five_minute_limit() {
        let mut last = None;
        assert!(take_turn(&mut last, 0));
        assert!(!take_turn(&mut last, 299_999));
        assert!(take_turn(&mut last, 300_000));
        assert!(!take_turn(&mut last, 300_000));
    }
}
