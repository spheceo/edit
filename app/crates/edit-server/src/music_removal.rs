//! Taking the music out from under footage's voices, and bringing a moment of the original back (music_removal.ts;
//! Sphe and JJ, Nov 23). `remove_music` sends only the stretches the edit plays through the relay (ElevenLabs' Voice
//! Isolator, $0.12 a minute) and points those sounds at the cleaned file, which keeps the source's clock: cuts, mutes,
//! subtitles and words all stay as they are and no word is transcribed again.
//!
//! Isolation can drop a quiet word, so the team says where they hear one, and `bring_back_sound` crossfades to the
//! original for just that stretch; asked again with other times, it replaces it (longer, shorter, or undone).
//!
//! The cleaned file's marker (`music removed`, house_rules.rs) says which source it is, what's cleaned and the
//! crossfade each seam had before a brought-back piece set its own.

use crate::fields::Fields as _;
use crate::keyed_locks::KeyedLocks;
use edit_formats::JoinText as _;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use edit_core::{Clip, ClipContent, Marker, Media, Project, SoundChannel, TextPreset};
use parking_lot::Mutex;
use reqwest::header::{HeaderValue, CONTENT_TYPE};
use reqwest::Method;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub use crate::house_rules::{cleaned_info, Cleaned};
use crate::house_rules::{covers_merged, gaps, merged, MUSIC_REMOVED as MARK};
use crate::mcp::registry::{text, Answer, ToolCall};
use crate::mcp::tools::common::save;
use crate::transcribe::Word;
use crate::{diag, App, ResultMessage};

/// Seconds of source cleaned past each end of a sound: room for a small trim or a crossfade.
const HANDLE: f64 = 1.0;
/// The relay takes up to 10 minutes a request.
const MOST_SECONDS: f64 = 540.0;
/// How long the crossfade to the original and back is, by default (frames).
const FADE_FRAMES: i64 = 6;
/// How far past a word an edge is moved so it doesn't cut through it (seconds).
const WORD_GUARD: f64 = 0.04;
/// What a brought-back piece is called on the timeline, and how it's told apart.
pub const ORIGINAL_SOUND: &str = "Original sound";
/// ElevenLabs refuses anything shorter than 4.6 s: a little over, to be safe.
pub const LEAST_SECONDS: f64 = 5.0;
/// Pieces sent at once.
pub const AT_ONCE: usize = 4;

pub type Stretch = (f64, f64);

/// A cleaned file's marker.
pub fn cleaned_marker(info: &Cleaned) -> Marker {
    Marker {
        time: 0.0,
        name: MARK.to_owned(),
        note: json!(info).to_string(),
    }
}

/// The project's cleaned file of `original`, if it has one.
pub fn cleaned_of<'a>(project: &'a Project, original: &str) -> Option<&'a Media> {
    project
        .media
        .iter()
        .find(|media| cleaned_info(media).is_some_and(|info| info.of == original))
}

/// What of `wanted` isn't in `have`: the only part that's paid for (a sliver under 20 ms isn't worth a request).
pub fn missing(wanted: &[Stretch], have: &[Stretch]) -> Vec<Stretch> {
    gaps(wanted, have)
        .into_iter()
        .filter(|(from, to)| to - from >= 0.02)
        .collect()
}

/// The seconds of its source a sound plays.
pub fn source_range(project: &Project, clip: &Clip) -> Stretch {
    let Some((_, source_in, speed)) = clip.audio_source() else {
        return (0.0, 0.0);
    };
    #[allow(clippy::cast_precision_loss)]
    let length = clip.duration as f64;
    (source_in, source_in + (length / project.fps()) * speed)
}

fn audio_parts(clip: &Clip) -> Option<(f64, f64, i64, Option<SoundChannel>)> {
    match &clip.content {
        ClipContent::Audio {
            source_in,
            speed,
            crossfade,
            channel,
            ..
        } => Some((*source_in, *speed, *crossfade, *channel)),
        _ => None,
    }
}

fn set_media(clip: &mut Clip, to: &str) {
    if let ClipContent::Audio { media, .. } = &mut clip.content {
        to.clone_into(media);
    }
}

fn set_crossfade(clip: &mut Clip, frames: i64) {
    if let ClipContent::Audio { crossfade, .. } = &mut clip.content {
        *crossfade = frames;
    }
}

fn crossfade_of(clip: &Clip) -> i64 {
    audio_parts(clip).map_or(0, |parts| parts.2)
}

fn is_original_piece(clip: &Clip) -> bool {
    clip.name.as_deref().is_some_and(|name| {
        name == ORIGINAL_SOUND
            || name
                .strip_prefix(ORIGINAL_SOUND)
                .is_some_and(|rest| rest.starts_with(" · "))
    })
}

fn without_label(name: Option<&str>) -> Option<String> {
    let name = name?;
    if name == ORIGINAL_SOUND {
        return None;
    }
    Some(
        name.strip_prefix(ORIGINAL_SOUND)
            .and_then(|rest| rest.strip_prefix(" · "))
            .unwrap_or(name)
            .to_owned(),
    )
}

/// A sound playing one side of its source stays on the original: the cleaned file is one channel.
fn one_side(clip: &Clip) -> bool {
    matches!(
        audio_parts(clip).and_then(|parts| parts.3),
        Some(SoundChannel::Left | SoundChannel::Right)
    )
}

/// One selection per snapshot. The fade boundaries and the actual work
/// must agree, and a muted track is never paid for.
struct Sounds<'a> {
    sources: crate::media::Sources<'a>,
    muted: HashSet<&'a str>,
}

impl<'a> Sounds<'a> {
    fn new(project: &'a Project) -> Self {
        Self {
            sources: crate::media::Sources::new(project),
            muted: project
                .tracks
                .iter()
                .filter(|t| t.muted)
                .map(|t| t.id.as_str())
                .collect(),
        }
    }
    fn footage(&self, clip: &Clip) -> Option<&'a Media> {
        let media = self.sources.file(clip.audio_id()?)?;
        (media.has_audio
            && media.library.is_none()
            && media.effect.is_none()
            && !self.muted.contains(clip.track.as_str())
            && !self.sources.is_voiceover(clip))
        .then_some(media)
    }
    fn cleanable(&self, clip: &Clip) -> bool {
        !one_side(clip) && !is_original_piece(clip) && self.footage(clip).is_some()
    }

    /// Group eligible sounds by recording. Count left/right clips separately,
    /// even if marked as original, to explain why they kept their music.
    fn select(&self, from: i64, to: i64) -> (BTreeMap<String, Vec<String>>, usize) {
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut sided = 0;
        for clip in self
            .sources
            .project
            .clips
            .iter()
            .filter(|clip| clip.overlaps(from, to))
        {
            let Some(media) = self.footage(clip) else {
                continue;
            };
            if one_side(clip) {
                sided += 1;
            } else if !is_original_piece(clip) {
                groups
                    .entry(self.sources.original(media).to_owned())
                    .or_default()
                    .push(clip.id.clone());
            }
        }
        (groups, sided)
    }
}

pub fn sounds_to_clean(project: &Project, from: i64, to: i64) -> BTreeMap<String, Vec<String>> {
    Sounds::new(project).select(from, to).0
}

pub fn one_sided_in(project: &Project, from: i64, to: i64) -> usize {
    Sounds::new(project).select(from, to).1
}

/// The seconds of its source a sound plays within frames from–to.
pub fn played_in(project: &Project, clip: &Clip, from: i64, to: i64) -> Stretch {
    let rate = project.fps();
    let (source_in, speed, _, _) = audio_parts(clip).unwrap_or((0.0, 1.0, 0, None));
    #[allow(clippy::cast_precision_loss)]
    let at = |frame: i64| source_in + ((frame - clip.start) as f64 / rate) * speed;
    (at(clip.start.max(from)), at(clip.end().min(to)))
}

