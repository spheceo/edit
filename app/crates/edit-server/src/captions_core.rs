//! What captions, subtitles, the watch and music removal all read (captions_core.ts): a media's words, heard first if
//! need be (`transcript_of`), "#rrggbb" as a colour (`hex`), a speaker's short name (`subtitle_name`), where
//! subtitles sit (`subtitle_row`) and a caption's rough size (`caption_size`).
//!
//! `transcript_of` waits for the words: they're in, the hearing failed or waits on the plan, or 20 minutes passed.
//! Sound with its music taken out is its source's: the words are the source's. Heard before pyannote's voices were on,
//! a transcript is given them now, once (voices.rs), and its voices named again (speakers.rs).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use edit_core::{
    Clip, ClipColor, ClipContent, Media, Project, Rgba, TextAnimation, TextPreset, TextStyle,
    Transform,
};

use crate::calls::Calls;
use crate::media::Stage;
use crate::subtitles::TimedWord;
use crate::transcribe::{Transcript, Word};
use crate::{diag, hearing, App};

/// A laid-out line. Placement assigns the clip id and track. Only speaker
/// captions animate each word, even when the line has no timing cues.
pub(crate) fn spoken_line(
    frames: std::ops::Range<i64>,
    name: String,
    text: String,
    style: TextStyle,
    transform: Transform,
    words: Option<Vec<f32>>,
) -> Clip {
    let preset = if words.is_some() {
        TextPreset::Words
    } else {
        TextPreset::None
    };
    Clip {
        id: String::new(),
        track: String::new(),
        start: frames.start,
        duration: frames.end - frames.start,
        color: ClipColor::Cyan,
        name: Some(name),
        link: None,
        fade_in: 0,
        fade_out: 0,
        keyframes: Default::default(),
        person: None,
        parent: None,
        track_lost: None,
        content: ClipContent::Text {
            text,
            style,
            transform,
            opacity: 1.0,
            animation: TextAnimation {
                preset,
                ..Default::default()
            },
            word_times: words.unwrap_or_default(),
        },
    }
}

pub(crate) fn place_subtitle(project: &mut Project, track: &str, mut clip: Clip) {
    clip.id = project.fresh_id("c");
    track.clone_into(&mut clip.track);
    project.clips.push(clip);
}

/// How long `transcript_of` waits for a transcription before giving up.
const TRANSCRIBE_LIMIT: Duration = Duration::from_secs(20 * 60);

pub use crate::mcp::tools::footage::sound_source;

/// The id of the media a sound really plays.
pub fn sound_source_id(project: &Project, id: &str) -> String {
    project.media(id).map_or_else(
        || id.to_owned(),
        |media| sound_source(project, media).id.clone(),
    )
}

/// A cut in the time of its original recording. A clean audio copy has
/// its own clip id but keeps the footage's words, faces and speaker markers.
pub(crate) struct AudioSpan<'a> {
    pub clip: &'a Clip,
    pub media: &'a Media,
    pub played: &'a str,
    pub from: f64,
    pub to: f64,
    start: f64,
    source_in: f64,
    speed: f64,
}

impl<'a> AudioSpan<'a> {
    pub fn of(
        sources: &crate::media::Sources<'a>,
        clip: &'a Clip,
        (from, to): (i64, i64),
    ) -> Option<Self> {
        let (played, source_in, speed) = clip.audio_source()?;
        let media = sources.source(sources.file(played)?);
        let fps = sources.project.fps();
        let at = |frame: i64| source_in + ((frame - clip.start) as f64 / fps) * speed;
        Some(Self {
            clip,
            media,
            played,
            from: at(from.max(clip.start)),
            to: at(to.min(clip.end())),
            start: clip.start as f64 / fps,
            source_in,
            speed,
        })
    }

    pub fn timeline_ms(&self, ms: f64) -> f64 {
        (self.start + (ms / 1000.0 - self.source_in) / self.speed) * 1000.0
    }
}

pub(crate) struct Recording {
    pub transcript: Transcript,
    pub calls: Calls,
    pub spans: Vec<(f64, f64)>,
}

pub(crate) type Recordings = std::collections::BTreeMap<String, Recording>;

pub(crate) struct Speech<'a, T> {
    pub audio: AudioSpan<'a>,
    pub recording: &'a Recording,
    pub words: Vec<TimedWord>,
    pub original: T,
}

