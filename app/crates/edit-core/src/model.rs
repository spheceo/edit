use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const PROJECT_VERSION: u32 = 1;

/// A whole edit. Times on the timeline are integer frames at `settings.fps`;
/// source offsets are seconds because sources keep their own frame rates.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Project {
    pub version: u32,
    pub id: String,
    pub name: String,
    /// The kind of video: which teaching the agent gets.
    #[serde(default, deserialize_with = "style_or_bodycam")]
    pub style: Style,
    pub settings: Settings,
    #[serde(default)]
    pub media: Vec<Media>,
    /// Video tracks composite in list order (first = bottom). Audio tracks mix.
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub clips: Vec<Clip>,
    #[serde(default)]
    pub next_id: u64,
    /// The script the edit follows (e.g. imported from a Google Doc).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub script: Option<Script>,
    /// In point (I): the first frame of the span that export renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub mark_in: Option<i64>,
    /// Out point (O): the last frame of that span (shown, inclusive); playback stops on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub mark_out: Option<i64>,
    /// A subtitled video's stretches and what each is (footage to subtitle,
    /// picture already subtitled, narration…): sorted, never overlapping.
    /// Empty: all of it is footage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<Segment>,
    /// The last whole export of a subtitled video, uploaded to the team's
    /// "Subtitles" folder on Google Drive. Cleared when the file is gone from Drive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub drive: Option<DriveFile>,
    /// Moments marked on the timeline itself (frames): what happens there
    /// ("photo lands", "door slam"), for lining sounds up on. A moment of a
    /// source goes on its media instead (`Media::markers`), so it moves with
    /// every clip that shows it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<TimelineMarker>,
    /// Stretches marked to export (`Range`), in order, never overlapping.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<Range>,
    /// Who speaks in it: each person's words on screen (subtitles, their
    /// label, intro captions, quotes) are text clips naming them by
    /// `Clip::person`, all in the person's one colour (`validate` holds every
    /// writer to it). Made by the subtitlers and kept by `people` in the
    /// server; empty for projects from before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<Person>,
    /// Who started it: the signed-in account at creation, never changed after.
    /// None for projects from before (and ones made signed out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub created_by: Option<Creator>,
    /// "dev" for a test project: one a coding agent, a script or a trial made
    /// (any project not started from Home's New project by a person), hidden
    /// on Home everywhere; None for real projects (and ones from before).
    /// Promoting it clears it. The server keeps it: a save never changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub origin: Option<String>,
    /// A test project brought forth on Home when asked for (Sphe, Nov 14:
    /// "I can ask you in the backend to just bring that project forth"):
    /// shown, still marked Test. False for every other one, hidden.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
    /// A note someone left on it from Home's ⋯ ("goes on Sam's channel"):
    /// the team's, shown beside its name on Home. None when there's none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub note: Option<String>,
    /// The channel this edit belongs to (a key of mamagi's channels): its
    /// agent is taught that channel's edit lane (`<channel>--edit`), and how
    /// its videos are made comes from the channel. None for an older project
    /// awaiting first-open preparation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub channel: Option<String>,
    /// Whether it's a compilation (several cases), when it isn't what its
    /// channel's videos usually are; None: as its channel says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub compilation: Option<bool>,
    /// How its subtitles and intro captions look, as its channel's taught
    /// style asks: "in_video" (white Gabarito Bold, a soft shadow falling
    /// down, no box or label; the intro's words in each speaker's colour).
    /// None: the house look (words in a box, the speaker's label above).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub subtitle_look: Option<String>,
    /// Its channel's removal doesn't start by itself here. Set when an edit
    /// made the old way is moved onto a channel (Sphe, Nov 21: the move
    /// changes nothing in the video, and blurring it unasked would), and kept
    /// in the project so it holds on every computer that opens it. Nothing
    /// reads it since the removal Edit had went (Dec 2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removal_held: bool,
    /// Its footage is local while it's in work (Nov 22): each source one
    /// plain file on the computer working on it (the original, and one
    /// working copy where the original is slow to jump in), the cloud
    /// keeping the originals and the working copies for other computers.
    /// Chosen once, at its first import, and never changed after, so it
    /// never changes path mid-life; false for every project from before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_media: bool,
    /// The edit in other languages (Dec 9, Sphe: "ONE project… when we select
    /// to export it in other languages it allows us to do that"), by language
    /// code ("es", "de"). One timeline for all of them: each language changes
    /// only what a clip says (its words, a voice-over's take), never when or
    /// where it is, so a revision to the edit is a revision to every language.
    /// The server's languages.ts makes them; `inLanguage` (@edit/types) plays
    /// and exports one. The edit itself is in English.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub languages: BTreeMap<String, Language>,
}

/// The edit in one other language (`Project::languages`): what each clip says
/// in it, by clip id. A clip with none is the same in every language (footage,
/// music, a name).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Language {
    #[serde(default)]
    pub clips: BTreeMap<String, InLanguage>,
}

/// One clip in another language: only what differs from the edit's own.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct InLanguage {
    /// A text clip's words, or what a voice-over's take says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub text: Option<String>,
    /// A text clip's speaker label ("Officer:").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub label: Option<String>,
    /// A `words` caption's times for these words (frames from the clip's start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub word_times: Option<Vec<f32>>,
    /// A voice-over's take in this language, and the speed that fits it in the clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub media: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub speed: Option<f64>,
    /// A left- or right-aligned text's move along x (px), so its words start
    /// (or end) where the edit's own did: a line of typed notes is placed by
    /// its middle, and its translation is longer or shorter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub shift: Option<f64>,
    /// What the clip said when this was made (its text and label, or its
    /// take's media id): once the clip's own changes, this is out of date and
    /// is made again.
    #[serde(default)]
    pub from: String,
    /// Changed by hand in this language (a note on the Spanish only): kept
    /// as it is until the clip's own words change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
}

/// The account that started a project (accounts.spheceo.com).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Creator {
    /// The account's id (the token's `sub`).
    pub sub: String,
    pub name: String,
    /// Their Google photo's address; shown through the server (`/api/avatar`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub picture: Option<String>,
}

/// Someone whose words are on screen.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Person {
    /// Stable within the project ("p1"): clips name them by it.
    pub id: String,
    /// Who they are, as the footage's transcripts name them ("Lauren Wambles (Suspect)").
    pub name: String,
    /// Their subtitles' label as shown ("Lauren:"); empty when their subtitles carry none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// officer, leader, suspect, victim, witness…; "other" when unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// Their one colour, "#rrggbb": by their role (the team's code); white or a near-white grey only for a bystander, a witness or a narrator.
    pub color: String,
    /// Their colour was picked for them (a channel whose officers are blue), so it stays whatever their role's is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chosen: bool,
    /// The transcripts' names their words came from ("Agent", "Travis Lawson (Agent)").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

/// "#rrggbb" as bytes.
pub fn parse_hex(color: &str) -> Option<[u8; 3]> {
    let digits = color.strip_prefix('#')?.as_bytes();
    if digits.len() != 6 {
        return None;
    }
    let nibble = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
    let byte = |at: usize| Some(nibble(*digits.get(at)?)? * 16 + nibble(*digits.get(at + 1)?)?);
    Some([byte(0)?, byte(2)?, byte(4)?])
}

impl Rgba {
    /// Its colour as "#rrggbb" bytes (alpha aside): channels clamped and rounded.
    pub fn bytes(&self) -> [u8; 3] {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [byte(self.0[0]), byte(self.0[1]), byte(self.0[2])]
    }
}

/// White or a near-white grey (CIELAB lightness over 85, chroma under 15):
/// never a person's colour, since the words they say are white.
pub fn whitish(color: [u8; 3]) -> bool {
    let channel = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v > 0.04045 {
            ((v + 0.055) / 1.055).powf(2.4)
        } else {
            v / 12.92
        }
    };
    let [r, g, b] = color.map(channel);
    let f = |t: f64| {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    let x = f((r * 0.4124 + g * 0.3576 + b * 0.1805) / 0.95047);
    let y = f(r * 0.2126 + g * 0.7152 + b * 0.0722);
    let z = f((r * 0.0193 + g * 0.1192 + b * 0.9505) / 1.08883);
    let (l, a, bb) = (116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z));
    l > 85.0 && (a * a + bb * bb).sqrt() < 15.0
}

/// A stretch of the edit marked to export on its own, or with the others
/// joined (Sphe, Nov 12: "go to all of the cut-ins and set all the in and out
/// points for me"): frames `[start, end)`, and what it is ("Cut-in 12").
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Range {
    pub start: i64,
    pub end: i64,
    #[serde(default)]
    pub name: String,
}

/// A marked moment on the timeline.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TimelineMarker {
    pub frame: i64,
    #[serde(default)]
    pub name: String,
    /// What it's for, for people (and agents) reading it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// The kind of video a project is. Each gets its own teaching for the agent
/// (`apps/server/src/styles.ts`); projects from before styles are bodycam.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum Style {
    #[default]
    Bodycam,
    Interrogation,
    Courtroom,
    // Stored in existing projects. No longer offered when creating an edit.
    Shorts,
}

impl Style {
    pub const ALL: [Style; 4] = [
        Style::Bodycam,
        Style::Interrogation,
        Style::Courtroom,
        Style::Shorts,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Style::Bodycam => "bodycam",
            Style::Interrogation => "interrogation",
            Style::Courtroom => "courtroom",
            Style::Shorts => "shorts",
        }
    }

    /// The style called `name`, if Edit still has it.
    pub fn named(name: &str) -> Option<Style> {
        Style::ALL.into_iter().find(|style| style.name() == name)
    }
}

/// A project's style as stored, where a style Edit no longer has (one retired since the project was saved) reads as
/// bodycam, the default, so the project still opens; asking for an unknown style anywhere else is still refused.
fn style_or_bodycam<'de, D: serde::Deserializer<'de>>(given: D) -> Result<Style, D::Error> {
    let name = Option::<String>::deserialize(given)?;
    Ok(name.as_deref().and_then(Style::named).unwrap_or_default())
}

/// A file on Google Drive.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DriveFile {
    pub file_id: String,
    /// Where it opens: `https://drive.google.com/file/d/<file_id>/view`.
    pub url: String,
    pub name: String,
    pub uploaded_ms: u64,
}

/// A stretch of a subtitled video (frames, `end` exclusive).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Segment {
    pub start: i64,
    pub end: i64,
    pub kind: SegmentKind,
    /// What's in it ("cold open", "map of the bank"), for people reading it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    /// Footage that gets subtitles.
    Footage,
    /// The picture already has subtitles burned in (an intro made before).
    Captioned,
    /// The narrator (a voice-over, never subtitled).
    Narration,
    /// Anything else not to subtitle: title cards, maps, music.
    Other,
}

impl SegmentKind {
    pub fn label(self) -> &'static str {
        match self {
            SegmentKind::Footage => "Footage",
            SegmentKind::Captioned => "Already subtitled",
            SegmentKind::Narration => "Narration",
            SegmentKind::Other => "Not subtitled",
        }
    }
}

/// A script: footage ranges and the narration between them, in order.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Script {
    /// Where it came from (a Google Doc link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub source: Option<String>,
    #[serde(default)]
    pub blocks: Vec<ScriptBlock>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScriptBlock {
    /// A range of linked footage, in seconds of that file.
    Footage {
        /// The link as written (a Google Drive file or a YouTube video).
        url: String,
        /// The source (Drive id, `youtube:<video id>`, or `sha256:<hash>` for a shared master).
        file: String,
        start: f64,
        end: f64,
        /// The range as the script wrote it ("01:31 - 01:37").
        label: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
        /// The producer's comments from Script mode: what the editor does at
        /// this block, each on the words it's about.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        comments: Vec<ScriptComment>,
        /// The media this range plays from, once downloaded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        media: Option<String>,
        /// Seconds into the file where `media` begins, when it's an excerpt of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        media_start: Option<f64>,
        /// The range's first and last spoken words, from the Doc's "word....word" comment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        words: Option<[String; 2]>,
        /// Where the range really plays (seconds of the file): just before its
        /// first word and just after its last, as the transcript times them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        cut: Option<[f64; 2]>,
        /// The clip that plays it on the timeline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        clip: Option<String>,
        /// The script clip it came from (Script mode's clip id): the link that
        /// keeps a script and its edit in step both ways (script_sync.ts).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        origin: Option<String>,
    },
    /// Words between footage: shown as a cut-in card until there's a voice-over.
    Narration {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
        /// The producer's comments from Script mode: what the editor does at
        /// this block, each on the words it's about.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        comments: Vec<ScriptComment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        clip: Option<String>,
        /// The voice-over clip reading it, once placed: it stands in for the
        /// card once the card is gone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        voiceover: Option<String>,
        /// The script clip it came from (Script mode's clip id): the link that
        /// keeps a script and its edit in step both ways (script_sync.ts).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        origin: Option<String>,
    },
}

impl ScriptBlock {
    pub fn notes(&self) -> &[String] {
        match self {
            Self::Footage { notes, .. } | Self::Narration { notes, .. } => notes,
        }
    }

    pub fn notes_mut(&mut self) -> &mut Vec<String> {
        match self {
            Self::Footage { notes, .. } | Self::Narration { notes, .. } => notes,
        }
    }

    /// The timeline clip recorded at placement, even if the editor later removed it.
    pub fn clip_id(&self) -> Option<&str> {
        match self {
            Self::Footage { clip, .. } | Self::Narration { clip, .. } => clip.as_deref(),
        }
    }
}

/// A comment the producer left on a script block for the editor (Script
/// mode's comments, kept in step with the script): what to do there.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ScriptComment {
    /// Script mode's id for it.
    pub id: String,
    pub text: String,
    /// The words it's on: the narration's for a cut-in, the footage's spoken
    /// words for a range. None is the whole block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub on: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// The NTSC rate near `fps`: ×1000/1001 (24 → 23.976, 30 → 29.97), the
    /// rate of footage shot that way, so its every frame is shown once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ntsc: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 30,
            ntsc: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    Audio,
    Image,
}