fn audio_at(project: &Project, track: &str, test: impl Fn(&Clip) -> bool) -> Option<String> {
    project
        .clips
        .iter()
        .find(|clip| clip.is_audio() && clip.track == track && test(clip))
        .map(|clip| clip.id.clone())
}

/// The part of each sound inside frames from–to plays the cleaned file, the rest staying as it was, with a crossfade
/// where a take carries on across the edge. How many sounds moved.
pub fn move_to_cleaned(
    project: &mut Project,
    ids: &[String],
    original: &str,
    cleaned: &str,
    stretches: &[Stretch],
    from: i64,
    to: i64,
) -> usize {
    let held = merged(stretches);
    let places: Vec<(String, i64, i64)> = ids
        .iter()
        .filter_map(|id| {
            let clip = project
                .clip(id)
                .filter(|one| one.audio_id() == Some(original))?;
            if !clip.overlaps(from, to) {
                return None;
            }
            let (start, end) = played_in(project, clip, from, to);
            covers_merged(&held, start, end)
                .then(|| (clip.track.clone(), clip.start.max(from), clip.end().min(to)))
        })
        .collect();
    for (track, place_from, place_to) in &places {
        for frame in [*place_from, *place_to] {
            let through = audio_at(project, track, |one| {
                one.audio_id() == Some(original) && one.straddles(frame)
            });
            if let Some(id) = through {
                split_linked(project, &id, frame);
            }
        }
    }
    let mut count = 0;
    for (track, place_from, place_to) in &places {
        let Some(inside) = audio_at(project, track, |one| {
            one.audio_id() == Some(original) && one.start == *place_from && one.end() == *place_to
        })
        .and_then(|id| project.clip(&id).cloned()) else {
            continue;
        };
        let before = audio_at(project, &inside.track, |one| {
            one.end() == inside.start
                && one.audio_id() == Some(original)
                && continues(project, one, &inside)
        });
        let after = audio_at(project, &inside.track, |one| {
            one.start == inside.end()
                && one.audio_id() == Some(original)
                && continues(project, &inside, one)
        });
        if let Some(clip) = project.clip_mut(&inside.id) {
            set_media(clip, cleaned);
            if before.is_some() {
                set_crossfade(clip, FADE_FRAMES);
            }
        }
        if let Some(clip) = after.and_then(|after| project.clip_mut(&after)) {
            set_crossfade(clip, FADE_FRAMES);
        }
        count += 1;
    }
    count
}

/// What's sent, as requests ElevenLabs takes: each stretch at least `least` seconds (grown about its middle, within
/// the source's `length`), then cut into equal pieces no longer than `most`.
pub fn requests(
    stretches: &[Stretch],
    length: f64,
    most: f64,
    least: f64,
) -> Result<Vec<Stretch>, String> {
    if !stretches.is_empty() && length < least {
        return Err(format!(
            "this footage is {length:.1} s long: music removal needs at least {least} s of it"
        ));
    }
    let grown = merged(
        &stretches
            .iter()
            .map(|&(from, to)| {
                if to - from >= least {
                    return (from, to);
                }
                let start = ((from + to) / 2.0 - least / 2.0)
                    .max(0.0)
                    .min(length - least);
                (start, start + least)
            })
            .collect::<Vec<_>>(),
    );
    Ok(grown
        .into_iter()
        .flat_map(|(from, to)| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let count = (((to - from) / most) - 1e-9).ceil().max(1.0) as usize;
            #[allow(clippy::cast_precision_loss)]
            let size = (to - from) / count as f64;
            (0..count)
                .map(move |index| {
                    #[allow(clippy::cast_precision_loss)]
                    let start = from + index as f64 * size;
                    #[allow(clippy::cast_precision_loss)]
                    let end = if index == count - 1 {
                        to
                    } else {
                        from + (index + 1) as f64 * size
                    };
                    (start, end)
                })
                .collect::<Vec<_>>()
        })
        .collect())
}

fn seconds(value: f64) -> String {
    format!("{value:.3}")
}

fn ffmpeg() -> String {
    edit_engine::util::ffmpeg().to_string_lossy().into_owned()
}

/// The one WAV format the relay takes, so it can read the billed length from the file.
pub fn wav_command(input: &str, (from, to): Stretch, out: &Path) -> Vec<String> {
    [
        ffmpeg().as_str(),
        "-nostdin",
        "-v",
        "error",
        "-y",
        "-ss",
        &seconds(from),
        "-t",
        &seconds(to - from),
        "-i",
        input,
        "-vn",
        "-ac",
        "1",
        "-ar",
        "44100",
        "-c:a",
        "pcm_s16le",
        "-map_metadata",
        "-1",
        "-fflags",
        "+bitexact",
        "-flags:a",
        "+bitexact",
        &out.to_string_lossy(),
    ]
    .iter()
    .map(|one| (*one).to_owned())
    .collect()
}

/// How long one request may go unanswered before it's sent again: a minute and a half, or one and a half times the
/// audio sent when that's longer; and the wait after "too many at once".
#[derive(Clone, Debug)]
pub struct IsolateTiming {
    pub least_answer: Duration,
    pub busy: Duration,
    pub again: Duration,
}

impl Default for IsolateTiming {
    fn default() -> Self {
        Self {
            least_answer: Duration::from_secs(90),
            busy: Duration::from_secs(20),
            again: Duration::from_secs(2),
        }
    }
}

static TIMING: LazyLock<Mutex<IsolateTiming>> = LazyLock::new(Mutex::default);

/// Tests: how the relay's isolation is waited for.
pub fn set_timing(timing: IsolateTiming) {
    *TIMING.lock() = timing;
}

/// What a piece is cut from, with a fresh cloud link asked for when the one it had is refused.
#[derive(Clone, Debug)]
pub struct RemovalInput {
    pub path: String,
    /// A cloud key whose link can be signed again on a 403.
    pub refresh: Option<String>,
    pub name: Option<String>,
}

fn access_refused(said: &str) -> bool {
    let lower = said.to_lowercase();
    lower.contains("403") || lower.contains("forbidden") || lower.contains("access denied")
}

fn refused_input(input: &RemovalInput, refreshed: bool) -> String {
    format!(
        "the cloud refused to read {} for music removal: access was denied (403){}",
        input.name.as_deref().unwrap_or("the footage"),
        if refreshed {
            ", with a fresh link too"
        } else {
            ""
        }
    )
}

async fn run_ffmpeg(argv: Vec<String>) -> Result<(), String> {
    let done = crate::process::run_async(argv, Duration::from_secs(3600))
        .await
        .or_message()?;
    if done.status.success() {
        Ok(())
    } else {
        Err(crate::process::last_line(
            &done.stderr_text(),
            "FFmpeg failed",
        ))
    }
}

/// Runs `command` on the input's path; on the cloud's 403, once more with a fresh link.
async fn with_input(
    app: &App,
    input: &RemovalInput,
    command: impl Fn(&str) -> Vec<String>,
) -> Result<(), String> {
    match run_ffmpeg(command(&input.path)).await {
        Ok(()) => Ok(()),
        Err(first) if !access_refused(&first) => Err(first),
        Err(_) => {
            let Some(key) = &input.refresh else {
                return Err(refused_input(input, false));
            };
            let fresh = crate::cloud_media::streaming_url(app, key, false).await?;
            match run_ffmpeg(command(&fresh)).await {
                Ok(()) => Ok(()),
                Err(second) if access_refused(&second) => Err(refused_input(input, true)),
                Err(second) => Err(second),
            }
        }
    }
}

