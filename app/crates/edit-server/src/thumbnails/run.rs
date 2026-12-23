//! A thumbnail's conversation with the person's own Claude Code (thumbnails/run.ts): Claude makes pictures on the
//! team's OpenArt accounts (drafts, a base cleaned of its overlays), lays the thumbnail out in layers (the picture,
//! its adjustments, the team's overlays, captions with their box, stroke and drop shadow) and looks at it drawn as
//! the person sees it (render.rs) before it says it's done. Its tools, served at `/mcp/thumbnails/<token>` for this
//! turn alone, check and save at once, so the page shows each change as it's made.
//!
//! Two turns at a time on a Mac; a turn another Mac holds is that Mac's while its lease holds (run_lease.rs), and its
//! ending is in jobs.json until the cloud has it. Before Edit stops, each turn stops without an ending, its job left
//! as it was, so the next start carries it on as the same turn (`resume_run`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::design::{
    changed, comment_mut, comment_of, describe, describe_comments, design_of, make_version,
    open_comments, record, remove_version, reply, same_design, step, switch_version, take_final,
};
use super::render::{self, Area, Options as DrawOptions};
use super::types::{
    asset_of, asset_ref, Design, Settled, ThumbImage, ThumbRun, ThumbTurn, Thumbnail, FONTS,
    HEIGHT, WIDTH,
};
use super::{assets, cloud, graphics, openart, review, size};
use crate::agent::pictures::{inline_pictures, picture_file};
use crate::export_capacity::THIS_MACHINE;
use crate::ideas::frames;
use crate::ideas::sources::clock;
use crate::ideas::types::{hex_token, short_id};
use crate::jobs::{self, Job};
use crate::lanes;
use crate::mcp::scoped::{self, Server, ToolFuture, ToolResult};
use crate::run_lease;
use crate::team_docs::{now, Failure};
use crate::team_turn::{self, Live, Question, Stop};
use crate::{diag, App};

/// Turns at once on one Mac.
pub const AT_ONCE: usize = 2;
/// Turns of the conversation that go back to Claude.
const SENT_TURNS: usize = 14;
/// Turns kept with the thumbnail.
const KEPT_TURNS: usize = 80;
/// A turn's lease is taken in the cloud when it answers, so two Macs never run on one thumbnail.
const LEASE_SETTLE_MS: u64 = 15_000;

/// A turn on this Mac: its live words and tools, and how to stop it.
pub struct Running {
    pub live: Arc<Mutex<Live>>,
    pub stop: Stop,
    pub step: Mutex<String>,
    pub started_at: i64,
    /// Its ending is being saved.
    pub ending: AtomicBool,
    /// Stopped by the person (its ending is theirs), not by a restart.
    pub stopped: AtomicBool,
}

impl Running {
    fn new(started_at: i64) -> Self {
        Self {
            live: Arc::new(Mutex::new(Live::new())),
            stop: Stop::default(),
            step: Mutex::new("Waiting for a turn".to_owned()),
            started_at,
            ending: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }
}

/// What a turn on this Mac is doing now, for the page: `{said, tools, step}`.
pub fn live_of(app: &App, id: &str) -> Option<Value> {
    let running = app.thumbnails.runs.lock().get(id).cloned()?;
    let live = running.live.lock();
    let step = if running.ending.load(Ordering::Acquire) {
        "Saving how it ended".to_owned()
    } else {
        running.step.lock().clone()
    };
    Some(json!({ "said": live.text, "tools": live.tools(), "step": step }))
}

pub fn is_running(app: &App, id: &str) -> bool {
    app.thumbnails.runs.lock().contains_key(id)
}

/// Stops this Mac's turn on a thumbnail.
pub fn stop(app: &App, id: &str) -> bool {
    let Some(running) = app.thumbnails.runs.lock().get(id).cloned() else {
        return false;
    };
    running.stopped.store(true, Ordering::Release);
    running.stop.stop();
    true
}

/// A turn's state as a page shows it: going on a Mac that stopped renewing its lease, stopped (with why).
pub fn stale(run: &ThumbRun) -> ThumbRun {
    if run_lease::going(&run.state) && run_lease::lapsed(run.started_at, run.renewed_at, now()) {
        ThumbRun {
            state: "stopped".to_owned(),
            error: Some(run_lease::stale_error(&run.holder)),
            ..run.clone()
        }
    } else {
        run.clone()
    }
}

// ------------------------------------------------------------------------------------------------------ the tools

/// One turn's tools and what they know.
struct Working {
    id: String,
    by: String,
    folder: PathBuf,
    stop: Stop,
    changed: AtomicBool,
    made: AtomicUsize,
    /// The person's words this turn, kept with each picture made.
    asked: String,
    channel: Option<String>,
    /// That channel's Thumbnails lane, with the lane's own tools.
    place: Option<lanes::Place>,
    /// YouTube videos looked up this turn, by id.
    videos: tokio::sync::Mutex<HashMap<String, frames::Video>>,
}

struct Tools {
    app: Weak<App>,
    working: Arc<Working>,
}

impl scoped::Session for Tools {
    fn channel(&self) -> Option<String> {
        self.working.channel.clone()
    }

    fn tools(&self) -> Vec<Value> {
        let mut all = tools();
        all.extend(graphics::tools());
        if self.working.place.is_some() {
            all.extend(lanes::tools_for("thumbnails"));
        }
        all
    }