/// A box burned into a media file is hidden at the source, before every clip
/// of it is cropped, zoomed, reframed, rendered into an effect's input or
/// grabbed as a still (#182). The box is a share of the source picture from
/// its top left, so it is the same on the original and every proxy; radius,
/// feather and mosaic are source pixels, as [`Blur`]'s are project pixels.
/// `from`/`to` are optional source seconds (absent: the whole file).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MediaMask {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub radius: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub feather: f32,
    #[serde(default, skip_serializing_if = "BlurShape::is_ellipse")]
    pub shape: BlurShape,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub mosaic: f32,
    #[serde(default, skip_serializing_if = "BlurStyle::is_gaussian")]
    pub style: BlurStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub purpose: Option<BlurPurpose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub from: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub to: Option<f64>,
}

impl MediaMask {
    /// Whether it hides the source at `time` seconds.
    pub fn active_at(&self, time: f64) -> bool {
        self.from.is_none_or(|from| time >= from) && self.to.is_none_or(|to| time < to)
    }

    /// The same mask as the compositor's region blur, in pixels of a source
    /// `width`×`height` (its centre and size as [`Blur`] takes them).
    pub fn blur(&self, width: u32, height: u32) -> Blur {
        let (width_px, height_px) = (width as f32, height as f32);
        Blur {
            radius: self.radius,
            x: (self.x + self.width / 2.0) * width_px - width_px / 2.0,
            y: (self.y + self.height / 2.0) * height_px - height_px / 2.0,
            width: self.width * width_px,
            height: self.height * height_px,
            feather: self.feather,
            shape: self.shape,
            mosaic: self.mosaic,
            style: self.style,
            purpose: self.purpose,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Media {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: MediaKind,
    /// Seconds.
    pub duration: f64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub fps: f64,
    #[serde(default)]
    pub has_audio: bool,
    /// Points marked in the source, carried by every clip of it (a sound's hit, a beat).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// Boxes burned into the source hidden on every use of it (#182).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masks: Vec<MediaMask>,
    /// Footage kept in the cloud (R2): the original stays there and `path`
    /// is this machine's copy of its small proxy (`crate::cloud_media` in edit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cloud: Option<CloudMedia>,
    /// Where the footage was fetched from, so it can be fetched again once the
    /// cloud's copy is cleared (`cloud.source` of an import is the file's
    /// `sha256:`, which names no place): `drive:<file id>`, `youtube:<video
    /// id>` or `post:<base64url link>`, and for an excerpt cut from it
    /// `#<from>-<to>`, the seconds of that file it holds (f64s as Rust writes
    /// them, so they read back exactly). None: a file from a disk, or Edit's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub origin: Option<String>,
    /// From the team's sound library: music or a sound effect, heard and never
    /// transcribed. Kept here because a cloud copy's `path` (the cache's
    /// `originals/sha256/…`) no longer says it came from `library/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub library: Option<LibraryKind>,
    /// A coded effect: the name of its folder of code among the project's
    /// effects (a page that draws any second on request). `path` is what the
    /// engine plays for it: a still of it until it's rendered, then the
    /// render. The viewer plays the page itself, live, in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub effect: Option<String>,
    /// For a coded effect: the version of its code (its files' key, the
    /// server's `effects.sourceKey`) that `path` was rendered from. None while
    /// `path` is only its still. A key that isn't the code's now is a render
    /// to make again; the viewer plays the code live until it's made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub effect_key: Option<String>,
    /// For a coded effect brought in from the library (`use_from_library`,
    /// or another channel's): the library item it came from, whatever its
    /// folder is called here. A channel's add-on checks know V1's house
    /// graphics by it (`v1-analog-look`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub effect_from: Option<String>,
    /// For a coded effect whose lines type on: when each does, `[from, to]` in
    /// its own seconds (its page's `window.typing`), so the typing sounds over
    /// it are cut to its lines as they are to a typewriter title's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub typing: Vec<[f64; 2]>,
    /// The file carries its transparency: an ordinary video twice `height`,
    /// the picture (its colour premultiplied by its alpha) on top and the
    /// alpha as grey below, so a coded effect with see-through parts plays
    /// over what's beneath it through every decoder, proxy and the cloud
    /// as any H.264 does. `width`×`height` stay the picture's own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stacked_alpha: bool,
    /// A strip of another media's picture with what was burned into it
    /// taken out (by the removal Edit had until Dec 2; nothing makes one
    /// now): what it covers there. Stacked (see-through outside a feathered
    /// box), laid by Edit over every clip of that media it covers, stuck to
    /// the clip (the server's `clean_strips.ts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cleans: Option<Cleans>,
    /// For a video cleaned by `edit-clean`: the original source media id it was
    /// cleaned from (re-cleans always start from the untouched original, keeping
    /// the same clock/duration so every cut, subtitle, and track stays aligned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cleaned_from: Option<String>,
    /// Source seconds `[from, to]` a cleaned copy ([`Media::cleaned_from`]) was
    /// cleaned in: what its clips played then, with a margin (#61); elsewhere it
    /// is the original's picture, burned-in text and all. None: all of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cleaned_ranges: Option<Vec<[f64; 2]>>,
    /// For a cleaned copy: the clips a clean moved onto it, or onto an earlier
    /// copy of the same original (#91). One of them on the original again was
    /// put back there on purpose, and no clean moves it off it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub moved_clips: Option<Vec<String>>,
    /// The media this took the place of, dropped as it came in: a cleaned
    /// copy's earlier copies of the same original, a still grabbed again from
    /// one (#110). A tool given one of their ids goes on with this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub replaced: Option<Vec<String>>,
    /// For a narration take Edit spoke (a cut-in's voice-over): the voice that
    /// read it, so anyone can tell whether a video is in its channel's voice
    /// now (#45: a take from before a channel's voice changed looked the same
    /// as one after). None: a recording, or a take made before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub spoken_by: Option<SpokenBy>,
}

/// Which voice spoke a narration take ([`Media::spoken_by`]).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SpokenBy {
    /// The voice's ElevenLabs id.
    pub voice_id: String,
    /// Its name when the take was made (the channel's name for it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub voice_name: Option<String>,
    /// The model that spoke it (`eleven_v4`).
    #[serde(default)]
    pub model: String,
    /// When it was made (ms since 1970).
    #[serde(default)]
    pub made_ms: u64,
}

/// What a cleaned strip ([`Media::cleans`]) stands in for.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Cleans {
    /// The footage it was made from (a media id of the project).
    pub media: String,
    /// Seconds of that footage at the strip's first frame, and where it ends.
    pub from: f64,
    pub to: f64,
    /// Its picture's box on the footage's picture, as shares from the top
    /// left: x0, y0, x1, y1.
    #[serde(rename = "box")]
    pub region: [f32; 4],
    /// What it took out: a re-uploader's text (the default; only strips made
    /// before Nov 19 are text) or their see-through watermark (Edit's own
    /// arithmetic, until Dec 2). A watermark's strip lies under a text strip
    /// of the same seconds, and only a text strip ends the blur over their
    /// subtitles.
    #[serde(default, skip_serializing_if = "CleanKind::is_text")]
    pub what: CleanKind,
}

/// What a cleaned strip took out of its footage.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum CleanKind {
    #[default]
    Text,
    Watermark,
}

impl CleanKind {
    pub fn is_text(&self) -> bool {
        *self == CleanKind::Text
    }
}

/// Which half of the team's sound library a sound is from.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LibraryKind {
    Music,
    Sfx,
}

/// Where a cloud media's files are on R2 (keys under `edit/`).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CloudMedia {
    /// What it was made from, the key of Convex's footage registry (`edit:getMedia`):
    /// `drive:<file id>`, or `sha256:<hex>` for a file from a disk.
    pub source: String,
    /// The full-quality file, read by export.
    pub original: String,
    /// The proxy every machine edits with, once it's made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub proxy: Option<String>,
    /// Bytes of the original.
    #[serde(default)]
    pub size: u64,
}

/// A point in a media file.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Marker {
    /// Seconds into the source.
    pub time: f64,
    #[serde(default)]
    pub name: String,
    /// What happens there ("the door slams"), for planning sounds on it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Track {
    pub id: String,
    pub kind: TrackKind,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub locked: bool,
    /// The subtitles' own track: the top video track (drawn over everything,
    /// shown slim under the ruler). New tracks go beneath it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subtitles: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ClipColor {
    #[default]
    Blue,
    Cyan,
    Green,
    Yellow,
    Orange,
    Red,
    Purple,
    Pink,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Clip {
    pub id: String,
    pub track: String,
    /// First frame on the timeline.
    pub start: i64,
    /// Length in frames.
    pub duration: i64,
    #[serde(default)]
    pub color: ClipColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub name: Option<String>,
    /// Clips sharing a link id move, trim and delete together (picture + sound).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub link: Option<String>,
    /// Frames.
    #[serde(default)]
    pub fade_in: i64,
    /// Frames.
    #[serde(default)]
    pub fade_out: i64,
    /// Animated parameters keyed by path (see [`Clip::param`]); frames are
    /// relative to the clip start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keyframes: BTreeMap<String, Vec<Keyframe>>,
    /// Whose words a text clip shows (a `Project::people` id): it's in their
    /// colour, its label's when it has one, else its text's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub person: Option<String>,
    /// The clip this one moves with (After Effects' parenting): the parent's
    /// movement away from its own transform (its keyframes and shake: a card
    /// sliding up, a push-in) carries this clip's transform, its blur's
    /// region and its leader the same way. Place it as it sits over the
    /// parent at rest. A parent that's gone, or not playing, holds where it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub parent: Option<String>,
    /// Stretches a tracked region was lost on, as end-exclusive frame ranges
    /// into this clip (`track_region` writes them): the clip rides with the
    /// camera there, so the audit checks them before the edit ships.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub track_lost: Option<Vec<(f64, f64)>>,
    #[serde(flatten)]
    pub content: ClipContent,
}

impl Clip {
    pub fn end(&self) -> i64 {
        self.start.saturating_add(self.duration)
    }

    pub fn contains(&self, frame: i64) -> bool {
        frame >= self.start && frame < self.end()
    }

    /// Does this clip intersect the frame range [from, to)? Touching an
    /// edge doesn't count. A point inside the clip straddles a cut.
    pub fn overlaps(&self, from: i64, to: i64) -> bool {
        self.start < to && self.end() > from
    }

    pub fn straddles(&self, frame: i64) -> bool {
        self.overlaps(frame, frame)
    }

    /// Its own transform (as set, unanimated), for a clip that has one.
    pub fn transform(&self) -> Option<&Transform> {
        match &self.content {
            ClipContent::Video { transform, .. }
            | ClipContent::Text { transform, .. }
            | ClipContent::Waveform { transform, .. } => Some(transform),
            _ => None,
        }
    }

    pub fn is_video(&self) -> bool {
        matches!(self.content, ClipContent::Video { .. })
    }
    pub fn is_audio(&self) -> bool {
        matches!(self.content, ClipContent::Audio { .. })
    }
    /// The audio clip's set gain before automation, in decibels.
    pub fn volume_db(&self) -> f32 {
        match &self.content {
            ClipContent::Audio { volume_db, .. } => *volume_db,
            _ => 0.0,
        }
    }

    pub fn is_text(&self) -> bool {
        matches!(self.content, ClipContent::Text { .. })
    }

    /// The file, source time in seconds and playback speed. Keep frozen and
    /// reversed clips here. Mapping back to the timeline needs a positive speed.
    pub fn video_source(&self) -> Option<(&str, f64, f64)> {
        match &self.content {
            ClipContent::Video {
                media,
                source_in,
                speed,
                ..
            } => Some((media, *source_in, *speed)),
            _ => None,
        }
    }

    pub fn audio_source(&self) -> Option<(&str, f64, f64)> {
        match &self.content {
            ClipContent::Audio {
                media,
                source_in,
                speed,
                ..
            } => Some((media, *source_in, *speed)),
            _ => None,
        }
    }

    /// Waveforms reference files but do not play them.
    pub fn playback(&self) -> Option<(&str, f64, f64)> {
        self.video_source().or_else(|| self.audio_source())
    }

    pub fn video_id(&self) -> Option<&str> {
        self.video_source().map(|(id, _, _)| id)
    }
    pub fn audio_id(&self) -> Option<&str> {
        self.audio_source().map(|(id, _, _)| id)
    }
    pub fn media_id(&self) -> Option<&str> {
        self.playback().map(|(id, _, _)| id)
    }
    pub fn source_timing(&self) -> Option<(f64, f64)> {
        self.playback()
            .map(|(_, source_in, speed)| (source_in, speed))
    }
}

/// A printed photo's border and drop shadow (project pixels).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PhotoFrame {
    #[serde(default = "frame_width")]
    pub width: f32,
    #[serde(default = "frame_color")]
    pub color: Rgba,
    /// How dark the shadow is under the photo (0 none, 1 black).
    #[serde(default = "frame_shadow")]
    pub shadow: f32,
    /// Rounded image corners, project pixels (zero keeps square corners).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub radius: f32,
    /// Soft light around the white frame (zero is off).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub glow: f32,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
}

impl BlendMode {
    pub fn is_normal(&self) -> bool {
        *self == Self::Normal
    }
}

fn frame_width() -> f32 {
    12.0
}

fn frame_color() -> Rgba {
    Rgba([0.08, 0.08, 0.08, 1.0])
}

fn frame_shadow() -> f32 {
    0.55
}

/// A muted stretch of an audio clip's source, in seconds of the media.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Mute {
    pub from: f64,
    pub to: f64,
}

