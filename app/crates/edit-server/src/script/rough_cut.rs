//! A script as its review link plays it (the feedback site's shared/roughcut.ts and script-player.tsx), laid out as an
//! Edit project that's never saved, so a stretch of it is rendered as any edit's is: the footage from the script's
//! 480p preview, and each cut-in's words on a card after the footage before it.
//!
//! Times are the review link's clock, in ms: a cut-in counts for as long as it takes to say (`blocks::read_ms`), though
//! its card is up for half that, as there, since people read faster than it's said. So a file with cut-ins in it is
//! shorter than its stretch of the clock. A cut-in with no words yet has no time and isn't shown.
//!
//! Captions are what's said in the footage, broken as the site's shared/captions.ts breaks them. Either they or the
//! cut-ins can be left out (`Shown`): a cut-in left out takes no time in the file, and the clock stays the link's.

use crate::fields::{Fields as _, ObjectField as _};
use edit_core::{Glow, Project, Rgba, Settings, TextAlign, TextBox, TextStyle, TrackKind};
use serde_json::{json, Value};

use super::blocks;

const FPS: f64 = 30.0;
/// The preview is 480p: more only sharpens the words over it.
const WIDTH: f32 = 1280.0;
const HEIGHT: f32 = 720.0;
/// How much faster a card's words are read than said.
const READING_PACE: f64 = 2.0;
/// About two lines over the picture.
const CAPTION_CHARS: usize = 72;
/// A sentence ending past this many characters ends its caption.
const SENTENCE_CHARS: usize = 24;
/// A stretch that starts or ends this near a cut, in ms, starts or ends on it: a minute that ended 44 ms into the next
/// shot flashed one frame of it.
const NEAR_CUT: f64 = 250.0;

/// One block of the script: where it is on the clock (ms), and in the project (frames).
struct Item {
    start: f64,
    length: f64,
    from: i64,
    to: i64,
    /// The cut-in's number, counted from 1; `None` for footage.
    cut_in: Option<usize>,
    /// The cut-in's words, or the footage's timestamp as the script prints it.
    text: String,
}

impl Item {
    fn end(&self) -> f64 {
        self.start + self.length
    }
}

/// What's on screen besides the footage.
#[derive(Clone, Copy)]
pub struct Shown {
    pub captions: bool,
    pub cut_ins: bool,
}

impl Shown {
    /// As the review link plays it.
    pub const ALL: Self = Self {
        captions: true,
        cut_ins: true,
    };
}

pub struct RoughCut {
    pub project: Project,
    items: Vec<Item>,
}

impl RoughCut {
    /// `source` is the script's preview as `window::preview` gives it.
    pub fn new(script: &Value, source: &Value, shown: Shown) -> Result<Self, String> {
        let settings = Settings {
            width: WIDTH as u32,
            height: HEIGHT as u32,
            fps: FPS as u32,
            ntsc: false,
        };
        let id = format!("script-{}", script.text("id"));
        let mut project = Project::new(id, script.text("title").to_owned(), settings);
        let sound = source.is_true("sound");
        project.media.push(parsed(json!({
            "id": "preview",
            "name": "preview",
            "path": source.text("path"),
            "kind": "video",
            "duration": source.number_or_zero("durationMs") / 1000.0,
            "width": source.child("width"),
            "height": source.child("height"),
            "fps": source.child("fps"),
            "has_audio": sound,
        }))?);
        let tracks = |kind: TrackKind| {
            let own = project.tracks.iter().filter(move |one| one.kind == kind);
            own.map(|one| one.id.clone()).collect::<Vec<_>>()
        };
        let (video, audio) = (tracks(TrackKind::Video), tracks(TrackKind::Audio));
        let ([pictures, words, ..], [heard, ..]) = (video.as_slice(), audio.as_slice()) else {
            return Err("no tracks to lay the script on".to_owned());
        };
        let mut put = |track: &str, from: i64, to: i64, mut clip: Value| -> Result<(), String> {
            if to > from {
                clip.put_if_object("id", json!(project.fresh_id("c")));
                clip.put_if_object("track", json!(track));
                clip.put_if_object("start", json!(from));
                clip.put_if_object("duration", json!(to - from));
                project.clips.push(parsed(clip)?);
            }
            Ok(())
        };
        let mut items = Vec::new();
        let (mut start, mut played, mut cut_ins) = (0.0, 0.0, 0);
        for block in blocks::blocks_of(script) {
            let footage = block.text("kind") == "footage";
            cut_ins += usize::from(!footage);
            let length = block.number_or_zero("durationMs");
            if length <= 0.0 {
                continue;
            }
            // Rounded from the whole, so nothing drifts over a long script.
            let from = frames(played);
            played += if footage {
                length
            } else if shown.cut_ins {
                length / READING_PACE
            } else {
                0.0
            };
            let to = frames(played);
            let said = block.text("text").trim();
            if footage {
                let at = block.items("previewMs").first().and_then(Value::as_f64);
                let at = at.unwrap_or(0.0);
                let source_in = at / 1000.0;
                put(
                    pictures,
                    from,
                    to,
                    json!({ "type": "video", "media": "preview", "source_in": source_in }),
                )?;
                if sound {
                    put(
                        heard,
                        from,
                        to,
                        json!({ "type": "audio", "media": "preview", "source_in": source_in }),
                    )?;
                }
                if shown.captions {
                    // Each is up until the next, the first from the clip's start.
                    let lines = captions_of(&timed(said, block.items("words"), at, length));
                    let begins = |at: usize| match lines.get(at) {
                        Some(_) if at == 0 => from,
                        Some((ms, _)) => (from + frames(*ms)).clamp(from, to),
                        None => to,
                    };
                    for (index, (_, line)) in lines.iter().enumerate() {
                        put(words, begins(index), begins(index + 1), caption(line))?;
                    }
                }
            } else {
                put(
                    pictures,
                    from,
                    to,
                    json!({ "type": "solid", "fill": CARD_BACK }),
                )?;
                put(words, from, to, card(said))?;
            }
            items.push(Item {
                start,
                length,
                from,
                to,
                cut_in: (!footage).then_some(cut_ins),
                text: if footage { block.text("label") } else { said }.to_owned(),
            });
            start += length;
        }
        Ok(Self { project, items })
    }