/// Transcribe and identify calls once per recording. Captions and subtitles
/// choose which edge words to keep, then correct the speakers on each cut.
pub(crate) async fn speech<'a, T>(
    app: &Arc<App>,
    project: &'a Project,
    clips: &[&'a Clip],
    frames: (i64, i64),
    recordings: &'a mut Recordings,
    select: impl Fn(&'a [Word], f64, f64) -> (Vec<TimedWord>, T),
) -> Result<Vec<Speech<'a, T>>, String> {
    let sources = crate::media::Sources::new(project);
    let cuts: Vec<_> = clips
        .iter()
        .filter_map(|clip| AudioSpan::of(&sources, clip, frames))
        .collect();
    for cut in &cuts {
        let entry = recordings.entry(cut.media.id.clone());
        let recording = match entry {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let transcript = transcript_of(app, cut.media, Some(project)).await?;
                entry.insert(
                    crate::blocking(move || Recording {
                        calls: Calls::of(&transcript),
                        transcript,
                        spans: Vec::new(),
                    })
                    .await?,
                )
            }
        };
        recording.spans.push((cut.from, cut.to));
    }
    let all: &Recordings = recordings;
    let mut spoken: Vec<_> = cuts
        .into_iter()
        .filter_map(|audio| {
            let recording = all.get(&audio.media.id)?;
            let (words, original) = select(&recording.transcript.words, audio.from, audio.to);
            Some(Speech {
                audio,
                recording,
                words,
                original,
            })
        })
        .collect();
    let kept = app.store.cache_dir().join("turns");
    let work = spoken.iter_mut().map(|line| {
        crate::turns::fix(
            app,
            &mut line.words,
            &line.recording.transcript.speakers,
            &project.name,
            &kept,
        )
    });
    futures_util::future::join_all(work).await;
    Ok(spoken)
}

/// A media's transcript, transcribing it first if needed; given the project, Scribe listens for the case's names.
pub async fn transcript_of(
    app: &Arc<App>,
    media: &Media,
    project: Option<&Project>,
) -> Result<Transcript, String> {
    let media = match project {
        Some(project) => sound_source(project, media).clone(),
        None => media.clone(),
    };
    let path = media.path.clone();
    let voiceover = project.is_some_and(|project| {
        project.clips.iter().any(|clip| {
            clip.media_id() == Some(media.id.as_str())
                && crate::mcp::tools::footage::is_voiceover(project, clip)
        })
    });
    let names = match project {
        Some(project) if media.has_audio && !voiceover => {
            crate::names::case_names(app, project).await
        }
        _ => Vec::new(),
    };
    if !media.has_audio {
        // No job can start for a silent file. An imported script may still
        // supply an existing transcript.
        return cached_transcript(app, &media)
            .ok_or_else(|| format!("{} has no audio to transcribe", media.name));
    }
    hearing::transcribe(app, &path, true, &names, false, false);
    let started = Instant::now();
    let mut refined = false;
    let mut revoiced = false;
    let mut reheard = false;
    loop {
        let status = app.media.status(&path);
        match status.transcript {
            Stage::Ready => {
                let target = app.media.paths(&path).transcript;
                let read = target.clone();
                let transcript = crate::blocking_default(move || Transcript::read(&read))
                    .await
                    .ok_or_else(|| format!("{}'s transcript couldn't be read", media.name))?;
                // Only the foreground timeline can request paid refinement. A background
                // scan keeps its rough words until the editor chooses the cuts.
                if let (Some(project), Some(heard)) = (project, transcript.heard.as_deref()) {
                    let uses = crate::watch::sound_uses(project, &media.id);
                    if !refined && !uses.is_empty() {
                        refined = true;
                        let changed = match refinement(&path, &transcript, heard, &uses, &names) {
                            Some(again) => {
                                hearing::refine(app, &path, &uses, &names, again).await?
                            }
                            None => false,
                        };
                        if changed {
                            if let Err(error) = crate::speakers::name_now(app, &path).await {
                                diag::warn!(
                                    "speakers",
                                    "{}: naming the kept voices: {error}",
                                    media.name
                                );
                            }
                            continue;
                        }
                    }
                }
                if !revoiced && transcript.voices.as_deref() != Some(crate::voices::MODEL) {
                    revoiced = true;
                    let cloud = media.cloud.as_ref().map(|cloud| cloud.source.clone());
                    if crate::voices::revoice(app, &path, &target, cloud.as_deref(), false).await {
                        if let Err(error) = crate::speakers::name_now(app, &path).await {
                            diag::warn!(
                                "speakers",
                                "{}: naming pyannote's voices: {error}",
                                media.name
                            );
                        }
                        continue;
                    }
                }
                // Its new voices named before the subtitles read them (unnamed, they'd show as "speaker_0", white).
                if reheard && crate::speakers::unnamed(&transcript) {
                    reheard = false;
                    if let Err(error) = crate::speakers::name_now(app, &path).await {
                        let said = format!("{}: naming its voices: {error}", media.name);
                        diag::warn("speakers", &said);
                    }
                    continue;
                }
                // Heard without the case's names: heard again with them (and those it had), once a run.
                if !voiceover && reheard_for(&path, &transcript, &names) {
                    (reheard, revoiced) = (true, false);
                    diag::info!(
                        "media",
                        "{}: heard again with the case's names ({})",
                        media.name,
                        names.len()
                    );
                    let names = crate::names::joined(&names, &transcript.keyterms);
                    hearing::transcribe(app, &path, true, &names, true, false);
                    continue;
                }
                return Ok(transcript);
            }
            Stage::Waiting => {
                return Err(format!(
                    "{} has no words yet: {}",
                    media.name,
                    status.transcript_error.unwrap_or_else(|| {
                        "its transcription waits and Edit tries it again by itself.".to_owned()
                    })
                ));
            }
            Stage::Failed => {
                return Err(match status.transcript_error {
                    Some(why) => format!("{} couldn't be transcribed: {why}", media.name),
                    None => format!("{} couldn't be transcribed", media.name),
                });
            }
            _ => {
                if started.elapsed() > TRANSCRIBE_LIMIT {
                    return Err("transcription took too long".to_owned());
                }
                tokio::time::sleep(app.hearing.poll()).await;
            }
        }
    }
}

