//! A file that didn't come in before layout can replace its own black
//! cards later. Never re-run layout, or put a removed card back.
use super::{gone_without, laid_out, pending_case, GONE_WITHOUT_NOTE};
use crate::{
    diag, failure,
    project_state::UNANSWERED_NOTE,
    script::preview,
    script_import::{self, Excerpt},
    script_layout, App,
};
use edit_core::{ClipContent, MediaKind, Project, ScriptBlock, TrackKind};
use serde_json::{json, Value};
use std::sync::Arc;

const BUSY: &str = "The import is still working: wait for it to finish first.";
const CHANGED: &str = "The edit changed while fetching its footage. Its cards were left alone.";
const ABSENT: &str = "That file isn't missing from this edit.";

pub(super) fn laid_out_here(app: &App, id: &str) -> bool {
    app.store
        .get(id)
        .is_some_and(|live| laid_out(&live.project) && !pending_case(&live.project))
}

fn belongs(block: &ScriptBlock, file: &str) -> bool {
    matches!(block, ScriptBlock::Footage{file: own,..} if own == file) && gone_without(block)
}

// A solid card has no source offset. After a ripple trim we cannot tell
// which end changed unless the script itself records the new source range.
fn check_card_lengths(p: &Project, file: &str) -> Result<(), String> {
    for block in &p.script.as_ref().ok_or(ABSENT)?.blocks {
        if !belongs(block, file) {
            continue;
        }
        let ScriptBlock::Footage {
            start,
            end,
            cut,
            clip: Some(id),
            ..
        } = block
        else {
            continue;
        };
        let Some(card) = p.clip(id) else { continue };
        let [from, to] = cut.unwrap_or([*start, *end]);
        if matches!(card.content, ClipContent::Solid { .. })
            && card.duration != script_layout::frames((to - from) * p.fps())
        {
            return Err("A missing footage card changed length. Restore its original length or set its source range before retrying.".into());
        }
    }
    Ok(())
}

// An answer and a fetch for the same file must not race. Share the
// import's claim, releasing on early errors, task cancellation and panic.
struct Claim {
    working: Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
    id: String,
}
impl Claim {
    fn take(app: &App, id: &str) -> Result<Self, String> {
        if let Some(why) = app.store.unavailable(id) {
            return Err(why);
        }
        if !app.project_scripts.working.lock().insert(id.to_owned()) {
            return Err(BUSY.into());
        }
        Ok(Self {
            working: app.project_scripts.working.clone(),
            id: id.to_owned(),
        })
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        self.working.lock().remove(&self.id);
    }
}

pub(crate) fn keep_black(app: &App, id: &str, file: &str) -> Result<(), String> {
    let _claim = Claim::take(app, id)?;
    super::update_script(app, id, |p| {
        if !laid_out(p) || pending_case(p) {
            return Err(CHANGED.into());
        }
        let mut cleared = false;
        for block in p.script.iter_mut().flat_map(|s| &mut s.blocks) {
            if !gone_without(block) {
                continue;
            }
            if let ScriptBlock::Footage {
                file: own, notes, ..
            } = block
            {
                if file == "*" || own == file {
                    let before = notes.len();
                    notes.retain(|note| !note.starts_with(UNANSWERED_NOTE));
                    cleared |= before != notes.len();
                }
            }
        }
        if !cleared {
            return Err("This edit is already laid out: add footage to it with insert_compilation_case, or import it as media.".into());
        }
        Ok(())
    })
}