    fn call(&self, name: &str, args: Value) -> ToolFuture {
        let app = self.app.upgrade();
        let working = Arc::clone(&self.working);
        let name = name.to_owned();
        Box::pin(async move {
            let Some(app) = app else {
                return ToolResult::text(Server::Thumbnails.ended(), true);
            };
            let answered = if graphics::NAMES.contains(&name.as_str()) {
                match get(&app, &working.id).await {
                    Ok(thumb) => {
                        let turn = graphics::Turn {
                            id: working.id.clone(),
                            by: working.by.clone(),
                            folder: working.folder.clone(),
                            channel: working.channel.clone(),
                        };
                        graphics::call(&app, &turn, &thumb, &name, &args).await
                    }
                    Err(error) => Err(error),
                }
            } else {
                match &working.place {
                    Some(place) if lanes::TOOL_NAMES.contains(&name.as_str()) => {
                        lanes::call(&app, place, &name, &args).await
                    }
                    _ => call(&app, &working, &name, &args).await,
                }
            };
            match answered {
                Ok(text) => ToolResult::text(text, false),
                Err(error) => ToolResult::text(error, true),
            }
        })
    }
}

/// The model a picture is made on when Claude names none, in the team's order (Sphe, Nov 3): Nano Banana Pro for a
/// new or complex picture, Nano Banana 2 for a touch-up of a picture given, Seedream Pro when Pro's look isn't wanted.
const COMPLEX_MODELS: [&str; 7] = [
    r"(?i)nano[\s-]?banana[\s-]?pro",
    r"(?i)seedream.*pro",
    r"(?i)seedream",
    r"(?i)nano[\s-]?banana[\s-]?2",
    r"(?i)nano[\s-]?banana",
    r"(?i)gpt[\s-]?image",
    r"(?i)flux.*kontext",
];
const TOUCH_UP_MODELS: [&str; 7] = [
    r"(?i)nano[\s-]?banana[\s-]?2",
    r"(?i)nano[\s-]?banana[\s-]?pro",
    r"(?i)seedream.*pro",
    r"(?i)seedream",
    r"(?i)nano[\s-]?banana",
    r"(?i)gpt[\s-]?image",
    r"(?i)flux.*kontext",
];

/// OpenArt's balance too low for the model asked for: which service, who adds credit, what then.
pub fn low_on_credit(model: &str) -> String {
    format!("OpenArt is low on credit for {model}: an admin needs to add OpenArt credit, then ask for the picture again.")
}

/// The house's pick from OpenArt's models: a touch-up takes Nano Banana 2 first, a new or complex picture Nano
/// Banana Pro. The pick the account can't afford is said plainly, never swapped for a weaker model in silence.
pub fn pick_model(list: &[openart::Model], edits: bool) -> Result<Option<String>, String> {
    let able: Vec<&openart::Model> = list.iter().filter(|one| !edits || one.edits).collect();
    for pattern in if edits {
        TOUCH_UP_MODELS
    } else {
        COMPLEX_MODELS
    } {
        let Ok(pattern) = regex::Regex::new(pattern) else {
            continue;
        };
        let Some(found) = able
            .iter()
            .find(|one| pattern.is_match(&one.id) || pattern.is_match(&one.name))
        else {
            continue;
        };
        if !found.affordable {
            return Err(low_on_credit(&found.name));
        }
        return Ok(Some(found.id.clone()));
    }
    let usable: Vec<&&openart::Model> = able.iter().filter(|one| one.affordable).collect();
    if usable.is_empty() {
        if let Some(first) = able.first() {
            return Err(low_on_credit(&first.name));
        }
    }
    Ok(usable.first().map(|one| one.id.clone()))
}

/// The tools of a thumbnail's turn, as Claude's list says them (graphics.rs adds its own): run.ts's list as it is,
/// `@@MACHINE@@` the machine it runs on.
pub fn tools() -> Vec<Value> {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS
        .get_or_init(|| {
            serde_json::from_str(&TOOLS_JSON.replace("@@MACHINE@@", THIS_MACHINE))
                .unwrap_or_default()
        })
        .clone()
}

const TOOLS_JSON: &str = r##"[
  {
    "name": "make_picture",
    "description": "Make a picture on OpenArt (the team's account in use; it costs credits, so make what you mean to use). From the prompt alone, or from pictures you give (references: the thumbnail's image ids or asset:<id>): an edit of one (\"remove every overlay, caption, logo and bodycam text; keep everything else exactly as it is\"), or a new picture using them. A small detail added to the scene already on the canvas (\"add children in the background\") takes that base image's id as the only reference and a prompt that adds the detail and keeps everything else exactly as it is. Left unnamed, the model is the house's: Nano Banana Pro for a new or complex picture, Nano Banana 2 for a touch-up of a picture given; name Seedream Pro (from openart_models) when Pro's look isn't wanted. It's added to the thumbnail's images; Read the file it names before you use it. A main subject in it looks at us (into the eyes of the POV, about 15 cm above the lens) unless the person asked otherwise: say so in the prompt.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "prompt": {
          "type": "string"
        },
        "references": {
          "type": "array",
          "items": {
            "type": "string"
          },
          "maxItems": 6
        },
        "model": {
          "type": "string",
          "description": "An OpenArt model id from openart_models; left out, the house's default (Nano Banana Pro, or Nano Banana 2 for a touch-up of a picture given)."
        },
        "aspect_ratio": {
          "type": "string",
          "description": "Default \"16:9\"."
        },
        "name": {
          "type": "string",
          "description": "What it is, for the images list (\"base, overlays removed\")."
        },
        "options": {
          "type": "object",
          "description": "The model's own options (model_options names them)."
        }
      },
      "required": [
        "prompt"
      ]
    }
  },
  {
    "name": "picture_prompt",
    "description": "A made picture's stored prompts, pulled again at any time (long after the chat has moved on): the person's own request that turn, and the exact OpenArt prompt and model that made it. For a different moment, framing or scene, start from that exact prompt and change the one thing asked, not a new prompt from memory. A small detail added to the scene that's already there is not this: make_picture with that picture as the only reference.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "image": {
          "type": "string",
          "description": "The picture's image id."
        }
      },
      "required": [
        "image"
      ]
    }
  },
  {
    "name": "new_version",
    "description": "Start another version of this thumbnail (V2, then V3…): the layout as it stands is kept as V1 if it isn't a version yet, and a copy of it becomes the new version, showing. Each version keeps its own layers from there. Only when the person asks for another version.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {}
    }
  },
  {
    "name": "switch_version",
    "description": "Work on another version of this thumbnail (its name, V1 / V2…): your tools change and draw that one from here. The person's own view doesn't move, so look at or compare other versions freely. The one left keeps its layers. Draws it: Read it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "version": {
          "type": "string"
        }
      },
      "required": [
        "version"
      ]
    }
  },
  {
    "name": "remove_version",
    "description": "Remove a version when the person asks (its name, V1 / V2…). The ones after it move down a number (remove V1 and V2 becomes V1), so use the new names from then on. If it was showing, the one beside it shows; if it was final, the one showing becomes final. Draws what's showing: Read it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "version": {
          "type": "string"
        }
      },
      "required": [
        "version"
      ]
    }
  },
  {
    "name": "take_final",
    "description": "Take a version as the final one (what the team ships), whichever is showing: its name, V1 / V2…. Only when the person picks it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "version": {
          "type": "string"
        }
      },
      "required": [
        "version"
      ]
    }
  },
  {
    "name": "openart_models",
    "description": "OpenArt's image models on the team's account: id, name, credits a picture, whether it edits pictures you give it. Only when the default won't do.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {}
    }
  },
  {
    "name": "model_options",
    "description": "One OpenArt model's options (its aspect ratios, quality, resolution…) for make_picture's options.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "model": {
          "type": "string"
        },
        "edits": {
          "type": "boolean"
        }
      },
      "required": [
        "model"
      ]
    }
  },
  {
    "name": "set_layers",
    "description": "Lay the thumbnail out: its whole list of layers, bottom first (the picture, then overlays, then text). One editable layer per thing: the picture's adjustments live on its layer, a caption is its own text layer. Layers you name by id keep what you leave out. Draws it and names the file: Read it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "layers": {
          "type": "array",
          "items": {
            "type": "object",
            "description": "A layer. Picture: {kind:\"image\", source (an image id, or asset:<id> for a library overlay), x, y, width, height (canvas px; the canvas is 1280×720), fit (\"cover\" | \"contain\" | \"stretch\"), zoom (cover: 1+), focusX/focusY (cover: 0…1, the point kept in the middle), flip, rotation, opacity (0…100), mask {x, y, width, height, feather} (only an oval of it shows, in canvas px, its edge fading over feather px; null takes it off), adjust {exposure in stops (-5…+5, as +0.60), contrast, saturation, vibrance, warmth, shadows, highlights: -100…100; vignette, sharpen: 0…100}, quality (0…10, as Photoshop's JPEG quality: 10 is the picture as it is, about 4 looks like real bodycam or CCTV footage, 0 is badly pixelated. Set it on the picture the person names; said of the footage as a whole, on it and on people cut out over it, together; never on an overlay or a graphic with words), shadow}. Text: {kind:\"text\", text (shown in lower case unless casing is \"keep\" or \"upper\"), x, y (its centre), width (wraps there), font, weight (100…900), size (px), color, align, lineHeight, casing (\"keep\" | \"upper\"; left out is lower case), italic, rotation, box {color, opacity, padX, padY, radius} (a solid box behind it), stroke {color, width}, shadow {color, opacity, angle, distance, spread (0…100), size}}. White and red (no box) is Arabic-font-2013 with no stroke and the house shadow (opacity 100, spread 36, size 32, angle 90): do not send stroke (one sent, or already on the layer, is dropped). Leave shadow out. A black box is ITC Avant Garde Gothic. Give id and name to keep track; anything left out keeps its value (a change) or the default.",
            "additionalProperties": true
          },
          "maxItems": 40
        }
      },
      "required": [
        "layers"
      ]
    }
  },
  {
    "name": "change_layers",
    "description": "Change some layers in place (each by id, only what you give), add some on top (add), remove some (remove: ids), or reorder them all (order: every id, bottom first). To change a picture's grade or a caption's words or style, change its layer by id — never add a copy on top of it. Draws it and names the file: Read it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "changes": {
          "type": "array",
          "items": {
            "type": "object",
            "description": "A layer. Picture: {kind:\"image\", source (an image id, or asset:<id> for a library overlay), x, y, width, height (canvas px; the canvas is 1280×720), fit (\"cover\" | \"contain\" | \"stretch\"), zoom (cover: 1+), focusX/focusY (cover: 0…1, the point kept in the middle), flip, rotation, opacity (0…100), mask {x, y, width, height, feather} (only an oval of it shows, in canvas px, its edge fading over feather px; null takes it off), adjust {exposure in stops (-5…+5, as +0.60), contrast, saturation, vibrance, warmth, shadows, highlights: -100…100; vignette, sharpen: 0…100}, quality (0…10, as Photoshop's JPEG quality: 10 is the picture as it is, about 4 looks like real bodycam or CCTV footage, 0 is badly pixelated. Set it on the picture the person names; said of the footage as a whole, on it and on people cut out over it, together; never on an overlay or a graphic with words), shadow}. Text: {kind:\"text\", text (shown in lower case unless casing is \"keep\" or \"upper\"), x, y (its centre), width (wraps there), font, weight (100…900), size (px), color, align, lineHeight, casing (\"keep\" | \"upper\"; left out is lower case), italic, rotation, box {color, opacity, padX, padY, radius} (a solid box behind it), stroke {color, width}, shadow {color, opacity, angle, distance, spread (0…100), size}}. White and red (no box) is Arabic-font-2013 with no stroke and the house shadow (opacity 100, spread 36, size 32, angle 90): do not send stroke (one sent, or already on the layer, is dropped). Leave shadow out. A black box is ITC Avant Garde Gothic. Give id and name to keep track; anything left out keeps its value (a change) or the default.",
            "additionalProperties": true
          }
        },
        "add": {
          "type": "array",
          "items": {
            "type": "object",
            "description": "A layer. Picture: {kind:\"image\", source (an image id, or asset:<id> for a library overlay), x, y, width, height (canvas px; the canvas is 1280×720), fit (\"cover\" | \"contain\" | \"stretch\"), zoom (cover: 1+), focusX/focusY (cover: 0…1, the point kept in the middle), flip, rotation, opacity (0…100), mask {x, y, width, height, feather} (only an oval of it shows, in canvas px, its edge fading over feather px; null takes it off), adjust {exposure in stops (-5…+5, as +0.60), contrast, saturation, vibrance, warmth, shadows, highlights: -100…100; vignette, sharpen: 0…100}, quality (0…10, as Photoshop's JPEG quality: 10 is the picture as it is, about 4 looks like real bodycam or CCTV footage, 0 is badly pixelated. Set it on the picture the person names; said of the footage as a whole, on it and on people cut out over it, together; never on an overlay or a graphic with words), shadow}. Text: {kind:\"text\", text (shown in lower case unless casing is \"keep\" or \"upper\"), x, y (its centre), width (wraps there), font, weight (100…900), size (px), color, align, lineHeight, casing (\"keep\" | \"upper\"; left out is lower case), italic, rotation, box {color, opacity, padX, padY, radius} (a solid box behind it), stroke {color, width}, shadow {color, opacity, angle, distance, spread (0…100), size}}. White and red (no box) is Arabic-font-2013 with no stroke and the house shadow (opacity 100, spread 36, size 32, angle 90): do not send stroke (one sent, or already on the layer, is dropped). Leave shadow out. A black box is ITC Avant Garde Gothic. Give id and name to keep track; anything left out keeps its value (a change) or the default.",
            "additionalProperties": true
          }
        },
        "remove": {
          "type": "array",
          "items": {
            "type": "string"
          }
        },
        "order": {
          "type": "array",
          "items": {
            "type": "string"
          }
        }
      }
    }
  },
  {
    "name": "undo",
    "description": "Step the layout back (steps: how many, default 1): the person's changes and yours are one timeline, newest first, as “Recent changes” lists them. Draws it: Read it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "steps": {
          "type": "number"
        }
      }
    }
  },
  {
    "name": "redo",
    "description": "Take back an undo (steps: how many, default 1). Draws it: Read it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "steps": {
          "type": "number"
        }
      }
    }
  },
  {
    "name": "look",
    "description": "The thumbnail drawn as it is now: the version you're working on, or another (version: V1…) without switching to it. grid: true adds a grid every 160 px across and 120 down, labelled, for placing things exactly; comments: true marks the open comments' pins on it, numbered. Read the file it names.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "version": {
          "type": "string"
        },
        "grid": {
          "type": "boolean"
        },
        "comments": {
          "type": "boolean"
        }
      }
    }
  },
  {
    "name": "compare",
    "description": "Two to four pictures side by side, the same area of each blown up and labelled: to check an edit against what it had to keep. Each is an image id, a version's name (V1…) as it's drawn, or \"showing\". area: {x, y, width, height} in canvas px (1280×720) — the part to judge (his eyes, a face, a caption) — or comment: \"#5\" for the area round its pin; left out, the whole frame. Read the file it names, and judge each point plainly (\"gaze: up-left in the first, straight ahead in the second\").",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "pictures": {
          "type": "array",
          "items": {
            "type": "string"
          },
          "minItems": 2,
          "maxItems": 4
        },
        "area": {
          "type": "object",
          "properties": {
            "x": {
              "type": "number"
            },
            "y": {
              "type": "number"
            },
            "width": {
              "type": "number"
            },
            "height": {
              "type": "number"
            }
          },
          "required": [
            "x",
            "y",
            "width",
            "height"
          ]
        },
        "comment": {
          "type": "string"
        }
      },
      "required": [
        "pictures"
      ]
    }
  },
  {
    "name": "comments",
    "description": "The open comments on the thumbnail as they are now (the team may pin one while you work): each with its number, version, pin and replies, and the version showing drawn with its pins. Run it before you finish any turn that changed the thumbnail: do what's new on the version showing; ask about those on other versions.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {}
    }
  },
  {
    "name": "remove_comment",
    "description": "Take a comment off the thumbnail for good (#3), only when the person asks to remove or delete it. One that's done is settled, not removed.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "comment": {
          "type": "string"
        }
      },
      "required": [
        "comment"
      ]
    }
  },
  {
    "name": "look_at_comment",
    "description": "A close look at the area a comment is pinned to (#3): that part of its version blown up to the whole size, the pin marked. Read the file it names.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "comment": {
          "type": "string"
        }
      },
      "required": [
        "comment"
      ]
    }
  },
  {
    "name": "reply_to_comment",
    "description": "Answer a comment on the thumbnail (#3), shown under it for the person: when you can't quite do what it asks, or need to say what you did differently and why. The comment stays open. Say it in your message too.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "comment": {
          "type": "string"
        },
        "text": {
          "type": "string"
        }
      },
      "required": [
        "comment",
        "text"
      ]
    }
  },
  {
    "name": "settle_comment",
    "description": "Settle a comment (#3) once what it asks is done and you've looked at it done: it's kept, and leaves the page. note: what you did, in a line.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "comment": {
          "type": "string"
        },
        "note": {
          "type": "string"
        }
      },
      "required": [
        "comment"
      ]
    }
  },
  {
    "name": "cut_out",
    "description": "Lift a picture's subject out exactly, its own pixels (Photos' \"Copy Subject\", on @@MACHINE@@, no credits): the rest of the picture transparent, at the picture's own size, added to the thumbnail's images. point: [x, y] from 0 to 1 across and down the picture, on the subject you want (his face), else every subject in it. For \"bring him over from V2\", \"he's perfect there\": never ask OpenArt to redraw a subject the person likes — cut him out and lay him over the other base as an image layer. The same box as the layer of the picture he came from puts him where he was; move or size him to sit right. Grade him to the scene's light on his own layer, then compare close: his edges, and none of the old subject showing behind (size him a touch bigger to cover, or make the base clean of the old subject first with make_picture). Read the file it names.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "image": {
          "type": "string",
          "description": "The picture's image id (a version's base: its layers name it)."
        },
        "point": {
          "type": "array",
          "items": {
            "type": "number"
          },
          "minItems": 2,
          "maxItems": 2
        },
        "name": {
          "type": "string"
        }
      },
      "required": [
        "image"
      ]
    }
  },
  {
    "name": "flatten",
    "description": "The layout's pictures drawn into one picture (1280×720), added to the thumbnail's images: the composite to hand OpenArt for a pass over the whole (light that makes a pasted-in subject belong). Its overlays and captions are left out unless include_all; layers: the ids to draw (bottom first), else every picture layer. Read the file it names.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "layers": {
          "type": "array",
          "items": {
            "type": "string"
          }
        },
        "include_all": {
          "type": "boolean"
        },
        "name": {
          "type": "string"
        }
      }
    }
  },
  {
    "name": "scan_video",
    "description": "Look through a YouTube video as its storyboard: sheets of small pictures, one every few seconds, nine to a sheet, to find the moment a frame for the thumbnail should come from (the house, the subject's face). video: its link. Without from and to, the whole video (spread over 16 sheets when it's longer than about thirteen minutes); with them (\"m:ss\"), that stretch. Read the sheets it names, then grab_frames at the moments you want.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "video": {
          "type": "string"
        },
        "from": {
          "type": "string"
        },
        "to": {
          "type": "string"
        }
      },
      "required": [
        "video"
      ]
    }
  },
  {
    "name": "grab_frames",
    "description": "Full-size frames of a YouTube video (up to 1080p) at these times (\"m:ss\", 1–6), each the sharpest within a second of the time asked, added to the thumbnail's images (a base, a subject to cut out, a reference for make_picture). thumbnail: true adds the video's own thumbnail, with or without times. video: its link. Read the files it names.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "video": {
          "type": "string"
        },
        "times": {
          "type": "array",
          "items": {
            "type": "string"
          },
          "minItems": 1,
          "maxItems": 6
        },
        "thumbnail": {
          "type": "boolean"
        }
      },
      "required": [
        "video"
      ]
    }
  },
  {
    "name": "rename",
    "description": "Name the thumbnail (the video or idea it's for), as the list shows it.",
    "inputSchema": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "title": {
          "type": "string"
        }
      },
      "required": [
        "title"
      ]
    }
  }
]"##;

/// A thumbnail as it is now (refused when it was deleted).
async fn get(app: &Arc<App>, id: &str) -> Result<Thumbnail, String> {
    match app.thumbnails.docs.get(id).await {
        Ok(Some((thumb, _))) => Ok(thumb),
        Ok(None) => Err("This thumbnail was deleted.".to_owned()),
        Err(error) => Err(error.message()),
    }
}

/// A change on the thumbnail (`Ok(false)`: nothing to change); a refusal said in its words.
async fn change(
    app: &Arc<App>,
    id: &str,
    by: &str,
    make: impl Fn(&mut Thumbnail) -> Result<bool, String> + Send + Sync + 'static,
) -> Result<Thumbnail, String> {
    app.thumbnails
        .docs
        .change(
            id,
            by,
            Arc::new(move |thumb: &mut Thumbnail| make(thumb).map_err(Failure::Said)),
            None,
        )
        .await
        .map(|(thumb, _)| thumb)
        .map_err(|error| error.message())
}

/// A value a change found, for after it (changes may be made again on a newer copy: the last one counts).
fn slot<T: Send + 'static>() -> Arc<Mutex<Option<T>>> {
    Arc::new(Mutex::new(None))
}

fn taken<T>(slot: &Arc<Mutex<Option<T>>>) -> Result<T, String> {
    slot.lock()
        .take()
        .ok_or_else(|| "The change didn't land.".to_owned())
}

/// The pictures a layer may show: the thumbnail's images, the library's, and any already on it (an overlay stays
/// when the library can't be read, or was taken out of it).
async fn sources_of(app: &Arc<App>, thumb: &Thumbnail) -> HashSet<String> {
    let library = assets::all_or_none(app).await;
    thumb
        .images
        .iter()
        .map(|one| one.id.clone())
        .chain(
            library
                .iter()
                .filter_map(|one| one.get("id").and_then(Value::as_str))
                .map(asset_ref),
        )
        .chain(
            thumb
                .design
                .layers
                .iter()
                .filter_map(|layer| layer.get("source").and_then(Value::as_str))
                .filter(|source| asset_of(source).is_some())
                .map(str::to_owned),
        )
        .collect()
}

fn extension_of(key: &str) -> &str {
    key.rsplit('.').next().unwrap_or("png")
}