/// Files heard again for a set of names in this run: a failed one isn't asked again and again.
static REHEARD: parking_lot::Mutex<BTreeSet<(String, Vec<String>)>> =
    parking_lot::Mutex::new(BTreeSet::new());

/// A later edit can add both new stretches and names at once. Ask once for
/// all the kept audio with those names, so the already-heard part is also
/// corrected and the new part isn't paid for twice.
fn refinement(
    path: &str,
    transcript: &Transcript,
    heard: &[[f64; 2]],
    uses: &[[f64; 2]],
    names: &[String],
) -> Option<bool> {
    if uses.is_empty() {
        return None;
    }
    let again = !heard.is_empty() && needs_names(path, transcript, names);
    (again || !crate::transcribe::hears_all(Some(heard), uses)).then_some(again)
}

/// Whether `path`, heard whole without most of `names`, is to be heard again for them now (said once a run).
fn reheard_for(path: &str, transcript: &Transcript, names: &[String]) -> bool {
    transcript.heard.is_none() && needs_names(path, transcript, names)
}

fn needs_names(path: &str, transcript: &Transcript, names: &[String]) -> bool {
    if crate::names::covers(&transcript.keyterms, names) {
        return false;
    }
    let mut asked: Vec<String> = names.iter().map(|name| name.to_lowercase()).collect();
    asked.sort();
    REHEARD.lock().insert((path.to_owned(), asked))
}

/// A media's transcript if it's already made (None when not, or unreadable): never heard or refined.
pub fn cached_transcript(app: &App, media: &Media) -> Option<Transcript> {
    let file = app.media.paths(&media.path).transcript;
    if !file.is_file() {
        return None;
    }
    let read = Transcript::read(&file);
    if read.is_none() {
        diag::warn!("media", "{}: its transcript couldn't be read", media.name);
    }
    read
}

/// A transcript at `path`, read as it is.
pub fn read_transcript(path: &Path) -> Option<Transcript> {
    Transcript::read(path)
}

/// "#00e5c7" → a colour.
pub fn hex(text: &str) -> Option<Rgba> {
    let digits = text.strip_prefix('#')?;
    if digits.is_empty() || digits.len() > 8 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    #[allow(clippy::cast_precision_loss)]
    let channel = |shift: u32| ((value >> shift) & 0xff) as f32 / 255.0;
    Some(Rgba([channel(16), channel(8), channel(0), 1.0]))
}

/// "#rrggbb" of a colour.
pub fn hex_of(color: Rgba) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        byte(color.0[0]),
        byte(color.0[1]),
        byte(color.0[2])
    )
}

/// A known speaker's first name; a short role kept when no name is known ("Child 2" stays: another person).
pub fn subtitle_name(given: &str) -> String {
    let head = given.split(" (").next().unwrap_or(given).trim();
    let name = head.trim_end_matches(':').to_owned();
    let words: Vec<&str> = name.split_whitespace().collect();
    let first = words.first().copied().unwrap_or("Speaker");
    let rest = words.get(1..).unwrap_or_default();
    if !rest.is_empty()
        && rest
            .iter()
            .all(|word| word.chars().all(|c| c.is_ascii_digit()))
    {
        return name;
    }
    if ["Officer", "Deputy", "Detective", "Sergeant", "Sgt.", "Det."].contains(&first) {
        return match words.get(1) {
            Some(next) if !next.chars().all(|c| c.is_ascii_digit()) => (*next).to_owned(),
            _ => name,
        };
    }
    first.to_owned()
}

/// Where subtitles sit (their box's centre, project pixels below the frame's centre): the bottom of a 16:9 frame; a
/// little below the middle of a 9:16 one.
pub fn subtitle_row(frame: (f32, f32)) -> f32 {
    if frame.1 > frame.0 {
        0.05 * frame.1
    } else {
        0.4 * frame.1
    }
}