fn begin(app: &App, id: &str, file: &str, url: Option<&str>) -> Result<Attempt, String> {
    let live = app.store.get(id).ok_or("no such project")?;
    let p = &live.project;
    if !laid_out(p) || pending_case(p) {
        return Err(CHANGED.into());
    }
    let blocks = &p.script.as_ref().ok_or(ABSENT)?.blocks;
    if !blocks.iter().any(|b| belongs(b, file)) {
        return Err(ABSENT.into());
    }
    check_card_lengths(p, file)?;
    let (target, project) = if let Some(url) = url.map(str::trim) {
        let replacement = preview::footage_file(url).ok_or(
            "Give a link to one video: a Google Drive file or a YouTube video (not a folder or a Doc).",
        )?;
        if replacement != file && blocks.iter().any(|b| belongs(b, &replacement)) {
            return Err("That replacement is already missing from this edit.".into());
        }
        let (saved, ()) = app.store.update(id, "script", |edited| {
            if edited.script != p.script {
                return Err(CHANGED.into());
            }
            for block in edited.script.iter_mut().flat_map(|s| &mut s.blocks) {
                if !belongs(block, file) {
                    continue;
                }
                if let ScriptBlock::Footage {
                    file: own,
                    url: link,
                    notes,
                    ..
                } = block
                {
                    own.clone_from(&replacement);
                    *link = url.to_owned();
                    if replacement != file {
                        notes.push(format!("Replaced: {file}"));
                    }
                }
            }
            Ok(())
        })?;
        (replacement, saved.project)
    } else {
        if !crate::project_state::unanswered_files(p)
            .iter()
            .any(|(own, _, _)| own == file)
        {
            return Err(ABSENT.into());
        }
        (file.to_owned(), p.clone())
    };
    let mut job =
        json!({"state":"downloading","files":[{"file":target,"bytes":0,"state":"downloading"}]});
    if let (Some(fields), Some(after)) = (
        job.as_object_mut(),
        app.project_scripts
            .get(id)
            .and_then(|j| j.get("after").cloned()),
    ) {
        fields.insert("after".into(), after);
    }
    app.project_scripts.set(id, job.clone());
    Ok(Attempt {
        project,
        target,
        job,
    })
}

struct Attempt {
    project: Arc<Project>,
    target: String,
    job: Value,
}

pub(super) fn replace(app: &Arc<App>, id: &str, file: &str, url: &str) -> Result<(), String> {
    let claim = Claim::take(app, id)?;
    let attempt = begin(app, id, file, Some(url))?;
    let (app, id) = (app.clone(), id.to_owned());
    // Move ownership of the active claim into the worker before returning.
    tokio::spawn(async move {
        let _claim = claim;
        attempt.run(&app, &id).await;
    });
    Ok(())
}

pub(crate) async fn retry(app: &Arc<App>, id: &str, file: &str) -> Result<(), String> {
    let claim = Claim::take(app, id)?;
    let attempt = begin(app, id, file, None)?;
    // A client closing the Retry request cannot strand the downloading job.
    let (app, id) = (app.clone(), id.to_owned());
    tokio::spawn(async move {
        let _claim = claim;
        attempt.run(&app, &id).await;
    })
    .await
    .map_err(|error| error.to_string())
}

impl Attempt {
    async fn run(mut self, app: &Arc<App>, id: &str) {
        let file = &self.target;
        let row = match self.fetch(app, id).await {
            Ok((bytes, name)) => {
                json!({"file":file,"state":"done","bytes":bytes,"total":bytes,"name":name})
            }
            Err(error) => {
                let why = diag::scrub(&error);
                diag::warn(
                    "script",
                    &format!("{id}: {file} still didn't come in: {why}"),
                );
                let result = super::update_script(app, id, |p| {
                    if p.script != self.project.script || p.channel != self.project.channel {
                        return Err(CHANGED.into());
                    }
                    for block in p.script.iter_mut().flat_map(|s| &mut s.blocks) {
                        if !belongs(block, file) {
                            continue;
                        }
                        if let ScriptBlock::Footage { notes, .. } = block {
                            notes.retain(|n| !n.starts_with(UNANSWERED_NOTE));
                            notes.push(format!("{UNANSWERED_NOTE}{why}"));
                        }
                    }
                    Ok(())
                });
                if let Err(e) = result {
                    diag::warn("script", &e);
                }
                let kind = failure::kind_of(&failure::Failure::new(&why));
                json!({"file":file,"state":"failed","bytes":0,"error":why,"why":kind.name()})
            }
        };
        if let Some(fields) = self.job.as_object_mut() {
            fields.insert("state".into(), json!("done"));
            fields.insert("files".into(), json!([row]));
        }
        app.project_scripts.set(id, self.job);
    }