    /// How long the review link says it is, in ms.
    pub fn length(&self) -> f64 {
        self.items.last().map_or(0.0, Item::end)
    }

    /// `ms`, or the cut it's beside.
    pub fn on_cut(&self, ms: f64) -> f64 {
        let cuts = self.items.iter().flat_map(|item| [item.start, item.end()]);
        cuts.min_by(|a, b| (a - ms).abs().total_cmp(&(b - ms).abs()))
            .filter(|cut| (cut - ms).abs() <= NEAR_CUT)
            .unwrap_or(ms)
    }

    /// The project's frame at `ms` of the clock.
    pub fn frame_at(&self, ms: f64) -> i64 {
        let playing = self.items.iter().rev().find(|item| item.start <= ms);
        playing.map_or(0, |item| {
            let share = ((ms - item.start) / item.length).clamp(0.0, 1.0);
            item.from + ((item.to - item.from) as f64 * share).round() as i64
        })
    }

    /// Cut-in `number` with the footage that leads into it (what follows the cut-in before), the last `most` ms of it.
    pub fn around(&self, number: usize, most: f64) -> Option<(f64, f64)> {
        let at = self
            .items
            .iter()
            .position(|item| item.cut_in == Some(number))?;
        let end = self.items.get(at)?.end();
        let before = self.items.get(..at)?;
        let start = before.iter().rev().find(|item| item.cut_in.is_some());
        Some((start.map_or(0.0, Item::end).max(end - most), end))
    }

    /// What's shown from `from` to `to`, as the script page prints it: the footage's timestamps and the cut-ins' words.
    pub fn script(&self, from: f64, to: f64) -> Vec<Value> {
        self.items
            .iter()
            .filter(|item| item.end() > from && item.start < to && item.to > item.from)
            .map(|item| {
                let at = tenths(item.start);
                match item.cut_in {
                    Some(number) => json!({ "at": at, "cut_in": number, "words": item.text }),
                    None => json!({ "at": at, "footage": item.text }),
                }
            })
            .collect()
    }
}

fn parsed<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// Milliseconds as seconds, to a tenth.
pub fn tenths(ms: f64) -> f64 {
    (ms / 100.0).round() / 10.0
}

fn frames(ms: f64) -> i64 {
    (ms * FPS / 1000.0).round() as i64
}