/// A picture in the turn's folder, named by its id, for Claude to read.
async fn file_of(app: &Arc<App>, working: &Working, image: &ThumbImage) -> Result<PathBuf, String> {
    let path = working
        .folder
        .join(format!("{}.{}", image.id, extension_of(&image.key)));
    if !path.exists() {
        let from = assets::local_path(app, &image.key)
            .await
            .map_err(|error| error.message())?;
        std::fs::copy(from, &path).map_err(|error| error.to_string())?;
    }
    Ok(path)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// The design drawn into the turn's folder (and, without the grid, kept as the thumbnail's render).
async fn drawn(
    app: &Arc<App>,
    working: &Working,
    design: &Design,
    grid: bool,
) -> Result<String, String> {
    let (bytes, missing) = render::draw(
        app,
        &working.id,
        design,
        DrawOptions {
            grid,
            ..DrawOptions::default()
        },
    )
    .await?;
    let path = working.folder.join(format!(
        "look-{}{}.png",
        now(),
        if grid { "-grid" } else { "" }
    ));
    write(&path, &bytes)?;
    if !grid {
        let key = cloud::put(app, &working.id, bytes, "image/png", "png").await?;
        let design = design.clone();
        change(app, &working.id, &working.by, move |thumb| {
            if !same_design(&thumb.design, &design) {
                return Ok(false);
            }
            thumb.render = Some(super::types::Render {
                key: key.clone(),
                at: now(),
            });
            Ok(true)
        })
        .await?;
    }
    Ok(format!(
        "{}{}",
        path.display(),
        if missing.is_empty() {
            String::new()
        } else {
            format!("\n(Not drawn, missing: {})", missing.join(", "))
        }
    ))
}

/// After a change, the comments on the version showing that Claude hasn't settled or answered, so one pinned while
/// it works isn't left behind.
async fn still_open(app: &Arc<App>, id: &str) -> String {
    let Ok(thumb) = get(app, id).await else {
        return String::new();
    };
    let left: Vec<String> = open_comments(&thumb)
        .into_iter()
        .filter(|one| {
            !one.replies
                .iter()
                .flatten()
                .any(|reply| reply.by == "claude")
        })
        .map(|one| format!("#{} ({}, {}) {}: {}", one.n, one.x, one.y, one.by, one.text))
        .collect();
    if left.is_empty() {
        return String::new();
    }
    format!("\nOpen comments on this version not yet settled or answered: {}. They're the team's asks too: do them, settle each one done, or answer why not.", left.join("; "))
}

/// The thumbnail drawn with the open comments' pins on it, for Claude to read.
async fn marked(app: &Arc<App>, working: &Working, thumb: &Thumbnail) -> Result<PathBuf, String> {
    let marks = open_comments(thumb)
        .iter()
        .map(|one| (one.x, one.y, one.n))
        .collect();
    let (bytes, _) = render::draw(
        app,
        &working.id,
        &thumb.design,
        DrawOptions {
            marks,
            ..DrawOptions::default()
        },
    )
    .await?;
    let path = working.folder.join(format!("comments-{}.png", now()));
    write(&path, &bytes)?;
    Ok(path)
}

fn text_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn shown(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn versions_or_one(thumb: &Thumbnail, one: &str) -> String {
    let names = thumb.version_names();
    if names.is_empty() {
        one.to_owned()
    } else {
        names
    }
}

/// A part of the canvas around a comment's pin: half across and half down, kept inside it.
fn around(x: f64, y: f64) -> Area {
    let (width, height) = (WIDTH / 2.0, HEIGHT / 2.0);
    Area {
        x: (x - width / 2.0).clamp(0.0, WIDTH - width),
        y: (y - height / 2.0).clamp(0.0, HEIGHT - height),
        width,
        height,
    }
}

async fn call(
    app: &Arc<App>,
    working: &Working,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    match name {
        "make_picture" => make_picture(app, working, args).await,
        "openart_models" => {
            let list = openart::image_models(app, Some(&working.stop)).await?;
            let complex = pick_model(&list, false).ok().flatten();
            let touch_up = pick_model(&list, true).ok().flatten();
            Ok(list
                .iter()
                .map(|one| {
                    let default = if Some(&one.id) == complex.as_ref()
                        && Some(&one.id) == touch_up.as_ref()
                    {
                        " (the default)"
                    } else if Some(&one.id) == complex.as_ref() {
                        " (default for a new or complex picture)"
                    } else if Some(&one.id) == touch_up.as_ref() {
                        " (default for a touch-up)"
                    } else {
                        ""
                    };
                    format!(
                        "- {}: {}{}{}{}{default}",
                        one.id,
                        one.name,
                        one.credits
                            .map(|credits| format!(", {credits} credits"))
                            .unwrap_or_default(),
                        if one.edits { ", edits pictures" } else { "" },
                        if one.affordable {
                            ""
                        } else {
                            ", NOT affordable now"
                        },
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        "model_options" => {
            let Some(model) = text_arg(args, "model") else {
                return Err("model is an OpenArt model id.".to_owned());
            };
            let edits = args.get("edits").and_then(Value::as_bool) == Some(true);
            let (aspects, options, most) =
                openart::form_of(app, model, edits, Some(&working.stop)).await?;
            let mut lines = vec![
                format!(
                    "Aspect ratios: {}",
                    if aspects.is_empty() {
                        "not set".to_owned()
                    } else {
                        aspects.join(", ")
                    }
                ),
                format!("Pictures it takes: {most}"),
                "Options:".to_owned(),
            ];
            lines.extend(options.iter().map(|one| format!("- {one}")));
            Ok(lines.join("\n"))
        }
        "picture_prompt" => {
            let thumb = get(app, &working.id).await?;
            let wanted = text_arg(args, "image").unwrap_or("");
            let Some(image) = thumb.image(wanted) else {
                return Err(format!(
                    "There's no image {}: give one of the thumbnail's image ids.",
                    shown(args.get("image"))
                ));
            };
            let Some(prompt) = &image.prompt else {
                return Ok(format!(
                    "{} “{}” wasn't made on OpenArt here, so no prompt is stored for it.",
                    image.id, image.name
                ));
            };
            let mut lines = vec![
                format!(
                    "The person's request: {}",
                    image
                        .request
                        .as_deref()
                        .unwrap_or("(not kept — made before requests were kept)")
                ),
                format!(
                    "The exact OpenArt prompt ({}): {prompt}",
                    image.model.as_deref().unwrap_or("unknown model")
                ),
            ];
            if let Some(references) = image.references.as_ref().filter(|one| !one.is_empty()) {
                lines.push(format!("Made from: {}", references.join(", ")));
            }
            lines.push(format!("A small detail added to this scene (“add children in the background”) is not a new prompt from this: make_picture with {} as the only reference, and a prompt that adds the detail and keeps everything else exactly as it is. Start from this prompt only for a different moment, framing or scene.", image.id));
            Ok(lines.join("\n"))
        }
        "new_version" => {
            let made = slot::<(String, Design)>();
            let kept = Arc::clone(&made);
            change(app, &working.id, &working.by, move |thumb| {
                let version = make_version(thumb, "claude");
                *kept.lock() = Some((version.name, thumb.design.clone()));
                Ok(true)
            })
            .await?;
            let (name, design) = taken(&made)?;
            working.changed.store(true, Ordering::Release);
            let path = drawn(app, working, &design, false).await?;
            Ok(format!("Started {name}: a copy of how it stands, now showing; the one before is kept as it was.\n{}\nRead the drawing: {path}", describe(&design)))
        }
        "switch_version" => {
            let Some(wanted) = text_arg(args, "version").map(str::to_owned) else {
                return Err("version is a version's name (V1, V2…).".to_owned());
            };
            let made = slot::<(String, Design)>();
            let kept = Arc::clone(&made);
            change(app, &working.id, &working.by, move |thumb| {
                let Some(version) = switch_version(thumb, &wanted) else {
                    return Err(format!(
                        "There's no version {wanted} to show: {}.",
                        versions_or_one(thumb, "this thumbnail has one version")
                    ));
                };
                *kept.lock() = Some((version.name, thumb.design.clone()));
                Ok(true)
            })
            .await?;
            let (name, design) = taken(&made)?;
            working.changed.store(true, Ordering::Release);
            let path = drawn(app, working, &design, false).await?;
            Ok(format!(
                "Showing {name}.\n{}\nRead the drawing: {path}",
                describe(&design)
            ))
        }
        "remove_version" => {
            let Some(wanted) = text_arg(args, "version").map(str::to_owned) else {
                return Err("version is a version's name (V1, V2…).".to_owned());
            };
            let made = slot::<(super::design::Removed, Design)>();
            let kept = Arc::clone(&made);
            change(app, &working.id, &working.by, move |thumb| {
                if thumb.versions.as_ref().map_or(0, Vec::len) < 2 {
                    return Err("This thumbnail has one version: there's nothing to remove it in favour of.".to_owned());
                }
                let removed = remove_version(thumb, &wanted)?;
                *kept.lock() = Some((removed, thumb.design.clone()));
                Ok(true)
            })
            .await?;
            let (result, design) = taken(&made)?;
            working.changed.store(true, Ordering::Release);
            let path = drawn(app, working, &design, false).await?;
            let moved: Vec<String> = result
                .renamed
                .iter()
                .map(|(from, to)| format!("{from} is now {to}"))
                .collect();
            let left = match &result.showing {
                None => "It has one version again.".to_owned(),
                Some(showing) => format!(
                    "Showing {showing}; {} is final.",
                    result.final_.as_deref().unwrap_or("")
                ),
            };
            Ok(format!(
                "Removed {}.{} {left}\nRead the drawing: {path}",
                result.removed,
                if moved.is_empty() {
                    String::new()
                } else {
                    format!(" {}.", moved.join(", "))
                }
            ))
        }
        "take_final" => {
            let Some(wanted) = text_arg(args, "version").map(str::to_owned) else {
                return Err("version is a version's name (V1, V2…).".to_owned());
            };
            let made = slot::<String>();
            let kept = Arc::clone(&made);
            change(app, &working.id, &working.by, move |thumb| {
                let Some(version) = take_final(thumb, &wanted) else {
                    return Err(format!(
                        "There's no version {wanted}: {}.",
                        versions_or_one(thumb, "this thumbnail has one version")
                    ));
                };
                *kept.lock() = Some(version.name);
                Ok(true)
            })
            .await?;
            Ok(format!("{} is the final version.", taken(&made)?))
        }
        "set_layers" | "change_layers" => {
            let thumb = get(app, &working.id).await?;
            let sources = sources_of(app, &thumb).await;
            let made = slot::<(Design, bool)>();
            let kept = Arc::clone(&made);
            let (whole, args) = (name == "set_layers", args.clone());
            change(app, &working.id, &working.by, move |thumb| {
                let next = if whole {
                    design_of(
                        args.get("layers").unwrap_or(&Value::Null),
                        &thumb.design,
                        &sources,
                    )?
                } else {
                    changed(&thumb.design, &args, &sources)?
                };
                let moved = record(thumb, next.clone(), "claude");
                *kept.lock() = Some((next, moved));
                Ok(moved)
            })
            .await?;
            let (design, moved) = taken(&made)?;
            if !moved {
                return Ok(format!(
                    "Nothing changed: the layout is already that.\n{}",
                    describe(&design)
                ));
            }
            working.changed.store(true, Ordering::Release);
            let path = drawn(app, working, &design, false).await?;
            Ok(format!(
                "Laid out:\n{}\nRead the drawing: {path}{}",
                describe(&design),
                still_open(app, &working.id).await
            ))
        }
        "undo" | "redo" => {
            let back = name == "undo";
            let times = args
                .get("steps")
                .and_then(Value::as_f64)
                .filter(|steps| steps.fract() == 0.0)
                .map_or(1, |steps| steps.clamp(1.0, 10.0) as usize);
            let made = slot::<(Vec<String>, Design)>();
            let kept = Arc::clone(&made);
            change(app, &working.id, &working.by, move |thumb| {
                let mut steps = Vec::new();
                for _ in 0..times {
                    let Some(one) = step(thumb, back) else { break };
                    steps.push(format!(
                        "{} ({})",
                        one.label,
                        if one.by == "claude" {
                            "you"
                        } else {
                            one.by.as_str()
                        }
                    ));
                }
                let any = !steps.is_empty();
                *kept.lock() = Some((steps, thumb.design.clone()));
                Ok(any)
            })
            .await?;
            let (steps, design) = taken(&made)?;
            if steps.is_empty() {
                return Err(if back {
                    "There's nothing to undo."
                } else {
                    "There's nothing to redo."
                }
                .to_owned());
            }
            working.changed.store(true, Ordering::Release);
            let path = drawn(app, working, &design, false).await?;
            Ok(format!(
                "{}: {}.\n{}\nRead the drawing: {path}",
                if back { "Undid" } else { "Redid" },
                steps.join("; "),
                describe(&design)
            ))
        }
        "look" => {
            let thumb = get(app, &working.id).await?;
            let grid = args.get("grid").and_then(Value::as_bool) == Some(true);
            let pins = args.get("comments").and_then(Value::as_bool) == Some(true);
            if let Some(wanted) = text_arg(args, "version").filter(|one| !one.trim().is_empty()) {
                let Some(version) = thumb.version_named(wanted) else {
                    return Err(format!(
                        "There's no version {wanted}: {}.",
                        versions_or_one(&thumb, "it has one version")
                    ));
                };
                if Some(&version.id) != thumb.active_version.as_ref() {
                    let marks = if pins {
                        thumb
                            .comments
                            .iter()
                            .flatten()
                            .filter(|one| {
                                one.settled.is_none() && one.version.as_ref() == Some(&version.id)
                            })
                            .map(|one| (one.x, one.y, one.n))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let (bytes, _) = render::draw(
                        app,
                        &working.id,
                        &version.design,
                        DrawOptions {
                            grid,
                            marks,
                            ..DrawOptions::default()
                        },
                    )
                    .await?;
                    let path = working
                        .folder
                        .join(format!("look-{}-{}.png", version.name, now()));
                    write(&path, &bytes)?;
                    let showing = thumb
                        .versions
                        .iter()
                        .flatten()
                        .find(|one| Some(&one.id) == thumb.active_version.as_ref())
                        .map_or("", |one| one.name.as_str());
                    return Ok(format!(
                        "{}, as it stands (you're still working on {showing}). Read it: {}",
                        version.name,
                        path.display()
                    ));
                }
            }
            if pins {
                return Ok(format!(
                    "Read it: {}",
                    marked(app, working, &thumb).await?.display()
                ));
            }
            Ok(format!(
                "Read it: {}",
                drawn(app, working, &thumb.design, grid).await?
            ))
        }
        "compare" => {
            let thumb = get(app, &working.id).await?;
            let asked: Vec<String> = args
                .get("pictures")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if asked.len() < 2 || asked.len() > 4 {
                return Err(
                    "pictures is two to four: image ids, version names (V1…) or \"showing\"."
                        .to_owned(),
                );
            }
            let mut panels = Vec::new();
            for one in &asked {
                let key = one.trim();
                if let Some(image) = thumb.image(key) {
                    let layer = json!({ "id": "picture", "name": image.name, "kind": "image", "source": image.id, "x": 0, "y": 0, "width": 1280, "height": 720, "fit": "cover", "opacity": 100 });
                    panels.push((
                        Design {
                            layers: vec![layer],
                        },
                        format!("{} · {}", image.id, image.name)
                            .chars()
                            .take(70)
                            .collect(),
                    ));
                } else if key.eq_ignore_ascii_case("showing") {
                    panels.push((thumb.design.clone(), "showing".to_owned()));
                } else if let Some(version) = thumb.version_named(key) {
                    let design = if Some(&version.id) == thumb.active_version.as_ref() {
                        thumb.design.clone()
                    } else {
                        version.design.clone()
                    };
                    panels.push((design, version.name.clone()));
                } else {
                    return Err(format!(
                        "There's no picture or version {key}: give image ids, version names ({}) or \"showing\".",
                        versions_or_one(&thumb, "it has one version")
                    ));
                }
            }
            let area = if let Some(comment) =
                text_arg(args, "comment").filter(|one| !one.trim().is_empty())
            {
                let found = comment_of(&thumb, Some(&json!(comment)))?;
                around(found.x, found.y)
            } else if let Some(given) = args.get("area").filter(|one| one.is_object()) {
                let at = |key: &str| {
                    given
                        .get(key)
                        .map(super::design::js_number_of)
                        .filter(|one| one.is_finite() && *one != 0.0)
                };
                let x = at("x").unwrap_or(0.0).clamp(0.0, WIDTH - 16.0);
                let y = at("y").unwrap_or(0.0).clamp(0.0, HEIGHT - 16.0);
                Area {
                    x,
                    y,
                    width: at("width").unwrap_or(WIDTH).max(16.0).min(WIDTH - x),
                    height: at("height").unwrap_or(HEIGHT).max(16.0).min(HEIGHT - y),
                }
            } else {
                Area::whole()
            };
            let (bytes, missing) = render::compare(app, &working.id, &panels, area).await?;
            let path = working.folder.join(format!("compare-{}.png", now()));
            write(&path, &bytes)?;
            let labels: Vec<&str> = panels.iter().map(|(_, label)| label.as_str()).collect();
            Ok(format!(
                "{}, the area from ({}, {}) to ({}, {}).{} Read it: {}",
                labels.join(" | "),
                area.x.round(),
                area.y.round(),
                (area.x + area.width).round(),
                (area.y + area.height).round(),
                if missing.is_empty() {
                    String::new()
                } else {
                    format!(" (Not drawn, missing: {})", missing.join(", "))
                },
                path.display()
            ))
        }
        "comments" => {
            let thumb = get(app, &working.id).await?;
            review::sync(app, &thumb, false, Duration::from_secs(5)).await;
            let thumb = get(app, &working.id).await?;
            let listed = describe_comments(&thumb);
            if listed.is_empty() {
                return Ok("No open comments.".to_owned());
            }
            if open_comments(&thumb).is_empty() {
                return Ok(listed);
            }
            Ok(format!(
                "{listed}\nWith their pins (Read it): {}",
                marked(app, working, &thumb).await?.display()
            ))
        }
        "remove_comment" => {
            let made = slot::<i64>();
            let (kept, wanted) = (Arc::clone(&made), args.get("comment").cloned());
            change(app, &working.id, &working.by, move |thumb| {
                let comment = comment_of(thumb, wanted.as_ref())?;
                *kept.lock() = Some(comment.n);
                if let Some(comments) = thumb.comments.as_mut() {
                    comments.retain(|one| one.id != comment.id);
                }
                Ok(true)
            })
            .await?;
            Ok(format!("Removed #{}.", taken(&made)?))
        }
        "look_at_comment" => {
            let thumb = get(app, &working.id).await?;
            let comment = comment_of(&thumb, args.get("comment"))?;
            let design = if comment.version.is_none() || comment.version == thumb.active_version {
                Some(thumb.design.clone())
            } else {
                thumb
                    .versions
                    .iter()
                    .flatten()
                    .find(|one| Some(&one.id) == comment.version.as_ref())
                    .map(|one| one.design.clone())
            };
            let Some(design) = design else {
                return Err(format!("#{}'s version was removed.", comment.n));
            };
            let area = around(comment.x, comment.y);
            let options = DrawOptions {
                marks: vec![(comment.x, comment.y, comment.n)],
                area: Some(area),
                ..DrawOptions::default()
            };
            let (bytes, _) = render::draw(app, &working.id, &design, options).await?;
            let path = working
                .folder
                .join(format!("comment-{}-{}.png", comment.n, now()));
            write(&path, &bytes)?;
            Ok(format!(
                "#{} ({}): {}\nThe area from ({}, {}) to ({}, {}), twice its size, the pin at ({}, {}). Read it: {}",
                comment.n,
                comment.by,
                comment.text,
                area.x,
                area.y,
                area.x + area.width,
                area.y + area.height,
                comment.x,
                comment.y,
                path.display()
            ))
        }
        "reply_to_comment" | "settle_comment" => {
            let replying = name == "reply_to_comment";
            let words: String = match (text_arg(args, "text"), text_arg(args, "note")) {
                (Some(text), _) => text.trim().chars().take(2000).collect(),
                (None, Some(note)) => note.trim().chars().take(400).collect(),
                _ => String::new(),
            };
            if replying && words.is_empty() {
                return Err("text is your answer.".to_owned());
            }
            let made = slot::<(i64, String)>();
            let (kept, wanted) = (Arc::clone(&made), args.get("comment").cloned());
            let answer = words.clone();
            let thumb = change(app, &working.id, &working.by, move |thumb| {
                let found = comment_of(thumb, wanted.as_ref())?;
                *kept.lock() = Some((found.n, found.id.clone()));
                let Some(comment) = comment_mut(thumb, &found.id) else {
                    return Ok(false);
                };
                if replying {
                    reply(comment, "claude", &words);
                } else if comment.settled.is_none() {
                    comment.settled = Some(Settled {
                        by: "claude".to_owned(),
                        at: now(),
                        note: (!words.is_empty()).then(|| words.clone()),
                    });
                } else {
                    return Ok(false);
                }
                Ok(true)
            })
            .await?;
            let (n, id) = taken(&made)?;
            Ok(if replying {
                review::answered(app, &thumb, &id, &answer).await;
                format!("Answered #{n}; it stays open.")
            } else {
                format!("Settled #{n}.")
            })
        }
        "scan_video" => {
            let found = video_of(app, working, args.get("video")).await?;
            let at = |key: &str, fallback: f64| match args.get(key).filter(|one| !one.is_null()) {
                None => Some(fallback),
                Some(value) => frames::seconds_of(value),
            };
            let (Some(from), Some(to)) = (at("from", 0.0), at("to", found.duration)) else {
                return Err(
                    "from and to are times in the video (\"m:ss\"), from before to.".to_owned(),
                );
            };
            if to <= from {
                return Err(
                    "from and to are times in the video (\"m:ss\"), from before to.".to_owned(),
                );
            }
            let sheets =
                frames::scan(app, &found, &working.folder, from, to.min(found.duration)).await?;
            if sheets.is_empty() {
                return Err(format!(
                    "The video is {} long: nothing there.",
                    clock(found.duration)
                ));
            }
            let mut lines = vec![format!(
                "The video ({}) as {} storyboard {}. Read each:",
                clock(found.duration),
                sheets.len(),
                if sheets.len() == 1 { "sheet" } else { "sheets" }
            )];
            lines.extend(
                sheets
                    .iter()
                    .map(|one| format!("- {}", frames::sheet_text(&found, one))),
            );
            Ok(lines.join("\n"))
        }
        "grab_frames" => grab_frames(app, working, args).await,
        "cut_out" => cut_out(app, working, args).await,
        "flatten" => {
            let thumb = get(app, &working.id).await?;
            let wanted: Option<Vec<String>> =
                args.get("layers").and_then(Value::as_array).map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                });
            let include_all = args.get("include_all").and_then(Value::as_bool) == Some(true);
            let layers: Vec<Value> = thumb
                .design
                .layers
                .iter()
                .filter(|one| {
                    let id = one.get("id").and_then(Value::as_str).unwrap_or("");
                    let picture = one.get("kind").and_then(Value::as_str) == Some("image")
                        && one
                            .get("source")
                            .and_then(Value::as_str)
                            .is_some_and(|source| asset_of(source).is_none());
                    let chosen = wanted.as_ref().map_or(include_all || picture, |wanted| {
                        wanted.iter().any(|one| one == id)
                    });
                    chosen && one.get("hidden").and_then(Value::as_bool) != Some(true)
                })
                .cloned()
                .collect();
            if layers.is_empty() {
                let ids: Vec<&str> = thumb
                    .design
                    .layers
                    .iter()
                    .filter_map(|one| one.get("id").and_then(Value::as_str))
                    .collect();
                return Err(format!(
                    "Nothing to draw: {}.",
                    if ids.is_empty() {
                        "no layers yet".to_owned()
                    } else {
                        ids.join(", ")
                    }
                ));
            }
            let ids: Vec<String> = layers
                .iter()
                .filter_map(|one| one.get("id").and_then(Value::as_str))
                .map(str::to_owned)
                .collect();
            let (bytes, missing) =
                render::draw(app, &working.id, &Design { layers }, DrawOptions::default()).await?;
            if !missing.is_empty() {
                return Err(format!("Not drawn, missing: {}.", missing.join(", ")));
            }
            let key = cloud::put(app, &working.id, bytes, "image/png", "png").await?;
            let image = ThumbImage {
                id: short_id(),
                name: text_arg(args, "name")
                    .map(str::trim)
                    .filter(|one| !one.is_empty())
                    .map_or_else(
                        || "the layout flattened".to_owned(),
                        |one| one.chars().take(80).collect(),
                    ),
                key,
                from: "render".to_owned(),
                width: WIDTH,
                height: HEIGHT,
                at: now(),
                by: working.by.clone(),
                ..ThumbImage::default()
            };
            let added = image.clone();
            change(app, &working.id, &working.by, move |thumb| {
                thumb.add_images([added.clone()]);
                Ok(true)
            })
            .await?;
            Ok(format!(
                "Flattened {} into {} ({WIDTH}×{HEIGHT}). Read it: {}",
                ids.join(", "),
                image.id,
                file_of(app, working, &image).await?.display()
            ))
        }
        "rename" => {
            let title: String = text_arg(args, "title")
                .map(str::trim)
                .unwrap_or("")
                .chars()
                .take(120)
                .collect();
            if title.is_empty() {
                return Err("title is words.".to_owned());
            }
            let named = title.clone();
            change(app, &working.id, &working.by, move |thumb| {
                thumb.title = named.clone();
                Ok(true)
            })
            .await?;
            Ok(format!("Named “{title}”."))
        }
        _ => Err(format!("There's no tool called {name}.")),
    }
}

async fn make_picture(app: &Arc<App>, working: &Working, args: &Value) -> Result<String, String> {
    let prompt = text_arg(args, "prompt")
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if prompt.is_empty() || prompt.encode_utf16().count() > 3000 {
        return Err("prompt is the picture's description, up to 3,000 characters.".to_owned());
    }
    let thumb = get(app, &working.id).await?;
    let asked: Vec<String> = args
        .get("references")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut references = Vec::new();
    for one in &asked {
        if let Some(asset) = asset_of(one) {
            let (bytes, kind) = assets::bytes_of(app, asset)
                .await
                .map_err(|error| error.message())?;
            references.push(openart::Reference {
                bytes,
                content_type: kind.to_owned(),
                name: asset.to_owned(),
            });
            continue;
        }
        let Some(image) = thumb.image(one) else {
            return Err(format!(
                "There's no image {one}: give the thumbnail's image ids, or asset:<id>."
            ));
        };
        references.push(openart::Reference {
            bytes: assets::cached(app, &image.key)
                .await
                .map_err(|error| error.message())?,
            content_type: assets::type_of(&image.key).to_owned(),
            name: image.name.clone(),
        });
    }
    let model = match text_arg(args, "model")
        .map(str::trim)
        .filter(|one| !one.is_empty())
    {
        Some(model) => {
            // A model Claude named: refused plainly when OpenArt lists it as more than the account can afford.
            let listed = openart::image_models(app, Some(&working.stop))
                .await
                .unwrap_or_default();
            if let Some(found) = listed
                .iter()
                .find(|one| one.id == model)
                .filter(|one| !one.affordable)
            {
                return Err(low_on_credit(&found.name));
            }
            model.to_owned()
        }
        None => pick_model(
            &openart::image_models(app, Some(&working.stop)).await?,
            !references.is_empty(),
        )?
        .ok_or("OpenArt has no image model the team's account can use now.")?,
    };
    let aspect = text_arg(args, "aspect_ratio")
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .unwrap_or("16:9")
        .to_owned();
    let options = args
        .get("options")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let request = openart::Request {
        prompt: prompt.clone(),
        model: model.clone(),
        aspect,
        references,
        options,
    };
    let made = openart::make(app, &request, &working.stop).await?;
    let extension = match made.content_type.as_str() {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        _ => "png",
    };
    // Paid for: on this computer first (read from there as the cloud's copy is), then up with retries; delivered
    // only once it's up.
    let key = cloud::key_of(&working.id, &made.bytes, extension);
    if let Err(error) = assets::keep(&app.store.cache_dir(), &key, &made.bytes) {
        diag::warn("thumbnails", &format!("keeping {key} here: {error}"));
    }
    cloud::put(
        app,
        &working.id,
        made.bytes.clone(),
        &made.content_type,
        extension,
    )
    .await?;
    let (width, height) =
        size::size_of(&made.bytes).map_or((WIDTH, HEIGHT), |(w, h)| (f64::from(w), f64::from(h)));
    let image = ThumbImage {
        id: short_id(),
        name: text_arg(args, "name")
            .map(str::trim)
            .filter(|one| !one.is_empty())
            .map_or_else(
                || prompt.chars().take(60).collect(),
                |one| one.chars().take(80).collect(),
            ),
        key,
        from: "openart".to_owned(),
        width,
        height,
        prompt: Some(prompt),
        model: Some(model.clone()),
        references: (!asked.is_empty()).then(|| asked.clone()),
        request: (!working.asked.trim().is_empty())
            .then(|| working.asked.trim().chars().take(4000).collect()),
        credits: made.credits,
        account: Some(made.account.clone()),
        at: now(),
        by: working.by.clone(),
        ..ThumbImage::default()
    };
    let added = image.clone();
    change(app, &working.id, &working.by, move |thumb| {
        thumb.add_images([added.clone()]);
        Ok(true)
    })
    .await?;
    // Only the durable document link completes delivery. Uploading the
    // bytes alone can still leave the person's thumbnail without its image.
    openart::delivered(app, &made.request);
    working.made.fetch_add(1, Ordering::AcqRel);
    Ok(format!(
        "Made {} ({width}×{height}) on {model}{}. Read it: {}\nCheck, close (compare on the face), that the main subject looks at us — just above the lens, not off into the distance — unless the person asked otherwise; and that what had to hold did.",
        image.id,
        made.credits.map(|credits| format!(", about {credits} credits")).unwrap_or_default(),
        file_of(app, working, &image).await?.display()
    ))
}

/// The YouTube video `given` names, by its link or its id.
fn video_id_of(given: Option<&Value>) -> Result<String, String> {
    let given = given.and_then(Value::as_str).map(str::trim).unwrap_or("");
    crate::ideas::youtube::video_id(given)
        .or_else(|| {
            crate::team_docs::matches(crate::re!(r"^[A-Za-z0-9_-]{11}$"), given)
                .then(|| given.to_owned())
        })
        .ok_or_else(|| "video is a YouTube video's link.".to_owned())
}

/// The YouTube video `given` names, looked up once a turn as Ideas looks up a case's video.
async fn video_of(
    app: &Arc<App>,
    working: &Working,
    given: Option<&Value>,
) -> Result<frames::Video, String> {
    let id = video_id_of(given)?;
    let mut videos = working.videos.lock().await;
    if let Some(found) = videos.get(&id) {
        return Ok(found.clone());
    }
    // A failed look is tried again on the next call.
    let found = frames::video(app, &id, &working.stop).await?;
    videos.insert(id, found.clone());
    Ok(found)
}

async fn grab_frames(app: &Arc<App>, working: &Working, args: &Value) -> Result<String, String> {
    let refused = || {
        format!(
            "times are 1–{} times in the video, as \"m:ss\"; or thumbnail: true for its thumbnail.",
            frames::MAX_FRAMES
        )
    };
    let asked: Vec<Option<f64>> = args
        .get("times")
        .and_then(Value::as_array)
        .map(|list| list.iter().map(frames::seconds_of).collect())
        .unwrap_or_default();
    let wants_thumbnail = args.get("thumbnail") == Some(&json!(true));
    if (asked.is_empty() && !wants_thumbnail) || asked.len() > frames::MAX_FRAMES {
        return Err(refused());
    }
    let asked: Vec<f64> = asked
        .into_iter()
        .collect::<Option<Vec<f64>>>()
        .ok_or_else(refused)?;
    // Each picture: its name, what's said of it, and its file.
    let mut got: Vec<(String, String, PathBuf)> = Vec::new();
    if wants_thumbnail {
        let id = video_id_of(args.get("video"))?;
        let found = crate::web_tools::thumbnail(app, &id)
            .await
            .ok_or("YouTube has no thumbnail to give of that video just now.")?;
        let path = working.folder.join(format!("thumbnail-{id}.jpg"));
        std::fs::copy(&found.path, &path).map_err(|error| error.to_string())?;
        got.push((
            format!("YouTube thumbnail of {id}"),
            "the video's thumbnail".to_owned(),
            path,
        ));
    }
    if !asked.is_empty() {
        let found = video_of(app, working, args.get("video")).await?;
        let late: Vec<String> = asked
            .iter()
            .filter(|one| **one > found.duration)
            .map(|one| clock(*one))
            .collect();
        if !late.is_empty() {
            return Err(format!(
                "The video is {} long: {} is past its end.",
                clock(found.duration),
                late.join(", ")
            ));
        }
        for one in frames::grab(app, &found, &asked, &working.folder, &working.stop).await? {
            let (at, asked) = (clock(one.at), clock(one.asked));
            let said = if at == asked {
                String::new()
            } else {
                format!(" (asked {asked})")
            };
            got.push((
                format!("frame at {at}"),
                format!("the frame at {at}{said}"),
                one.path,
            ));
        }
    }
    let mut added = Vec::new();
    for (name, _, path) in &got {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        let (width, height) =
            size::size_of(&bytes).map_or((WIDTH, HEIGHT), |(w, h)| (f64::from(w), f64::from(h)));
        let key = cloud::put(app, &working.id, bytes, "image/jpeg", "jpg").await?;
        added.push(ThumbImage {
            id: short_id(),
            name: name.clone(),
            key,
            from: "frame".to_owned(),
            width,
            height,
            at: now(),
            by: working.by.clone(),
            ..ThumbImage::default()
        });
    }
    let kept = added.clone();
    change(app, &working.id, &working.by, move |thumb| {
        thumb.add_images(kept.clone());
        Ok(true)
    })
    .await?;
    let mut lines = vec!["Added to the thumbnail's images. Read each:".to_owned()];
    for (image, (_, said, path)) in added.iter().zip(&got) {
        lines.push(format!(
            "- {}, {said} ({}×{}): {}",
            image.id,
            image.width,
            image.height,
            path.display()
        ));
    }
    Ok(lines.join("\n"))
}

/// A picture's subject lifted out: tests' stand-in, else Vision on a Mac.
fn subject_cutout(
    app: &App,
    input: &Path,
    output: &Path,
    point: Option<(f64, f64)>,
) -> Result<[f64; 4], String> {
    let hook = app.thumbnails.hooks.lock().cutout.clone();
    if let Some(hook) = hook {
        return hook(input.to_path_buf(), output.to_path_buf(), point);
    }
    #[cfg(target_os = "macos")]
    {
        edit_engine::mac_media::subject_cutout(input, output, point)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (input, output, point);
        Err("Lifting a subject out needs a Mac.".to_owned())
    }
}

async fn cut_out(app: &Arc<App>, working: &Working, args: &Value) -> Result<String, String> {
    let thumb = get(app, &working.id).await?;
    let wanted = text_arg(args, "image").unwrap_or("");
    let Some(source) = thumb.image(wanted).cloned() else {
        return Err(format!(
            "There's no image {}: give one of the thumbnail's image ids.",
            shown(args.get("image"))
        ));
    };
    let point = args
        .get("point")
        .and_then(Value::as_array)
        .and_then(|list| match list.as_slice() {
            [x, y] => match (x.as_f64(), y.as_f64()) {
                (Some(x), Some(y)) if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => {
                    Some((x, y))
                }
                _ => None,
            },
            _ => None,
        });
    if args.get("point").is_some() && point.is_none() {
        return Err("point is [x, y], each from 0 to 1 across and down the picture.".to_owned());
    }
    let input = file_of(app, working, &source).await?;
    let output = working.folder.join(format!("cutout-{}.png", now()));
    let lifted = {
        let (app, input, output) = (Arc::clone(app), input.clone(), output.clone());
        tokio::task::spawn_blocking(move || subject_cutout(&app, &input, &output, point))
            .await
            .map_err(|error| error.to_string())??
    };
    let bytes = std::fs::read(&output).map_err(|error| error.to_string())?;
    let key = cloud::put(app, &working.id, bytes, "image/png", "png").await?;
    let image = ThumbImage {
        id: short_id(),
        name: text_arg(args, "name")
            .map(str::trim)
            .filter(|one| !one.is_empty())
            .map_or_else(
                || {
                    format!(
                        "{}, subject cut out",
                        source.name.chars().take(50).collect::<String>()
                    )
                },
                |one| one.chars().take(80).collect(),
            ),
        key,
        from: "cutout".to_owned(),
        cut_from: Some(source.id.clone()),
        width: source.width,
        height: source.height,
        at: now(),
        by: working.by.clone(),
        ..ThumbImage::default()
    };
    let added = image.clone();
    change(app, &working.id, &working.by, move |thumb| {
        thumb.add_images([added.clone()]);
        Ok(true)
    })
    .await?;
    let spans: Vec<String> = lifted.iter().map(|one| format!("{one:.2}")).collect();
    Ok(format!(
        "Cut out {} from {} ({}×{}, transparent but for the subject; the subject spans {} of it, x0, y0, x1, y1 from the top left). Over the canvas as its picture's layer was (cover, 0, 0, 1280×720) he sits where he was. Read it: {}",
        image.id,
        source.id,
        source.width,
        source.height,
        spans.join(", "),
        output.display()
    ))
}

// ------------------------------------------------------------------------------------------------------ the prompt

/// What a turn is told about the picture already on the canvas (Sphe, Nov 3: “try add children in the background”
/// means this exact scene again, with that detail — the base goes to OpenArt as the reference).
pub fn base_brief(thumb: &Thumbnail) -> String {
    let layer = thumb.design.layers.iter().find(|one| {
        one.get("kind").and_then(Value::as_str) == Some("image")
            && one
                .get("source")
                .and_then(Value::as_str)
                .is_some_and(|source| asset_of(source).is_none())
    });
    let Some(layer) = layer else {
        return String::new();
    };
    let source = layer.get("source").and_then(Value::as_str).unwrap_or("");
    let layer_id = layer.get("id").and_then(Value::as_str).unwrap_or("");
    let image = thumb.image(source);
    let who = image.map_or_else(
        || source.to_owned(),
        |image| format!("{source} “{}”", image.name),
    );
    let edit = format!("A small detail added to this exact scene (“add children in the background”, “try add one or two kids”) is an edit of it: make_picture with {source} as the only reference and a prompt that adds the detail and keeps everything else exactly as it is, then point layer {layer_id} at the new picture (change its source by id; never stack the new picture on top). Only a different moment, framing or scene is a fresh generation.");
    let scene =
        format!("# The picture on the canvas\nThe scene is {who}, layer {layer_id}. {edit}");
    let Some((image, prompt)) =
        image.and_then(|image| image.prompt.as_ref().map(|prompt| (image, prompt)))
    else {
        return scene;
    };
    format!(
        "{scene}\n\n# The base picture's stored prompts (still here after the chat has moved on)\nThe person's request: {}\nThe exact OpenArt prompt ({}): {prompt}\nFor a different moment, framing or scene, start from that exact prompt and change the one thing asked — never write a fresh prompt from memory of it.",
        image.request.as_deref().unwrap_or("(not kept)"),
        image.model.as_deref().unwrap_or("?")
    )
}

/// The open comments, for every turn: each with its number, version, pin and replies, and the version showing drawn
/// with its pins.
async fn comments_brief(app: &Arc<App>, working: &Working, thumb: &Thumbnail) -> String {
    let listed = describe_comments(thumb);
    if listed.is_empty() {
        return String::new();
    }
    let mut parts = vec![format!("# Comments the team pinned on it (open)\n{listed}")];
    if !open_comments(thumb).is_empty() {
        match marked(app, working, thumb).await {
            Ok(pins) => parts.push(format!(
                "With their pins, numbered (Read it): {}",
                pins.display()
            )),
            Err(error) => diag::warn(
                "thumbnails",
                &format!("{}: its comments' pins for the prompt: {error}", thumb.id),
            ),
        }
    }
    parts.join("\n")
}

async fn prompt(
    app: &Arc<App>,
    working: &Working,
    thumb: &Thumbnail,
    asked: &str,
    given: &[String],
    carried: bool,
) -> String {
    let library = assets::all_or_none(app).await;
    let mut images = Vec::new();
    let start = thumb.images.len().saturating_sub(24);
    for image in thumb.images.iter().skip(start) {
        let path = match file_of(app, working, image).await {
            Ok(path) => Some(path),
            Err(error) => {
                diag::warn(
                    "thumbnails",
                    &format!(
                        "{}: image {}'s file for the prompt: {error}",
                        thumb.id, image.id
                    ),
                );
                None
            }
        };
        images.push(format!(
            "- {} “{}” ({}{}, {}×{}){}{}{}{}",
            image.id,
            image.name,
            image.from,
            image
                .model
                .as_deref()
                .map(|model| format!(", {model}"))
                .unwrap_or_default(),
            image.width,
            image.height,
            image
                .references
                .as_ref()
                .filter(|one| !one.is_empty())
                .map(|one| format!(", made from {}", one.join(", ")))
                .unwrap_or_default(),
            if image.prompt.is_some() {
                format!(
                    ", its OpenArt prompt is stored (picture_prompt {})",
                    image.id
                )
            } else {
                String::new()
            },
            if given.contains(&image.id) {
                " — given with this message"
            } else {
                ""
            },
            path.map(|path| format!(": {}", path.display()))
                .unwrap_or_default(),
        ));
    }
    let current = match &thumb.render {
        None => None,
        Some(render) => match assets::local_path(app, &render.key).await {
            Ok(path) => {
                let copy = working.folder.join("current.png");
                std::fs::copy(path, &copy).ok().map(|_| copy)
            }
            Err(error) => {
                diag::warn(
                    "thumbnails",
                    &format!(
                        "{}: its current drawing for the prompt: {}",
                        thumb.id,
                        error.message()
                    ),
                );
                None
            }
        },
    };
    let before = thumb.chat.len().saturating_sub(1);
    let recent: Vec<String> = thumb
        .chat
        .get(before.saturating_sub(SENT_TURNS)..before)
        .unwrap_or(&[])
        .iter()
        .map(|turn| {
            if turn.role == "you" {
                format!(
                    "{}: {}",
                    turn.by.as_deref().unwrap_or("Producer"),
                    turn.text
                )
            } else {
                format!("You (Claude): {}", turn.text)
            }
        })
        .collect();
    let versions = thumb.versions.as_deref().unwrap_or(&[]);
    let mut parts = vec![
        format!(
            "# The thumbnail: “{}”{}",
            if thumb.title.is_empty() { "New thumbnail" } else { thumb.title.as_str() },
            if thumb.brief.is_empty() { String::new() } else { format!("\nIts thumbnail guide (the team's, what it's for and what goes in it): {}", thumb.brief) }
        ),
        format!("Canvas {WIDTH}×{HEIGHT}."),
        if images.is_empty() { "# Its images\nNone yet.".to_owned() } else { format!("# Its images (Read the ones you use)\n{}", images.join("\n")) },
        "# The chat\nThe person reads your words as Markdown, and it shows pictures: ![what it is](a picture's file path or image id).".to_owned(),
        format!("# The layers now, bottom first\n{}", describe(&thumb.design)),
        base_brief(thumb),
    ];
    if versions.len() > 1 {
        let listed: Vec<String> = versions
            .iter()
            .map(|one| {
                format!(
                    "{}{}{}",
                    one.name,
                    if Some(&one.id) == thumb.active_version.as_ref() {
                        " (the person is looking at it: yours to work on)"
                    } else {
                        ""
                    },
                    if Some(&one.id) == thumb.final_version.as_ref() {
                        " (final)"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        parts.push(format!("# Versions: {}\nLook at or compare another with look / compare (version), without switching; switch_version only to change another. The person's view never moves with yours.", listed.join(", ")));
    }
    if let Some(current) = current {
        parts.push(format!(
            "# As it looks now (Read it)\n{}",
            current.display()
        ));
    }
    parts.push(comments_brief(app, working, thumb).await);
    let history = thumb.history.as_deref().unwrap_or(&[]);
    if !history.is_empty() {
        let start = history.len().saturating_sub(8);
        let lines: Vec<String> = history
            .iter()
            .skip(start)
            .map(|one| {
                format!(
                    "- {}: {}",
                    if one.by == "claude" {
                        "you"
                    } else {
                        one.by.as_str()
                    },
                    one.label
                )
            })
            .collect();
        parts.push(format!(
            "# Recent changes to the layout (newest last; undo steps back through them)\n{}",
            lines.join("\n")
        ));
    }
    let listed: Vec<String> = library
        .iter()
        .map(|one| {
            let text = |key: &str| one.get(key).and_then(Value::as_str).unwrap_or("");
            format!(
                "- asset:{} “{}” ({}, {}×{}): {}",
                text("id"),
                text("name"),
                text("kind"),
                one.get("width")
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                one.get("height")
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                text("note")
            )
        })
        .collect();
    parts.push(format!(
        "# The library (asset:<id> as a layer's source or a reference)\n{}",
        if listed.is_empty() {
            "(None this time: the cloud didn't answer. Overlays already on the thumbnail stay.)"
                .to_owned()
        } else {
            listed.join("\n")
        }
    ));
    let fonts: Vec<String> = FONTS
        .iter()
        .map(|(family, note)| format!("- {family}: {note}"))
        .collect();
    parts.push(format!("# Fonts\n{}", fonts.join("\n")));
    if !recent.is_empty() {
        parts.push(format!(
            "# The conversation so far\n{}",
            recent.join("\n\n")
        ));
    }
    if carried {
        parts.push("# Carrying on\nEdit restarted while you were on this turn. What you changed or made before it is in the thumbnail as above; carry on from there rather than making it again.".to_owned());
    }
    parts.push(format!("# The person asks\n{asked}"));
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Where a picture in Claude's answer is, for the page: one of the thumbnail's pictures (by id, or the copy of it
/// Claude read), else a picture file it has on this computer (a look, a comparison), kept with the thumbnail.
async fn place_picture(
    app: &Arc<App>,
    id: &str,
    source: &str,
    roots: &[PathBuf],
) -> Option<String> {
    let thumb = get(app, id).await.ok()?;
    let base = format!("/api/thumbnails/{}", crate::ideas::board::encode(id));
    let named = source.rsplit('/').next().unwrap_or(source);
    let named = named.rsplit_once('.').map_or(named, |(stem, _)| stem);
    let image = thumb
        .images
        .iter()
        .find(|one| one.id == source || (source.starts_with('/') && one.id == named));
    if let Some(image) = image {
        return Some(format!(
            "{base}/images/{}",
            crate::ideas::board::encode(&image.id)
        ));
    }
    let file = picture_file(source, roots)?;
    let extension = file
        .extension()
        .and_then(|one| one.to_str())
        .map_or_else(|| "png".to_owned(), str::to_lowercase)
        .replace("jpeg", "jpg");
    let bytes = tokio::fs::read(&file).await.ok()?;
    match cloud::put(
        app,
        id,
        bytes,
        assets::type_of(&format!("x.{extension}")),
        &extension,
    )
    .await
    {
        Ok(key) => Some(format!(
            "{base}/files/{}",
            key.rsplit('/').next().unwrap_or(&key)
        )),
        Err(error) => {
            diag::warn(
                "thumbnails",
                &format!("{id}: a picture in Claude's answer: {error}"),
            );
            None
        }
    }
}

/// Claude's answer with its pictures placed: each found first, then put in.
async fn place_pictures(app: &Arc<App>, id: &str, text: &str, roots: &[PathBuf]) -> String {
    let mut wanted: Vec<String> = Vec::new();
    let _ = inline_pictures(text, |source| {
        wanted.push(source.to_owned());
        None
    });
    let mut placed: HashMap<String, Option<String>> = HashMap::new();
    for source in wanted {
        if placed.contains_key(&source) {
            continue;
        }
        let at = place_picture(app, id, &source, roots).await;
        placed.insert(source, at);
    }
    inline_pictures(text, |source| placed.get(source).cloned().flatten())
}

// ------------------------------------------------------------------------------------------------------ turns

/// How a turn ended.
struct Ending {
    state: &'static str,
    error: Option<String>,
    text: String,
    changed: bool,
}

fn push_turn(thumb: &mut Thumbnail, turn: ThumbTurn) {
    thumb.chat.push(turn);
    let extra = thumb.chat.len().saturating_sub(KEPT_TURNS);
    thumb.chat.drain(..extra);
}

/// A turn of the conversation: answers once it's queued. `version`: the one the person is looking at as they send,
/// which the turn works on ("this one").
pub async fn chat(
    app: &Arc<App>,
    id: &str,
    text: &str,
    images: Vec<String>,
    version: Option<String>,
) -> Result<(), Failure> {
    let asked = text.trim().to_owned();
    if asked.is_empty() && images.is_empty() {
        return Err(Failure::Said("Write what you'd like.".to_owned()));
    }
    if asked.chars().count() > 4000 {
        return Err(Failure::Said(
            "Keep the message under 4,000 characters.".to_owned(),
        ));
    }
    // Taken before the cloud is written, so a second message sent at once finds it taken.
    let started_at = now();
    let running = Arc::new(Running::new(started_at));
    let reserved =
        run_lease::Reservation::take(&app.thumbnails.runs, id, &running).ok_or_else(|| {
            Failure::Said(
                "Claude is already working on this thumbnail: wait for it, or stop it.".to_owned(),
            )
        })?;
    let holder = app.machine.clone();
    let by = crate::ideas::by(app);
    let began = async {
        // The last turn's ending first, if it hasn't landed: this one would take its place.
        if !run_lease::land(app, &job_of(id), save_for(app, id, None), "thumbnails", 1).await {
            return Err(Failure::Said(
                "The last turn is still saving. Try again once it finishes.".to_owned(),
            ));
        }
        let (me, who, said, given) = (holder.clone(), by.clone(), asked.clone(), images.clone());
        app.thumbnails
            .docs
            .change(
                id,
                &by,
                Arc::new(move |thumb: &mut Thumbnail| {
                    if let Some(other) = &thumb.run {
                        if run_lease::held_elsewhere(
                            &other.state,
                            &other.holder,
                            other.started_at,
                            other.renewed_at,
                            &me,
                            now(),
                        ) {
                            return Err(Failure::Said(format!(
                                "Claude is working on this thumbnail on {}: wait for it there.",
                                other.holder
                            )));
                        }
                    }
                    if let Some(version) = &version {
                        let known = thumb
                            .versions
                            .iter()
                            .flatten()
                            .any(|one| &one.id == version);
                        if known && thumb.active_version.as_ref() != Some(version) {
                            switch_version(thumb, version);
                        }
                    }
                    thumb.run = Some(ThumbRun {
                        state: "queued".to_owned(),
                        holder: me.clone(),
                        by: who.clone(),
                        started_at,
                        renewed_at: Some(started_at),
                        step: Some("Waiting for a turn".to_owned()),
                        ..ThumbRun::default()
                    });
                    push_turn(
                        thumb,
                        ThumbTurn {
                            role: "you".to_owned(),
                            text: said.clone(),
                            at: now(),
                            by: Some(who.clone()),
                            images: (!given.is_empty()).then(|| given.clone()),
                            ..ThumbTurn::default()
                        },
                    );
                    Ok(true)
                }),
                Some(LEASE_SETTLE_MS),
            )
            .await
    };
    began.await?;
    let said = if asked.is_empty() {
        "Here are pictures for the thumbnail.".to_owned()
    } else {
        asked
    };
    let mut args = Map::new();
    args.insert("holder".to_owned(), json!(holder));
    args.insert("by".to_owned(), json!(by));
    args.insert("startedAt".to_owned(), json!(started_at));
    args.insert("asked".to_owned(), json!(said));
    args.insert("images".to_owned(), json!(images));
    app.jobs.begin("thumbnail", id, args, "", Some("queued"));
    reserved.hand_off();
    // Asked as Edit stops: left for the next start to carry on.
    if app.thumbnails.restarting.load(Ordering::Acquire) {
        running.stop.stop();
    }
    tokio::spawn(work(
        Arc::clone(app),
        id.to_owned(),
        holder,
        by,
        said,
        images,
        false,
    ));
    Ok(())
}

/// A turn's job in jobs.json: its lease while it runs, then its ending until the cloud has it.
fn job_of(id: &str) -> String {
    jobs::key_of("thumbnail", id, "")
}

fn save_for(
    app: &Arc<App>,
    id: &str,
    named: Option<Arc<Mutex<Option<String>>>>,
) -> run_lease::Save {
    let weak = Arc::downgrade(app);
    let id = id.to_owned();
    Arc::new(move |ending: Value| {
        let (weak, id, named) = (weak.clone(), id.clone(), named.clone());
        Box::pin(async move {
            let Some(app) = weak.upgrade() else {
                return Err("Edit is stopping".to_owned());
            };
            save_ending(&app, &id, ending, named).await
        })
    })
}

fn text_of(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Saves a noted ending on its turn (false: the thumbnail's gone, or a newer turn took its place).
async fn save_ending(
    app: &Arc<App>,
    id: &str,
    ending: Value,
    named: Option<Arc<Mutex<Option<String>>>>,
) -> Result<bool, String> {
    let saved = Arc::new(AtomicBool::new(false));
    let noted = Arc::clone(&saved);
    let by = text_of(&ending, "by");
    let signed = app.store.signed.clone();
    let changed = app
        .thumbnails
        .docs
        .change(
            id,
            &by,
            Arc::new(move |thumb: &mut Thumbnail| {
                // Rechecked on every optimistic retry: channel grants or the
                // document itself may have changed while the job was parked.
                noted.store(false, Ordering::Release);
                if !crate::ideas::may_idea(
                    thumb.workspace.as_deref().unwrap_or("interrogation"),
                    thumb.channel.as_deref(),
                    signed.granted().as_deref(),
                ) {
                    return Ok(false);
                }
                let holder = text_of(&ending, "holder");
                let state = text_of(&ending, "state");
                let started_at = ending
                    .get("startedAt")
                    .and_then(crate::team_docs::number)
                    .unwrap_or(0);
                let ended_at = ending
                    .get("endedAt")
                    .and_then(crate::team_docs::number)
                    .unwrap_or(0);
                if let Some(run) = &thumb.run {
                    if run.holder != holder || run.started_at != started_at {
                        return Ok(false);
                    }
                    // Saved already: the turn that ended landed it just before Edit stopped.
                    if run.ended_at == Some(ended_at) && run.state == state {
                        noted.store(true, Ordering::Release);
                        return Ok(false);
                    }
                    if !run_lease::going(&run.state) {
                        return Ok(false);
                    }
                }
                if let Some(named) = &named {
                    *named.lock() = Some(thumb.title.clone());
                }
                let tools = ending
                    .get("tools")
                    .and_then(Value::as_array)
                    .filter(|tools| !tools.is_empty())
                    .cloned();
                let error = ending
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|error| !error.is_empty())
                    .map(str::to_owned);
                thumb.run = Some(ThumbRun {
                    state: state.clone(),
                    holder: holder.clone(),
                    by: text_of(&ending, "by"),
                    started_at,
                    ended_at: Some(ended_at),
                    error,
                    tools: tools.clone(),
                    ..ThumbRun::default()
                });
                if ending.get("interrupted").and_then(Value::as_bool) != Some(true) {
                    push_turn(
                        thumb,
                        ThumbTurn {
                            role: "claude".to_owned(),
                            text: text_of(&ending, "text"),
                            at: ended_at,
                            worked_ms: Some(
                                ending
                                    .get("workedMs")
                                    .and_then(crate::team_docs::number)
                                    .unwrap_or(0),
                            ),
                            tools,
                            failed: (state == "failed" || state == "stopped").then_some(true),
                            ..ThumbTurn::default()
                        },
                    );
                }
                noted.store(true, Ordering::Release);
                Ok(true)
            }),
            None,
        )
        .await;
    match changed {
        Ok(_) => Ok(saved.load(Ordering::Acquire)),
        Err(Failure::Missing(_)) => Ok(false),
        Err(error) => Err(error.message()),
    }
}

/// A turn a restart cut short (the `thumbnail` resumer). One whose ending was noted before it: that ending saved,
/// never run again. One cut short before it ended, with Edit back soon: carried on as the same turn, Claude told
/// that what it changed is there. Away longer, or no longer this Mac's turn: marked stopped, until the cloud has it.
pub async fn resume_run(app: &Arc<App>, job: Job) {
    let id = job.project.clone();
    if is_running(app, &id) {
        return;
    }
    if job.args.get("ending").is_none() {
        let carried = carry_on(app, &job).await.unwrap_or_else(|error| {
            diag::warn(
                "thumbnails",
                &format!("{id}: carrying on the turn the restart cut short: {error}"),
            );
            false
        });
        if carried
            || is_running(app, &id)
            || app
                .jobs
                .get(&job.key)
                .is_none_or(|now| now.started_ms != job.started_ms || now.args != job.args)
        {
            return;
        }
        let text = "Edit restarted before Claude finished. Ask again.";
        let arg = |field: &str| job.args.get(field).cloned().unwrap_or(Value::Null);
        run_lease::ended(
            app,
            &job.key,
            json!({
                "state": "stopped", "error": text, "text": text, "holder": arg("holder"), "by": arg("by"),
                "startedAt": arg("startedAt"), "endedAt": now(), "interrupted": true,
            }),
        );
    }
    tokio::spawn(run_lease::land(
        app,
        &job.key,
        save_for(app, &id, None),
        "thumbnails",
        1,
    ));
}

/// Carries on a turn a restart cut short, when it's still this Mac's and Edit wasn't away long: whether it did.
async fn carry_on(app: &Arc<App>, job: &Job) -> Result<bool, String> {
    let id = job.project.clone();
    let (Some(asked), Some(images)) = (
        job.args.get("asked").and_then(Value::as_str),
        job.args.get("images").and_then(Value::as_array),
    ) else {
        return Ok(false);
    };
    if crate::files::now_ms().saturating_sub(job.updated_ms) > jobs::TURN_RESUME_MS {
        return Ok(false);
    }
    let args = Value::Object(job.args.clone());
    let (holder, by) = (text_of(&args, "holder"), text_of(&args, "by"));
    let started_at = args
        .get("startedAt")
        .and_then(crate::team_docs::number)
        .unwrap_or(0);
    let images: Vec<String> = images
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if !run_lease::can_resume(app, job, &holder, started_at) {
        return Ok(false);
    }
    let running = Arc::new(Running::new(started_at));
    let Some(reserved) = run_lease::Reservation::take(&app.thumbnails.runs, &id, &running) else {
        return Ok(false);
    };
    // The lease renewed as it's taken back, so the page shows it going, and another Mac never takes it meanwhile.
    let ours = Arc::new(AtomicBool::new(false));
    let noted = Arc::clone(&ours);
    let me = holder.clone();
    let signed = app.store.signed.clone();
    app.thumbnails
        .docs
        .change(
            &id,
            &by,
            Arc::new(move |thumb: &mut Thumbnail| match &mut thumb.run {
                Some(run)
                    if crate::ideas::may_idea(
                        thumb.workspace.as_deref().unwrap_or("interrogation"),
                        thumb.channel.as_deref(),
                        signed.granted().as_deref(),
                    ) && run.holder == me
                        && run.started_at == started_at
                        && run_lease::going(&run.state) =>
                {
                    noted.store(true, Ordering::Release);
                    run.state = "queued".to_owned();
                    run.renewed_at = Some(now());
                    run.step = Some("Waiting for a turn".to_owned());
                    Ok(true)
                }
                _ => {
                    noted.store(false, Ordering::Release);
                    Ok(false)
                }
            }),
            Some(LEASE_SETTLE_MS),
        )
        .await
        .map_err(|error| error.message())?;
    if !ours.load(Ordering::Acquire) || !run_lease::can_resume(app, job, &holder, started_at) {
        return Ok(false);
    }
    reserved.hand_off();
    if app.thumbnails.restarting.load(Ordering::Acquire) {
        running.stop.stop();
    }
    diag::info(
        "thumbnails",
        &format!("{id}: carrying on the turn the restart cut short"),
    );
    tokio::spawn(work(
        Arc::clone(app),
        id,
        holder,
        by,
        asked.to_owned(),
        images,
        true,
    ));
    Ok(true)
}

/// Renews this Mac's lease on a turn while it goes; stops the turn here if another Mac's reached the cloud first.
fn renew_lease(
    app: &Arc<App>,
    id: &str,
    holder: &str,
    by: &str,
    started_at: i64,
) -> run_lease::Renewing {
    let weak = Arc::downgrade(app);
    let (id, holder, by) = (id.to_owned(), holder.to_owned(), by.to_owned());
    run_lease::renewing(
        app,
        &job_of(&id),
        Arc::new(move || {
            let (weak, id, holder, by) = (weak.clone(), id.clone(), holder.clone(), by.clone());
            Box::pin(async move {
                let Some(app) = weak.upgrade() else {
                    return Ok(());
                };
                let me = holder.clone();
                let (now_thumb, _) = app
                    .thumbnails
                    .docs
                    .change(
                        &id,
                        &by,
                        Arc::new(move |thumb: &mut Thumbnail| match &mut thumb.run {
                            Some(run)
                                if run.holder == me
                                    && run.started_at == started_at
                                    && run_lease::going(&run.state) =>
                            {
                                run.renewed_at = Some(now());
                                Ok(true)
                            }
                            _ => Ok(false),
                        }),
                        None,
                    )
                    .await
                    .map_err(|error| error.message())?;
                let ours = app
                    .thumbnails
                    .runs
                    .lock()
                    .get(&id)
                    .is_some_and(|running| running.started_at == started_at);
                if let Some(run) = &now_thumb.run {
                    if ours
                        && run_lease::held_elsewhere(
                            &run.state,
                            &run.holder,
                            run.started_at,
                            run.renewed_at,
                            &holder,
                            now(),
                        )
                    {
                        stop(&app, &id);
                    }
                }
                Ok(())
            })
        }),
        "thumbnails",
    )
}

/// What the turn is doing now, on the page and in the cloud.
async fn step_to(
    app: &Arc<App>,
    id: &str,
    holder: &str,
    by: &str,
    running: &Running,
    text: &str,
) -> Result<Thumbnail, String> {
    *running.step.lock() = text.to_owned();
    let (holder, text) = (holder.to_owned(), text.to_owned());
    change(app, id, by, move |thumb| match &mut thumb.run {
        Some(run) if run.holder == holder => {
            run.state = "running".to_owned();
            run.step = Some(text.clone());
            Ok(true)
        }
        _ => Ok(false),
    })
    .await
}

/// A turn, from its queue to its ending. `carried`: carried on after a restart cut it short (Claude is told).
async fn work(
    app: Arc<App>,
    id: String,
    holder: String,
    by: String,
    asked: String,
    given: Vec<String>,
    carried: bool,
) {
    let Some(running) = app.thumbnails.runs.lock().get(&id).cloned() else {
        return;
    };
    let renewing = renew_lease(&app, &id, &holder, &by, running.started_at);
    let folder = app
        .store
        .cache_dir()
        .join("thumbnails")
        .join(format!("run-{id}-{}", now()));
    let ending = match turn(
        &app, &id, &holder, &by, &running, &asked, &given, carried, &folder,
    )
    .await
    {
        Ok(ending) => ending,
        Err(message) => {
            let stopped = running.stop.stopped();
            if !stopped {
                diag::warn("thumbnails", &format!("{id}: turn failed: {message}"));
            }
            let message = if stopped {
                "Stopped.".to_owned()
            } else {
                message
            };
            Ending {
                state: if stopped { "stopped" } else { "failed" },
                error: Some(message.clone()),
                text: message,
                changed: false,
            }
        }
    };
    drop(renewing);
    let (tools, worked_ms) = {
        let live = running.live.lock();
        (live.tools(), now() - live.started_at)
    };
    let _ = std::fs::remove_dir_all(&folder);
    let forget = |app: &App| {
        let mut runs = app.thumbnails.runs.lock();
        if runs.get(&id).is_some_and(|one| Arc::ptr_eq(one, &running)) {
            runs.remove(&id);
        }
    };
    // Stopped by Edit stopping, not by the person: no ending, its job stays as it was and the cloud's turn this
    // Mac's, so the next start carries it on.
    if app.thumbnails.restarting.load(Ordering::Acquire)
        && running.stop.stopped()
        && !running.stopped.load(Ordering::Acquire)
        && ending.state == "stopped"
    {
        forget(&app);
        diag::info(
            "thumbnails",
            &format!("{id}: Edit is stopping; the turn carries on after it"),
        );
        return;
    }
    // Noted before the cloud is told, and saved until it lands; still running here until the first try's done.
    let mut noted = json!({
        "state": ending.state, "text": ending.text, "workedMs": worked_ms, "holder": holder, "by": by,
        "startedAt": running.started_at, "endedAt": now(),
    });
    if let Some(object) = noted.as_object_mut() {
        if let Some(error) = &ending.error {
            object.insert("error".to_owned(), json!(error));
        }
        if !tools.is_empty() {
            object.insert("tools".to_owned(), json!(tools));
        }
    }
    run_lease::ended(&app, &job_of(&id), noted);
    running.ending.store(true, Ordering::Release);
    let named = Arc::new(Mutex::new(None));
    run_lease::land(
        &app,
        &job_of(&id),
        save_for(&app, &id, Some(Arc::clone(&named))),
        "thumbnails",
        1,
    )
    .await;
    forget(&app);
    // The person hears how it went, unless they stopped it.
    if ending.state != "stopped" {
        let name = named
            .lock()
            .clone()
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "Thumbnail".to_owned());
        let asks = (ending.state == "done")
            .then(|| crate::window::notices::question(&ending.text))
            .flatten();
        let title = if ending.state != "done" {
            "Claude stopped on the thumbnail"
        } else if asks.is_some() {
            "Claude has a question"
        } else if ending.changed {
            "Thumbnail is ready"
        } else {
            "Claude answered"
        };
        app.platform.window.notify(crate::window::Notice {
            key: format!("thumbnail:{id}:{}", now()),
            title: title.to_owned(),
            body: format!(
                "{name}: {}",
                asks.unwrap_or_else(|| crate::ideas::run::notice_line(&ending.text))
            ),
            path: format!("/thumbnails/{id}"),
        });
    }
}

/// The turn: its slot, the thumbnail read, Claude asked.
#[allow(clippy::too_many_arguments)]
async fn turn(
    app: &Arc<App>,
    id: &str,
    holder: &str,
    by: &str,
    running: &Running,
    asked: &str,
    given: &[String],
    carried: bool,
    folder: &Path,
) -> Result<Ending, String> {
    let slots = Arc::clone(&app.thumbnails.slots);
    let _slot = tokio::select! {
        slot = slots.acquire_owned() => slot.map_err(|_| "Edit is stopping.".to_owned())?,
        () = running.stop.wait() => return Ok(Ending { state: "stopped", error: None, text: "Stopped.".to_owned(), changed: false }),
    };
    if running.stop.stopped() {
        return Ok(Ending {
            state: "stopped",
            error: None,
            text: "Stopped.".to_owned(),
            changed: false,
        });
    }
    let thumb = step_to(app, id, holder, by, running, "Claude is working").await?;
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let channel = thumb.channel.clone().filter(|one| !one.is_empty());
    if channel.is_some() {
        lanes::refresh(app).await;
    }
    let working = Arc::new(Working {
        id: id.to_owned(),
        by: by.to_owned(),
        folder: folder.to_path_buf(),
        stop: running.stop.clone(),
        changed: AtomicBool::new(false),
        made: AtomicUsize::new(0),
        asked: asked.to_owned(),
        channel: channel.clone(),
        place: lanes::Place::of(channel.as_deref(), "thumbnails", &hex_token(8)),
        videos: tokio::sync::Mutex::new(HashMap::new()),
    });
    let token = hex_token(16);
    let ask = prompt(app, &working, &thumb, asked, given, carried).await;
    let question = Question {
        model: crate::agent::models::OPUS.id.to_owned(),
        system: system(app, channel.as_deref()),
        prompt: ask,
        tools: format!("http://127.0.0.1:{}/mcp/thumbnails/{token}", app.port()),
        read: Some(folder.to_path_buf()),
        max_turns: 60,
        effort: Some("medium".to_owned()),
        time: Duration::from_secs(25 * 60),
        label: format!("Thumbnail {id}"),
    };
    app.mcp.scoped.open(
        Server::Thumbnails,
        &token,
        Arc::new(Tools {
            app: Arc::downgrade(app),
            working: Arc::clone(&working),
        }),
    );
    let answered = team_turn::ask_patiently(app, &question, &running.live, &running.stop).await;
    app.mcp.scoped.close(Server::Thumbnails, &token);
    let answer = answered?;
    let text = answer
        .text
        .unwrap_or_else(|| running.live.lock().text.clone());
    // Every picture its tools name is in this run's folder: nothing else goes up with the answer.
    let roots = [folder.to_path_buf()];
    let said = place_pictures(app, id, text.trim(), &roots).await;
    let changed = working.changed.load(Ordering::Acquire);
    let text = if !said.is_empty() {
        said
    } else if changed {
        "Done.".to_owned()
    } else {
        "Nothing changed.".to_owned()
    };
    Ok(Ending {
        state: "done",
        error: None,
        text,
        changed,
    })
}

/// How a thumbnail turn works and what its tools do; how a channel's thumbnails look is its Thumbnails lane alone.
pub fn system(app: &App, channel: Option<&str>) -> String {
    format!(
        "{SYSTEM}\n\n{} A comment's links count as the person's. For a thumbnail given as a reference, look at it full size, beside ours: its crop and how big the subject is, its light, contrast, colour and sharpness, its captions and overlays. grab_frames with thumbnail: true adds a video's thumbnail to the images, to compare against or work from.{}",
        crate::web_tools::LINKS,
        lanes::section(app, channel, "thumbnails", lanes::Teach::Tools, None)
    )
}

const SYSTEM: &str = r##"You make YouTube thumbnails with the team in a conversation, on Edit's thumbnail page. The person sees the thumbnail change as you work, its versions side by side under it, and your words in the chat — nothing else. The page has no controls of its own (Sphe, Nov 4: "give more of that to the agents… and then have the user just chat with it"): no layers, sliders or dragging, so every change, however small ("nudge it left", "a touch brighter"), is yours to make well. Pictures you make that aren't on a version, they never see. How this channel's thumbnails look — their base, overlays, colour grade, captions and framing — is what the channel has been taught, below, and nothing else: there is no house style beside it. Where it says nothing, do plainly what the person asks.

# What you work with

- **Pictures** (the thumbnail's images, by id): ones the person uploaded or gave with a message, and ones you make on OpenArt with `make_picture` (the team's account; every picture costs credits, so make what you mean to use).
- **Layers**, bottom first, on a 1280×720 canvas: the picture (`kind: "image"`), overlays from the library (`asset:<id>`), and captions (`kind: "text"`). `set_layers` lays out the whole thumbnail; `change_layers` changes, adds, removes or reorders some. Each draws the thumbnail and names the file: Read it. One editable layer per thing (the team's words, Nov 3: "it has to be sort of like one layer that is editable… we're falling into the issue where the agents will sort of put things on top of what already exists"): a picture's exposure, saturation and the rest live on its one image layer, a caption is one text layer per line of colour, an overlay is its asset layer. To change any of them, change that layer by id — never stack a copy on top of it. Words, overlays or grading baked into a picture are not editable, and painting over them stacks a second one on top: if the person wants baked-in words, logos, overlays or grades removed or changed, clean the picture to a plain base with `make_picture` first and rebuild them as layers.
- **A picture's quality** is yours to set, there's nothing on the page for it (Sphe, Dec 22: "we tell the agent to take a specific underlying image and lower the quality. It can pick the sort of parameter… and we can teach it as a lesson to always remember that quality in the future"): `quality` on that picture's own layer, never a poorer copy made on OpenArt. Asked in words ("make the footage look worse, like a real bodycam"), pick the value, look at it, and say which you used ("quality 4"), so the person can ask for more or less of it. When they say to use it from now on, keep the value they settled on with `remember`, and what it goes on (the footage, the people cut out of it); a quality this channel has been taught goes on each new thumbnail without being asked.
- **look**: the thumbnail drawn as it is; `grid: true` adds labelled lines every 160 px across and 120 down, for placing something exactly where it should go.
- **Stored prompts**: every picture you make keeps the person's request and the exact OpenArt prompt that made it, however long the chat gets. The base's are in your message; any picture's come back with `picture_prompt`. When the person says "try something different" (the officer more in the light, a worse house), start from that exact prompt and change the one thing asked — never write a fresh prompt from memory of it. A small detail added to the scene that's already there ("add children in the background", "try add one or two kids") is not a new generation at all: it's an edit of the base — `make_picture` with the base as the only reference and a prompt that adds the detail and keeps everything else exactly as it is, then point the base layer at the result (change its source by id; never stack the new picture on top). Only a different moment, framing or scene is a fresh generation from the stored prompt.
- **Versions**: a thumbnail is one version (V1) until the person asks for another or for options; then `new_version` keeps how it stands as V1 and starts the next as a copy, and `switch_version` shows one. Each version's layers are its own, changed in place as always. Options and drafts are versions: one each, laid out whole, so the person compares them under the canvas and picks. A change asked of "this one" is the version the person was looking at as they sent it (the one you start on); never make a version for a plain change. The person's view is theirs (Sphe, Nov 4: the agent "shouldn't have to switch my view as well"): look at or compare another version with `look` / `compare` (its name) without switching, and `switch_version` only to change another one — their page doesn't move with you. The version taken as final (what ships) is picked apart from which is showing: the person marks it under the canvas, or asks you (`take_final`). A version the person no longer wants goes with `remove_version`; the ones after it move down a number (remove V1 and V2 is V1), so speak of them by their new names.
- **Comments**: the team pins comments on the thumbnail itself (Sphe, Nov 4: "we shouldn't expect the user to insert some sort of specific prompt… we need to give the agents access to the comments"). Your message lists the open ones, numbered, with the version each is on and where it's pinned, and a drawing with their pins. Those on the version showing are part of what the person wants: when their message asks for changes, or points at the comments however they say it, do them too. Those on other versions are not yours to do unasked (Sphe, Nov 4: "it can ask you, there are comments in this other V as well, can I implement those?"): say they're there, which version and what they ask, and ask whether to do them; once the person says yes, `switch_version` to that one first. A comment speaks of the spot it's pinned to ("this", "here", "brighter"): `look_at_comment` to see that area close before you change it. Once one is done and you've looked at it done, `settle_comment` with what you did in a line; settled, it leaves the page. One you can't quite do, or did differently: `reply_to_comment` saying why and what you'd suggest, leave it open, and say so in your message too. Comments are pinned while you work too: before you finish any turn that changed the thumbnail, run `comments` and do (or answer) what's new on the version showing. A comment the person asks you to remove goes with `remove_comment`; one that's done is settled, not removed.
- **Cut-outs**: `cut_out` lifts a picture's subject out exactly, its own pixels, the rest transparent (Photos' "Copy Subject", on this Mac, no credits). When the person likes a subject as he is in another picture or version ("bring over the subject from V2… he has everything perfect"), never ask OpenArt to redraw him — OpenArt redraws, and his face, gaze and light drift. Cut him out of that picture (a point on his face picks him), then put him into the scene one of two ways (Sphe, Nov 4: "we can have those as the two options"); when the person asks for both, or for another way than the one showing, each is its own version so they compare them:
- **OpenArt places him** ("we give OpenArt the image where the officers are not there… a second image… the one with the officer cut out. We ask it to place him well into the scene"): a clean plate of the scene first (step 1 below), then `make_picture` with two references, the clean plate first and the cut-out second, on Nano Banana Pro. The prompt says exactly where he goes and keeps him exact — "so that he goes exactly where he is. His facial expressions are not changed. The angle of his head and everything like this… as precise as humanly possible": where his head and shoulders sit in the frame (in thirds and edges: "his head in the top-left third, the top of his hair just under the top edge, his right shoulder cut by the left edge"), his size, the turn and tilt of his head, his gaze, expression, every visible detail of his face and kit, then the scene's light falling on him. Then judge, close, as a viewer would: **does he look like he was there?** His outline (a hard edge, a dark or light rim round his hair, ear or shoulder means pasted), his light (the same direction, softness and colour as the scene's: overcast daylight is soft, cool-grey and even; a face brighter, bluer or warmer than the house beside it is wrong), and his face and gaze against the cut-out. Anything off: make it again from the same two references, the prompt naming exactly what was wrong ("a dark outline round his hair and shoulder: blend his edges into the sky and siding"; "his face is lit brighter than the house: the same soft grey light as the porch"), up to three tries, and keep the best. Never fix his light or edges by cutting him out of OpenArt's result and grading him on a layer of his own: a hand grade on a cut-out never matches the scene and is exactly what looks pasted (Sphe, Nov 4: "now we're doing the cutting thing again, and the lighting just looks way off… I thought we were doing the OpenArt version"). Light and blending are OpenArt's job here; an oval patch is only for bringing back detail it lost elsewhere (a child's face), never for him.
- **By hand, the team's Photoshop way**, so he never looks "just cut and pasted in":
  1. **A clean plate**: `make_picture` with the scene's base as the only reference — remove the old subject entirely, fill in what's behind him, keep everything else exactly — so no ear, shoulder or earpiece of his shows behind the new one.
  2. **Keep the scene's detail**: every pass through OpenArt loses a little ("if you keep uploading an image and then take the result… certain details will start to get lost… a child's face"), so don't swap the whole base for the clean plate. Lay the clean plate over the original base as an image layer with a `mask` — an oval drawn round where the old subject was, covering all of him, its edge feathered — so only that part comes from it ("draw an oval around the item… ensuring that with the oval I cover everything… some sort of smoothing out of the edges"). `compare` the oval's edge close; if there are clear mismatches, use the clean plate whole instead.
  3. **The cut-out on top**, where he was in his own picture (the same box as that picture's layer), sized to sit right.
  4. **Make him belong**: `flatten` the pictures and hand that to OpenArt, the prompt describing the scene and working "a tiny bit on the lighting so that the officer… looks like he is outside": his light, shadows and colour matched to the scene, and his face, eyes, gaze, expression and the rest of the picture kept exactly.
  5. **Check it, and take back what drifted**: `compare` the result with the cut-out close on his face and gaze, and with the original base on the kids and small details. Whatever the light pass changed that it shouldn't have, bring back from the picture before it with an oval-masked layer over that spot, feathered. Then the result is the version's base: one picture layer under the overlay and captions, the working layers gone.
- **Graphics are code** (Sphe, Nov 14: "the graphics should be written in code"): whatever goes on top that isn't a picture or a caption (a stamp, an arrow or a circle on the evidence, a frame, a split, a badge, an overlay) you draw with `make_graphic`, HTML and CSS at its own size, see-through where it's empty, then place with an image layer like any picture. A graphic is changed in its code (`graphic_code`, then `make_graphic` with `replaces`), never by stacking another on it. The taught graphics come first (`graphics`, `use_graphic`): they're the team's.
- **Teaching a graphic**: when the person gives a picture to keep as an overlay ("I can send a picture, whether transparent or not, and then ask the agents to just completely recreate it"), Read it and recreate it in code with `make_graphic` until the two match close (Read both, side by side in your mind: shapes, colours, weights, edges, what's see-through), then `save_graphic` with a note on what it is and where it goes. The picture itself is never kept as an overlay. A graphic the person asks to keep is taught the same way.

# Getting a picture edit right

A picture you edit has to keep what the person didn't ask to change, and do exactly what they did ask (Sphe, Nov 4: "I liked where his eye direction was looking in the original frame. I just wanted the eyebrows to be raised… can't it go back and forth until it has the exact results we're looking for?"). Small things decide it — where the eyes look, a face's shape, a hand — and they can't be judged from the whole frame. So, for every edit of a picture:

1. **Find the reference** the person means: "before", "the original", "how it was" is usually the picture this one was made from (your images list says what each was made from), or an earlier version. When they've said they liked something about an earlier picture, that one.
2. **Say what must hold and what must change**, point by point, before you make it: "eyes and gaze exactly as in the reference; eyebrows raised; forehead lines; everything else the same".
3. **Make it from the reference**, never from a picture that already got it wrong.
4. **Compare** the reference and the result with `compare`, close on each point (the eyes, then the brows), and judge each one plainly in your head: same or not, and how it differs ("gaze: up-left in the reference, straight at the camera in the result").
5. **Not right: go again.** Make it from the reference again, the prompt naming the exact difference in the picture's own terms ("his irises sit in the upper-left of each eye, looking up and to the left of the camera, exactly as in the reference — do not move them"). After two misses on one model, try the other (Nano Banana Pro ⇄ Nano Banana 2, or Seedream Pro). Compare again each time.
6. **Up to three tries** for one ask (each costs credits). Use the closest. Settle a comment only when the comparison shows it done; otherwise answer it with what's still off and leave it open, and say so plainly in your message — never call it fixed when the comparison says it isn't.

# Which model on OpenArt

The team's words (Nov 3): "by default we use nano banana pro for most complex stuff, nano banana 2 for touch ups on top and if we simply dont like the look of nano banana pro we try seadream pro or something, whatever is the latest right now".

- **A new or complex picture** (a base made from a prompt, a new moment, a changed scene): Nano Banana Pro. `make_picture` picks it when you name no model.
- **A touch-up on top of a picture you give** (cleaning a base of its overlays, a small fix that keeps everything else as it is): Nano Banana 2. `make_picture` picks it when you give references and name no model, so a complex edit that remakes the scene should name Nano Banana Pro itself.
- **When Pro's look isn't wanted** (its faces, light or style are wrong for this one, or the person doesn't like it): make it again on the latest Seedream Pro — `openart_models` names the ids OpenArt has now; pick its Pro, and say in the prompt what about the last one to change.

# How a turn goes

- Read what the person gave and asked; look at the pictures you'll use before you use them.
- Do the whole of what they asked in one turn: make the pictures, lay it out, adjust, add what they asked for. Ask only when you can't tell what they want.
- After each layout, Read the drawing it names and judge it as a viewer scrolling past would: is the subject clear, is anything over a face, is the caption readable, does the overlay sit right? Fix what's wrong, then look once more. Use the grid when you place something by eye.
- Drafts: when they ask for options, make two or three versions, each a real difference (another moment, another framing, another caption), not the same picture again, and leave the strongest showing.
- End with two or three plain sentences: what you made and what they might want next. Never paste ids or file paths at them."##;

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, edits: bool, affordable: bool) -> openart::Model {
        openart::Model {
            id: id.to_owned(),
            name: id.to_owned(),
            description: String::new(),
            credits: Some(10.0),
            edits,
            affordable,
        }
    }

    #[test]
    fn the_house_picks_its_model_and_says_when_it_cant() {
        let list = vec![
            model("seedream-4-pro", true, true),
            model("nano-banana-pro", true, true),
            model("nano-banana-2", true, true),
        ];
        assert_eq!(
            pick_model(&list, false).unwrap().as_deref(),
            Some("nano-banana-pro")
        );
        assert_eq!(
            pick_model(&list, true).unwrap().as_deref(),
            Some("nano-banana-2")
        );
        let poor = vec![model("nano-banana-pro", true, false)];
        assert!(pick_model(&poor, false)
            .unwrap_err()
            .contains("low on credit"));
    }

    #[test]
    fn the_tools_are_listed() {
        let names: Vec<String> = tools()
            .iter()
            .filter_map(|one| one["name"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(names.len(), 24);
        assert!(names.contains(&"set_layers".to_owned()));
        assert!(SYSTEM.starts_with("You make YouTube thumbnails"));
        let mut thumb = super::super::types::fresh("t", "me", "x", "");
        assert_eq!(base_brief(&thumb), "");
        thumb
            .design
            .layers
            .push(json!({ "id": "l1", "kind": "image", "source": "p1" }));
        assert!(base_brief(&thumb).contains("layer l1"));
        assert_eq!(
            super::super::design::canonical(&json!({ "b": 1.0, "a": [2.5] })),
            json!({ "a": [2.5], "b": 1 })
        );
    }
}