    async fn fetch(&self, app: &Arc<App>, id: &str) -> Result<(u64, String), String> {
        let key = crate::jobs::key_of("media", id, "");
        let (path, drive_name) =
            script_import::fetch(app, &key, id, &self.project, &self.target).await?;
        let ranges = script_layout::file_ranges(&self.project, &self.target);
        let cut = script_import::excerpts(&path, &ranges).await?;
        script_import::share_for_excerpts(app, &self.target, &path, drive_name.as_deref(), &cut);
        let from = script_import::origin_of(&self.target);
        let paths: Vec<_> = cut
            .iter()
            .map(|e| {
                (
                    e.path.to_string_lossy().into_owned(),
                    from.as_deref()
                        .map(|f| script_import::excerpt_origin(f, e, &path)),
                )
            })
            .collect();
        let bytes = tokio::fs::metadata(&path)
            .await
            .map_err(|e| e.to_string())?
            .len();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let (worker, project) = (app.clone(), id.to_owned());
        let target = self.target.clone();
        let expected = self.project.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            if worker.store.get(&project).is_none_or(|live| {
                live.project.script != expected.script || live.project.channel != expected.channel
            }) {
                return Err(CHANGED.into());
            }
            let imported = crate::import::import_from(&worker, &project, &paths, false, "script")?;
            if let Some(error) = imported.errors.first() {
                return Err(error.clone());
            }
            let media = paths
                .iter()
                .map(|(input, _)| {
                    imported
                        .by_input
                        .get(std::path::Path::new(input))
                        .cloned()
                        .ok_or("The downloaded excerpt could not be matched to its media.")
                })
                .collect::<Result<Vec<_>, _>>()?;
            crate::import::remember_added(&worker, &project, &imported.added);
            super::update_script(&worker, &project, |p| {
                if p.script != expected.script || p.channel != expected.channel {
                    return Err(CHANGED.into());
                }
                fill_cards(p, &target, &cut, &media)
            })
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok((bytes, name))
    }
}