/// A block's words, each with when it's said (ms from the block's start): spread evenly when its times aren't of these
/// words, as on the site.
fn timed<'a>(said: &'a str, times: &[Value], at: f64, length: f64) -> Vec<(f64, &'a str)> {
    let words: Vec<&str> = said.split_whitespace().collect();
    let count = words.len();
    words
        .into_iter()
        .enumerate()
        .map(|(index, word)| {
            let own = times.get(index).filter(|_| times.len() == count);
            let begins = own.and_then(|time| time.get(0)).and_then(Value::as_f64);
            let spread = index as f64 / count as f64 * length;
            (begins.map_or(spread, |ms| (ms - at).max(0.0)), word)
        })
        .collect()
}

/// Words as captions, each with when it comes up: a new one when the next word won't fit, or after a sentence that
/// fills enough of one.
fn captions_of(words: &[(f64, &str)]) -> Vec<(f64, String)> {
    let mut lines: Vec<(f64, String)> = Vec::new();
    for (at, word) in words {
        let room = lines.last().filter(|(_, line)| {
            let long = line.chars().count();
            let ended = line
                .trim_end_matches(['"', '\'', '”', '’', ')', ']'])
                .ends_with(['.', '!', '?', '…']);
            long + 1 + word.chars().count() <= CAPTION_CHARS && !(ended && long >= SENTENCE_CHARS)
        });
        match (room.is_some(), lines.last_mut()) {
            (true, Some((_, line))) => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push((*at, (*word).to_owned())),
        }
    }
    lines
}

/// The site's card: `#101010`, its words in `#ededed`.
const CARD_BACK: Rgba = Rgba([0.063, 0.063, 0.063, 1.0]);
const CARD_WORDS: Rgba = Rgba([0.93, 0.93, 0.93, 1.0]);

fn text(text: &str, y: f32, style: TextStyle) -> Value {
    let style = TextStyle {
        weight: 500,
        glow: Glow {
            enabled: false,
            ..Glow::default()
        },
        ..style
    };
    json!({ "type": "text", "text": text, "style": style, "transform": { "y": y } })
}

/// A cut-in's words, as big as lets them all fit.
fn card(words: &str) -> Value {
    let size = WIDTH / 100.0 * (60.0 / (words.chars().count().max(1) as f32).sqrt()).min(4.7);
    let style = TextStyle {
        size,
        color: CARD_WORDS,
        tracking: -0.02 * size,
        line_height: 1.42,
        max_width: Some(WIDTH * 0.84),
        align: TextAlign::Left,
        ..TextStyle::default()
    };
    text(words, 0.0, style)
}

