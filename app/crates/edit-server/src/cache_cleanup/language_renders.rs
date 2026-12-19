//! A Done edit can drop a language render after R2 confirms its recorded
//! review download or export archive. Imported originals can be swept by
//! the relay, so they are insufficient on their own.

use super::*;
use crate::exports::ExportRecord;

pub(crate) fn is_language_render(home: &Path, path: &Path) -> bool {
    let Some(relative) = path
        .strip_prefix(home.join("media"))
        .ok()
        .and_then(Path::to_str)
    else {
        return false;
    };
    let mut parts = relative.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(id), Some("languages"), Some(name), None)
            if ledger::is_id(id) && name.ends_with(".mp4") && !is_partial(name)
    )
}

fn eligible(
    entry: &Entry,
    ctx: &Context,
    used: &Used,
    standing: &HashMap<String, Standing>,
    pending: &HashSet<String>,
    now: u64,
) -> bool {
    entry.kind == ledger::Kind::LanguageRenders
        && entry.bytes > 0
        && now.saturating_sub(entry.at) >= COPY_RECENT
        && entry.project.as_ref().is_some_and(|id| ctx.done.contains(id))
        && !entry.owners.is_empty()
        && entry.owners.iter().all(|id| {
            standing.get(id).is_some_and(|one| one.state == State::Done && !one.active)
        })
        // An old local import can still point straight at the render.
        // It has no cloud media resolver, so that file is still needed.
        && !used.paths.contains(&entry.path)
        && !pending.contains(&entry.path)
        && !crate::file_pins::pinned(&entry.path)
}

type Records = BTreeMap<String, Vec<ExportRecord>>;

fn candidates<'a>(
    entries: &'a [Entry],
    ctx: &Context,
    used: &Used,
    standing: &HashMap<String, Standing>,
    pending: &HashSet<String>,
    records: &'a Records,
    now: u64,
) -> Vec<(&'a Entry, &'a str, &'a ExportRecord)> {
    let mut exports: HashMap<&str, Vec<(&str, &ExportRecord)>> = HashMap::new();
    for (id, rows) in records {
        for record in rows {
            exports.entry(&record.path).or_default().push((id, record));
        }
    }
    entries
        .iter()
        .filter_map(|entry| {
            let [(id, record)] = exports.get(entry.path.as_str())?.as_slice() else {
                return None;
            };
            let key = record.cloud_key.as_deref()?;
            let path = Path::new(&entry.path);
            if !eligible(entry, ctx, used, standing, pending, now)
                || ctx.busy.contains(*id)
                || pending.contains(key)
                || !is_language_render(&ctx.home, path)
                || path.canonicalize().as_deref().ok() != Some(path)
                || !crate::reviews::language_download(key, id, record)
                || !listed_file(entry, record)
            {
                return None;
            }
            Some((entry, *id, *record))
        })
        .collect()
}

fn listed_file(entry: &Entry, record: &ExportRecord) -> bool {
    record.bytes == Some(entry.bytes)
        && record
            .rest
            .get("archiveModifiedNs")
            .and_then(Value::as_str)
            .and_then(|stamp| stamp.parse::<u64>().ok())
            .zip(crate::exports::file_stamp(
                Path::new(&entry.path),
                entry.bytes,
            ))
            .is_some_and(|(saved, current)| saved == current)
}

impl Pass<'_> {
    pub(super) fn language_renders(
        &mut self,
        entries: &[Entry],
        used: &Used,
        standing: &HashMap<String, Standing>,
        pending: Option<&HashSet<String>>,
        now: u64,
    ) {
        let (Some(app), Some(pending)) = (self.app, pending) else {
            return;
        };
        if self.ctx.done.is_empty() || !app.cloud.enabled() {
            return;
        }
        let records = app.exports.all_listed(&self.ctx.home);
        let candidates = candidates(entries, self.ctx, used, standing, pending, &records, now);
        let asks: Vec<_> = candidates
            .iter()
            .filter_map(|(entry, _, record)| {
                let key = record.cloud_key.clone()?;
                // A review download can be replaced or deleted. This pass
                // needs a fresh HEAD even if cleanup checked the key before.
                app.cloud.original_checks.note(&key, None);
                Some((*entry, key))
            })
            .collect();
        self.confirm(&asks, now);
        for (entry, id, record) in candidates {
            let Some(key) = record.cloud_key.as_deref() else {
                continue;
            };
            if !self.original_confirmed(key, entry.bytes) {
                continue;
            }
            let (busy, unknown) = crate::platform::cache_activity(app);
            let opened = opened_times(&self.ctx.home);
            if unknown
                || busy.contains(id)
                || app.jobs.list().into_iter().any(|job| {
                    job.live()
                        && matches!(job.kind.as_str(), "archive" | "drive" | "full")
                        && ["path", "output"].into_iter().any(|field| {
                            job.args.get(field).and_then(Value::as_str) == Some(&entry.path)
                        })
                })
                || entry.owners.iter().any(|id| {
                    busy.contains(id)
                        || opened
                            .get(id)
                            .is_some_and(|at| now_ms().saturating_sub(*at) < OPEN_NOW)
                })
                || !projects_current(&self.ctx.home, used)
                || app
                    .exports
                    .record_of(&self.ctx.home, &entry.path)
                    .as_ref()
                    .is_none_or(|(current_id, current)| current_id != id || current != record)
                || !unchanged(entry)
                || !listed_file(entry, record)
                || pending_uploads(&self.ctx.home)
                    .is_none_or(|pending| pending.contains(&entry.path) || pending.contains(key))
            {
                continue;
            }
            self.remove(Path::new(&entry.path));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn language_render_needs_a_done_project_with_no_local_reader_or_pending_upload() {
        let id = "p123-1".to_owned();
        let mut ctx = Context {
            done: HashSet::from([id.clone()]),
            ..Context::default()
        };
        let entry = Entry {
            path: "media/p123-1/languages/render.mp4".to_owned(),
            project: Some(id.clone()),
            owners: vec![id.clone()],
            bytes: 64,
            at: 1,
            file: (0, 0),
            disk: 0,
            kind: ledger::Kind::LanguageRenders,
            evictable: false,
        };
        let mut used = Used::default();
        let mut standing = HashMap::from([(
            id.clone(),
            Standing {
                state: State::Done,
                active: false,
                last: 0,
                opened: 0,
            },
        )]);
        let pending = HashSet::new();
        let now = COPY_RECENT + 1;
        assert!(eligible(&entry, &ctx, &used, &standing, &pending, now));
        assert!(!eligible(&entry, &ctx, &used, &standing, &pending, now - 1));
        assert!(!eligible(
            &entry,
            &ctx,
            &used,
            &standing,
            &HashSet::from([entry.path.clone()]),
            now
        ));
        used.paths.insert(entry.path.clone());
        assert!(!eligible(&entry, &ctx, &used, &standing, &pending, now));
        used.paths.clear();
        standing.get_mut(&id).unwrap().active = true;
        assert!(!eligible(&entry, &ctx, &used, &standing, &pending, now));
        standing.get_mut(&id).unwrap().active = false;
        ctx.done.clear();
        assert!(!eligible(&entry, &ctx, &used, &standing, &pending, now));
    }
}