/// A stretch of an audio clip's source played quieter, in seconds of the
/// media: gunfire, still heard but no longer loud (the server's `gunfire_pass.rs`).
/// Apart from `Mute`, whose stretches are silent and rewritten with the words.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Lowered {
    pub from: f64,
    pub to: f64,
    /// How much quieter, in dB (below 0).
    pub db: f64,
}

/// Where an audio clip's file has words, around and inside it
/// (`ClipContent::Audio::room`), in seconds of the media: a crossfade at a
/// cut fades a sound only where it has none.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SoundRoom {
    /// The earliest second of the source a crossfade into the clip may start playing (the end of the word before it).
    pub from: f64,
    /// The latest second of the source a crossfade out of the clip may play to (the start of the word after it).
    pub to: f64,
    /// Where the clip's own first word starts (its end when it has none): before it the clip may fade in.
    pub words_from: f64,
    /// Where its last word ends (its start when it has none): after it the clip may fade out.
    pub words_to: f64,
}

/// Which of a stereo source's sides an audio clip plays in both ears (its
/// `channel`): one side (the other silent), or both mixed (a call recorded
/// with a voice on each side: Sphe, Nov 13, "part of the audio appears in
/// one ear and part of the audio appears in the other ear"). `Stereo` plays
/// the source's own sides, as no channel does, but said on purpose: Bodycam
/// HQ sets a side by itself only on clips that say none, and a stereo put
/// back by hand was set to one side again at the turn's end.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SoundChannel {
    Left,
    Right,
    Both,
    Stereo,
}

/// How long a mute takes to fade out and back in, outside its stretch
/// (seconds): a cosine ramp, as Repack's renderer does.
pub const MUTE_FADE_SECONDS: f64 = 0.012;

/// The gain a clip's mutes leave at `time` (seconds of the source): 1 away
/// from every mute, 0 inside one, a cosine ramp within MUTE_FADE_SECONDS of one.
pub fn mute_gain(mutes: &[Mute], time: f64) -> f64 {
    mutes.iter().fold(1.0, |gain: f64, mute| {
        let distance = (mute.from - time).max(time - mute.to).max(0.0);
        let ramp =
            (1.0 - (std::f64::consts::PI * (distance / MUTE_FADE_SECONDS).min(1.0)).cos()) / 2.0;
        gain.min(ramp)
    })
}

/// How long a lowered stretch takes to go down before it starts and to come
/// back after it ends (seconds), straight in dB: down before a shot is heard,
/// back up as its ringing would fade.
pub const LOWER_SECONDS: f64 = 0.012;
pub const RAISE_SECONDS: f64 = 0.06;

/// The gain a clip's lowered stretches leave at `time` (seconds of the
/// source): the quietest one's there, 1 away from them all.
pub fn lowered_gain(lowered: &[Lowered], time: f64) -> f64 {
    let db = lowered.iter().fold(0.0, |least: f64, part| {
        let away = if time < part.from {
            (part.from - time) / LOWER_SECONDS
        } else {
            (time - part.to).max(0.0) / RAISE_SECONDS
        };
        least.min(part.db * (1.0 - away.min(1.0)))
    });
    10f64.powf(db / 20.0)
}

/// The gain a clip's mutes and lowered stretches leave together.
pub fn held_gain(mutes: &[Mute], lowered: &[Lowered], time: f64) -> f64 {
    mute_gain(mutes, time) * lowered_gain(lowered, time)
}

/// How much of a picture is cut off each side, as shares of its width and height.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Crop {
    #[serde(default)]
    pub left: f32,
    #[serde(default)]
    pub right: f32,
    #[serde(default)]
    pub top: f32,
    #[serde(default)]
    pub bottom: f32,
}

impl Crop {
    pub fn is_none(&self) -> bool {
        *self == Self::default()
    }
}

/// A solid that fades across the frame, left to right: clear at `from` and
/// full at `to` (shares of the frame width, 0 the left edge, 1 the right; `to`
/// below `from` fades the other way).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Gradient {
    pub from: f32,
    pub to: f32,
}

// Text carries the most settings; a project holds a few hundred clips, so the
// size is fine and boxing it would only add a hop to every match.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClipContent {
    Video {
        media: String,
        /// Seconds into the source at the clip's first frame.
        #[serde(default)]
        source_in: f64,
        #[serde(default = "one")]
        speed: f64,
        #[serde(default)]
        transform: Transform,
        #[serde(default = "one_f32")]
        opacity: f32,
        /// Cut off the picture's edges (a split screen's halves).
        #[serde(default, skip_serializing_if = "Crop::is_none")]
        crop: Crop,
        /// A border and soft drop shadow around the picture: a printed photo
        /// on an evidence board.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        frame: Option<PhotoFrame>,
        #[serde(default, skip_serializing_if = "BlendMode::is_normal")]
        blend: BlendMode,
    },
    Audio {
        media: String,
        #[serde(default)]
        source_in: f64,
        #[serde(default = "one")]
        speed: f64,
        #[serde(default)]
        volume_db: f32,
        /// Stretches of the source silenced (a swear word): seconds of the
        /// media, like source_in, each ramped over MUTE_FADE_SECONDS outside it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mutes: Vec<Mute>,
        /// Stretches of the source played quieter (gunfire): seconds of the media, like `mutes`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lowered: Vec<Lowered>,
        /// Plays only this side of the source, in both ears: footage whose
        /// sound is in one ear (JJ, Nov 6: "we only have audio in the left ear").
        /// None (or `Stereo`, chosen): the source's own stereo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        channel: Option<SoundChannel>,
        /// A crossfade into this clip from the sound ending where it starts
        /// on its track, this many frames long, centred on the cut (`eval`'s
        /// `audio_segments`): set only where it's asked for (Sphe, Nov 11:
        /// "optional… between these audio layers, add cross dissolve"). 0: a
        /// plain cut, each clip with its own fades.
        #[serde(default, skip_serializing_if = "is_zero_i64")]
        crossfade: i64,
        /// The source around the clip that has no word in it (seconds of
        /// the media, from before `source_in` to past where the clip ends):
        /// how far a crossfade at a cut may play the clip's sound beyond its
        /// own edges (`eval`'s `audio_segments`). Edit writes it from the
        /// file's words on every save (the server's `sound_room.ts`); None
        /// (no words known): a crossfade goes as far as the file does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        room: Option<SoundRoom>,
        /// A voice's polish run on its sound as it's mixed (`voice.rs`): the
        /// file and its words stay as they are (#32: "any way to make it
        /// sound more crisp?"). None: as recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        voice: Option<crate::VoicePolish>,
    },
    Text {
        text: String,
        #[serde(default)]
        style: TextStyle,
        #[serde(default)]
        transform: Transform,
        #[serde(default)]
        animation: TextAnimation,
        #[serde(default = "one_f32")]
        opacity: f32,
        /// Frames from the clip start at which each word appears (the `words` preset).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        word_times: Vec<f32>,
    },
    /// Applies a blur, a grade, camera shake and a glitch to everything composited beneath it.
    Adjustment {
        #[serde(default)]
        grade: Grade,
        #[serde(default, skip_serializing_if = "Shake::is_off")]
        shake: Shake,
        #[serde(default, skip_serializing_if = "Glitch::is_off")]
        glitch: Glitch,
        #[serde(default, skip_serializing_if = "Blur::is_off")]
        blur: Blur,
        #[serde(default = "one_f32")]
        opacity: f32,
    },
    /// Full-frame colour: flashes, fades to black, backgrounds.
    Solid {
        #[serde(default = "white")]
        fill: Rgba,
        #[serde(default = "one_f32")]
        opacity: f32,
        /// Fades across the frame instead of covering it evenly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        gradient: Option<Gradient>,
    },
    /// A glowing waveform of the sound heard on the timeline (phone calls,
    /// voice notes): mirrored bars over a stretch of time centred on now.
    Waveform {
        /// Only this media's sound; everything heard when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        media: Option<String>,
        #[serde(default)]
        style: WaveformStyle,
        #[serde(default)]
        transform: Transform,
        #[serde(default = "one_f32")]
        opacity: f32,
    },
}

/// How a waveform looks. Sizes are project pixels.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct WaveformStyle {
    #[serde(default)]
    pub kind: WaveformKind,
    #[serde(default = "default_wave_color")]
    pub color: Rgba,
    /// Bars across the width (bars).
    #[serde(default = "default_wave_bars")]
    pub bars: u32,
    /// Tangled strands (line).
    #[serde(default = "default_wave_strands")]
    pub strands: u32,
    /// Across all the bars.
    #[serde(default = "default_wave_width")]
    pub width: f32,
    /// The tallest bar, top to bottom.
    #[serde(default = "default_wave_height")]
    pub height: f32,
    /// Each bar's share of its slot (the rest is the gap), 0..1.
    #[serde(default = "default_wave_fill")]
    pub fill: f32,
    /// Seconds of sound across the width, centred on now.
    #[serde(default = "default_wave_window")]
    pub window: f32,
    /// Multiplies the sound's level before drawing.
    #[serde(default = "one_f32")]
    pub gain: f32,
    /// The house glow, in the waveform's colour unless set.
    #[serde(default)]
    pub glow: Glow,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WaveformKind {
    /// Glowing strands that zigzag with the sound, tangled together, like a real signal.
    #[default]
    Line,
    /// Mirrored bars with round ends.
    Bars,
}

fn default_wave_color() -> Rgba {
    Rgba([1.0, 0.03, 0.03, 1.0])
}

fn default_wave_bars() -> u32 {
    48
}

fn default_wave_strands() -> u32 {
    2
}

fn default_wave_width() -> f32 {
    1400.0
}

fn default_wave_height() -> f32 {
    360.0
}

fn default_wave_fill() -> f32 {
    0.5
}

fn default_wave_window() -> f32 {
    1.6
}

impl Default for WaveformStyle {
    fn default() -> Self {
        Self {
            kind: WaveformKind::default(),
            color: default_wave_color(),
            bars: default_wave_bars(),
            strands: default_wave_strands(),
            width: default_wave_width(),
            height: default_wave_height(),
            fill: default_wave_fill(),
            window: default_wave_window(),
            gain: 1.0,
            glow: Glow::default(),
        }
    }
}

fn one() -> f64 {
    1.0
}

fn one_f32() -> f32 {
    1.0
}

fn white() -> Rgba {
    Rgba::WHITE
}

/// Straight (not premultiplied) sRGB colour, 0..1.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Rgba(pub [f32; 4]);

impl Rgba {
    pub const WHITE: Self = Self([1.0, 1.0, 1.0, 1.0]);
    pub const BLACK: Self = Self([0.0, 0.0, 0.0, 1.0]);
}

/// Offsets are project pixels from the frame centre; scale is a multiplier.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Transform {
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default = "one_f32")]
    pub scale: f32,
    /// Degrees, clockwise.
    #[serde(default)]
    pub rotation: f32,
    /// A little handheld camera shake: how far it wanders, in project pixels (0 = still).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shake: f32,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

fn is_one(value: &f32) -> bool {
    *value == 1.0
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            rotation: 0.0,
            shake: 0.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TextStyle {
    #[serde(default = "default_font")]
    pub font: String,
    #[serde(default = "default_weight")]
    pub weight: u16,
    /// Project pixels.
    #[serde(default = "default_size")]
    pub size: f32,
    #[serde(default = "white")]
    pub color: Rgba,
    /// Extra pixels between glyphs.
    #[serde(default)]
    pub tracking: f32,
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    #[serde(default)]
    pub glow: Glow,
    /// Wrap lines wider than this many project pixels (subtitles). `None` = only at newlines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub max_width: Option<f32>,
    /// A box behind the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub background: Option<TextBox>,
    /// A soft drop shadow (the text grown, blurred and offset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub shadow: Option<TextShadow>,
    /// A small line above the text, in its own colour (and box, when the
    /// text has one): who's speaking ("Officer:").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub label: Option<TextLabel>,
    /// A straight line from a point in the picture (a person's chin) to the
    /// text's box, drawn in from the point when the clip starts: a callout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub leader: Option<Box<Leader>>,
    /// How lines line up with each other (the block stays where it's placed).
    #[serde(default, skip_serializing_if = "TextAlign::is_center")]
    pub align: TextAlign,
    /// Shown in capitals (the text itself is kept as written: transcripts,
    /// starring and word times still read it): a courtroom's subtitles.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uppercase: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

impl TextAlign {
    pub fn is_center(&self) -> bool {
        *self == Self::Center
    }
}

/// A callout's line: from (x, y) to the nearest edge of the text's box.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Leader {
    /// The point it starts from: project pixels from the frame centre (y down).
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    /// Project pixels.
    #[serde(default = "default_leader_width")]
    pub width: f32,
    #[serde(default = "default_leader_color")]
    pub color: Rgba,
    /// Frames from the clip's start it takes to draw from the point to the box.
    #[serde(default = "default_leader_draw")]
    pub draw: f32,
    /// Where it meets the box.
    #[serde(default)]
    pub attach: LeaderAttach,
    /// Frames the box (and its words, which start their animation then)
    /// takes to fade in once the line reaches it.
    #[serde(default = "default_leader_fade")]
    pub fade: f32,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LeaderAttach {
    /// The nearest point of the box's edge, on the way to its centre.
    #[default]
    Nearest,
    /// The middle of the box's side facing the point (a box off to the side).
    Side,
}

fn default_leader_fade() -> f32 {
    8.0
}

fn default_leader_width() -> f32 {
    3.0
}

fn default_leader_color() -> Rgba {
    Rgba([1.0, 0.1, 0.1, 1.0])
}

fn default_leader_draw() -> f32 {
    10.0
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TextLabel {
    pub text: String,
    #[serde(default = "white")]
    pub color: Rgba,
    /// Project pixels.
    #[serde(default = "default_label_size")]
    pub size: f32,
}

fn default_label_size() -> f32 {
    26.0
}

/// Behind-the-text box, sized to the lines plus padding (project pixels).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TextBox {
    #[serde(default = "black")]
    pub color: Rgba,
    #[serde(default = "default_box_opacity")]
    pub opacity: f32,
    #[serde(default = "default_pad_x")]
    pub pad_x: f32,
    #[serde(default = "default_pad_y")]
    pub pad_y: f32,
    /// A line around the box, outside it (project pixels; 0 = none).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub border: f32,
    #[serde(default = "white")]
    pub border_color: Rgba,
}

fn black() -> Rgba {
    Rgba::BLACK
}

fn default_box_opacity() -> f32 {
    0.75
}

fn default_pad_x() -> f32 {
    12.0
}

fn default_pad_y() -> f32 {
    8.0
}

impl Default for TextBox {
    fn default() -> Self {
        Self {
            color: Rgba::BLACK,
            opacity: default_box_opacity(),
            pad_x: default_pad_x(),
            pad_y: default_pad_y(),
            border: 0.0,
            border_color: Rgba::WHITE,
        }
    }
}

/// Drop shadow as Premiere/Repack describe it (project pixels, degrees clockwise from up).
/// Text in a box: the box casts it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TextShadow {
    #[serde(default = "black")]
    pub color: Rgba,
    #[serde(default = "default_shadow_opacity")]
    pub opacity: f32,
    #[serde(default = "default_shadow_distance")]
    pub distance: f32,
    #[serde(default = "default_shadow_angle")]
    pub angle: f32,
    /// How far the text is grown before blurring.
    #[serde(default = "default_shadow_size")]
    pub size: f32,
    /// Blur radius.
    #[serde(default = "default_shadow_blur")]
    pub blur: f32,
}

fn default_shadow_opacity() -> f32 {
    0.65
}

fn default_shadow_distance() -> f32 {
    3.0
}

fn default_shadow_angle() -> f32 {
    112.0
}

fn default_shadow_size() -> f32 {
    6.0
}

fn default_shadow_blur() -> f32 {
    8.0
}

impl Default for TextShadow {
    fn default() -> Self {
        Self {
            color: Rgba::BLACK,
            opacity: default_shadow_opacity(),
            distance: default_shadow_distance(),
            angle: default_shadow_angle(),
            size: default_shadow_size(),
            blur: default_shadow_blur(),
        }
    }
}

fn default_font() -> String {
    "Geist".to_owned()
}

fn default_weight() -> u16 {
    700
}

fn default_size() -> f32 {
    96.0
}

fn default_line_height() -> f32 {
    1.15
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: default_font(),
            weight: default_weight(),
            size: default_size(),
            color: Rgba::WHITE,
            tracking: 0.0,
            line_height: default_line_height(),
            glow: Glow::default(),
            max_width: None,
            background: None,
            shadow: None,
            label: None,
            leader: None,
            align: TextAlign::Center,
            uppercase: false,
        }
    }
}