// Imported ids follow excerpt order, even when the local-first pipeline
// moved a file into its cache. A failing update rolls back all the cards.
fn fill_cards(
    p: &mut Project,
    file: &str,
    cut: &[Excerpt],
    added: &[String],
) -> Result<(), String> {
    check_card_lengths(p, file)?;
    let mut blocks = p.script.as_ref().ok_or(ABSENT)?.blocks.clone();
    for block in &mut blocks {
        if !belongs(block, file) {
            continue;
        }
        let ScriptBlock::Footage {
            start,
            end,
            media,
            media_start,
            notes,
            clip,
            cut: trim,
            ..
        } = block
        else {
            continue;
        };
        let (excerpt, id) = cut
            .iter()
            .zip(added)
            .find(|(e, _)| e.from <= *start + 1e-6 && *end <= e.to + 1e-6)
            .ok_or("The new recording doesn't cover the requested range.")?;
        let found = p
            .media(id)
            .cloned()
            .ok_or("The excerpt isn't in this edit.")?;
        *media = Some(id.clone());
        *media_start = (excerpt.from > 0.).then_some(excerpt.from);
        notes.retain(|n| !n.starts_with(GONE_WITHOUT_NOTE) && !n.starts_with(UNANSWERED_NOTE));
        let Some(mut card) = clip.as_deref().and_then(|key| p.clip(key)).cloned() else {
            continue;
        };
        let ClipContent::Solid { fill, .. } = &card.content else {
            continue;
        };
        if fill.0 != [0., 0., 0., 1.] {
            return Err("A missing footage card was recolored. Its picture was left alone.".into());
        }
        if card.link.is_some() || p.track(&card.track).is_some_and(|t| t.locked) {
            return Err(
                "A missing footage card is linked or locked. Unlock it to replace its footage."
                    .into(),
            );
        }
        let from = (trim.map_or(*start, |[start, _]| start) - excerpt.from).max(0.);
        #[allow(clippy::cast_precision_loss)]
        if from + card.duration as f64 / p.fps() > found.duration + 0.5 / p.fps() {
            return Err("The replacement footage is shorter than its card.".into());
        }
        if found.kind == MediaKind::Audio {
            card.name = Some(format!("{} · sound only", found.name));
        } else if found.kind == MediaKind::Video {
            card.name = None;
            card.content = serde_json::from_value(json!({
                "type":"video", "media":id, "source_in":from, "speed":1,
                "transform":script_layout::fill(p,&found)
            }))
            .map_err(|e| e.to_string())?;
        } else {
            return Err("Expected a video or sound recording.".into());
        }
        if found.has_audio || found.kind == MediaKind::Audio {
            let link = p.fresh_id("l");
            card.link = Some(link.clone());
            let track = p
                .tracks
                .iter()
                .find(|t| {
                    t.kind == TrackKind::Audio
                        && !t.locked
                        && !p.clips.iter().any(|c| {
                            c.track == t.id && c.start < card.end() && c.end() > card.start
                        })
                })
                .map(|t| t.id.clone())
                .unwrap_or_else(|| p.add_track(TrackKind::Audio));
            let sound = script_layout::clip(json!({
                "type":"audio", "id":p.fresh_id("c"), "track":track,
                "start":card.start, "duration":card.duration, "color":card.color,
                "link":link, "media":id,"source_in":from,"speed":1
            }))
            .ok_or("Invalid excerpt sound.")?;
            p.clips.push(sound);
        }
        let slot = p
            .clips
            .iter_mut()
            .find(|c| c.id == card.id)
            .ok_or(CHANGED)?;
        *slot = card;
    }
    p.script.as_mut().ok_or(ABSENT)?.blocks = blocks;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{missing_media, project_script, project_state};

    const MISSING: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn layout() -> Project {
        let mut p = Project::new(
            "p1".into(),
            "Black cards".into(),
            edit_core::Settings::default(),
        );
        let range = |file: &str, start: f64| json!({"kind":"footage","file":file,"url":"old","label":"range","start":start,"end":start+3.,"notes":["Keep this",format!("{GONE_WITHOUT_NOTE}Recording"),format!("{UNANSWERED_NOTE}Timed out")]});
        p.script = Some(
            serde_json::from_value(
                json!({"blocks":[range(MISSING,12.),range("other_drive_recording",2.),range(MISSING,22.)]}),
            )
            .unwrap(),
        );
        script_layout::lay_out(&mut p);
        p.validate().unwrap();
        p
    }

    fn imported(p: &mut Project, kind: &str) -> Excerpt {
        p.media.push(serde_json::from_value(json!({"id":"m1","name":"Test","path":"/tmp/example.mp4","kind":kind,"duration":20.,"width":1280,"height":720,"fps":30,"has_audio":true})).unwrap());
        Excerpt {
            path: "example.mp4".into(),
            from: 10.,
            to: 30.,
        }
    }

    #[test]
    fn replacing_a_card_preserves_timing_and_leaves_removed_ranges_off_the_cut() {
        let mut p = layout();
        let cut = imported(&mut p, "video");
        let deleted = p.clips.pop().unwrap();
        let first = p.clips[0].clone();
        let next = p.clips[1].clone();
        fill_cards(&mut p, MISSING, &[cut], &["m1".to_owned()]).unwrap();
        p.validate().unwrap();
        assert_eq!(p.clips.len(), 3);
        assert!(p.clip(&deleted.id).is_none());
        assert_eq!(p.clip(&next.id), Some(&next));
        let picture = p.clip(&first.id).unwrap();
        assert_eq!(
            (picture.start, picture.duration, &picture.track),
            (first.start, first.duration, &first.track)
        );
        assert!(matches!(picture.content, ClipContent::Video{source_in,..} if source_in==2.));
        assert!(picture.link.is_some());
        let sound = p.clips.last().unwrap();
        assert_eq!(sound.link, picture.link);
        assert_eq!((sound.start, sound.duration), (first.start, first.duration));
        assert!(matches!(sound.content, ClipContent::Audio{source_in,..} if source_in==2.));
        let blocks = &p.script.as_ref().unwrap().blocks;
        for index in [0, 2] {
            assert!(
                matches!(&blocks[index],ScriptBlock::Footage{media:Some(id),media_start:Some(offset),notes,..} if id=="m1" && *offset==10. && notes.len()==1 && notes.first().map(String::as_str)==Some("Keep this"))
            );
        }
        assert_eq!(project_state::unanswered_files(&p).len(), 1);
    }

    #[test]
    fn a_trimmed_card_needs_a_known_source_range_for_both_picture_and_sound() {
        let mut p = layout();
        let cut = imported(&mut p, "video");
        let second = script_layout::frames(p.fps());
        p.clips[0].duration -= second;
        let before = p.clips.clone();
        assert!(fill_cards(&mut p, MISSING, std::slice::from_ref(&cut), &["m1".into()]).is_err());
        assert_eq!(p.clips, before);
        if let ScriptBlock::Footage { cut, .. } = &mut p.script.as_mut().unwrap().blocks[0] {
            *cut = Some([13., 15.]);
        }
        fill_cards(&mut p, MISSING, &[cut], &["m1".into()]).unwrap();
        let picture = &p.clips[0];
        assert!(matches!(picture.content, ClipContent::Video { source_in, .. } if source_in == 3.));
        assert!(p.clips.iter().any(|c| c.link == picture.link
            && matches!(c.content, ClipContent::Audio { source_in, .. } if source_in == 3.)));
    }

    #[test]
    fn a_sound_only_replacement_keeps_the_picture_black_and_links_the_sound() {
        let mut p = layout();
        let cut = imported(&mut p, "audio");
        fill_cards(&mut p, MISSING, &[cut], &["m1".to_owned()]).unwrap();
        p.validate().unwrap();
        assert_eq!(p.clips.len(), 5);
        for (index, at) in [(0, 2.), (2, 12.)] {
            let card = &p.clips[index];
            assert!(matches!(card.content, ClipContent::Solid { .. }));
            assert!(card.link.is_some());
            assert!(p.clips.iter().any(|c| c.link == card.link
                && matches!(c.content,ClipContent::Audio{source_in,..} if source_in==at)));
        }
    }

    #[tokio::test]
    async fn retry_failure_keeps_cards_and_a_person_can_keep_one_or_all_black() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let p = layout();
        app.store.put(p.clone(), "test").unwrap();
        let missing = missing_media::state(&app, "p1", false).unwrap();
        assert_eq!(missing["missing"][0]["id"], format!("file:{MISSING}"));
        assert_eq!(missing["missing"][0]["link"], true);
        app.project_scripts
            .set("p1", json!({"state":"done","after":"recording"}));
        // A valid shared file without an original key fails locally before any network request.
        retry(&app, "p1", MISSING).await.unwrap();
        assert!(!app.project_scripts.working("p1"));
        let job = app.project_scripts.get("p1").unwrap();
        assert_eq!(job["after"], "recording");
        assert_eq!(job["state"], "done");
        assert_eq!(job["files"][0]["state"], "failed");
        let claim = Claim::take(&app, "p1").unwrap();
        assert!(project_script::skip_footage(&app, "p1", "*").is_err());
        drop(claim);
        project_script::skip_footage(&app, "p1", MISSING).unwrap();
        assert!(begin(&app, "p1", MISSING, None).is_err());
        assert_eq!(
            missing_media::state(&app, "p1", false).unwrap()["missing"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        project_script::skip_footage(&app, "p1", "*").unwrap();
        let kept = app.store.get("p1").unwrap().project;
        assert!(project_state::unanswered_files(&kept).is_empty());
        assert_eq!(p.clips, kept.clips);
        assert!(kept
            .script
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .all(gone_without));
    }

    #[tokio::test]
    async fn an_incomplete_replacement_leaves_every_card_in_place() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        let mut p = layout();
        let mut cut = imported(&mut p, "video");
        cut.to = 19.;
        app.store.put(p.clone(), "test").unwrap();
        assert!(project_script::replace_footage(&app, "p1", MISSING, "not a link").is_err());
        assert!(!app.project_scripts.working("p1"));
        let attempt = begin(&app, "p1", MISSING, Some("https://youtu.be/dQw4w9WgXcQ")).unwrap();
        assert_eq!(attempt.target, "youtube:dQw4w9WgXcQ");
        assert!(
            project_script::update_script(&app, "p1", |edited| fill_cards(
                edited,
                &attempt.target,
                &[cut],
                &["m1".to_owned()]
            ))
            .is_err()
        );
        let kept = app.store.get("p1").unwrap().project;
        assert_eq!(kept.clips, p.clips);
        assert_eq!(kept.script, attempt.project.script);
    }
}