/// A caption's rough size (project pixels): wrapped at the style's width.
pub fn caption_size(text: &str, style: &TextStyle) -> (f32, f32) {
    let size = style.size;
    #[allow(clippy::cast_precision_loss)]
    let width = text.chars().count() as f32 * size * 0.56;
    let max = style.max_width.unwrap_or(f32::MAX);
    let lines = (width / max).ceil().max(1.0);
    let pad = style.background.as_ref().map_or((0.0, 0.0), |background| {
        (background.pad_x, background.pad_y)
    });
    (
        width.min(max) + pad.0 * 2.0,
        lines * size * style.line_height + pad.1 * 2.0,
    )
}

/// Face detection runs outside the project lock. Apply a batch only to
/// text clips still identical to the ones analysed, even after reordering.
pub(crate) fn apply_layout<T>(
    project: &mut Project,
    plans: Vec<(&Clip, T)>,
    mut apply: impl FnMut(&mut Clip, T),
) -> usize {
    let mut pending: HashMap<_, _> = plans
        .into_iter()
        .map(|(clip, plan)| (clip.id.as_str(), (clip, plan)))
        .collect();
    let mut moved = 0;
    for clip in &mut project.clips {
        let Some((was, plan)) = pending.remove(clip.id.as_str()) else {
            continue;
        };
        if clip.is_text() && clip == was {
            apply(clip, plan);
            moved += 1;
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_skips_replaced_deleted_or_edited_lines_and_keeps_their_keyframes() {
        use serde_json::json;
        let mut project = Project::new("p".into(), "test".into(), Default::default());
        let lines: Vec<Clip> = [
            "unchanged",
            "moved",
            "animated",
            "trimmed",
            "replaced",
            "deleted",
        ]
        .into_iter()
        .map(|id| {
            serde_json::from_value(
                json!({"type":"text","text":"hello","track":"v1","id":id,"start":10,"duration":20}),
            )
            .expect("text")
        })
        .collect();
        project.clips = lines
            .iter()
            .rev()
            .filter(|c| c.id != "deleted")
            .cloned()
            .collect();
        for clip in &mut project.clips {
            if let edit_core::ClipContent::Text { transform, .. } = &mut clip.content {
                match clip.id.as_str() {
                    "moved" => transform.x = 40.,
                    "animated" => {
                        clip.keyframes.insert("x".into(), vec![]);
                    }
                    "trimmed" => clip.duration = 19,
                    "replaced" => {
                        clip.content = serde_json::from_value(json!({"type":"video","media":"m"}))
                            .expect("video")
                    }
                    _ => {}
                }
            }
        }
        let before = project.clips.clone();
        let n = apply_layout(
            &mut project,
            lines.iter().map(|clip| (clip, 12.)).collect(),
            |clip, x| {
                clip.keyframes.remove("x");
                if let edit_core::ClipContent::Text { transform, .. } = &mut clip.content {
                    transform.x = x
                }
            },
        );
        assert_eq!(n, 1);
        for (clip, was) in project.clips.iter().zip(before) {
            if clip.id == "unchanged" {
                assert_eq!(clip.transform().map(|t| t.x), Some(12.));
            } else {
                assert_eq!(clip, &was);
            }
        }
    }

    #[test]
    fn new_names_and_new_cuts_get_one_hearing() {
        let path = "/test/new-names-and-cuts";
        let names = ["Mel".to_owned()];
        let first = Transcript::default();
        let heard = [[0., 20.]];
        let uses = [[5., 15.], [50., 60.]];
        assert_eq!(refinement(path, &first, &heard, &[], &names), None);
        assert_eq!(refinement(path, &first, &[], &uses, &names), Some(false));
        assert_eq!(refinement(path, &first, &heard, &uses, &names), Some(true));
        assert_eq!(refinement(path, &first, &heard, &uses, &names), Some(false));
        assert_eq!(refinement(path, &first, &heard, &uses[..1], &names), None);
    }

    #[test]
    fn a_speakers_short_name() {
        assert_eq!(subtitle_name("Officer Smith (speaker_0)"), "Smith");
        assert_eq!(subtitle_name("Child 2"), "Child 2");
        assert_eq!(subtitle_name("Kimberly Jones"), "Kimberly");
        assert_eq!(subtitle_name("Officer"), "Officer");
    }

    #[test]
    fn colours_read_from_hex() {
        let teal = hex("#00e5c7").unwrap_or(Rgba([0.0; 4]));
        assert!((teal.0[1] - 229.0 / 255.0).abs() < 1e-6);
        assert_eq!(hex_of(teal), "#00e5c7");
        assert!(hex("00e5c7").is_none());
    }
}