/// A stretch with its music taken out, and how many seconds were sent for it (none when it was kept from a try that
/// failed later).
pub async fn isolated_piece(
    app: &App,
    input: &RemovalInput,
    dir: &Path,
    (from, to): Stretch,
) -> Result<(PathBuf, f64), String> {
    #[allow(clippy::cast_possible_truncation)]
    let out = dir.join(format!(
        "{}-{}.mp3",
        (from * 1000.0).round() as i64,
        (to * 1000.0).round() as i64
    ));
    if std::fs::metadata(&out).is_ok_and(|meta| meta.len() > 0) {
        return Ok((out, 0.0));
    }
    let wav = crate::transcribe::with_extension(&out, "mp3.wav");
    let partial = crate::transcribe::with_extension(&out, "mp3.partial");
    with_input(app, input, |path| wav_command(path, (from, to), &wav)).await?;
    let sent = send_piece(app, &wav, &partial, &out, to - from).await;
    let _ = std::fs::remove_file(&wav);
    let _ = std::fs::remove_file(&partial);
    sent?;
    Ok((out, to - from))
}

async fn send_piece(
    app: &App,
    wav: &Path,
    partial: &Path,
    out: &Path,
    length: f64,
) -> Result<(), String> {
    let _paid = crate::paid::enter().await;
    let timing = TIMING.lock().clone();
    let within = timing
        .least_answer
        .max(Duration::from_secs_f64((length * 1.5).max(0.0)));
    let body = tokio::fs::read(wav)
        .await
        .map_err(|error| format!("the piece's audio: {error}"))?;
    for attempt in 0..3 {
        let mut headers = app.relay.signed_headers().await?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
        let asked = crate::service::request(
            &app.relay.http(),
            "the music removal relay",
            Method::POST,
            &format!("{}/v1/isolate", app.relay.url()),
            headers,
            Some(body.clone()),
            within,
        )
        .await;
        let answer = match asked {
            Ok(answer) => answer,
            Err(error) => {
                if attempt >= 2 {
                    return Err(format!(
                        "Edit's relay can't be reached: {}",
                        error.message()
                    ));
                }
                tokio::time::sleep(timing.again * (attempt + 1)).await;
                continue;
            }
        };
        if (200..300).contains(&answer.status) {
            tokio::fs::write(partial, &answer.body).await.or_message()?;
            tokio::fs::rename(partial, out).await.or_message()?;
            return Ok(());
        }
        if ![429, 502, 503, 504].contains(&answer.status) || attempt >= 2 {
            let said = answer.text();
            let reason = serde_json::from_str::<Value>(&said)
                .ok()
                .and_then(|value| value.owned_string("error"))
                .unwrap_or_else(|| said.chars().take(300).collect());
            return Err(format!(
                "music removal was refused ({}): {reason}",
                answer.status
            ));
        }
        tokio::time::sleep(if answer.status == 429 {
            timing.busy
        } else {
            timing.again * (attempt + 1)
        })
        .await;
    }
    Err("music removal was refused".to_owned())
}

/// One removal per source at a time, whoever asks: they share its pieces and its folder.
static CLEANING: LazyLock<KeyedLocks<String>> = LazyLock::new(Default::default);

/// A stretch of a cleaned piece to lay in: `from`–`to` of the source, read from `at` seconds into the piece's file.
#[derive(Clone, Debug, PartialEq)]
pub struct Laid {
    pub file: PathBuf,
    pub from: f64,
    pub to: f64,
    pub at: f64,
}