fn caption(words: &str) -> Value {
    let size = WIDTH * 0.034;
    let style = TextStyle {
        size,
        tracking: -0.01 * size,
        line_height: 1.35,
        max_width: Some(WIDTH * 0.84),
        background: Some(TextBox {
            opacity: 0.78,
            pad_x: 20.0,
            pad_y: 10.0,
            ..TextBox::default()
        }),
        ..TextStyle::default()
    };
    text(words, HEIGHT * 0.35, style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use edit_core::ClipContent;

    fn many(word: &str, count: usize) -> String {
        vec![word; count].join(" ")
    }

    fn script() -> Value {
        let word = |id: &str, text: &str, start: f64| json!({"id": id, "text": text, "startMs": start, "endMs": start + 300.0});
        json!({
            "id": "a1", "title": "Case",
            "clips": [
                {"id": "f1", "startMs": 10_000, "endMs": 14_000},
                // Twenty words: said in 8 s, up for 4.
                {"id": "n1", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": many("word", 20)},
                {"id": "n2", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": " "},
                {"id": "f2", "startMs": 60_000, "endMs": 62_000},
                {"id": "f3", "startMs": 90_000, "endMs": 93_000},
                {"id": "n3", "kind": "cut-in", "startMs": 0, "endMs": 3000, "narration": many("more", 10)}
            ],
            "words": [
                word("w1", "Get", 10_500.0), word("w2", "on", 10_800.0), word("w3", "the", 11_100.0), word("w4", "grund", 11_400.0),
                word("w5", "right", 11_700.0), word("w6", "now.", 12_000.0), word("w7", "Hands!", 13_000.0), word("w8", "Yes.", 90_000.0)
            ],
            "corrections": {"w4": "ground"}
        })
    }

    fn cut_of(script: &Value, shown: Shown, sound: bool) -> RoughCut {
        let source = json!({"path": "/p.mp4", "width": 854, "height": 480, "fps": 30.0, "durationMs": 100_000.0, "sound": sound});
        RoughCut::new(script, &source, shown).unwrap()
    }

    fn cut(captions: bool, sound: bool) -> RoughCut {
        let shown = Shown {
            captions,
            ..Shown::ALL
        };
        cut_of(&script(), shown, sound)
    }

    fn words(cut: &RoughCut) -> Vec<(i64, i64, String)> {
        let texts = cut
            .project
            .clips
            .iter()
            .filter_map(|clip| match &clip.content {
                ClipContent::Text { text, .. } => Some((clip.start, clip.end(), text.clone())),
                _ => None,
            });
        texts.collect()
    }

    #[test]
    fn a_script_plays_its_footage_captioned_and_each_cut_in_on_a_card() {
        let cut = cut(true, true);
        assert!(cut.project.validate().is_ok());
        // 4 s of footage, 4 s of card, 5 s of footage, 2 s of card.
        assert_eq!(cut.project.duration(), 450);
        assert_eq!(cut.length(), 21_000.0);
        let shown = words(&cut);
        assert_eq!(shown[0], (0, 90, "Get on the ground right now.".to_owned()));
        assert_eq!(shown[1], (90, 120, "Hands!".to_owned()));
        assert_eq!((shown[2].0, shown[2].1), (120, 240));
        // Footage with nothing said in it has no caption.
        assert_eq!(shown[3], (300, 390, "Yes.".to_owned()));
        assert_eq!(shown.len(), 5);
        let heard = |cut: &RoughCut| {
            let clips = cut.project.clips.iter();
            clips
                .filter(|clip| matches!(clip.content, ClipContent::Audio { .. }))
                .count()
        };
        assert_eq!(heard(&cut), 3);
        let bare = self::cut(false, false);
        assert_eq!((words(&bare).len(), heard(&bare)), (2, 0));
    }

    #[test]
    fn times_are_the_review_links_though_cards_are_up_for_half_as_long() {
        let cut = cut(true, true);
        assert_eq!(cut.frame_at(2_000.0), 60);
        assert_eq!(cut.frame_at(8_000.0), 180, "halfway through the card");
        assert_eq!(cut.frame_at(12_000.0), 240);
        assert_eq!(cut.frame_at(99_000.0), 450);
        assert_eq!(
            (cut.on_cut(12_044.0), cut.on_cut(11_900.0)),
            (12_000.0, 12_000.0)
        );
        assert_eq!(cut.on_cut(12_800.0), 12_800.0);
        assert_eq!(
            cut.script(3_000.0, 12_500.0),
            [
                json!({"at": 0.0, "footage": "0:10–0:14"}),
                json!({"at": 4.0, "cut_in": 1, "words": many("word", 20)}),
                json!({"at": 12.0, "footage": "1:00–1:02"}),
            ]
        );
    }

    #[test]
    fn a_cut_in_comes_with_the_footage_that_leads_into_it() {
        let cut = cut(true, true);
        assert_eq!(cut.around(1, 60_000.0), Some((0.0, 12_000.0)));
        assert_eq!(cut.around(3, 60_000.0), Some((12_000.0, 21_000.0)));
        assert_eq!(cut.around(3, 6_000.0), Some((15_000.0, 21_000.0)));
        assert_eq!(cut.around(2, 60_000.0), None, "it has no words yet");
        assert_eq!(cut.around(4, 60_000.0), None);
    }

    #[test]
    fn cut_ins_left_out_take_no_time_and_the_clock_stays_the_links() {
        let shown = Shown {
            cut_ins: false,
            ..Shown::ALL
        };
        let cut = cut_of(&script(), shown, true);
        assert!(cut.project.validate().is_ok());
        assert_eq!((cut.project.duration(), cut.length()), (270, 21_000.0));
        let words = words(&cut);
        assert_eq!(words.len(), 3, "captions alone");
        assert_eq!((words[2].0, words[2].1), (180, 270));
        // Both ends of the cut-in are the one cut.
        assert_eq!((cut.frame_at(4_000.0), cut.frame_at(12_000.0)), (120, 120));
        assert_eq!(cut.around(1, 60_000.0), Some((0.0, 12_000.0)));
        assert_eq!(
            cut.script(3_000.0, 12_500.0),
            [
                json!({"at": 0.0, "footage": "0:10–0:14"}),
                json!({"at": 12.0, "footage": "1:00–1:02"}),
            ]
        );
    }

    #[test]
    fn a_script_with_nothing_in_it_has_no_length() {
        let cut = cut_of(&json!({"id": "a"}), Shown::ALL, true);
        assert_eq!((cut.length(), cut.frame_at(5.0)), (0.0, 0));
    }
}