/// A soft glow in the text's colour, drawn close and wide under the letters
/// (the house style carried over from Repack's subtitles).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Glow {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// `None` follows the text colour.
    #[serde(default)]
    pub color: Option<Rgba>,
    /// Blur in project pixels at 1080p scale (CSS text-shadow radius of the wide layer).
    #[serde(default = "default_glow_radius")]
    pub radius: f32,
    /// Opacity of each layer: 0 = invisible, 1 = solid.
    #[serde(default = "default_glow_strength")]
    pub strength: f32,
}

fn yes() -> bool {
    true
}

fn default_glow_radius() -> f32 {
    46.0
}

fn default_glow_strength() -> f32 {
    0.5
}

impl Default for Glow {
    fn default() -> Self {
        Self {
            enabled: true,
            color: None,
            radius: default_glow_radius(),
            strength: default_glow_strength(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TextPreset {
    #[default]
    None,
    /// Whole block fades in.
    Fade,
    /// A soft character opacity sweep; the complete phrase keeps its geometry.
    Soft,
    /// Glyphs rise and fade in one after another.
    Rise,
    /// Glyphs scale up from small with a slight overshoot.
    Pop,
    /// Glyphs appear one at a time.
    Typewriter,
    /// Words appear one at a time, no motion: at the clip's `word_times` when
    /// given (synced to speech), else every `stagger` frames.
    Words,
    /// Only the word being said shows, alone, each replacing the last: timed
    /// like `Words`. For punchy lines.
    Word,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct TextAnimation {
    #[serde(default)]
    pub preset: TextPreset,
    /// Frames for one glyph (or the whole block for `fade`) to finish.
    #[serde(default = "default_anim_duration")]
    pub duration: f32,
    /// Frames between consecutive glyph starts.
    #[serde(default = "default_stagger")]
    pub stagger: f32,
}

fn default_anim_duration() -> f32 {
    12.0
}

fn default_stagger() -> f32 {
    1.5
}

impl Default for TextAnimation {
    fn default() -> Self {
        Self {
            preset: TextPreset::None,
            duration: default_anim_duration(),
            stagger: default_stagger(),
        }
    }
}

/// Camera shake on everything beneath an adjustment layer, modelled on
/// Sapphire S_Shake: a fast random wiggle `frequency` times a second,
/// `amount` px at its peak, with real motion blur along the movement and
/// mirrored edges. A preset supplies every number; any given here overrides it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Shake {
    #[serde(default)]
    pub preset: ShakePreset,
    /// Pixels at its peak, at 1080p (scaled with the frame).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub amount: Option<f32>,
    /// Wiggles per second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub frequency: Option<f32>,
    /// Degrees of tilt at its peak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub rotation: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub direction: Option<ShakeDirection>,
    /// How strong it is across the clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub envelope: Option<ShakeEnvelope>,
    /// Motion blur length in frames of movement (S_Shake's Mo Blur Length): 0 = sharp, 1 = a full frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub motion_blur: Option<f32>,
    /// What shows past the frame's edges as it moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub edges: Option<ShakeEdges>,
    /// A random wiggle, or one fast move in a single direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub motion: Option<ShakeMotion>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ShakeMotion {
    /// Random jolts `frequency` times a second, shaped by the envelope.
    #[default]
    Wiggle,
    /// A whip through a cut at the clip's middle: the picture accelerates away
    /// until the cut, then the next shot comes in from the other side and
    /// settles; `amount` px is a full move each side. Down (vertical) or right
    /// (horizontal); a negative amount goes up or left.
    Drop,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ShakePreset {
    /// No preset: only the numbers given (none = no shake).
    #[default]
    None,
    /// Slow, gentle drift, like a hand holding the camera.
    Handheld,
    /// A fast, heavily blurred drop: the picture slams downwards into the cut.
    Vertical,
    /// The same, whipping sideways.
    Horizontal,
    /// A violent jolt at the start that dies away, with a little tilt.
    Impact,
    /// Strong, fast and in every direction, throughout.
    Earthquake,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ShakeDirection {
    #[default]
    Both,
    Vertical,
    Horizontal,
}

/// The shake's strength over the clip.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ShakeEnvelope {
    /// Full strength throughout.
    #[default]
    Steady,
    /// Rises to full strength at the end (into a cut).
    Build,
    /// Full strength at the start, eased down to nothing (AE: amplitude keyed down with easy ease).
    Hit,
    /// Up to full strength in the middle and back down.
    Swell,
}

impl ShakeEnvelope {
    /// Strength at `progress` 0..1 through the clip.
    pub fn at(self, progress: f32) -> f32 {
        let p = progress.clamp(0.0, 1.0);
        match self {
            ShakeEnvelope::Steady => 1.0,
            ShakeEnvelope::Build => p * p * (3.0 - 2.0 * p),
            ShakeEnvelope::Hit => (1.0 - p) * (1.0 - p),
            ShakeEnvelope::Swell => (p * std::f32::consts::PI).sin(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ShakeEdges {
    /// Mirror the picture past its edges (S_Shake's Reflect): big moves, no crop.
    #[default]
    Mirror,
    /// Zoom in just enough that the edges never show.
    Zoom,
}

/// A shake with every number filled in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShakeSettings {
    pub amount: f32,
    pub frequency: f32,
    pub rotation: f32,
    pub direction: ShakeDirection,
    pub envelope: ShakeEnvelope,
    pub motion_blur: f32,
    pub edges: ShakeEdges,
    pub motion: ShakeMotion,
}

impl ShakePreset {
    pub const ALL: [ShakePreset; 6] = [
        ShakePreset::None,
        ShakePreset::Handheld,
        ShakePreset::Vertical,
        ShakePreset::Horizontal,
        ShakePreset::Impact,
        ShakePreset::Earthquake,
    ];

    /// The preset's numbers (amount at 1080p).
    pub fn settings(self) -> ShakeSettings {
        use ShakeDirection::{Both, Horizontal, Vertical};
        use ShakeEdges::{Mirror, Zoom};
        use ShakeEnvelope::{Hit, Steady};
        use ShakeMotion::{Drop, Wiggle};
        let (amount, frequency, rotation, direction, envelope, motion_blur, edges, motion) =
            match self {
                ShakePreset::None => (0.0, 8.0, 0.0, Both, Steady, 1.0, Mirror, Wiggle),
                ShakePreset::Handheld => (8.0, 1.2, 0.4, Both, Steady, 0.0, Zoom, Wiggle),
                ShakePreset::Vertical => (540.0, 0.0, 0.0, Vertical, Steady, 2.0, Mirror, Drop),
                ShakePreset::Horizontal => (540.0, 0.0, 0.0, Horizontal, Steady, 2.0, Mirror, Drop),
                ShakePreset::Impact => (160.0, 30.0, 3.0, Both, Hit, 1.5, Mirror, Wiggle),
                ShakePreset::Earthquake => (60.0, 16.0, 1.5, Both, Steady, 1.0, Mirror, Wiggle),
            };
        ShakeSettings {
            amount,
            frequency,
            rotation,
            direction,
            envelope,
            motion_blur,
            edges,
            motion,
        }
    }
}

impl Shake {
    pub fn is_off(&self) -> bool {
        *self == Shake::default()
    }

    /// Every number: the preset's unless given (amount at 1080p).
    pub fn resolved(&self) -> ShakeSettings {
        let preset = self.preset.settings();
        ShakeSettings {
            amount: self.amount.unwrap_or(preset.amount),
            frequency: self.frequency.unwrap_or(preset.frequency),
            rotation: self.rotation.unwrap_or(preset.rotation),
            direction: self.direction.unwrap_or(preset.direction),
            envelope: self.envelope.unwrap_or(preset.envelope),
            motion_blur: self.motion_blur.unwrap_or(preset.motion_blur),
            edges: self.edges.unwrap_or(preset.edges),
            motion: self.motion.unwrap_or(preset.motion),
        }
    }
}

/// A basic grade. All zeros (and a vignette of size 1, round, centred) is identity.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Grade {
    /// Stops.
    #[serde(default)]
    pub exposure: f32,
    /// -1..1.
    #[serde(default)]
    pub contrast: f32,
    /// -1..1 (-1 = greyscale).
    #[serde(default)]
    pub saturation: f32,
    /// -1 (cool) .. 1 (warm).
    #[serde(default)]
    pub temperature: f32,
    /// 0..1.
    #[serde(default)]
    pub vignette: f32,
    /// Where the vignette's light falls: project pixels from the frame centre
    /// (y down), so it can sit on a person and follow them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub vignette_x: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub vignette_y: f32,
    /// How far the clear area reaches: 1 = the whole frame's vignette, 0.5 = half as far.
    #[serde(default = "one_f32", skip_serializing_if = "is_one")]
    pub vignette_size: f32,
    /// The clear area's width over its height: 1 = round, 0.6 = tall (a standing person).
    #[serde(default = "one_f32", skip_serializing_if = "is_one")]
    pub vignette_aspect: f32,
    /// Stops added inside the vignette's clear area only (lifts the person it's on).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub focus_exposure: f32,
    /// Saturation change where the vignette falls only, -1..1 (-0.7 = the
    /// surroundings nearly grey while the person keeps their colour).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub vignette_saturation: f32,
    /// A light leak: warm light washing over the picture from one side, added
    /// as light (0 = none, 1 = a strong orange glow, 3+ burns to white where
    /// it's brightest). Keyed up and down across a cut it's the courtroom's
    /// and interrogation's transition.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub leak: f32,
    /// Where the leak's light comes from across the frame: -1 the left edge,
    /// 0 the centre, 1 the right edge (keyed to sweep it across).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub leak_x: f32,
    /// Film grain, 0..1: a fine noise that moves every frame (the team's
    /// overlay look on pictures and B-roll).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub grain: f32,
    /// Faint horizontal scan lines, 0..1 (an old monitor or tape).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub scanlines: f32,
    /// A faded print, 0..1: blacks lifted and whites dimmed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade: f32,
    /// Chromatic aberration, 0..1: red and blue pulled apart, nothing in the
    /// middle and most at the edges, like a cheap old lens.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub chromatic: f32,
    /// An unsharp mask, 0..1: edges and faces crisper.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sharpen: f32,
    /// A spherical lens over the picture, -1..1: the middle bulges toward the
    /// viewer (After Effects' CC Lens); negative pinches it. Keyframed in and
    /// out as a move.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lens: f32,
}

impl Default for Grade {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            contrast: 0.0,
            saturation: 0.0,
            temperature: 0.0,
            vignette: 0.0,
            vignette_x: 0.0,
            vignette_y: 0.0,
            vignette_size: 1.0,
            vignette_aspect: 1.0,
            focus_exposure: 0.0,
            vignette_saturation: 0.0,
            leak: 0.0,
            leak_x: 0.0,
            grain: 0.0,
            scanlines: 0.0,
            fade: 0.0,
            chromatic: 0.0,
            sharpen: 0.0,
            lens: 0.0,
        }
    }
}

/// A digital glitch on everything beneath an adjustment layer: the picture
/// is cut into horizontal bands of uneven height and some slide sideways,
/// a new pattern every frame, with only a touch of colour split.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Glitch {
    /// How far the bands slide at most, in pixels at 1080p (0 = off).
    #[serde(default)]
    pub amount: f32,
    /// How many bands the frame is cut into.
    #[serde(default = "default_glitch_slices")]
    pub slices: f32,
    /// Colour split as a share of each band's slide (0 = none).
    #[serde(default = "default_glitch_rgb")]
    pub rgb: f32,
}

fn default_glitch_slices() -> f32 {
    6.0
}

fn default_glitch_rgb() -> f32 {
    0.08
}

impl Default for Glitch {
    fn default() -> Self {
        Self {
            amount: 0.0,
            slices: default_glitch_slices(),
            rgb: default_glitch_rgb(),
        }
    }
}

impl Glitch {
    pub fn is_off(&self) -> bool {
        self.amount == 0.0
    }
}

/// What a blur is meant to cover. Kept on the blur so a channel's logo or
/// watermark cover is never mistaken for the cover over a minor's face.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BlurPurpose {
    Child,
    Face,
    Logo,
    Label,
}

/// A blur of the picture beneath an adjustment layer, over a region (a
/// minor's face, a name on screen) or the whole frame: blurred before the
/// grade, so the grade and shake apply to it as to the rest.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Blur {
    /// How strong: the Gaussian's spread in project px, as CSS `blur()`
    /// (0 = off; ~35 at 1080p leaves a face unrecognisable).
    #[serde(default)]
    pub radius: f32,
    /// The region's centre: project px from the frame centre, y down (as transforms).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub x: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub y: f32,
    /// The region's size in project px; 0 (either) = the whole frame.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub width: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub height: f32,
    /// Project px over which the blur fades out beyond the region's edge
    /// (the region itself is always fully blurred).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub feather: f32,
    #[serde(default, skip_serializing_if = "BlurShape::is_ellipse")]
    pub shape: BlurShape,
    /// Pixelated instead of smooth: square blocks this many project px wide
    /// (0 = the Gaussian): a face censored in coarse blocks.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub mosaic: f32,
    /// How the region is blurred/filled: standard `gaussian` blur (the default)
    /// or `smooth` border-inward feathered fill (no inside smear, wide soft
    /// cosine feather).
    #[serde(default, skip_serializing_if = "BlurStyle::is_gaussian")]
    pub style: BlurStyle,
    /// What it's meant to cover; absent on older projects and look blurs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub purpose: Option<BlurPurpose>,
}

impl Blur {
    pub fn is_off(&self) -> bool {
        if self.style == BlurStyle::Smooth && !self.is_whole_frame() {
            return false;
        }
        self.radius <= 0.0 && self.mosaic <= 0.0
    }

    /// Whether it covers the whole frame (no region given).
    pub fn is_whole_frame(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BlurStyle {
    /// Standard 2-pass Gaussian blur (or mosaic when `mosaic > 0`).
    #[default]
    Gaussian,
    /// Border-inward feathered smooth fill: fills cleanly from surrounding
    /// clean border pixels with a soft cosine falloff (never smears text/marks
    /// inside the box).
    Smooth,
}

impl BlurStyle {
    fn is_gaussian(&self) -> bool {
        *self == Self::Gaussian
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BlurShape {
    /// Fits a face.
    #[default]
    Ellipse,
    /// A rectangle with slightly rounded corners: a word, a plate, a screen.
    Rect,
}

impl BlurShape {
    fn is_ellipse(&self) -> bool {
        *self == Self::Ellipse
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Ease {
    Linear,
    #[default]
    InOut,
    In,
    Out,
    /// Jump to the next value at the next keyframe.
    Hold,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Keyframe {
    /// Frame relative to the clip start.
    pub frame: f32,
    pub value: f32,
    /// Easing from this keyframe to the next (a preset; see `handle_out`).
    #[serde(default)]
    pub ease: Ease,
    /// Bezier handle arriving at this keyframe. `None` = from the previous keyframe's `ease`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub handle_in: Option<Handle>,
    /// Bezier handle leaving this keyframe. `None` = from `ease`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub handle_out: Option<Handle>,
}

/// After Effects-style temporal ease: how fast the value moves at the
/// keyframe and how far along the segment that speed pulls the curve.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Handle {
    /// Value units per frame at the keyframe.
    pub speed: f32,
    /// Share of the segment the handle reaches, 0 < influence <= 1.
    pub influence: f32,
}

/// Parameter paths that accept keyframes, per clip type.
pub fn animatable_params(content: &ClipContent) -> &'static [&'static str] {
    match content {
        ClipContent::Video { .. } => &[
            "opacity",
            "x",
            "y",
            "scale",
            "rotation",
            "shake",
            "crop.left",
            "crop.right",
            "crop.top",
            "crop.bottom",
        ],
        ClipContent::Audio { .. } => &["volume_db"],
        ClipContent::Text { .. } => &[
            "opacity",
            "x",
            "y",
            "scale",
            "rotation",
            "shake",
            "size",
            "tracking",
            "glow.radius",
            "glow.strength",
            "leader.x",
            "leader.y",
        ],
        ClipContent::Adjustment { .. } => &[
            "opacity",
            "shake",
            "exposure",
            "contrast",
            "saturation",
            "temperature",
            "vignette",
            "vignette_x",
            "vignette_y",
            "vignette_size",
            "leak",
            "leak_x",
            "lens",
            "glitch",
            "blur",
            "blur.x",
            "blur.y",
            "blur.width",
            "blur.height",
        ],
        ClipContent::Solid { .. } => &["opacity"],
        ClipContent::Waveform { .. } => &[
            "opacity",
            "x",
            "y",
            "scale",
            "rotation",
            "gain",
            "glow.radius",
            "glow.strength",
        ],
    }
}

impl Project {
    pub fn new(id: String, name: String, settings: Settings) -> Self {
        let mut project = Self {
            version: PROJECT_VERSION,
            id,
            name,
            style: Style::default(),
            settings,
            media: Vec::new(),
            tracks: Vec::new(),
            clips: Vec::new(),
            next_id: 1,
            script: None,
            mark_in: None,
            mark_out: None,
            segments: Vec::new(),
            drive: None,
            markers: Vec::new(),
            ranges: Vec::new(),
            people: Vec::new(),
            created_by: None,
            origin: None,
            shown: false,
            note: None,
            channel: None,
            compilation: None,
            subtitle_look: None,
            removal_held: false,
            local_media: false,
            languages: BTreeMap::new(),
        };
        for kind in [
            TrackKind::Video,
            TrackKind::Video,
            TrackKind::Video,
            TrackKind::Audio,
            TrackKind::Audio,
        ] {
            project.add_track(kind);
        }
        project
    }

    pub fn fresh_id(&mut self, prefix: &str) -> String {
        loop {
            let next = self.next_id.clamp(1, 9_007_199_254_740_991);
            let id = format!("{prefix}{next}");
            self.next_id = if next == 9_007_199_254_740_991 {
                1
            } else {
                next + 1
            };
            if !self.tracks.iter().any(|track| track.id == id)
                && !self.media.iter().any(|media| media.id == id)
                && !self
                    .clips
                    .iter()
                    .any(|clip| clip.id == id || clip.link.as_deref() == Some(&id))
            {
                return id;
            }
        }
    }

    pub fn add_track(&mut self, kind: TrackKind) -> String {
        let id = self.fresh_id(match kind {
            TrackKind::Video => "v",
            TrackKind::Audio => "a",
        });
        let track = Track {
            id: id.clone(),
            kind,
            hidden: false,
            muted: false,
            locked: false,
            subtitles: false,
        };
        // Video goes on top of the rest, but under the subtitles.
        match self.tracks.iter().position(|track| track.subtitles) {
            Some(at) if kind == TrackKind::Video => self.tracks.insert(at, track),
            _ => self.tracks.push(track),
        }
        id
    }

    pub fn script_blocks(&self) -> &[ScriptBlock] {
        self.script
            .as_ref()
            .map_or(&[], |script| script.blocks.as_slice())
    }

    pub fn script_blocks_mut(&mut self) -> &mut [ScriptBlock] {
        self.script
            .as_mut()
            .map_or(&mut [], |script| script.blocks.as_mut_slice())
    }

    pub fn track(&self, id: &str) -> Option<&Track> {
        self.tracks.iter().find(|track| track.id == id)
    }

    pub fn media(&self, id: &str) -> Option<&Media> {
        self.media.iter().find(|media| media.id == id)
    }

    pub fn media_mut(&mut self, id: &str) -> Option<&mut Media> {
        self.media.iter_mut().find(|item| item.id == id)
    }

    pub fn clip_mut(&mut self, id: &str) -> Option<&mut Clip> {
        self.clips.iter_mut().find(|item| item.id == id)
    }

    pub fn clip(&self, id: &str) -> Option<&Clip> {
        self.clips.iter().find(|clip| clip.id == id)
    }

    /// Last frame covered by any clip.
    pub fn duration(&self) -> i64 {
        self.clips.iter().map(Clip::end).max().unwrap_or(0)
    }

    /// Frames per second: `settings.fps`, ×1000/1001 when `settings.ntsc`.
    pub fn fps(&self) -> f64 {
        let fps = f64::from(self.settings.fps.max(1));
        if self.settings.ntsc {
            fps * 1000.0 / 1001.0
        } else {
            fps
        }
    }

    /// One-based display index for a track among tracks of its kind (V1, A2…).
    pub fn track_label(&self, id: &str) -> Option<String> {
        let track = self.track(id)?;
        let index = self
            .tracks
            .iter()
            .filter(|other| other.kind == track.kind)
            .position(|other| other.id == id)?;
        Some(format!(
            "{}{}",
            match track.kind {
                TrackKind::Video => "V",
                TrackKind::Audio => "A",
            },
            index + 1
        ))
    }

    /// The span between the in and out points as frames `[start, end)`, or
    /// None when neither is set. A missing in is the start; a missing out, the end.
    pub fn in_out(&self) -> Option<(i64, i64)> {
        if self.mark_in.is_none() && self.mark_out.is_none() {
            return None;
        }
        let duration = self.duration();
        let start = self.mark_in.unwrap_or(0).min((duration - 1).max(0));
        let end = self.mark_out.map_or(duration, |out| out + 1).min(duration);
        (end > start).then_some((start, end))
    }

    /// Checks references and ranges. Agents write projects, so this runs on every save.
    pub fn validate(&self) -> Result<(), String> {
        use std::collections::{HashMap, HashSet};
        if !ordered_spans(self.segments.iter().map(|span| (span.start, span.end))) {
            return Err(
                "segments must be sorted, from frame 0, non-empty and never overlap".to_owned(),
            );
        }
        if self.markers.iter().any(|marker| marker.frame < 0) {
            return Err("timeline markers must be frames from 0".to_owned());
        }
        if !ordered_spans(self.ranges.iter().map(|span| (span.start, span.end))) {
            return Err(
                "ranges must be in order, from frame 0, non-empty and never overlap".to_owned(),
            );
        }
        if self.mark_in.is_some_and(|frame| frame < 0)
            || self.mark_out.is_some_and(|frame| frame < 0)
        {
            return Err("mark_in and mark_out must be frames from 0".to_owned());
        }
        if let (Some(start), Some(end)) = (self.mark_in, self.mark_out) {
            if start > end {
                return Err("mark_in must not come after mark_out".to_owned());
            }
        }
        if self
            .drive
            .as_ref()
            .is_some_and(|file| !file.url.starts_with("https://drive.google.com/"))
        {
            return Err("drive.url must be a https://drive.google.com/ link".to_owned());
        }
        if self.next_id > 9_007_199_254_740_991 {
            return Err("next_id must fit in a JavaScript safe integer".to_owned());
        }
        if self.settings.width == 0 || self.settings.height == 0 || self.settings.fps == 0 {
            return Err("settings width, height and fps must be positive".to_owned());
        }
        if self.settings.width > 8192 || self.settings.height > 8192 {
            return Err("settings width and height must be at most 8192".to_owned());
        }
        let nonnegative = |n: f64| n.is_finite() && n >= 0.0;
        if let Some(script) = &self.script {
            for block in &script.blocks {
                if let ScriptBlock::Footage {
                    file, start, end, ..
                } = block
                {
                    if !script_file(file) {
                        return Err(
                            "script file must be a Google Drive ID, youtube:<video id>, post:<link> or sha256:<hash>, without path separators"
                                .to_owned(),
                        );
                    }
                    if !nonnegative(*start) || !end.is_finite() || end <= start {
                        return Err(
                            "script footage needs a finite, positive source range".to_owned()
                        );
                    }
                }
            }
        }
        let mut tracks = HashMap::with_capacity(self.tracks.len());
        for track in &self.tracks {
            if track.id.is_empty() || tracks.insert(track.id.as_str(), track).is_some() {
                return Err(format!("empty or duplicate track id {}", track.id));
            }
        }
        let mut subtitles = self.tracks.iter().filter(|track| track.subtitles);
        if subtitles
            .next()
            .is_some_and(|track| track.kind != TrackKind::Video)
            || subtitles.next().is_some()
        {
            return Err("there can be one subtitles track, a video track".to_owned());
        }
        let mut media_ids = HashSet::with_capacity(self.media.len());
        for media in &self.media {
            if media.id.is_empty() || !media_ids.insert(media.id.as_str()) {
                return Err(format!("empty or duplicate media id {}", media.id));
            }
            if !nonnegative(media.duration) || !nonnegative(media.fps) {
                return Err(format!("media {} has invalid duration or fps", media.id));
            }
            if media.markers.iter().any(|marker| !nonnegative(marker.time)) {
                return Err(format!("media {} has an invalid marker", media.id));
            }
            for mask in &media.masks {
                let outside = !(0.0..=1.0).contains(&mask.x)
                    || !(0.0..=1.0).contains(&mask.y)
                    || !mask.width.is_finite()
                    || !mask.height.is_finite()
                    || mask.width <= 0.0
                    || mask.height <= 0.0
                    || mask.x + mask.width > 1.0
                    || mask.y + mask.height > 1.0;
                let invalid = [mask.radius, mask.feather, mask.mosaic]
                    .into_iter()
                    .any(|n| !nonnegative(n.into()))
                    || mask.from.is_some_and(|time| !nonnegative(time))
                    || mask.to.is_some_and(|time| !nonnegative(time))
                    || mask.from.zip(mask.to).is_some_and(|(from, to)| to <= from);
                if outside || invalid {
                    return Err(format!("media {} has an invalid mask", media.id));
                }
            }
        }
        // Parents may come later in the file. Preserve the first occurrence so
        // a malformed project still reports errors in timeline storage order.
        let mut clips = HashMap::with_capacity(self.clips.len());
        for (index, clip) in self.clips.iter().enumerate() {
            clips.entry(clip.id.as_str()).or_insert(index);
        }
        let lookup = |id: &str| clips.get(id).and_then(|&index| self.clips.get(index));
        let mut checked_from = HashMap::new();
        for (index, clip) in self.clips.iter().enumerate() {
            let id = clip.id.as_str();
            if id.is_empty() || clips.get(id) != Some(&index) {
                return Err(format!("duplicate clip id {id}"));
            }
            let track = tracks
                .get(clip.track.as_str())
                .ok_or_else(|| format!("clip {id} is on unknown track {}", clip.track))?;
            if clip.duration <= 0 {
                return Err(format!("clip {id} must have a positive duration"));
            }
            if clip.start < 0 {
                return Err(format!("clip {id} starts before frame 0"));
            }
            if clip
                .start
                .checked_add(clip.duration)
                .is_none_or(|end| end > 9_007_199_254_740_991)
            {
                return Err(format!("clip {id} exceeds the timeline's integer range"));
            }
            // Deleted parents leave their children in place.
            if let Some(parent) = clip.parent.as_deref().and_then(lookup) {
                if parent.transform().is_none() {
                    return Err(format!("clip {id} can't move with {}: only a video, text or waveform clip has a transform to follow", parent.id));
                }
                // Reaching the same clip on this walk is a cycle. A previous
                // walk already checked the entire path from that clip.
                let mut at = Some(clip);
                while let Some(child) = at {
                    if let Some(from) = checked_from.insert(child.id.as_str(), id) {
                        if from == id {
                            return Err(format!("clip {id}'s parents go round in a circle"));
                        }
                        break;
                    }
                    at = child.parent.as_deref().and_then(lookup);
                }
            }
            if clip.fade_in < 0
                || clip.fade_out < 0
                || matches!(clip.content, ClipContent::Audio { crossfade, .. } if crossfade < 0)
            {
                return Err(format!("clip {id} fades must be nonnegative"));
            }
            let audio_clip = matches!(clip.content, ClipContent::Audio { .. });
            if audio_clip != (track.kind == TrackKind::Audio) {
                let kind = if audio_clip { "video" } else { "audio" };
                return Err(format!("clip {id} is on a {kind} track"));
            }
            let source = match &clip.content {
                ClipContent::Waveform { media, .. } => media.as_deref(),
                _ => clip.media_id(),
            };
            if let Some(media) = source.filter(|id| !media_ids.contains(*id)) {
                return Err(format!("clip {id} references unknown media {media}"));
            }
            if let ClipContent::Waveform { style, .. } = &clip.content {
                if !(1..=512).contains(&style.bars) {
                    return Err(format!("clip {id} waveform bars must be 1 to 512"));
                }
                if !(1..=8).contains(&style.strands) {
                    return Err(format!("clip {id} waveform strands must be 1 to 8"));
                }
                if style.width <= 0.0 || style.height <= 0.0 || style.window <= 0.0 {
                    return Err(format!(
                        "clip {id} waveform width, height and window must be positive"
                    ));
                }
            }
            if let ClipContent::Video { crop, .. } = &clip.content {
                let sides = [crop.left, crop.right, crop.top, crop.bottom];
                if sides.iter().any(|side| !(0.0..1.0).contains(side))
                    || crop.left + crop.right >= 0.99
                    || crop.top + crop.bottom >= 0.99
                {
                    return Err(format!(
                        "clip {id} crop sides must be 0 to 1 and leave some of the picture"
                    ));
                }
            }
            if let ClipContent::Adjustment { blur, .. } = &clip.content {
                if [blur.radius, blur.width, blur.height, blur.feather]
                    .iter()
                    .any(|value| *value < 0.0)
                {
                    return Err(format!(
                        "clip {id} blur radius, width, height and feather can't be negative"
                    ));
                }
            }
            if let ClipContent::Solid {
                gradient: Some(gradient),
                ..
            } = &clip.content
            {
                if (gradient.from - gradient.to).abs() < 1e-3 {
                    return Err(format!("clip {id} gradient from and to must differ"));
                }
            }
            if let ClipContent::Audio { mutes, lowered, .. } = &clip.content {
                if mutes.iter().any(|mute| {
                    !(mute.from.is_finite() && mute.to.is_finite() && mute.from < mute.to)
                }) {
                    return Err(format!(
                        "clip {id} mutes must be finite with from before to"
                    ));
                }
                if lowered.iter().any(|part| {
                    !(part.from.is_finite()
                        && part.to.is_finite()
                        && part.from < part.to
                        && (-60.0..0.0).contains(&part.db))
                }) {
                    return Err(format!(
                        "clip {id} lowered stretches must run from before to, by -60 to 0 dB"
                    ));
                }
            }
            if let Some((source_in, speed)) = clip.source_timing() {
                if !nonnegative(source_in) {
                    return Err(format!(
                        "clip {id} source_in must be finite and nonnegative"
                    ));
                }
                if !(0.05..=20.0).contains(&speed) {
                    return Err(format!("clip {id} speed must be between 0.05 and 20"));
                }
            }
            let allowed = animatable_params(&clip.content);
            if !content_finite(&clip.content) {
                return Err(format!("clip {id} parameters must be finite"));
            }
            for (param, keys) in &clip.keyframes {
                if !allowed.contains(&param.as_str()) {
                    return Err(format!(
                        "clip {id} cannot animate {param}; animatable: {}",
                        allowed.join(", ")
                    ));
                }
                if keys.is_empty() {
                    return Err(format!("clip {id} has an empty keyframe list for {param}"));
                }
                if keys
                    .iter()
                    .any(|key| !key.frame.is_finite() || !key.value.is_finite())
                    || keys
                        .windows(2)
                        .any(|pair| matches!(pair, [a, b] if a.frame >= b.frame))
                {
                    return Err(format!(
                        "clip {id} {param}: keys must be finite and in strictly increasing order"
                    ));
                }
                for handle in keys
                    .iter()
                    .flat_map(|key| [key.handle_in, key.handle_out])
                    .flatten()
                {
                    if !handle.speed.is_finite()
                        || !(handle.influence > 0.0 && handle.influence <= 1.0)
                    {
                        return Err(format!(
                            "clip {id} {param}: handle influence must be in (0, 1] and speed finite"
                        ));
                    }
                }
            }
        }
        self.validate_people()?;
        let mut ordered: Vec<_> = self.clips.iter().collect();
        ordered.sort_unstable_by(|a, b| (&a.track, a.start).cmp(&(&b.track, b.start)));
        for pair in ordered.windows(2) {
            let [clip, other] = pair else { continue };
            if clip.track == other.track && other.start < clip.end() {
                return Err(format!(
                    "clips {} and {} overlap on track {}",
                    clip.id,
                    other.id,
                    self.track_label(&clip.track).unwrap_or_default()
                ));
            }
        }
        Ok(())
    }

    /// One colour per person: every clip naming a person is a text clip in
    /// their colour, and nobody is white.
    fn validate_people(&self) -> Result<(), String> {
        let mut people = std::collections::HashMap::new();
        for person in &self.people {
            if person.id.is_empty() || people.contains_key(person.id.as_str()) {
                return Err(format!("empty or duplicate person id {}", person.id));
            }
            let color = parse_hex(&person.color).ok_or_else(|| {
                format!(
                    "person {} needs a colour as #rrggbb, not {:?}",
                    person.id, person.color
                )
            })?;
            // The team's code gives white only to a bystander, or a witness
            // when a victim is in it too, and to a source's narrator (a news
            // reporter subtitled in an edit's teasers: "the narrator and
            // background talk stay white"); anyone else in white reads as nobody's.
            if whitish(color)
                && !matches!(person.role.as_str(), "bystander" | "witness" | "narrator")
            {
                return Err(format!(
                    "{} ({}) can't be white or a near-white grey: their words are white (only a bystander's, a witness's or a narrator's may be)",
                    person.name, person.id
                ));
            }
            people.insert(person.id.as_str(), (person, color));
        }
        for clip in &self.clips {
            let Some(id) = &clip.person else { continue };
            let (person, color) = people.get(id.as_str()).ok_or_else(|| {
                format!("clip {} names person {id}, who isn't in people", clip.id)
            })?;
            let ClipContent::Text { style, .. } = &clip.content else {
                return Err(format!("clip {} names a person but isn't text", clip.id));
            };
            // A courtroom video's subtitles have no name label, and their
            // words stay white whoever speaks (the team: "for courtroom videos
            // we have the text for subtitles be white and not change by subject").
            if self.style == Style::Courtroom && style.label.is_none() {
                continue;
            }
            // Nor do the in-video look's (Sphe, Nov 18: all white after the
            // intro); its intro captions still take the speaker's colour.
            if self.subtitle_look.as_deref() == Some("in_video")
                && style.label.is_none()
                && clip
                    .name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("Subtitle · "))
            {
                continue;
            }
            let shown = style
                .label
                .as_ref()
                .map_or(style.color, |label| label.color)
                .bytes();
            if shown != *color {
                let [r, g, b] = shown;
                return Err(format!(
                    "clip {} is {}'s ({}), so it must be in their colour {}, not #{r:02x}{g:02x}{b:02x}: recolour the person, not one of their clips",
                    clip.id, person.name, person.id, person.color
                ));
            }
        }
        Ok(())
    }
}

fn ordered_spans(bounds: impl Iterator<Item = (i64, i64)>) -> bool {
    let mut previous_end = 0;
    for (start, end) in bounds {
        if start < previous_end || end <= start {
            return false;
        }
        previous_end = end;
    }
    true
}

// Bare IDs are Drive files. Finished videos start as feedback codes
// and resolve to a project and version. Posts carry a base64url link.
fn script_file(file: &str) -> bool {
    let valid_id = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    match file.split_once(':') {
        None => (1..=200).contains(&file.len()) && valid_id(file),
        Some(("youtube", id)) => id.len() == 11 && valid_id(id),
        Some(("sha256", hash)) => hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        Some(("feedback", id)) => (16..=64).contains(&id.len()) && valid_id(id),
        Some(("post", id)) => (1..=800).contains(&id.len()) && valid_id(id),
        Some(("review", key)) => key.split_once('/').is_some_and(|(id, v)| {
            id.starts_with('p')
                && id.len() <= 64
                && valid_id(id)
                && (1..=6).contains(&v.len())
                && v.bytes().all(|b| b.is_ascii_digit())
        }),
        _ => false,
    }
}

fn content_finite(content: &ClipContent) -> bool {
    let finite = |values: &[f32]| values.iter().all(|value| value.is_finite());
    let transform_finite = |t: &Transform| finite(&[t.x, t.y, t.scale, t.rotation, t.shake]);
    match content {
        ClipContent::Video {
            transform,
            opacity,
            crop,
            frame,
            ..
        } => {
            transform_finite(transform)
                && opacity.is_finite()
                && finite(&[crop.left, crop.right, crop.top, crop.bottom])
                && frame.is_none_or(|f| {
                    finite(&[f.width, f.shadow, f.radius, f.glow])
                        && finite(&f.color.0)
                        && f.width >= 0.0
                        && f.radius >= 0.0
                        && f.glow >= 0.0
                })
        }
        // The mute and lowered ranges are checked with their bounds in validate.
        ClipContent::Audio {
            volume_db, room, ..
        } => {
            volume_db.is_finite()
                && room.is_none_or(|room| {
                    [room.from, room.to, room.words_from, room.words_to]
                        .iter()
                        .all(|value| value.is_finite())
                })
        }
        ClipContent::Solid {
            fill,
            opacity,
            gradient,
        } => {
            finite(&fill.0)
                && opacity.is_finite()
                && gradient.is_none_or(|gradient| finite(&[gradient.from, gradient.to]))
        }
        ClipContent::Waveform {
            style,
            transform,
            opacity,
            ..
        } => {
            transform_finite(transform)
                && opacity.is_finite()
                && finite(&style.color.0)
                && finite(&[
                    style.width,
                    style.height,
                    style.fill,
                    style.window,
                    style.gain,
                    style.glow.radius,
                    style.glow.strength,
                ])
                && style.glow.color.is_none_or(|color| finite(&color.0))
        }
        ClipContent::Adjustment {
            grade,
            shake,
            glitch,
            blur,
            opacity,
        } => {
            let shake = shake.resolved();
            finite(&[
                blur.radius,
                blur.x,
                blur.y,
                blur.width,
                blur.height,
                blur.feather,
                grade.exposure,
                grade.contrast,
                grade.saturation,
                grade.temperature,
                grade.vignette,
                grade.vignette_x,
                grade.vignette_y,
                grade.vignette_size,
                grade.vignette_aspect,
                grade.focus_exposure,
                grade.vignette_saturation,
                grade.leak,
                grade.leak_x,
                glitch.amount,
                glitch.slices,
                glitch.rgb,
                shake.amount,
                shake.frequency,
                shake.rotation,
                shake.motion_blur,
                *opacity,
            ])
        }
        ClipContent::Text {
            style,
            transform,
            animation,
            opacity,
            word_times,
            ..
        } => {
            transform_finite(transform)
                && finite(&[
                    style.size,
                    style.tracking,
                    style.line_height,
                    style.glow.radius,
                    style.glow.strength,
                    animation.duration,
                    animation.stagger,
                    *opacity,
                ])
                && finite(&style.color.0)
                && style.glow.color.is_none_or(|color| finite(&color.0))
                && style.max_width.is_none_or(|value| value.is_finite())
                && finite(word_times)
                && style.background.is_none_or(|background| {
                    finite(&background.color.0)
                        && finite(&background.border_color.0)
                        && finite(&[
                            background.opacity,
                            background.pad_x,
                            background.pad_y,
                            background.border,
                        ])
                        && background.border >= 0.0
                })
                && style.leader.as_deref().is_none_or(|leader| {
                    finite(&leader.color.0)
                        && finite(&[leader.x, leader.y, leader.width, leader.draw, leader.fade])
                })
                && style.shadow.is_none_or(|shadow| {
                    finite(&shadow.color.0)
                        && finite(&[
                            shadow.opacity,
                            shadow.distance,
                            shadow.angle,
                            shadow.size,
                            shadow.blur,
                        ])
                })
        }
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;
    fn project() -> Project {
        let mut project = Project::new("p".into(), "test".into(), Settings::default());
        project.clips.push(Clip {
            id: "c".into(),
            track: project.tracks[0].id.clone(),
            start: 0,
            duration: 30,
            color: ClipColor::Blue,
            name: None,
            link: None,
            fade_in: 0,
            fade_out: 0,
            keyframes: Default::default(),
            person: None,
            parent: None,
            track_lost: None,
            content: ClipContent::Solid {
                fill: Rgba::BLACK,
                opacity: 1.0,
                gradient: None,
            },
        });
        project
    }
    #[test]
    fn adjacent_clips_share_no_frames_and_only_split_in_their_interior() {
        let mut clip = project().clips.remove(0);
        clip.start = 10;
        clip.duration = 3;
        for (from, to, overlaps) in [
            (0, 10, false),
            (9, 11, true),
            (10, 13, true),
            (11, 12, true),
            (12, 13, true),
            (13, 19, false),
        ] {
            assert_eq!(clip.overlaps(from, to), overlaps);
        }
        assert!(clip.contains(10));
        assert!(!clip.straddles(10));
        assert!(clip.straddles(11));
        assert!(clip.straddles(12));
        assert!(!clip.straddles(13));
        assert!(!clip.contains(13));
        clip.start = i64::MAX - 1;
        assert!(clip.overlaps(i64::MAX - 1, i64::MAX));
        assert!(!clip.straddles(i64::MAX));
    }

    #[test]
    fn playback_keeps_the_file_offset_and_rate_for_each_playable_clip() {
        let mut clip = project().clips.remove(0);
        assert_eq!(clip.playback(), None);
        for kind in ["video", "audio"] {
            for speed in [0.0, -1.5, 0.25, 2.0] {
                clip.content = serde_json::from_value(serde_json::json!({
                    "type":kind,"media":"file","source_in":12.25,"speed":speed
                }))
                .unwrap();
                let source = ("file", 12.25, speed);
                assert_eq!(clip.playback(), Some(source));
                assert_eq!(clip.video_source(), (kind == "video").then_some(source));
                assert_eq!(clip.audio_source(), (kind == "audio").then_some(source));
                assert_eq!(clip.media_id(), Some("file"));
                assert_eq!(clip.source_timing(), Some((12.25, speed)));
            }
        }
        clip.content = ClipContent::Waveform {
            media: Some("file".into()),
            style: Default::default(),
            transform: Default::default(),
            opacity: 1.0,
        };
        assert_eq!(clip.playback(), None);
        assert_eq!(clip.media_id(), None);
        assert_eq!(clip.source_timing(), None);
    }

    #[test]
    fn white_is_for_a_bystander_a_witness_or_a_sources_narrator() {
        let with = |role: &str| {
            let mut project = project();
            project.people = vec![serde_json::from_value(serde_json::json!({
                "id": "p1", "name": "Narrator", "label": "Narrator:", "role": role, "color": "#ffffff", "names": []
            }))
            .unwrap()];
            project.validate()
        };
        // The Cop video's news reporter, subtitled in its teasers (Oct 28).
        assert!(with("narrator").is_ok());
        assert!(with("witness").is_ok());
        assert!(with("suspect")
            .unwrap_err()
            .contains("only a bystander's, a witness's or a narrator's"));
    }

    #[test]
    fn script_files_are_drive_ids_or_youtube_videos() {
        let with = |file: &str| {
            let mut project = project();
            project.script = Some(Script {
                source: None,
                blocks: vec![serde_json::from_value(serde_json::json!({
                    "kind": "footage", "url": "", "file": file, "start": 1.0, "end": 2.0, "label": ""
                }))
                .unwrap_or_else(|error| panic!("{error}"))],
            });
            project.validate()
        };
        assert!(with("1H9hY3w4LjzWlSAqY8hfp3I5Ft5PP0X9Y").is_ok());
        assert!(with("youtube:MeT7tyZqfiw").is_ok());
        assert!(with(&format!("sha256:{}", "a".repeat(64))).is_ok());
        // A finished video by its review link, before and after it's looked up.
        assert!(with("feedback:9YYjQzHWrP9lh4nJWSs8DA").is_ok());
        assert!(with("review:p1793003918016-1/8").is_ok());
        // A post by its link, base64url (posts.ts): https://www.instagram.com/p/DU6q9WeEjRX/
        assert!(with("post:aHR0cHM6Ly93d3cuaW5zdGFncmFtLmNvbS9wL0RVNnE5V2VFalJYLw").is_ok());
        for bad in [
            "post:",
            "post:https://www.instagram.com/p/x/",
            "post:../../etc/x",
            "feedback:short",
            "review:p1/../../x",
            "review:p1793003918016-1/",
            "review:../x/1",
            "youtube:short",
            "youtube:../../etc/x",
            "drive:abc",
            "sha256:short",
            "sha256:../../etc/x",
            "../x",
            "",
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_ntsc_project_runs_at_a_thousand_over_a_thousand_and_one() {
        let mut project: Project = serde_json::from_str(
            r#"{"version":1,"id":"p","name":"p","settings":{"width":1920,"height":1080,"fps":24},"media":[],"tracks":[],"clips":[]}"#,
        )
        .unwrap();
        assert_eq!(project.fps(), 24.0);
        assert!(!serde_json::to_string(&project.settings)
            .unwrap()
            .contains("ntsc"));
        project.settings.ntsc = true;
        assert!((project.fps() - 24000.0 / 1001.0).abs() < 1e-12);
        assert!(serde_json::to_string(&project.settings)
            .unwrap()
            .contains(r#""ntsc":true"#));
    }

    #[test]
    fn a_persons_clips_are_all_in_their_colour_and_nobody_is_white() {
        let mut p = project();
        let track = p.tracks[0].id.clone();
        let line = |id: &str, start: i64, color: Rgba, label: bool| Clip {
            id: id.into(),
            track: track.clone(),
            start,
            duration: 10,
            color: ClipColor::Cyan,
            name: Some("Subtitle · Lauren (Suspect)".into()),
            link: None,
            fade_in: 0,
            fade_out: 0,
            keyframes: Default::default(),
            person: Some("p1".into()),
            parent: None,
            track_lost: None,
            content: ClipContent::Text {
                text: "No.".into(),
                style: TextStyle {
                    color: if label { Rgba::WHITE } else { color },
                    label: label.then(|| TextLabel {
                        text: "Lauren:".into(),
                        color,
                        size: 26.0,
                    }),
                    ..Default::default()
                },
                transform: Default::default(),
                animation: Default::default(),
                opacity: 1.0,
                word_times: Vec::new(),
            },
        };
        let yellow = Rgba([1.0, 1.0, 0.0, 1.0]);
        p.clips = vec![line("a", 0, yellow, false), line("b", 10, yellow, true)];
        // Nobody by that id yet.
        assert!(p.validate().unwrap_err().contains("isn't in people"));
        p.people.push(Person {
            id: "p1".into(),
            name: "Lauren (Suspect)".into(),
            color: "#ffff00".into(),
            ..Default::default()
        });
        assert!(p.validate().is_ok(), "{:?}", p.validate());
        // One of her lines in another colour: refused, naming her.
        p.clips[1] = line("b", 10, Rgba([0.0, 0.9, 0.78, 1.0]), true);
        let error = p.validate().unwrap_err();
        assert!(
            error.contains("Lauren (Suspect)") && error.contains("#ffff00"),
            "{error}"
        );
        p.clips[1] = line("b", 10, yellow, true);
        // White isn't anyone's colour.
        p.people[0].color = "#f4f4f4".into();
        p.clips = vec![line("a", 0, Rgba([0.957, 0.957, 0.957, 1.0]), false)];
        assert!(p.validate().unwrap_err().contains("white"));
        p.people[0].color = "yellow".into();
        assert!(p.validate().unwrap_err().contains("#rrggbb"));
        // Two people under one id.
        p.people[0].color = "#ffff00".into();
        p.clips = vec![line("a", 0, yellow, false)];
        p.people.push(p.people[0].clone());
        assert!(p.validate().unwrap_err().contains("duplicate person id"));
        // A courtroom video's unlabelled subtitles keep white words, whoever's they are.
        p.people.pop();
        p.style = Style::Courtroom;
        p.clips = vec![line("a", 0, Rgba::WHITE, false)];
        assert!(p.validate().is_ok(), "{:?}", p.validate());
    }

    /// The page keeps its own copy of the people rule (apps/web/src/lib/people.ts),
    /// and the two drifted (its copy refused Judge EXPLODES' white courtroom
    /// subtitles, Oct 23). These cases and this core's verdicts are written to
    /// apps/web/src/lib/people-cases.json, which the page's test checks itself
    /// against: `EDIT_WRITE_PEOPLE_CASES=1 cargo test -p edit-core people_rule`
    /// writes it again after a change here.
    #[test]
    fn people_rule_cases_for_the_page() {
        let base = project();
        let track = base.tracks[0].id.clone();
        let line = |color: Rgba, label: Option<Rgba>| Clip {
            id: "s".into(),
            track: track.clone(),
            start: 0,
            duration: 10,
            color: ClipColor::Cyan,
            name: Some("Subtitle · Lauren (Suspect)".into()),
            link: None,
            fade_in: 0,
            fade_out: 0,
            keyframes: Default::default(),
            person: Some("p1".into()),
            parent: None,
            track_lost: None,
            content: ClipContent::Text {
                text: "No.".into(),
                style: TextStyle {
                    color,
                    label: label.map(|color| TextLabel {
                        text: "Lauren:".into(),
                        color,
                        size: 26.0,
                    }),
                    ..Default::default()
                },
                transform: Default::default(),
                animation: Default::default(),
                opacity: 1.0,
                word_times: Vec::new(),
            },
        };
        let person = |color: &str, role: &str| Person {
            id: "p1".into(),
            name: "Lauren (Suspect)".into(),
            color: color.into(),
            role: role.into(),
            ..Default::default()
        };
        let yellow = Rgba([1.0, 1.0, 0.0, 1.0]);
        let teal = Rgba([0.0, 0.9, 0.78, 1.0]);
        let caption = |color: Rgba| Clip {
            name: Some("Caption · Lauren".into()),
            ..line(color, None)
        };
        let cases: Vec<(&str, Style, Person, Clip)> = vec![
            (
                "courtroom: an unlabelled subtitle stays white",
                Style::Courtroom,
                person("#ffff00", "suspect"),
                line(Rgba::WHITE, None),
            ),
            (
                "bodycam: an unlabelled subtitle in white isn't the person's colour",
                Style::Bodycam,
                person("#ffff00", "suspect"),
                line(Rgba::WHITE, None),
            ),
            (
                "bodycam: an unlabelled subtitle in the person's colour",
                Style::Bodycam,
                person("#ffff00", "suspect"),
                line(yellow, None),
            ),
            (
                "courtroom: a labelled one in the person's colour",
                Style::Courtroom,
                person("#ffff00", "suspect"),
                line(Rgba::WHITE, Some(yellow)),
            ),
            (
                "courtroom: a labelled one in another colour",
                Style::Courtroom,
                person("#ffff00", "suspect"),
                line(Rgba::WHITE, Some(teal)),
            ),
            (
                "a suspect can't be white",
                Style::Bodycam,
                person("#f4f4f4", "suspect"),
                line(Rgba([0.957, 0.957, 0.957, 1.0]), None),
            ),
            (
                "a bystander may be a light grey",
                Style::Courtroom,
                person("#e6e6e6", "bystander"),
                line(Rgba::WHITE, None),
            ),
            (
                "in-video look: an unlabelled subtitle stays white",
                Style::Bodycam,
                person("#ffff00", "suspect"),
                line(Rgba::WHITE, None),
            ),
            (
                "in-video look: an intro caption in the person's colour",
                Style::Bodycam,
                person("#ffff00", "suspect"),
                caption(yellow),
            ),
            (
                "in-video look: an intro caption in white isn't the person's colour",
                Style::Bodycam,
                person("#ffff00", "suspect"),
                caption(Rgba::WHITE),
            ),
        ];
        let written: Vec<serde_json::Value> = cases
            .into_iter()
            .map(|(name, style, person, clip)| {
                let mut p = base.clone();
                p.subtitle_look = name.starts_with("in-video look").then(|| "in_video".into());
                p.style = style;
                p.people = vec![person];
                p.clips = vec![clip];
                serde_json::json!({ "name": name, "ok": p.validate().is_ok(), "project": p })
            })
            .collect();
        let text = serde_json::to_string_pretty(&written).unwrap() + "\n";
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../apps/web/src/lib/people-cases.json");
        if std::env::var_os("EDIT_WRITE_PEOPLE_CASES").is_some() {
            std::fs::write(&file, &text).unwrap();
        }
        let kept = std::fs::read_to_string(&file).unwrap_or_default();
        assert_eq!(kept, text, "apps/web/src/lib/people-cases.json is out of date: EDIT_WRITE_PEOPLE_CASES=1 cargo test -p edit-core people_rule");
    }

    #[test]
    fn fresh_ids_skip_existing_clips_and_links_and_wrap_safely() {
        let mut p = project();
        p.clips[0].id = "c1".into();
        p.clips[0].link = Some("l2".into());
        p.next_id = 1;
        assert_eq!(p.fresh_id("c"), "c2");
        p.next_id = 2;
        assert_eq!(p.fresh_id("l"), "l3");
        p.next_id = 9_007_199_254_740_991;
        assert_eq!(p.fresh_id("c"), "c9007199254740991");
        assert_eq!(p.fresh_id("c"), "c2");
        assert!(p.validate().is_ok());
    }

    #[test]
    fn blur_defaults_off_round_and_whole_frame_and_rejects_negatives() {
        let json = r#"{"type":"adjustment","grade":{"exposure":0,"contrast":0,"saturation":0,"temperature":0,"vignette":0}}"#;
        let content: ClipContent = serde_json::from_str(json).unwrap();
        let ClipContent::Adjustment { blur, .. } = content else {
            panic!("not an adjustment");
        };
        assert!(blur.is_off() && blur.is_whole_frame());
        assert_eq!(blur.shape, BlurShape::Ellipse);
        // Off, it isn't written; on, only what's set is.
        let written = serde_json::to_string(&content).unwrap();
        assert!(!written.contains("blur"), "{written}");
        let json = r#"{"type":"adjustment","grade":{"exposure":0,"contrast":0,"saturation":0,"temperature":0,"vignette":0},"blur":{"radius":35,"x":-120,"width":180,"height":220,"shape":"rect"}}"#;
        let content: ClipContent = serde_json::from_str(json).unwrap();
        let ClipContent::Adjustment { blur, .. } = content else {
            panic!("not an adjustment");
        };
        assert_eq!(
            blur,
            Blur {
                radius: 35.0,
                x: -120.0,
                y: 0.0,
                width: 180.0,
                height: 220.0,
                feather: 0.0,
                shape: BlurShape::Rect,
                mosaic: 0.0,
                style: BlurStyle::Gaussian,
                purpose: None,
            }
        );
        assert!(!blur.is_off() && !blur.is_whole_frame());
        let written = serde_json::to_string(&content).unwrap();
        assert!(
            written.contains(
                r#""blur":{"radius":35.0,"x":-120.0,"width":180.0,"height":220.0,"shape":"rect"}"#
            ),
            "{written}"
        );

        let mut p = project();
        p.clips[0].content = content;
        p.clips[0].keyframes.insert(
            "blur.x".into(),
            vec![Keyframe {
                frame: 0.0,
                value: 10.0,
                ease: Ease::Linear,
                handle_in: None,
                handle_out: None,
            }],
        );
        assert!(p.validate().is_ok());
        let ClipContent::Adjustment { blur, .. } = &mut p.clips[0].content else {
            panic!("not an adjustment");
        };
        blur.radius = -1.0;
        assert!(p.validate().is_err());
    }

    #[test]
    fn lowered_stretches_go_down_before_and_come_back_slowly() {
        let part = |from, to| Lowered {
            from,
            to,
            db: -30.0,
        };
        let shots = [part(2.0, 2.5), part(2.52, 3.0)];
        let db = |time| 20.0 * lowered_gain(&shots, time).log10();
        assert!((db(2.2) + 30.0).abs() < 1e-9);
        assert_eq!(lowered_gain(&shots, 1.98), 1.0);
        assert!((db(1.994) + 15.0).abs() < 1e-6);
        assert!((db(3.03) + 15.0).abs() < 1e-6);
        assert_eq!(lowered_gain(&shots, 3.07), 1.0);
        // Between two close ones it doesn't come back up.
        assert!(db(2.51) < -24.0);
        // A mute inside one is still silence.
        assert_eq!(held_gain(&[Mute { from: 2.1, to: 2.3 }], &shots, 2.2), 0.0);
        let loose = serde_json::json!({"version":1,"id":"p","name":"p","next_id":3,
            "settings":{"width":1920,"height":1080,"fps":30},
            "tracks":[{"id":"a1","kind":"audio"}],
            "media":[{"id":"m","name":"m","path":"/m.mp3","kind":"audio","duration":9.0,"has_audio":true}],
            "clips":[{"id":"c","type":"audio","track":"a1","start":0,"duration":30,"media":"m","lowered":[{"from":1.0,"to":1.5,"db":-30.0}]}]});
        let mut project: Project = serde_json::from_value(loose.clone()).unwrap();
        assert!(project.validate().is_ok());
        assert_eq!(
            serde_json::to_value(&project).unwrap()["clips"][0]["lowered"],
            loose["clips"][0]["lowered"]
        );
        for db in [0.0, 6.0, f64::NAN] {
            if let ClipContent::Audio { lowered, .. } = &mut project.clips[0].content {
                lowered[0].db = db;
            }
            assert!(project.validate().is_err(), "{db}");
        }
    }

    #[test]
    fn mutes_ramp_and_must_run_forwards() {
        let mutes = [Mute { from: 2.0, to: 2.5 }];
        assert_eq!(mute_gain(&mutes, 2.2), 0.0);
        assert_eq!(mute_gain(&mutes, 1.9), 1.0);
        assert!((mute_gain(&mutes, 2.506) - 0.5).abs() < 1e-9);
        let json = r#"{"type":"audio","media":"m","mutes":[{"from":1.0,"to":1.5}]}"#;
        let content: ClipContent = serde_json::from_str(json).unwrap();
        assert!(matches!(&content, ClipContent::Audio { mutes, .. } if mutes.len() == 1));
        let silent = serde_json::to_string(&ClipContent::Audio {
            media: "m".into(),
            source_in: 0.0,
            speed: 1.0,
            volume_db: 0.0,
            mutes: Vec::new(),
            lowered: Vec::new(),
            channel: None,
            crossfade: 0,
            room: None,
            voice: None,
        })
        .unwrap();
        assert!(!silent.contains("room"));
        assert!(!silent.contains("voice"));
        let crisp: ClipContent =
            serde_json::from_str(r#"{"type":"audio","media":"m","voice":"crisp"}"#).unwrap();
        assert!(matches!(
            crisp,
            ClipContent::Audio {
                voice: Some(crate::VoicePolish::Crisp),
                ..
            }
        ));
        assert!(!silent.contains("mutes"));
        assert!(!silent.contains("channel"));
        let left: ClipContent =
            serde_json::from_str(r#"{"type":"audio","media":"m","channel":"left"}"#).unwrap();
        assert!(matches!(
            left,
            ClipContent::Audio {
                channel: Some(SoundChannel::Left),
                ..
            }
        ));
        let stereo: ClipContent =
            serde_json::from_str(r#"{"type":"audio","media":"m","channel":"stereo"}"#).unwrap();
        assert!(matches!(
            stereo,
            ClipContent::Audio {
                channel: Some(SoundChannel::Stereo),
                ..
            }
        ));
    }

    #[test]
    fn parents_can_come_later_share_an_ancestor_or_disappear() {
        let mut p = project();
        let base = p.clips.remove(0);
        let child = |id: &str, parent: &str, start| Clip {
            id: id.into(),
            parent: Some(parent.into()),
            start,
            content: ClipContent::Waveform {
                media: None,
                style: Default::default(),
                transform: Default::default(),
                opacity: 1.0,
            },
            ..base.clone()
        };
        p.clips = vec![
            child("a", "b", 0),
            child("b", "c", 30),
            child("c", "deleted", 60),
            child("d", "b", 90),
        ];
        p.validate().unwrap();
        p.clips[2].parent = Some("b".into());
        assert_eq!(
            p.validate().unwrap_err(),
            "clip a's parents go round in a circle"
        );
        p.clips[2].parent = None;
        p.clips[2].content = base.content;
        assert!(p
            .validate()
            .unwrap_err()
            .starts_with("clip b can't move with c"));
        p.clips[2].id = "b".into();
        assert_eq!(p.validate().unwrap_err(), "duplicate clip id b");
        p.clips[2].id = "other".into();
        if let ClipContent::Waveform { media, .. } = &mut p.clips[0].content {
            *media = Some("gone".into());
        }
        assert_eq!(
            p.validate().unwrap_err(),
            "clip a references unknown media gone"
        );
    }

    #[test]
    fn spans_can_touch_or_skip_frames_without_overlapping() {
        assert!(ordered_spans([(0, 1), (1, 2), (4, 10)].into_iter()));
        for bad in [(-1, 1), (0, 0), (4, 2), (1, 3)] {
            assert!(!ordered_spans([(0, 2), bad].into_iter()));
        }
    }

    #[test]
    fn rejects_overflow_and_duplicate_references() {
        let mut p = project();
        p.clips[0].start = i64::MAX;
        assert!(p.validate().is_err());
        assert_eq!(p.duration(), i64::MAX);
        let mut p = project();
        p.tracks.push(p.tracks[0].clone());
        assert!(p.validate().is_err());
    }
    #[test]
    fn rejects_nonfinite_and_unsorted_keys() {
        let mut p = project();
        p.clips[0].content = ClipContent::Solid {
            fill: Rgba::BLACK,
            opacity: f32::NAN,
            gradient: None,
        };
        assert!(p.validate().is_err());
        let mut p = project();
        p.clips[0].keyframes.insert(
            "opacity".into(),
            vec![
                Keyframe {
                    frame: 10.0,
                    value: 1.0,
                    ease: Ease::Linear,
                    handle_in: None,
                    handle_out: None,
                },
                Keyframe {
                    frame: 0.0,
                    value: 0.0,
                    ease: Ease::Linear,
                    handle_in: None,
                    handle_out: None,
                },
            ],
        );
        assert!(p.validate().is_err());
    }
    #[test]
    fn drive_links_go_to_drive() {
        let mut p = project();
        let file = |url: &str| DriveFile {
            file_id: "f".into(),
            url: url.into(),
            name: "Case.mp4".into(),
            uploaded_ms: 1,
        };
        p.drive = Some(file("https://drive.google.com/file/d/f/view"));
        assert!(p.validate().is_ok());
        let text = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Project>(&text).unwrap(), p);
        p.drive = Some(file("javascript:alert(1)"));
        assert!(p.validate().is_err());
        p.drive = None;
        assert!(!serde_json::to_string(&p).unwrap().contains("\"drive\""));
    }
    #[test]
    fn blur_purpose_and_track_lost_are_optional_and_roundtrip() {
        // Projects written before either field load exactly as they did, and save without them.
        let json = r#"{"id":"c","track":"v1","start":0,"duration":30,"type":"adjustment","blur":{"radius":35}}"#;
        let clip: Clip = serde_json::from_str(json).unwrap();
        assert_eq!(clip.track_lost, None);
        let ClipContent::Adjustment { blur, .. } = &clip.content else {
            panic!("not an adjustment");
        };
        assert_eq!(blur.purpose, None);
        let written = serde_json::to_string(&clip).unwrap();
        assert!(!written.contains("purpose"), "{written}");
        assert!(!written.contains("track_lost"), "{written}");

        let mut clip = clip;
        clip.track_lost = Some(vec![(3.5, 8.0)]);
        clip.content = ClipContent::Adjustment {
            grade: Grade::default(),
            shake: Shake::default(),
            glitch: Glitch::default(),
            blur: Blur {
                radius: 35.0,
                width: 100.0,
                height: 120.0,
                purpose: Some(BlurPurpose::Child),
                ..Blur::default()
            },
            opacity: 1.0,
        };
        let written = serde_json::to_string(&clip).unwrap();
        assert!(written.contains(r#""purpose":"child""#), "{written}");
        assert!(written.contains(r#""track_lost":[[3.5,8.0]]"#), "{written}");
        assert_eq!(serde_json::from_str::<Clip>(&written).unwrap(), clip);
    }

    #[test]
    fn a_project_from_before_still_loads_with_legacy_fields_dropped() {
        // Legacy `hq` and `niche` fields from older builds still load cleanly and are dropped on save.
        let p = project();
        let mut value = serde_json::to_value(&p).unwrap();
        value["hq"] = serde_json::json!(true);
        value["niche"] = serde_json::json!("bodycam-hq");
        let loaded: Project = serde_json::from_value(value).unwrap();
        assert_eq!(loaded, p);
        let saved = serde_json::to_string(&loaded).unwrap();
        assert!(!saved.contains("\"hq\""));
        assert!(!saved.contains("niche"));
    }

    #[test]
    fn a_project_in_a_retired_style_still_loads_as_bodycam() {
        // Commentary and horror were taken out of Edit (Dec 2026); projects saved in them still open.
        for retired in ["commentary", "horror"] {
            let mut value = serde_json::to_value(project()).unwrap();
            value["style"] = serde_json::json!(retired);
            let loaded: Project = serde_json::from_value(value).unwrap();
            assert_eq!(loaded.style, Style::Bodycam);
        }
        let mut value = serde_json::to_value(project()).unwrap();
        value["style"] = serde_json::Value::Null;
        assert_eq!(
            serde_json::from_value::<Project>(value).unwrap().style,
            Style::Bodycam
        );
        let mut value = serde_json::to_value(project()).unwrap();
        value["style"] = serde_json::json!("courtroom");
        assert_eq!(
            serde_json::from_value::<Project>(value).unwrap().style,
            Style::Courtroom
        );
        // Anywhere a style is asked for, an unknown one is still refused.
        assert!(serde_json::from_value::<Style>(serde_json::json!("horror")).is_err());
    }
}