/// The new pieces, cut to what isn't cleaned yet: everywhere else the file is silence, so laying a piece there
/// replaces nothing and doubles nothing.
pub fn layout(pieces: &[(PathBuf, f64, f64)], had: &[Stretch]) -> Vec<Laid> {
    pieces
        .iter()
        .flat_map(|(file, piece_from, piece_to)| {
            gaps(&[(*piece_from, *piece_to)], had)
                .into_iter()
                .map(|(from, to)| Laid {
                    file: file.clone(),
                    from,
                    to,
                    at: from - piece_from,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The cleaned file: what was cleaned before, with the new stretches laid in at their times, by the sample; silence
/// elsewhere.
pub async fn build_file(
    app: &App,
    base: Option<&RemovalInput>,
    pieces: &[Laid],
    length: f64,
    out: &Path,
) -> Result<(), String> {
    let format = "aformat=sample_fmts=fltp:sample_rates=44100:channel_layouts=mono";
    #[allow(clippy::cast_possible_truncation)]
    let sample = |time: f64| (time * 44100.0).round() as i64;
    let command = |base_path: Option<&str>| -> Vec<String> {
        let mut argv: Vec<String> = vec![
            ffmpeg(),
            "-nostdin".into(),
            "-v".into(),
            "error".into(),
            "-y".into(),
        ];
        match base_path {
            None => argv.extend([
                "-f".to_owned(),
                "lavfi".to_owned(),
                "-t".to_owned(),
                seconds(length),
                "-i".to_owned(),
                "anullsrc=r=44100:cl=mono".to_owned(),
            ]),
            Some(path) => argv.extend(["-i".to_owned(), path.to_owned()]),
        }
        for piece in pieces {
            argv.push("-i".to_owned());
            argv.push(piece.file.to_string_lossy().into_owned());
        }
        let laid: Vec<String> = pieces
            .iter()
            .enumerate()
            .map(|(index, piece)| {
                let start = sample(piece.at);
                let count = sample(piece.to) - sample(piece.from);
                format!(
                    "[{}:a]{format},atrim=start_sample={start}:end_sample={},asetpts=PTS-STARTPTS,adelay={}S:all=1[p{index}]",
                    index + 1,
                    start + count,
                    sample(piece.from)
                )
            })
            .collect();
        let mut graph = vec![format!("[0:a]{format}[base]")];
        graph.extend(laid);
        graph.push(format!(
            "[base]{}amix=inputs={}:normalize=0:duration=first[out]",
            (0..pieces.len())
                .map(|index| format!("[p{index}]"))
                .collect::<String>(),
            pieces.len() + 1
        ));
        argv.extend([
            "-filter_complex".to_owned(),
            graph.join(";"),
            "-map".to_owned(),
            "[out]".to_owned(),
            "-t".to_owned(),
            seconds(length),
            "-c:a".to_owned(),
            "flac".to_owned(),
            out.to_string_lossy().into_owned(),
        ]);
        argv
    };
    match base {
        None => run_ffmpeg(command(None)).await,
        Some(base) => with_input(app, base, |path| command(Some(path))).await,
    }
}

/// Seconds from–to (either open) as the frames that cover them; an empty or reversed span is refused.
pub fn span_frames(rate: f64, from: Option<f64>, to: Option<f64>) -> Result<(i64, i64), String> {
    if let Some(to) = to {
        crate::reject_if(to <= from.unwrap_or(0.0), "end must be after start")?;
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok((
        from.map_or(0, |from| (from * rate).floor() as i64),
        to.map_or(9_007_199_254_740_991, |to| (to * rate).ceil() as i64),
    ))
}

/// What music removal reads for `media`: a whole copy here when this computer still has one, else a fresh cloud link
/// that can be signed again on a 403.
async fn removal_input(app: &App, media: &Media) -> Result<RemovalInput, String> {
    if Path::new(&media.path).is_file() {
        return Ok(RemovalInput {
            path: media.path.clone(),
            refresh: None,
            name: Some(media.name.clone()),
        });
    }
    let cache = app.store.cache_dir();
    if let Some(cloud) = &media.cloud {
        let mut keys: Vec<String> = vec![cloud.original.clone()];
        keys.extend(cloud.proxy.clone());
        keys.retain(|key| crate::cloud::valid_key(key));
        keys.dedup();
        if crate::cloud::valid_key(&cloud.original) {
            if let Some(here) = crate::cloud_media::local_original(&cache, &cloud.original, true) {
                return Ok(RemovalInput {
                    path: here.to_string_lossy().into_owned(),
                    refresh: None,
                    name: Some(media.name.clone()),
                });
            }
        }
        for key in &keys {
            let copy = crate::cloud_media::local_path(&cache, key);
            if copy.is_file() {
                return Ok(RemovalInput {
                    path: copy.to_string_lossy().into_owned(),
                    refresh: None,
                    name: Some(media.name.clone()),
                });
            }
        }
        if let Some(key) = keys.first() {
            let url = crate::cloud_media::streaming_url(app, key, false).await?;
            return Ok(RemovalInput {
                path: url,
                refresh: Some(key.clone()),
                name: Some(media.name.clone()),
            });
        }
    }
    Ok(RemovalInput {
        path: media.path.clone(),
        refresh: None,
        name: Some(media.name.clone()),
    })
}

/// Cleans the sounds in a span of the edit (all of it by default). Only what isn't cleaned yet is paid for.
pub async fn remove_music(
    app: &Arc<App>,
    id: &str,
    from: Option<f64>,
    to: Option<f64>,
) -> Result<Value, String> {
    let live = app.store.require(id).await?;
    let project = &live.project;
    let (asked, until) = span_frames(project.fps(), from, to)?;
    let sounds = Sounds::new(project);
    let cuts = |clip: &Clip| sounds.cleanable(clip);
    let first = if from.is_none() {
        asked
    } else {
        out_of_fades(project, asked, Side::Start, &cuts)
    };
    let last = if to.is_none() {
        until
    } else {
        out_of_fades(project, until, Side::End, &cuts)
    };
    let (mut groups, sided) = sounds.select(first, last);
    if groups.is_empty() {
        return Err(if sided > 0 {
            "the footage sound there plays one side of its source (left or right), which music removal can't keep apart".to_owned()
        } else {
            "there's no footage sound in that span".to_owned()
        });
    }
    let short: Vec<Media> = groups
        .keys()
        .filter_map(|one| sounds.sources.file(one))
        .filter(|source| source.duration < LEAST_SECONDS)
        .cloned()
        .collect();
    for source in &short {
        groups.remove(&source.id);
    }
    if groups.is_empty() {
        return Err(format!(
            "the only sound there is shorter than {LEAST_SECONDS} s ({}): too short to have music taken out",
            short
                .iter()
                .map(|one| one.name.as_str())
                .join_text(", ")
        ));
    }
    let mut paid_seconds = 0.0;
    let mut moved = 0;
    for original_id in groups.keys() {
        let Some(source) = project.media(original_id) else {
            continue;
        };
        let hashed = crate::ids::hex(&Sha256::digest(
            source
                .cloud
                .as_ref()
                .map_or(source.path.as_str(), |cloud| cloud.source.as_str())
                .as_bytes(),
        ));
        let key = hashed.get(..24).unwrap_or(&hashed).to_owned();
        let _held = CLEANING.lock(&key).await;
        let (sent, changed) = clean_source(app, id, original_id, &key, first, last).await?;
        paid_seconds += sent;
        moved += changed;
    }
    let mut out = Map::new();
    out.insert("sounds_cleaned".into(), json!(moved));
    out.insert(
        "seconds_sent".into(),
        json!((paid_seconds * 10.0).round() / 10.0),
    );
    out.insert(
        "cost_usd".into(),
        json!(((paid_seconds / 60.0) * 0.12 * 100.0).round() / 100.0),
    );
    out.insert(
        "then".into(),
        json!(
            "Listen back. Where the team hears a word lost, use bring_back_sound at that moment."
        ),
    );
    if !short.is_empty() {
        out.insert(
            "left_as_they_are".into(),
            json!(short.iter().map(|one| one.name.clone()).collect::<Vec<_>>()),
        );
        out.insert(
            "too_short".into(),
            json!(format!(
                "under {LEAST_SECONDS} s, with no dialogue to clean"
            )),
        );
    }
    if sided > 0 {
        out.insert("left_with_music".into(), json!(sided));
        out.insert("why".into(), json!("they play one side of their source (left or right): cleaning makes one channel, which would bring back the side left out"));
    }
    Ok(Value::Object(out))
}

/// The old cleaned copy `from` gone for the new one `to`: everything that named it names the new one.
pub fn replace_cleaned(project: &mut Project, from: &str, to: &str) {
    for clip in &mut project.clips {
        match &mut clip.content {
            ClipContent::Audio { media, .. } | ClipContent::Video { media, .. }
                if media == from =>
            {
                to.clone_into(media);
            }
            ClipContent::Waveform {
                media: Some(media), ..
            } if media == from => {
                to.clone_into(media);
            }
            _ => {}
        }
    }
    project.media.retain(|one| one.id != from);
}

fn file_stem(name: &str) -> String {
    let stem = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && !extension.contains('/') => stem,
        _ => name,
    };
    stem.replace('/', "-")
}

/// One source's sounds in frames first–last cleaned, read afresh once it's this one's turn: seconds sent and sounds
/// moved.
async fn clean_source(
    app: &Arc<App>,
    id: &str,
    original_id: &str,
    key: &str,
    first: i64,
    last: i64,
) -> Result<(f64, usize), String> {
    let Some(live) = app.store.load(id).await else {
        return Ok((0.0, 0));
    };
    let project = live.project;
    let Some(original) = project.media(original_id).cloned() else {
        return Ok((0.0, 0));
    };
    let sounds: Vec<String> = sounds_to_clean(&project, first, last)
        .remove(original_id)
        .unwrap_or_default();
    let before = cleaned_of(&project, original_id).cloned();
    let had: Vec<Stretch> = before
        .as_ref()
        .and_then(cleaned_info)
        .map(|info| info.stretches)
        .unwrap_or_default();
    let wanted = merged(
        &sounds
            .iter()
            .filter_map(|clip| project.clip(clip))
            .map(|clip| {
                let (start, end) = played_in(&project, clip, first, last);
                (
                    (start - HANDLE).max(0.0),
                    (end + HANDLE).min(original.duration),
                )
            })
            .collect::<Vec<_>>(),
    );
    let need = missing(&wanted, &had);
    let mut paid_seconds = 0.0;
    let mut cleaned_id = before.as_ref().map(|media| media.id.clone());
    let mut stretches = had.clone();
    if !need.is_empty() {
        // Its words first: the cleaned file shares them, so nothing is heard twice.
        crate::captions_core::transcript_of(app, &original, Some(&project)).await?;
        let dir = app.store.cache_dir().join("music-removed").join(key);
        std::fs::create_dir_all(&dir).or_message()?;
        let input = removal_input(app, &original).await?;
        let sent = requests(&need, original.duration, MOST_SECONDS, LEAST_SECONDS)?;
        let mut pieces: Vec<(PathBuf, f64, f64)> = Vec::with_capacity(sent.len());
        for batch in sent.chunks(AT_ONCE) {
            let done = futures_util::future::join_all(
                batch
                    .iter()
                    .map(|piece| isolated_piece(app, &input, &dir, *piece)),
            )
            .await;
            for (piece, made) in batch.iter().zip(done) {
                let (file, seconds) = made?;
                paid_seconds += seconds;
                pieces.push((file, piece.0, piece.1));
            }
        }
        let folder = app.store.uploads_dir(id).join("music-removed");
        std::fs::create_dir_all(&folder).or_message()?;
        let out = folder.join(format!(
            "{} (music removed {}).flac",
            file_stem(&original.name),
            crate::files::now_ms()
        ));
        let base = match &before {
            Some(before) => Some(removal_input(app, before).await?),
            None => None,
        };
        build_file(
            app,
            base.as_ref(),
            &layout(&pieces, &had),
            original.duration,
            &out,
        )
        .await?;
        let real = std::fs::canonicalize(&out).unwrap_or_else(|_| out.clone());
        let words = app.media.paths(&real.to_string_lossy()).transcript;
        let _ = crate::files::ensure_parent(&words);
        std::fs::copy(app.media.paths(&original.path).transcript, &words)
            .map_err(|error| format!("the cleaned sound's words: {error}"))?;
        let (app_for, id_for, path) = (
            Arc::clone(app),
            id.to_owned(),
            out.to_string_lossy().into_owned(),
        );
        let imported = crate::blocking(move || {
            crate::import::import_paths(&app_for, &id_for, &[path], false, "voice")
        })
        .await??;
        cleaned_id = imported.added.first().cloned();
        if cleaned_id.is_none() {
            return Err(format!(
                "Couldn't bring in the cleaned sound: {}",
                imported.errors.join("; ")
            ));
        }
        let mut all = had.clone();
        all.extend(sent);
        stretches = merged(&all);
        let _ = std::fs::remove_dir_all(&dir);
    }
    let Some(new_id) = cleaned_id else {
        return Ok((paid_seconds, 0));
    };
    let before_id = before.map(|media| media.id);
    let (_, changed) = app
        .store
        .update(id, "agent", |draft| {
            let seams = before_id
                .as_deref()
                .and_then(|before| draft.media(before))
                .and_then(cleaned_info)
                .map(|info| info.seams)
                .unwrap_or_default();
            let Some(media) = draft.media_mut(&new_id) else {
                return Err("the cleaned sound went missing".to_owned());
            };
            media.markers.retain(|marker| marker.name != MARK);
            media.markers.push(cleaned_marker(&Cleaned {
                of: original_id.to_owned(),
                stretches: stretches.clone(),
                seams,
            }));
            if let Some(before) = before_id.as_deref() {
                if before != new_id {
                    replace_cleaned(draft, before, &new_id);
                }
            }
            Ok(move_to_cleaned(
                draft,
                &sounds,
                original_id,
                &new_id,
                &stretches,
                first,
                last,
            ))
        })
        .or_message()?;
    Ok((paid_seconds, changed))
}

/// A free id for a part cut off `id`: `<the take's first id>~<n>`.
fn part_id(project: &Project, id: &str) -> String {
    let take = id.split('~').next().unwrap_or(id);
    let mut n = 1;
    loop {
        let candidate = format!("{take}~{n}");
        let taken = project
            .clips
            .iter()
            .any(|clip| clip.id == candidate || clip.link.as_deref() == Some(&candidate))
            || project.tracks.iter().any(|track| track.id == candidate)
            || project.media.iter().any(|media| media.id == candidate);
        if !taken {
            return candidate;
        }
        n += 1;
    }
}

/// What a cut at `frame` through `clip` cuts: it, what's linked to it and what follows it, all crossing the frame.
fn cut_with(project: &Project, clip: &str, frame: i64) -> Vec<String> {
    let crosses = |one: &Clip| one.straddles(frame);
    let mut group: Vec<String> = Vec::new();
    if !project.clip(clip).is_some_and(crosses) {
        return group;
    }
    let mut stack = vec![clip.to_owned()];
    while let Some(at) = stack.pop() {
        if group.contains(&at) {
            continue;
        }
        let Some(one) = project.clip(&at) else {
            continue;
        };
        for other in &project.clips {
            if !crosses(other) || group.contains(&other.id) || other.id == at {
                continue;
            }
            let linked = one.link.is_some() && other.link == one.link;
            if linked || other.parent.as_deref() == Some(one.id.as_str()) {
                stack.push(other.id.clone());
            }
        }
        group.push(at);
    }
    group
}

/// When each word of a text clip appears (frames from its start), as the engine reads them.
fn word_times_of(clip: &Clip) -> Vec<f32> {
    let ClipContent::Text {
        text,
        word_times,
        animation,
        ..
    } = &clip.content
    else {
        return Vec::new();
    };
    let words = text.split_whitespace().count();
    (0..words.max(word_times.len()))
        .map(|index| {
            #[allow(clippy::cast_precision_loss)]
            word_times
                .get(index)
                .copied()
                .unwrap_or(index as f32 * animation.stagger.max(0.0))
        })
        .collect()
}

/// The razor at `frame` through a clip, whatever's linked to it and whatever follows it, as the timeline's split
/// does: each part after the cut follows the part it's on.
pub fn split_linked(project: &mut Project, id: &str, frame: i64) {
    let group = cut_with(project, id, frame);
    if group.is_empty() {
        return;
    }
    let rate = project.fps();
    let mut links: HashMap<String, String> = HashMap::new();
    let mut halves: HashMap<String, String> = HashMap::new();
    for part in group {
        let Some(mut right) = project.clip(&part).cloned() else {
            continue;
        };
        let offset = frame - right.start;
        right.id = part_id(project, &part);
        right.start = frame;
        right.duration -= offset;
        right.fade_in = 0;
        if let Some(link) = right.link.clone() {
            let fresh = match links.get(&link) {
                Some(fresh) => fresh.clone(),
                None => {
                    let fresh = project.fresh_id("l");
                    links.insert(link, fresh.clone());
                    fresh
                }
            };
            right.link = Some(fresh);
        }
        #[allow(clippy::cast_precision_loss)]
        let moved = offset as f64 / rate;
        let word_times = word_times_of(&right);
        match &mut right.content {
            ClipContent::Audio {
                crossfade,
                source_in,
                speed,
                ..
            } => {
                *crossfade = 0;
                *source_in += moved * *speed;
            }
            ClipContent::Video {
                source_in, speed, ..
            } => *source_in += moved * *speed,
            ClipContent::Text {
                animation,
                word_times: times,
                ..
            } => {
                if matches!(animation.preset, TextPreset::Words | TextPreset::Word) {
                    #[allow(clippy::cast_precision_loss)]
                    let by = offset as f32;
                    *times = word_times.iter().map(|time| time - by).collect();
                } else if animation.preset != TextPreset::None {
                    animation.preset = TextPreset::None;
                }
            }
            _ => {}
        }
        #[allow(clippy::cast_precision_loss)]
        let by = offset as f32;
        for keys in right.keyframes.values_mut() {
            for key in keys {
                key.frame -= by;
            }
        }
        if let Some(left) = project.clip_mut(&part) {
            left.duration = offset;
            left.fade_out = 0;
        }
        halves.insert(part, right.id.clone());
        project.clips.push(right);
    }
    for one in &mut project.clips {
        if let Some(parent) = &one.parent {
            if one.start >= frame {
                if let Some(half) = halves.get(parent) {
                    one.parent = Some(half.clone());
                }
            }
        }
    }
}

/// Whether `after` plays on from `before` in the same source (a split, not a real cut).
fn continues(project: &Project, before: &Clip, after: &Clip) -> bool {
    let (Some(b), Some(a)) = (audio_parts(before), audio_parts(after)) else {
        return false;
    };
    #[allow(clippy::float_cmp)]
    let same_speed = b.1 == a.1;
    if before.track != after.track || before.end() != after.start || !same_speed {
        return false;
    }
    (source_range(project, before).1 - a.0).abs() < 0.5 / project.fps()
}

/// What differs between the two halves of a split: everything else must match to join them.
const SEAM_FIELDS: [&str; 11] = [
    "id",
    "start",
    "duration",
    "link",
    "source_in",
    "fade_in",
    "fade_out",
    "keyframes",
    "room",
    "crossfade",
    "word_times",
];

fn playback(clip: &Clip) -> Value {
    let mut value = serde_json::to_value(clip).unwrap_or(Value::Null);
    if let Some(fields) = value.as_object_mut() {
        for field in SEAM_FIELDS {
            fields.remove(field);
        }
    }
    value
}

/// Whether `after` is the same take carrying on from `before`, nothing to tell them apart at the seam.
fn same_take(project: &Project, before: &Clip, after: &Clip) -> bool {
    if before.id.split('~').next() != after.id.split('~').next() {
        return false;
    }
    let mut entered = after.clone();
    if let (
        ClipContent::Text {
            animation: before_animation,
            ..
        },
        ClipContent::Text { animation, .. },
    ) = (&before.content, &mut entered.content)
    {
        if animation.preset == TextPreset::None
            && !matches!(
                before_animation.preset,
                TextPreset::Words | TextPreset::Word
            )
        {
            *animation = *before_animation;
        }
    }
    let same_kind =
        std::mem::discriminant(&before.content) == std::mem::discriminant(&after.content);
    if before.end() != after.start
        || before.fade_out != 0
        || after.fade_in != 0
        || !same_kind
        || playback(before) != playback(&entered)
    {
        return false;
    }
    if let (Some((before_in, before_speed)), Some((after_in, _))) =
        (before.source_timing(), after.source_timing())
    {
        #[allow(clippy::cast_precision_loss)]
        let played = before.duration as f64 / project.fps();
        if (before_in + played * before_speed - after_in).abs() >= 0.5 / project.fps() {
            return false;
        }
    }
    if crossfade_of(after) != 0 {
        return false;
    }
    if let (
        ClipContent::Text {
            animation,
            word_times: before_times,
            ..
        },
        ClipContent::Text {
            word_times: after_times,
            ..
        },
    ) = (&before.content, &after.content)
    {
        let words = matches!(animation.preset, TextPreset::Words | TextPreset::Word);
        if words {
            let (a, b) = (word_times_of(before), word_times_of(after));
            #[allow(clippy::cast_precision_loss)]
            let shift = before.duration as f32;
            let same =
                a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| (x - y - shift).abs() < 1e-6);
            if !same {
                return false;
            }
        } else if before_times != after_times {
            return false;
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let shift = before.duration as f32;
    let mut shifted = after.keyframes.clone();
    for keys in shifted.values_mut() {
        for key in keys {
            key.frame += shift;
        }
    }
    shifted == before.keyframes
}

/// `left` and `right`, butted at a cut, joined again with whatever's linked to each, when every pair is the same
/// take: the ids kept, or None if they differ.
fn join_across(project: &mut Project, left: &str, right: &str) -> Option<Vec<String>> {
    let left_clip = project.clip(left)?.clone();
    let right_clip = project.clip(right)?.clone();
    let lefts: Vec<Clip> = match &left_clip.link {
        None => vec![left_clip],
        Some(link) => project
            .clips
            .iter()
            .filter(|clip| clip.link.as_deref() == Some(link))
            .cloned()
            .collect(),
    };
    let rights: Vec<Clip> = match &right_clip.link {
        None => vec![right_clip],
        Some(link) => project
            .clips
            .iter()
            .filter(|clip| clip.link.as_deref() == Some(link))
            .cloned()
            .collect(),
    };
    if lefts.len() != rights.len() {
        return None;
    }
    let mut pairs: Vec<(Clip, Clip)> = Vec::new();
    for one in lefts {
        let other = rights
            .iter()
            .find(|other| other.track == one.track)?
            .clone();
        if !same_take(project, &one, &other) {
            return None;
        }
        pairs.push((one, other));
    }
    let mut gone: HashMap<String, String> = HashMap::new();
    for (one, other) in &pairs {
        if let Some(kept) = project.clip_mut(&one.id) {
            kept.duration += other.duration;
            kept.fade_out = other.fade_out;
        }
        gone.insert(other.id.clone(), one.id.clone());
    }
    project.clips.retain(|clip| !gone.contains_key(&clip.id));
    for clip in &mut project.clips {
        if let Some(parent) = &clip.parent {
            if let Some(kept) = gone.get(parent) {
                clip.parent = Some(kept.clone());
            }
        }
    }
    Some(gone.into_values().collect())
}

/// The cut at `frame` taken out again where picture and sound both carry straight on.
fn rejoin_at(project: &mut Project, frame: i64) {
    let rights: Vec<String> = project
        .clips
        .iter()
        .filter(|clip| clip.is_audio() && clip.start == frame)
        .map(|clip| clip.id.clone())
        .collect();
    for right_id in rights {
        let Some(track) = project.clip(&right_id).map(|clip| clip.track.clone()) else {
            continue;
        };
        let Some(left) = audio_at(project, &track, |clip| clip.end() == frame) else {
            continue;
        };
        if let Some(kept) = join_across(project, &left, &right_id) {
            rejoin_followers(project, frame, &kept.into_iter().collect());
        }
    }
}

/// What follows rejoined footage, cut at `frame` with it, joined again where nothing tells the parts apart.
fn rejoin_followers(project: &mut Project, frame: i64, parents: &HashSet<String>) {
    let mut joined: HashSet<String> = HashSet::new();
    let rights: Vec<String> = project
        .clips
        .iter()
        .filter(|clip| {
            clip.start == frame
                && clip
                    .parent
                    .as_ref()
                    .is_some_and(|parent| parents.contains(parent))
        })
        .map(|clip| clip.id.clone())
        .collect();
    for right_id in rights {
        let Some((track, parent)) = project
            .clip(&right_id)
            .map(|clip| (clip.track.clone(), clip.parent.clone()))
        else {
            continue;
        };
        let Some(left) = project
            .clips
            .iter()
            .find(|clip| {
                clip.id != right_id
                    && clip.track == track
                    && clip.end() == frame
                    && clip.parent == parent
            })
            .map(|clip| clip.id.clone())
        else {
            continue;
        };
        joined.extend(join_across(project, &left, &right_id).unwrap_or_default());
    }
    if !joined.is_empty() {
        rejoin_followers(project, frame, &joined);
    }
}

fn original_of_piece(project: &Project, clip: &Clip) -> Option<String> {
    if !is_original_piece(clip) {
        return None;
    }
    let media = clip.audio_id()?;
    cleaned_of(project, media).map(|cleaned| cleaned.id.clone())
}

fn set_seams(project: &mut Project, media: &str, seams: BTreeMap<String, i64>) {
    let Some(media) = project.media_mut(media) else {
        return;
    };
    let Some(mut info) = cleaned_info(media) else {
        return;
    };
    info.seams = seams;
    let marker = cleaned_marker(&info);
    for one in &mut media.markers {
        if one.name == MARK {
            *one = marker.clone();
        }
    }
}

fn is_cleaned_media(project: &Project, clip: &Clip) -> bool {
    clip.audio_id()
        .and_then(|id| project.media(id))
        .is_some_and(|media| cleaned_info(media).is_some())
}

/// What bring_back_sound did.
#[derive(Clone, Debug, PartialEq)]
pub struct BroughtBack {
    pub pieces: usize,
    pub undone: usize,
    pub from: i64,
    pub to: i64,
}

/// Frames from–to play the original sound, crossfading in and out over `fade` frames. Any brought-back piece touching
/// that span is replaced by it; `undo`: the span goes back to the cleaned sound.
pub fn apply_bring_back(
    project: &mut Project,
    asked: i64,
    until: i64,
    fade: i64,
    undo: bool,
) -> Result<BroughtBack, String> {
    crate::reject_if(until <= asked, "end must be after start")?;
    let snapshot = project.clone();
    let cleaned_sound = |clip: &Clip| {
        clip.is_audio()
            && (is_cleaned_media(&snapshot, clip) || original_of_piece(&snapshot, clip).is_some())
    };
    let from = if undo {
        asked
    } else {
        out_of_fades(&snapshot, asked, Side::Start, &cleaned_sound)
    };
    let to = if undo {
        until
    } else {
        out_of_fades(&snapshot, until, Side::End, &cleaned_sound)
    };
    let mut undone = 0;
    let mut seams: Vec<i64> = Vec::new();
    let pieces: Vec<String> = project
        .clips
        .iter()
        .filter(|clip| {
            clip.is_audio() && clip.overlaps(from, to) && original_of_piece(project, clip).is_some()
        })
        .map(|clip| clip.id.clone())
        .collect();
    for piece in pieces {
        let Some(clip) = project.clip(&piece).cloned() else {
            continue;
        };
        let Some(cleaned) = original_of_piece(project, &clip) else {
            continue;
        };
        seams.extend([clip.start, clip.end()]);
        let mut kept = project
            .media(&cleaned)
            .and_then(cleaned_info)
            .map(|info| info.seams)
            .unwrap_or_default();
        let after = audio_at(project, &clip.track, |one| {
            one.start == clip.end() && one.audio_id() == Some(cleaned.as_str())
        });
        for id in after.iter().chain([&piece]) {
            if let Some(one) = project.clip_mut(id) {
                let value = kept.remove(&one.id).unwrap_or(0);
                set_crossfade(one, value);
            }
        }
        set_seams(project, &cleaned, kept);
        if let Some(one) = project.clip_mut(&piece) {
            set_media(one, &cleaned);
            one.name = without_label(one.name.as_deref());
        }
        undone += 1;
    }
    seams.sort_unstable();
    seams.dedup();
    for seam in seams {
        rejoin_at(project, seam);
    }
    if undo {
        return Ok(BroughtBack {
            pieces: 0,
            undone,
            from,
            to,
        });
    }
    let targets: Vec<(String, String, String)> = project
        .clips
        .iter()
        .filter(|clip| {
            clip.is_audio() && clip.overlaps(from, to) && is_cleaned_media(project, clip)
        })
        .map(|clip| {
            (
                clip.id.clone(),
                clip.track.clone(),
                clip.audio_id().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    if targets.is_empty() {
        return Err("no cleaned sound plays there: remove_music first, or that moment is already the original".to_owned());
    }
    for (id, track, media) in targets {
        split_linked(project, &id, from);
        let inside = match project.clip(&id) {
            Some(clip) if clip.start >= from => Some(id.clone()),
            _ => project
                .clips
                .iter()
                .find(|one| {
                    one.is_audio()
                        && one.track == track
                        && one.start == from
                        && one.audio_id() == Some(media.as_str())
                })
                .map(|one| one.id.clone()),
        };
        if let Some(inside) = inside {
            split_linked(project, &inside, to);
        }
    }
    let middles: Vec<String> = project
        .clips
        .iter()
        .filter(|clip| {
            clip.is_audio()
                && clip.start >= from
                && clip.end() <= to
                && is_cleaned_media(project, clip)
        })
        .map(|clip| clip.id.clone())
        .collect();
    for middle in &middles {
        let Some(clip) = project.clip(middle).cloned() else {
            continue;
        };
        let cleaned_id = clip.audio_id().unwrap_or_default().to_owned();
        let Some(info) = project.media(&cleaned_id).and_then(cleaned_info) else {
            continue;
        };
        let before = audio_at(project, &clip.track, |one| {
            one.end() == clip.start
                && one.audio_id() == Some(cleaned_id.as_str())
                && continues(project, one, &clip)
        });
        let after = audio_at(project, &clip.track, |one| {
            one.start == clip.end() && one.audio_id() == Some(cleaned_id.as_str())
        })
        .and_then(|after| project.clip(&after).cloned());
        let mut kept = info.seams.clone();
        let own_fade = crossfade_of(&clip);
        kept.entry(clip.id.clone()).or_insert(own_fade);
        if let Some(one) = project.clip_mut(middle) {
            set_media(one, &info.of);
            one.name = Some(match &one.name {
                None => ORIGINAL_SOUND.to_owned(),
                Some(name) => format!("{ORIGINAL_SOUND} · {name}"),
            });
            set_crossfade(
                one,
                if before.is_none() {
                    own_fade
                } else {
                    fade.max(own_fade)
                },
            );
        }
        if let Some(after) = after {
            let after_fade = crossfade_of(&after);
            let carries = continues(project, &clip, &after);
            kept.entry(after.id.clone()).or_insert(after_fade);
            if let Some(one) = project.clip_mut(&after.id) {
                set_crossfade(
                    one,
                    if carries {
                        fade.max(after_fade)
                    } else {
                        after_fade
                    },
                );
            }
        }
        set_seams(project, &cleaned_id, kept);
    }
    Ok(BroughtBack {
        pieces: middles.len(),
        undone,
        from,
        to,
    })
}

/// Whether a clip's look is shaped over its whole length, so no cut through it leaves it as it was.
fn shaped_over_its_length(clip: &Clip) -> bool {
    let ClipContent::Adjustment { shake, .. } = &clip.content else {
        return false;
    };
    if shake.is_off() {
        return false;
    }
    let resolved = shake.resolved();
    let mut amounts = vec![resolved.amount];
    amounts.extend(
        clip.keyframes
            .get("shake")
            .into_iter()
            .flatten()
            .map(|key| key.value),
    );
    let drop = resolved.motion == edit_core::ShakeMotion::Drop;
    let moves = if drop {
        amounts.iter().any(|one| *one != 0.0)
    } else {
        amounts.iter().any(|one| *one > 0.0)
    };
    if !moves && resolved.rotation.abs() <= 0.0 {
        return false;
    }
    resolved.envelope != edit_core::ShakeEnvelope::Steady || drop
}

/// Which edge of a span a frame is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Start,
    End,
}

/// `frame` moved out of anything a cut there would change, the span made wider: a fade or a clip shaped over its
/// length. Only what's cut counts: the sounds `cuts` picks crossing the frame, and what's linked to them or follows
/// them. Each move is outward to a clip's edge, so it ends.
pub fn out_of_fades(
    project: &Project,
    frame: i64,
    side: Side,
    cuts: &dyn Fn(&Clip) -> bool,
) -> i64 {
    let mut at = frame;
    for _ in 0..=project.clips.len() * 2 + 2 {
        let cut: Vec<&Clip> = project
            .clips
            .iter()
            .filter(|clip| cuts(clip))
            .flat_map(|clip| cut_with(project, &clip.id, at))
            .filter_map(|id| project.clip(&id))
            .collect();
        if let Some(shaped) = cut.iter().find(|clip| shaped_over_its_length(clip)) {
            at = match side {
                Side::Start => shaped.start,
                Side::End => shaped.end(),
            };
            continue;
        }
        let Some(clip) = cut.iter().find(|one| {
            (one.start < at && at < one.start + one.fade_in)
                || (one.end() - one.fade_out < at && at < one.end())
        }) else {
            return at;
        };
        let in_fade_in = clip.start < at && at < clip.start + clip.fade_in;
        at = match (in_fade_in, side) {
            (true, Side::Start) => clip.start,
            (true, Side::End) => clip.start + clip.fade_in,
            (false, Side::Start) => clip.end() - clip.fade_out,
            (false, Side::End) => clip.end(),
        };
    }
    at
}

/// `time` (a source second) moved out of any word it falls in, earlier for a start and later for an end.
pub fn off_word(words: &[Word], time: f64, side: Side) -> f64 {
    let mut at = time;
    for _ in 0..=words.len() {
        let word = words
            .iter()
            .find(|one| one.start < at && at < one.end)
            .or_else(|| {
                words
                    .iter()
                    .find(|one| one.start - WORD_GUARD < at && at < one.end + WORD_GUARD)
            });
        let Some(word) = word else {
            return at;
        };
        let moved = match side {
            Side::Start => word.start - WORD_GUARD,
            Side::End => word.end + WORD_GUARD,
        };
        #[allow(clippy::float_cmp)]
        if moved == at {
            return at;
        }
        at = moved;
    }
    at
}

fn edge_off_word(app: &App, project: &Project, frame: i64, side: Side) -> i64 {
    let Some(clip) = project.clips.iter().find(|one| {
        one.is_audio()
            && one.start <= frame
            && one.end() >= frame
            && (is_cleaned_media(project, one) || is_original_piece(one))
    }) else {
        return frame;
    };
    let Some(media) = clip.audio_id().and_then(|id| project.media(id)) else {
        return frame;
    };
    let words = crate::captions_core::cached_transcript(app, media)
        .map(|transcript| transcript.words)
        .unwrap_or_default();
    let rate = project.fps();
    let (source_in, speed, _, _) = audio_parts(clip).unwrap_or((0.0, 1.0, 0, None));
    #[allow(clippy::cast_precision_loss)]
    let source = source_in + ((frame - clip.start) as f64 / rate) * speed;
    let moved = off_word(&words, source, side);
    #[allow(clippy::cast_precision_loss)]
    let out = clip.start as f64 + ((moved - source_in) / speed) * rate;
    #[allow(clippy::cast_possible_truncation)]
    match side {
        Side::Start => clip.start.max(out.floor() as i64),
        Side::End => clip.end().min(out.ceil() as i64),
    }
}

/// A seconds argument: none, or seconds on the timeline.
pub fn seconds_arg(value: Option<&Value>, name: &str) -> Result<Option<f64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .map(Some)
            .ok_or_else(|| format!("{name} is seconds on the timeline")),
    }
}

/// The agent's `remove_music`.
pub async fn remove_music_tool(call: ToolCall) -> Answer {
    let from = seconds_arg(call.args.get("start"), "start")?;
    let to = seconds_arg(call.args.get("end"), "end")?;
    let began = std::time::Instant::now();
    let done = remove_music(&call.app, &call.project, from, to).await;
    diag::info!(
        "music",
        "remove music {} in {} ms",
        if done.is_ok() { "done" } else { "failed" },
        began.elapsed().as_millis()
    );
    Ok(text(crate::mcp::stable_stringify(&done?)))
}

/// The agent's `bring_back_sound`.
pub async fn bring_back_sound(call: ToolCall) -> Answer {
    let start = seconds_arg(call.args.get("start"), "start")?;
    let end = seconds_arg(call.args.get("end"), "end")?;
    let (Some(start), Some(end)) = (start, end) else {
        return Err("start and end are required (seconds on the timeline)".into());
    };
    let fade_seconds = seconds_arg(call.args.get("fade"), "fade")?;
    let undo = call.flag("undo") == Some(true);
    let live = call.app.store.require(&call.project).await?;
    let rate = live.project.fps();
    #[allow(clippy::cast_possible_truncation)]
    let (start_frame, end_frame) = ((start * rate).round() as i64, (end * rate).round() as i64);
    let from = if undo {
        start_frame
    } else {
        edge_off_word(&call.app, &live.project, start_frame, Side::Start)
    };
    let to = if undo {
        end_frame
    } else {
        edge_off_word(&call.app, &live.project, end_frame, Side::End)
    };
    #[allow(clippy::cast_possible_truncation)]
    let fade = fade_seconds.map_or(FADE_FRAMES, |seconds| {
        (seconds * rate).round().max(2.0) as i64
    });
    let (saved, done) = save(&call, |project| {
        apply_bring_back(project, from, to, fade, undo)
    })?;
    #[allow(clippy::cast_precision_loss)]
    let answer = json!({
        "pieces": done.pieces,
        "undone": done.undone,
        "start": done.from as f64 / rate,
        "end": done.to as f64 / rate,
        "fade_frames": fade,
        "rev": saved.rev,
    });
    Ok(text(crate::mcp::stable_stringify(&answer)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_removal_follows_the_current_mix_and_keeps_one_sided_sound() {
        let mut project:Project=serde_json::from_value(json!({
            "id":"p","version":1,"name":"mix","next_id":12,"settings":{"width":1280,"height":720,"fps":30},
            "tracks":[{"id":"a","kind":"audio"},{"id":"b","kind":"audio","muted":true}],
            "media":[
                {"id":"cam","kind":"video","name":"cam","path":"/c","has_audio":true,"duration":60.0},
                {"id":"copy","kind":"audio","name":"clean","path":"/s","has_audio":true,"duration":60.0},
                {"id":"v","kind":"audio","name":"take - Cut-in 1","path":"/n","has_audio":true,"duration":60.0}
            ],
            "clips":[
                {"id":"live","type":"audio","start":0,"duration":30,"media":"cam","track":"a"},
                {"id":"clean","type":"audio","start":30,"duration":30,"media":"copy","track":"a"},
                {"id":"left","type":"audio","start":30,"duration":30,"media":"cam","track":"a","channel":"left","name":"Original sound"},
                {"id":"kept","type":"audio","start":30,"duration":30,"media":"cam","track":"a","name":"Original sound · radio"},
                {"id":"off","type":"audio","start":30,"duration":30,"media":"cam","track":"b"},
                {"id":"take","type":"audio","start":30,"duration":30,"media":"v","track":"a"},
                {"id":"script","type":"audio","start":30,"duration":30,"media":"cam","track":"a"}
            ],
            "script":{"blocks":[{"kind":"narration","text":"line","voiceover":"script"}]}
        })).unwrap();
        project
            .media_mut("copy")
            .unwrap()
            .markers
            .push(cleaned_marker(&Cleaned {
                of: "cam".to_owned(),
                stretches: vec![(0., 1.)],
                seams: BTreeMap::new(),
            }));
        // Both direct lookups and larger, indexed projects use the first file.
        for _ in 0..2 {
            let (groups, sided) = Sounds::new(&project).select(0, 60);
            assert_eq!(sided, 1);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups["cam"], ["live", "clean"]);
            assert_eq!(sounds_to_clean(&project, 30, 60)["cam"], ["clean"]);
            assert_eq!(one_sided_in(&project, 0, 30), 0);
            let mut duplicate = project.media("copy").unwrap().clone();
            duplicate.markers.clear();
            project.media.extend(vec![duplicate; 6]);
        }
        project.script = None;
        project.media_mut("copy").unwrap().markers.clear();
        let groups = sounds_to_clean(&project, 30, 60);
        assert_eq!(groups["cam"], ["script"]);
        assert_eq!(groups["copy"], ["clean"]);
    }

    #[test]
    fn requests_are_at_least_five_seconds_and_at_most_nine_minutes() {
        assert_eq!(
            requests(&[(10.0, 11.0)], 100.0, MOST_SECONDS, LEAST_SECONDS).unwrap_or_default(),
            vec![(8.0, 13.0)]
        );
        let long =
            requests(&[(0.0, 1000.0)], 1000.0, MOST_SECONDS, LEAST_SECONDS).unwrap_or_default();
        assert_eq!(long.len(), 2);
        assert!((long[0].1 - 500.0).abs() < 1e-9);
        assert!(requests(&[(0.0, 1.0)], 3.0, MOST_SECONDS, LEAST_SECONDS).is_err());
    }

    #[test]
    fn a_new_piece_is_laid_only_where_nothing_was_cleaned() {
        let laid = layout(&[(PathBuf::from("a.mp3"), 0.0, 10.0)], &[(2.0, 4.0)]);
        assert_eq!(laid.len(), 2);
        assert_eq!((laid[1].from, laid[1].to, laid[1].at), (4.0, 10.0, 4.0));
    }

    #[test]
    fn edges_move_off_words() {
        let words = vec![Word::new("hello", 1.0, 1.5)];
        assert!((off_word(&words, 1.2, Side::Start) - 0.96).abs() < 1e-9);
        assert!((off_word(&words, 1.2, Side::End) - 1.54).abs() < 1e-9);
        assert!((off_word(&words, 3.0, Side::End) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn the_marker_says_what_was_cleaned_and_its_seams() {
        let info = Cleaned {
            of: "m1".into(),
            stretches: vec![(0.0, 5.5)],
            seams: BTreeMap::from([("c2".to_owned(), 6)]),
        };
        let marker = cleaned_marker(&info);
        let media: Media = serde_json::from_value(json!({
            "id": "m2", "name": "x", "path": "/x", "kind": "audio", "duration": 10, "width": 0, "height": 0,
            "fps": 0, "has_audio": true, "markers": [marker],
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(cleaned_info(&media), Some(info));
        let mut old = media;
        let mut note: Value = serde_json::from_str(&old.markers[0].note).unwrap();
        note["seams"] = json!({"kept":5.6, "bad": "6"});
        old.markers[0].note = note.to_string();
        assert_eq!(
            cleaned_info(&old).unwrap().seams,
            BTreeMap::from([("kept".to_owned(), 6)])
        );
        note["seams"] = Value::Null;
        old.markers[0].note = note.to_string();
        let legacy = cleaned_info(&old).unwrap();
        assert!(legacy.seams.is_empty());
        assert!(!cleaned_marker(&legacy).note.contains("seams"));
        note["stretches"] = json!([[5., 1.]]);
        old.markers[0].note = note.to_string();
        assert!(cleaned_info(&old).is_none());
    }
}
