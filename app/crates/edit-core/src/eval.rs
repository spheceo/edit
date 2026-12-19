use crate::model::*;

/// Everything needed to draw one frame, bottom layer first.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<Layer>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Layer {
    Video {
        clip: String,
        media: String,
        /// Seconds into the source.
        source_time: f64,
        transform: Transform,
        opacity: f32,
        crop: Crop,
        frame: Option<PhotoFrame>,
        blend: crate::BlendMode,
        /// The media's file is the picture over its alpha ([`crate::Media::stacked_alpha`]).
        stacked: bool,
        /// The media's logical source size (`Media::width`×`height`), so the
        /// masks' source-pixel radii scale with the decoded texture.
        media_size: [u32; 2],
        /// The media's source-space boxes hiding what was burned into it now (#182).
        masks: Vec<MediaMask>,
    },
    Text {
        clip: String,
        text: String,
        style: TextStyle,
        transform: Transform,
        animation: TextAnimation,
        /// Frames since the clip started.
        local_frame: f32,
        opacity: f32,
        /// Glyphs drawn so far, not counting whitespace (`None`: all). The
        /// rest keep their place unseen, so the text is laid out once, whole.
        shown_glyphs: Option<usize>,
    },
    Adjustment {
        grade: Grade,
        /// How the picture beneath moves this frame.
        shake: ShakeOffset,
        glitch: GlitchFrame,
        /// Blurs the picture beneath (in a region) before the grade; project px.
        blur: Blur,
        opacity: f32,
    },
    Solid {
        color: Rgba,
        opacity: f32,
        gradient: Option<Gradient>,
    },
    Waveform {
        clip: String,
        /// The sound heard now, which the waveform shows.
        sources: Vec<WaveSource>,
        /// Seconds on the timeline: the line's tangle moves on with time.
        seconds: f32,
        style: WaveformStyle,
        transform: Transform,
        opacity: f32,
    },
}

/// An adjustment's glitch this frame: how far its bands slide (project px),
/// how many there are, the colour split, and which pattern (a new one every
/// frame, different per clip).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlitchFrame {
    pub amount: f32,
    pub slices: f32,
    pub rgb: f32,
    pub seed: f32,
}

/// One sound a waveform shows: where its media is now, how fast it plays,
/// how loud it's heard (linear), and the stretch of the media its clip plays
/// (seconds), outside which it's silent.
#[derive(Clone, Debug, PartialEq)]
pub struct WaveSource {
    pub media: String,
    pub time: f64,
    pub speed: f64,
    pub gain: f32,
    pub from: f64,
    pub to: f64,
}

/// The picture beneath an adjustment layer, moved by its shake: offset in
/// project px and tilt in degrees clockwise now, and where it was one
/// shutter earlier (`from_*`, the same when there's no motion blur), so the
/// renderer can blur along the move; `zoom` keeps the edges out of sight, or
/// `mirror` reflects the picture past them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShakeOffset {
    pub x: f32,
    pub y: f32,
    pub rotation: f32,
    pub from_x: f32,
    pub from_y: f32,
    pub from_rotation: f32,
    pub zoom: f32,
    pub mirror: bool,
}

impl Default for ShakeOffset {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            rotation: 0.0,
            from_x: 0.0,
            from_y: 0.0,
            from_rotation: 0.0,
            zoom: 1.0,
            mirror: false,
        }
    }
}

pub fn evaluate(project: &Project, frame: i64) -> Scene {
    let fps = project.fps();
    let mut layers = Vec::new();
    let active: std::collections::HashMap<_, _> = project
        .clips
        .iter()
        .filter(|clip| clip.contains(frame))
        .map(|clip| (clip.track.as_str(), clip))
        .collect();
    for track in project
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video && !track.hidden)
    {
        let Some(clip) = active.get(track.id.as_str()) else {
            continue;
        };
        let local = (frame - clip.start) as f32;
        let fade = fade_factor(clip, local);
        let anim = |param: &str, base: f32| animated(clip, param, local, base);
        let seconds = frame as f32 / fps as f32;
        // What its parent's movement does to it this frame (nothing without one).
        let follow = following(project, clip, frame, 0);
        let animated_transform =
            |transform: &Transform| follow.transform(moved(clip, transform, frame, fps));
        let layer = match &clip.content {
            ClipContent::Video {
                media,
                source_in,
                speed,
                transform,
                opacity,
                crop,
                frame,
                blend,
            } => {
                let source_time = source_in + f64::from(local) / fps * speed;
                // A sparse cleaned copy outside where it's clean shows its original's picture (cleaned.rs).
                let clip_media = project.media(media);
                let media_record =
                    clip_media.and_then(|record| project.picture_at(record, source_time));
                if clip_media.is_some_and(crate::Media::is_sparse) && media_record.is_none() {
                    continue;
                }
                let stand_in = media_record.filter(|shown| shown.id != *media);
                Layer::Video {
                    clip: clip.id.clone(),
                    media: media_record.map_or_else(|| media.clone(), |shown| shown.id.clone()),
                    source_time,
                    transform: animated_transform(transform),
                    opacity: anim("opacity", *opacity) * fade,
                    crop: Crop {
                        left: anim("crop.left", crop.left).clamp(0.0, 1.0),
                        right: anim("crop.right", crop.right).clamp(0.0, 1.0),
                        top: anim("crop.top", crop.top).clamp(0.0, 1.0),
                        bottom: anim("crop.bottom", crop.bottom).clamp(0.0, 1.0),
                    },
                    frame: *frame,
                    blend: *blend,
                    stacked: media_record.is_some_and(|one| one.stacked_alpha),
                    media_size: media_record.map_or([0, 0], |one| [one.width, one.height]),
                    // The original's boxes go with its picture, beside any given the copy.
                    masks: clip_media
                        .into_iter()
                        .chain(stand_in)
                        .flat_map(|one| one.masks.iter().copied())
                        .filter(|mask| mask.active_at(source_time))
                        .collect(),
                }
            }
            ClipContent::Text {
                text,
                style,
                transform,
                animation,
                opacity,
                word_times,
            } => {
                // Words: only those said so far, in place of a glyph animation.
                // The whole line is laid out from the first word, so each word
                // lands where it ends up and nothing shifts as the line fills.
                let still = TextAnimation {
                    preset: TextPreset::None,
                    ..*animation
                };
                let (text, shown_glyphs, animation) = match animation.preset {
                    TextPreset::Words => {
                        let shown = words_shown(text, word_times, animation.stagger, local)
                            .chars()
                            .filter(|c| !c.is_whitespace())
                            .count();
                        if shown == 0 {
                            continue;
                        }
                        (text.clone(), Some(shown), still)
                    }
                    // Word: just the latest, laid out on its own.
                    TextPreset::Word => {
                        let said = words_shown(text, word_times, animation.stagger, local);
                        let Some(word) = said.split_whitespace().last() else {
                            continue;
                        };
                        (word.to_owned(), None, still)
                    }
                    _ => (text.clone(), None, *animation),
                };
                // Capitals letter for letter, so a typewriter's glyph count
                // and word times still line up with the text as written.
                let text = if style.uppercase {
                    capitals(&text)
                } else {
                    text
                };
                let mut style = style.clone();
                style.size = anim("size", style.size);
                style.tracking = anim("tracking", style.tracking);
                style.glow.radius = anim("glow.radius", style.glow.radius);
                style.glow.strength = anim("glow.strength", style.glow.strength);
                if let Some(leader) = &mut style.leader {
                    [leader.x, leader.y] =
                        follow.point([anim("leader.x", leader.x), anim("leader.y", leader.y)]);
                }
                Layer::Text {
                    clip: clip.id.clone(),
                    text,
                    style,
                    transform: animated_transform(transform),
                    animation,
                    local_frame: local,
                    opacity: anim("opacity", *opacity) * fade,
                    shown_glyphs,
                }
            }
            ClipContent::Adjustment {
                grade,
                shake,
                glitch,
                blur,
                opacity,
            } => {
                let settings = shake.resolved();
                // Amounts are at 1080p.
                let amount =
                    anim("shake", settings.amount) * project.settings.height as f32 / 1080.0;
                Layer::Adjustment {
                    grade: Grade {
                        exposure: anim("exposure", grade.exposure),
                        contrast: anim("contrast", grade.contrast),
                        saturation: anim("saturation", grade.saturation),
                        temperature: anim("temperature", grade.temperature),
                        vignette: anim("vignette", grade.vignette),
                        vignette_x: anim("vignette_x", grade.vignette_x),
                        vignette_y: anim("vignette_y", grade.vignette_y),
                        vignette_size: anim("vignette_size", grade.vignette_size),
                        vignette_aspect: grade.vignette_aspect,
                        focus_exposure: grade.focus_exposure,
                        vignette_saturation: grade.vignette_saturation,
                        leak: anim("leak", grade.leak).max(0.0),
                        leak_x: anim("leak_x", grade.leak_x),
                        grain: grade.grain.clamp(0.0, 1.0),
                        scanlines: grade.scanlines.clamp(0.0, 1.0),
                        fade: grade.fade.clamp(0.0, 1.0),
                        chromatic: grade.chromatic.clamp(0.0, 1.0),
                        sharpen: grade.sharpen.clamp(0.0, 1.0),
                        lens: anim("lens", grade.lens).clamp(-1.0, 1.0),
                    },
                    glitch: GlitchFrame {
                        // Amounts are at 1080p.
                        amount: anim("glitch", glitch.amount) * project.settings.height as f32
                            / 1080.0,
                        slices: glitch.slices.max(1.0),
                        rgb: glitch.rgb,
                        seed: ((seed_of(take_of(&clip.id))
                            ^ (frame as u32).wrapping_mul(0x9E37_79B9))
                            % 997) as f32,
                    },
                    blur: follow.blur(Blur {
                        radius: anim("blur", blur.radius).max(0.0),
                        x: anim("blur.x", blur.x),
                        y: anim("blur.y", blur.y),
                        width: anim("blur.width", blur.width).max(0.0),
                        height: anim("blur.height", blur.height).max(0.0),
                        feather: blur.feather.max(0.0),
                        shape: blur.shape,
                        mosaic: blur.mosaic.max(0.0),
                        style: blur.style,
                        purpose: blur.purpose,
                    }),
                    shake: shake_offset(
                        take_of(&clip.id),
                        &ShakeSettings { amount, ..settings },
                        ShakeTime {
                            seconds,
                            local: local / fps as f32,
                            length: clip.duration.max(1) as f32 / fps as f32,
                            frame: 1.0 / fps as f32,
                        },
                        (project.settings.width, project.settings.height),
                    ),
                    opacity: anim("opacity", *opacity) * fade,
                }
            }
            ClipContent::Solid {
                fill,
                opacity,
                gradient,
            } => Layer::Solid {
                color: *fill,
                opacity: anim("opacity", *opacity) * fade,
                gradient: *gradient,
            },
            ClipContent::Waveform {
                media,
                style,
                transform,
                opacity,
            } => Layer::Waveform {
                clip: clip.id.clone(),
                sources: heard(project, frame, media.as_deref()),
                seconds,
                style: WaveformStyle {
                    gain: anim("gain", style.gain),
                    glow: Glow {
                        radius: anim("glow.radius", style.glow.radius),
                        strength: anim("glow.strength", style.glow.strength),
                        ..style.glow
                    },
                    ..style.clone()
                },
                transform: animated_transform(transform),
                opacity: anim("opacity", *opacity) * fade,
            },
            ClipContent::Audio { .. } => continue,
        };
        layers.push(layer);
    }
    Scene {
        width: project.settings.width,
        height: project.settings.height,
        layers,
    }
}

/// The scene at `frame` as it's seen: [`evaluate`]'s, less the layers wholly
/// hidden under an opaque full-frame video above them ([`covers_frame`]:
/// footage under full-frame B-roll). What the preview and the export both
/// draw, so neither decodes a picture nobody sees, and they draw alike.
pub fn evaluate_seen(project: &Project, frame: i64) -> Scene {
    let mut scene = evaluate(project, frame);
    scene.drop_hidden(project);
    scene
}

impl Scene {
    /// Removes the layers beneath the topmost one that covers the frame.
    pub fn drop_hidden(&mut self, project: &Project) {
        let hidden = self
            .layers
            .iter()
            .rposition(|layer| covers_frame(project, self, layer))
            .unwrap_or(0);
        self.layers.drain(..hidden);
    }
}

/// Whether `layer` hides everything beneath it: an opaque video (not an image
/// or a video carrying its alpha, which may have see-through parts),
/// uncropped and unturned, filling the frame.
pub fn covers_frame(project: &Project, scene: &Scene, layer: &Layer) -> bool {
    let Layer::Video {
        media,
        transform,
        opacity,
        crop,
        blend,
        frame,
        ..
    } = layer
    else {
        return false;
    };
    let Some(media) = project.media(media) else {
        return false;
    };
    if frame.is_some_and(|f| f.radius > 0.0)
        || *blend != crate::BlendMode::Normal
        || media.kind != MediaKind::Video
        || media.stacked_alpha
        || *opacity < 0.999
        || !crop.is_none()
        || transform.rotation.abs() > 1e-3
        || media.width == 0
        || media.height == 0
    {
        return false;
    }
    let (width, height) = (scene.width as f32, scene.height as f32);
    let fit = (width / media.width as f32).min(height / media.height as f32) * transform.scale;
    let (half_w, half_h) = (
        media.width as f32 * fit / 2.0,
        media.height as f32 * fit / 2.0,
    );
    // A pixel's slack: a fitted 16:9 shot is exactly the frame.
    transform.x - half_w <= -width / 2.0 + 0.5
        && transform.x + half_w >= width / 2.0 - 0.5
        && transform.y - half_h <= -height / 2.0 + 0.5
        && transform.y + half_h >= height / 2.0 - 0.5
}

/// The text up to the last word that has appeared by `local` (frames into the
/// clip): at `times` when given, else one word every `stagger` frames.
/// Whitespace and line breaks are kept as written.
pub fn words_shown(text: &str, times: &[f32], stagger: f32, local: f32) -> String {
    let mut count = 0;
    let mut end = 0;
    let mut in_word = false;
    for (index, c) in text.char_indices() {
        if c.is_whitespace() {
            in_word = false;
            continue;
        }
        if !in_word {
            in_word = true;
            let appears = times
                .get(count)
                .copied()
                .unwrap_or(count as f32 * stagger.max(0.0));
            if appears > local {
                break;
            }
            count += 1;
        }
        end = index + c.len_utf8();
    }
    // `end` always follows a char, so this is the whole prefix.
    text.get(..end).unwrap_or_default().to_owned()
}

/// `text` in capitals, one letter for one (a letter whose capital is longer,
/// like "ß", stays as it is).
pub fn capitals(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

/// The take a clip's id names: a part split off a clip is `<id>~<n>`
/// (music removal's cuts), and shakes the same as the clip it came from.
fn take_of(id: &str) -> &str {
    id.split('~').next().unwrap_or(id)
}

fn seed_of(text: &str) -> u32 {
    text.bytes().fold(2166136261_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16777619)
    })
}

/// Smooth value noise in -1..1, one wave per unit of `t`.
fn noise(seed: u32, channel: u32, t: f32) -> f32 {
    let lattice = |i: i64| {
        let mut h = seed ^ channel.wrapping_mul(0x9E37_79B9) ^ (i as u32).wrapping_mul(0x85EB_CA6B);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        (h as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let i = t.floor();
    let f = t - i;
    let s = f * f * (3.0 - 2.0 * f);
    lattice(i as i64) * (1.0 - s) + lattice(i as i64 + 1) * s
}

/// Smooth handheld wander for `seconds`, each axis in -1..1 (x, y, tilt).
/// Seeded by the clip so stacked clips don't shake in lockstep.
fn wobble(seed: &str, seconds: f32) -> [f32; 3] {
    let seed = seed_of(seed);
    // A slow drift plus a quicker jitter, like a hand holding a camera.
    let axis = |channel: u32| {
        0.7 * noise(seed, channel, seconds * 2.5) + 0.3 * noise(seed, channel + 7, seconds * 9.0)
    };
    [axis(1), axis(2), axis(3)]
}

/// When a shake is evaluated, in seconds: on the timeline, into the clip,
/// the clip's length, and one frame.
#[derive(Clone, Copy, Debug)]
pub struct ShakeTime {
    pub seconds: f32,
    pub local: f32,
    pub length: f32,
    pub frame: f32,
}

/// An adjustment layer's shake, after Sapphire S_Shake: a fast random wiggle
/// (a wave `frequency` times a second with a finer one on top), shaped over
/// the clip by its envelope, plus where it was a shutter earlier for the
/// motion blur, and the edge handling.
pub fn shake_offset(
    seed: &str,
    shake: &ShakeSettings,
    time: ShakeTime,
    (width, height): (u32, u32),
) -> ShakeOffset {
    let drop = shake.motion == ShakeMotion::Drop;
    // A drop can go either way; a wiggle's amount is a size.
    let amount = if drop {
        shake.amount
    } else {
        shake.amount.max(0.0)
    };
    if amount == 0.0 && shake.rotation.abs() <= 0.0 {
        return ShakeOffset::default();
    }
    let seed = seed_of(seed);
    let (along_x, along_y) = match shake.direction {
        ShakeDirection::Both => (1.0, 1.0),
        ShakeDirection::Vertical => (0.0, 1.0),
        ShakeDirection::Horizontal => (1.0, 0.0),
    };
    let at = |back: f32| {
        if drop {
            // A whip through the cut at the clip's middle: the picture accelerates
            // away up to the cut, then the next shot comes in from the other side
            // and settles, so it's fastest (and most blurred) either side of the
            // cut. Measured mid-frame, so the frames either side mirror each other.
            let half = time.length.max(1e-3) / 2.0;
            let at = |local: f32| (local + time.frame / 2.0) / half;
            let now = at(time.local);
            let p = if now < 1.0 {
                at(time.local - back).clamp(0.0, 1.0).powi(3)
            } else {
                // The old shot's blur mirrored: it smears toward where the
                // picture settles, so the new shot comes clean as it lands.
                -(2.0 - at(time.local + back).clamp(1.0, 2.0)).powi(3)
            };
            return (
                amount * p * along_x,
                amount * p * along_y,
                shake.rotation * p,
            );
        }
        let t = (time.seconds - back) * shake.frequency.max(0.0);
        let strength = shake
            .envelope
            .at((time.local - back) / time.length.max(1e-3));
        let axis = |channel: u32| {
            (0.75 * noise(seed, channel, t) + 0.25 * noise(seed, channel + 7, t * 2.3)) * strength
        };
        (
            axis(1) * amount * along_x,
            axis(2) * amount * along_y,
            axis(3) * shake.rotation,
        )
    };
    let (x, y, rotation) = at(0.0);
    let (from_x, from_y, from_rotation) = at(shake.motion_blur.max(0.0) * time.frame);
    let zoom = match shake.edges {
        ShakeEdges::Mirror => 1.0,
        // Cover the furthest it can go, so the zoom holds steady while it moves.
        ShakeEdges::Zoom => {
            let (w, h) = (width.max(1) as f32, height.max(1) as f32);
            let turn = shake.rotation.abs().to_radians();
            (turn.cos() + (w / h).max(h / w) * turn.sin())
                + 2.0 * (amount.abs() * along_x / w).max(amount.abs() * along_y / h)
        }
    };
    ShakeOffset {
        x,
        y,
        rotation,
        from_x,
        from_y,
        from_rotation,
        zoom,
        mirror: shake.edges == ShakeEdges::Mirror,
    }
}

/// A picture's fade at `local` frames into its clip: whole frames
/// (`(local + 1) / (fade + 1)`), and the lower of the fade in and out where
/// they overlap. Sound fades are the export mixer's (`edit_engine::mix`'s
/// `fade_gain`, which the preview matches): seconds, `time / fade`, and the two
/// multiplied. (`heard` uses this one only for the waveform's drawing.)
fn fade_factor(clip: &Clip, local: f32) -> f32 {
    let mut factor = 1.0_f32;
    if clip.fade_in > 0 {
        factor = factor.min(((local + 1.0) / (clip.fade_in as f32 + 1.0)).clamp(0.0, 1.0));
    }
    if clip.fade_out > 0 {
        let remaining = clip.duration as f32 - local;
        factor = factor.min((remaining / (clip.fade_out as f32 + 1.0)).clamp(0.0, 1.0));
    }
    factor
}

/// A clip's transform as it moves at timeline `frame`: its keyframes and
/// its handheld shake on what's set.
fn moved(clip: &Clip, transform: &Transform, frame: i64, fps: f64) -> Transform {
    let local = (frame - clip.start) as f32;
    let anim = |param: &str, base: f32| animated(clip, param, local, base);
    let shake = anim("shake", transform.shake);
    let [dx, dy, turn] = if shake > 0.0 {
        wobble(take_of(&clip.id), frame as f32 / fps as f32)
    } else {
        [0.0; 3]
    };
    Transform {
        x: anim("x", transform.x) + dx * shake,
        y: anim("y", transform.y) + dy * shake,
        scale: anim("scale", transform.scale),
        // A degree of tilt for every 40 px of shake: barely there.
        rotation: anim("rotation", transform.rotation) + turn * shake / 40.0,
        shake,
    }
}

/// A move of the frame's points (project px from the centre, y down): scaled
/// and turned (degrees, clockwise) about the centre, then shifted. What a
/// parent's movement does to the clips that follow it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Follow {
    pub scale: f32,
    pub turn: f32,
    pub shift: [f32; 2],
}

impl Follow {
    pub const STILL: Follow = Follow {
        scale: 1.0,
        turn: 0.0,
        shift: [0.0, 0.0],
    };

    fn rotate(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let (sin, cos) = self.turn.to_radians().sin_cos();
        [x * cos - y * sin, x * sin + y * cos]
    }

    pub fn point(&self, point: [f32; 2]) -> [f32; 2] {
        let [x, y] = self.rotate(point);
        [
            x * self.scale + self.shift[0],
            y * self.scale + self.shift[1],
        ]
    }

    /// This move, then `outer` (a grandparent's).
    fn then(self, outer: Follow) -> Follow {
        Follow {
            scale: self.scale * outer.scale,
            turn: self.turn + outer.turn,
            shift: outer.point(self.shift),
        }
    }

    pub fn transform(&self, transform: Transform) -> Transform {
        if *self == Self::STILL {
            return transform;
        }
        let [x, y] = self.point([transform.x, transform.y]);
        Transform {
            x,
            y,
            scale: transform.scale * self.scale,
            rotation: transform.rotation + self.turn,
            shake: transform.shake,
        }
    }

    /// A blur's region goes where the picture under it went, as big as it
    /// now is (a whole-frame blur stays whole). The region stays upright.
    pub fn blur(&self, blur: Blur) -> Blur {
        if *self == Self::STILL || blur.is_whole_frame() {
            return blur;
        }
        let [x, y] = self.point([blur.x, blur.y]);
        let scale = self.scale.abs();
        Blur {
            radius: blur.radius * scale,
            x,
            y,
            width: blur.width * scale,
            height: blur.height * scale,
            feather: blur.feather * scale,
            shape: blur.shape,
            mosaic: blur.mosaic * scale,
            style: blur.style,
            purpose: blur.purpose,
        }
    }
}

/// What `clip`'s parent's movement does to it at timeline `frame`: the
/// parent's transform as it moves there against as it's set, then its own
/// parent's, and so on. A parent that's gone or has no transform moves
/// nothing; one that isn't playing holds its first or last frame.
pub fn following(project: &Project, clip: &Clip, frame: i64, depth: u32) -> Follow {
    let Some(id) = clip.parent.as_deref() else {
        return Follow::STILL;
    };
    // Validation refuses a circle; this keeps a bad file from looping.
    if depth > 16 {
        return Follow::STILL;
    }
    let Some(parent) = project.clips.iter().find(|one| one.id == id) else {
        return Follow::STILL;
    };
    let Some(set) = parent.transform() else {
        return Follow::STILL;
    };
    let at = frame.clamp(parent.start, parent.end() - 1);
    let now = moved(parent, set, at, project.fps());
    let scale = if set.scale.abs() > 1e-6 {
        now.scale / set.scale
    } else {
        1.0
    };
    // Each point of the parent at rest to where it is now: about its own
    // centre, so q -> scale * turn(q - set) + now.
    let own = Follow {
        scale,
        turn: now.rotation - set.rotation,
        shift: [0.0, 0.0],
    };
    let [rx, ry] = own.point([set.x, set.y]);
    let own = Follow {
        shift: [now.x - rx, now.y - ry],
        ..own
    };
    own.then(following(project, parent, frame, depth + 1))
}

fn animated(clip: &Clip, param: &str, local: f32, base: f32) -> f32 {
    clip.keyframes
        .get(param)
        .and_then(|keys| sample(keys, local))
        .unwrap_or(base)
}

/// Value of a keyframe track at `frame`. Holds the first/last value outside the keyed range.
pub fn sample(keys: &[Keyframe], frame: f32) -> Option<f32> {
    let first = keys.first()?;
    if keys.len() == 1 || frame <= first.frame {
        return Some(first.value);
    }
    for pair in keys.windows(2) {
        let &[from, to] = pair else { continue };
        if frame < to.frame {
            if from.ease == Ease::Hold {
                return Some(from.value);
            }
            let [p1, p2] = segment_handles(&from, &to);
            return Some(bezier_value(&from, &to, p1, p2, frame));
        }
    }
    keys.last().map(|key| key.value)
}

/// The two inner control points of the segment `from`→`to` as (frame, value):
/// each end's explicit handle, else the one its `ease` preset implies.
pub fn segment_handles(from: &Keyframe, to: &Keyframe) -> [[f32; 2]; 2] {
    let span = (to.frame - from.frame).max(f32::EPSILON);
    let [out, inn] = preset_handles(from.ease, (to.value - from.value) / span);
    let out = from.handle_out.unwrap_or(out);
    let inn = to.handle_in.unwrap_or(inn);
    let (a, b) = (out.influence.clamp(0.0, 1.0), inn.influence.clamp(0.0, 1.0));
    [
        [from.frame + a * span, from.value + out.speed * a * span],
        [to.frame - b * span, to.value - inn.speed * b * span],
    ]
}

/// The handles a preset ease stands for, given the segment's average slope
/// (value per frame). Matches the CSS cubic easings.
pub fn preset_handles(kind: Ease, slope: f32) -> [Handle; 2] {
    // cubic-bezier(x1, y1, x2, y2) on a unit segment.
    let [x1, y1, x2, y2] = match kind {
        Ease::Linear | Ease::Hold => [1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0],
        Ease::In => [0.32, 0.0, 0.67, 0.0],
        Ease::Out => [0.33, 1.0, 0.68, 1.0],
        Ease::InOut => [0.65, 0.0, 0.35, 1.0],
    };
    [
        Handle {
            speed: slope * y1 / x1,
            influence: x1,
        },
        Handle {
            speed: slope * (1.0 - y2) / (1.0 - x2),
            influence: 1.0 - x2,
        },
    ]
}

/// Value of the cubic through `from`, `p1`, `p2`, `to` at `frame`. Influences
/// in [0, 1] keep frame monotonic in the curve parameter, so solve for it.
fn bezier_value(from: &Keyframe, to: &Keyframe, p1: [f32; 2], p2: [f32; 2], frame: f32) -> f32 {
    let cubic = |a: f32, b: f32, c: f32, d: f32, u: f32| {
        let v = 1.0 - u;
        v * v * v * a + 3.0 * v * v * u * b + 3.0 * v * u * u * c + u * u * u * d
    };
    let x = |u: f32| cubic(from.frame, p1[0], p2[0], to.frame, u);
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    let mut u = ((frame - from.frame) / (to.frame - from.frame).max(f32::EPSILON)).clamp(0.0, 1.0);
    for _ in 0..30 {
        let at = x(u);
        if (at - frame).abs() < 1e-4 {
            break;
        }
        if at < frame {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    cubic(from.value, p1[1], p2[1], to.value, u)
}

/// A preset's progress curve, for built-in motion (text animation).
pub fn ease(kind: Ease, t: f32) -> f32 {
    match kind {
        Ease::Linear => t,
        Ease::In => t * t * t,
        Ease::Out => 1.0 - (1.0 - t).powi(3),
        Ease::InOut => {
            if t < 0.5 {
                4.0 * t * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
            }
        }
        Ease::Hold => 0.0,
    }
}

/// Sound the export mixes. Times are seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioSegment {
    pub clip: String,
    pub media: String,
    pub start: f64,
    pub duration: f64,
    pub source_in: f64,
    pub speed: f64,
    pub volume_db: f32,
    /// The clip's `volume_db` keyframes (frames into the clip; empty: the
    /// volume holds at `volume_db`), and the project's rate to read them.
    /// The mix samples them once a frame and ramps linearly between, as the
    /// preview's gain automation does ([`AudioSegment::volume_at`]).
    pub volume_keys: Vec<Keyframe>,
    pub fps: f64,
    pub fade_in: f64,
    pub fade_out: f64,
    /// Seconds the segment starts before its clip does: a crossfade's sound
    /// from before the clip's `source_in` (its volume keys read from the clip's start).
    pub lead: f64,
    /// Seconds of an equal-power crossfade at the segment's start and end
    /// ([`crossfade_gain`]), each in place of the clip's own fade there.
    pub cross_in: f64,
    pub cross_out: f64,
    /// Stretches silenced, in seconds of the source (see `Mute`).
    pub mutes: Vec<Mute>,
    /// Only this side of the source, in both ears (the clip's `channel`).
    pub channel: Option<SoundChannel>,
    /// The clip's voice polish (`voice.rs`), run on its sound before volume and fades.
    pub voice: Option<crate::VoicePolish>,
}

impl AudioSegment {
    /// The volume (dB) at `frame` frames into the clip: its keyframes, else `volume_db`.
    pub fn volume_db_at(&self, frame: f32) -> f32 {
        sample(&self.volume_keys, frame).unwrap_or(self.volume_db)
    }

    /// The volume (linear) `seconds` into the segment: the keyed volume sampled
    /// on the frames either side and interpolated linearly in gain, the
    /// preview's `linearRampToValueAtTime` between one frame's value and the next.
    /// A crossfade's sound before the clip starts (`lead`) holds its first frame's.
    pub fn volume_at(&self, seconds: f64) -> f32 {
        let gain = |frame: f32| 10_f32.powf(self.volume_db_at(frame) / 20.0);
        if self.volume_keys.is_empty() {
            return gain(0.0);
        }
        let frame = (seconds - self.lead).max(0.0) * self.fps;
        let below = frame.floor();
        let t = (frame - below) as f32;
        let (from, to) = (gain(below as f32), gain(below as f32 + 1.0));
        from + (to - from) * t
    }
}

/// What's heard at `frame` (audio clips on unmuted tracks), only `media`'s if given.
/// The recording a sound file is of: its own id, or for a copy with its music
/// taken out (the server's music_removed.ts), the id its "music removed"
/// marker names, so a waveform of a recording follows it through its copy.
fn sound_of<'a>(project: &'a Project, id: &'a str) -> &'a str {
    project
        .media(id)
        .and_then(|media| {
            media
                .markers
                .iter()
                .find(|marker| marker.name == "music removed")
        })
        .and_then(|marker| serde_json::from_str::<serde_json::Value>(&marker.note).ok())
        .and_then(|note| note.get("of").and_then(|of| of.as_str()).map(str::to_owned))
        .and_then(|of| project.media(&of).map(|media| media.id.as_str()))
        .unwrap_or(id)
}

fn heard(project: &Project, frame: i64, media: Option<&str>) -> Vec<WaveSource> {
    let fps = project.fps();
    project
        .clips
        .iter()
        .filter(|clip| clip.contains(frame))
        .filter(|clip| {
            project
                .track(&clip.track)
                .is_some_and(|track| track.kind == TrackKind::Audio && !track.muted)
        })
        .filter_map(|clip| {
            let ClipContent::Audio {
                media: source,
                source_in,
                speed,
                volume_db,
                ..
            } = &clip.content
            else {
                return None;
            };
            if media.is_some_and(|wanted| sound_of(project, wanted) != sound_of(project, source)) {
                return None;
            }
            let local = (frame - clip.start) as f32;
            let db = animated(clip, "volume_db", local, *volume_db);
            Some(WaveSource {
                media: source.clone(),
                time: source_in + (frame - clip.start) as f64 / fps * speed,
                speed: *speed,
                gain: 10f32.powf(db / 20.0) * fade_factor(clip, local),
                from: *source_in,
                to: source_in + clip.duration as f64 / fps * speed,
            })
        })
        .collect()
}

/// The most a cut's crossfade reaches either side of it (seconds): JJ, Nov 10,
/// "the two sounds overlapping and blended" where footage meets footage, in
/// place of one sound fading down and the next fading up (a dip that sounds
/// like the speaker pausing), on the cuts the agent is asked to blend
/// (`ClipContent::Audio::crossfade`). It goes only as far as the source has
/// no word (`ClipContent::Audio::room`), so nothing cut out is heard in it;
/// the server's sound_room.ts looks this far for that.
pub const CROSSFADE_REACH: f64 = 1.0;
pub const CROSSFADE_LEAST: f64 = 0.01;

/// The equal-power curve of a crossfade `x` of the way through it (0 to 1):
/// the sound coming in at `sin`, the one going out at its mirror, so two
/// unrelated sounds (wind on two takes) keep their loudness all through.
pub fn crossfade_gain(x: f64) -> f64 {
    (x.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2).sin()
}

pub fn audio_segments(project: &Project) -> Vec<AudioSegment> {
    let fps = project.fps();
    let mut segments: Vec<(&Clip, AudioSegment)> = project
        .clips
        .iter()
        .filter(|clip| {
            project
                .track(&clip.track)
                .is_some_and(|track| track.kind == TrackKind::Audio && !track.muted)
        })
        .filter_map(|clip| match &clip.content {
            ClipContent::Audio {
                media,
                source_in,
                speed,
                volume_db,
                mutes,
                channel,
                voice,
                ..
            } => Some((
                clip,
                AudioSegment {
                    clip: clip.id.clone(),
                    media: media.clone(),
                    start: clip.start as f64 / fps,
                    duration: clip.duration as f64 / fps,
                    source_in: *source_in,
                    speed: *speed,
                    volume_db: *volume_db,
                    volume_keys: clip.keyframes.get("volume_db").cloned().unwrap_or_default(),
                    fps,
                    fade_in: clip.fade_in as f64 / fps,
                    fade_out: clip.fade_out as f64 / fps,
                    lead: 0.0,
                    cross_in: 0.0,
                    cross_out: 0.0,
                    mutes: mutes.clone(),
                    channel: *channel,
                    voice: *voice,
                },
            )),
            _ => None,
        })
        .collect();
    // Each cut between two sounds on one track: the clip after it starts where the one before ends.
    segments.sort_by(|(a, _), (b, _)| a.track.cmp(&b.track).then(a.start.cmp(&b.start)));
    let cuts: Vec<Option<Crossfade>> = segments
        .windows(2)
        .map(|pair| match pair {
            [(before, _), (after, _)] => crossfade(project, before, after),
            _ => None,
        })
        .collect();
    for (index, cut) in cuts.into_iter().enumerate() {
        let Some(cut) = cut else { continue };
        if let Some((_, out)) = segments.get_mut(index) {
            out.duration += cut.tail;
            out.cross_out = cut.fade_out + cut.tail;
        }
        if let Some((_, into)) = segments.get_mut(index + 1) {
            into.start -= cut.lead;
            into.duration += cut.lead;
            into.source_in -= cut.lead * into.speed;
            into.lead = cut.lead;
            into.cross_in = cut.lead + cut.fade_in;
        }
    }
    segments.into_iter().map(|(_, segment)| segment).collect()
}

/// A cut's crossfade, in seconds: the incoming sound starts `lead` before
/// the cut (source it plays early) and rises until `fade_in` after it; the
/// outgoing one falls from `fade_out` before the cut and plays on `tail` past
/// it. Each fades only where its file has no word: the source either side
/// of the clip that the edit cut out, and its own quiet at its edge. So a
/// word on either side of a cut is never heard faded, or heard at all if it
/// was cut out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Crossfade {
    lead: f64,
    fade_in: f64,
    fade_out: f64,
    tail: f64,
}

/// The crossfade at the cut from `before` to `after` (two audio clips on one
/// track, one starting where the other ends), when `after` asks for one
/// (`crossfade` frames, centred on the cut). None for no cut, none asked,
/// sound from the team's library (music and effects have their own fades),
/// one take carrying on (a clip split), or no quiet to fade in.
fn crossfade(project: &Project, before: &Clip, after: &Clip) -> Option<Crossfade> {
    if before.track != after.track || before.end() != after.start {
        return None;
    }
    let (
        ClipContent::Audio {
            media: from_media,
            source_in: from_in,
            speed: from_speed,
            room: from_room,
            ..
        },
        ClipContent::Audio {
            media: to_media,
            source_in: to_in,
            speed: to_speed,
            room: to_room,
            crossfade: frames,
            ..
        },
    ) = (&before.content, &after.content)
    else {
        return None;
    };
    if *frames <= 0 {
        return None;
    }
    let fps = project.fps();
    let footage = |id: &str| {
        project
            .media(id)
            .filter(|media| media.library.is_none() && media.has_audio)
    };
    let (Some(from_file), Some(_)) = (footage(from_media), footage(to_media)) else {
        return None;
    };
    let from_out = from_in + before.duration as f64 / fps * from_speed;
    let carries_on = from_media == to_media
        && (to_in - from_out).abs() < 0.5 / fps
        && (to_speed - from_speed).abs() < 1e-9;
    if carries_on {
        return None;
    }
    // No words known: asked for, it goes as far as the file does.
    let blind = SoundRoom {
        from: 0.0,
        to: f64::INFINITY,
        words_from: f64::INFINITY,
        words_to: f64::NEG_INFINITY,
    };
    let (from_room, to_room) = (from_room.unwrap_or(blind), to_room.unwrap_or(blind));
    let (from_length, to_length) = (before.duration as f64 / fps, after.duration as f64 / fps);
    let reach = (*frames as f64 / fps / 2.0).min(CROSSFADE_REACH);
    // Seconds of quiet each way, on the timeline: what the edit cut out either side, and each clip's own edge.
    let quiet =
        |seconds: f64, speed: f64, most: f64| (seconds.max(0.0) / speed).min(reach).min(most);
    let cut = Crossfade {
        lead: quiet(to_in - to_room.from.max(0.0), *to_speed, from_length),
        fade_in: quiet(to_room.words_from - to_in, *to_speed, to_length / 2.0),
        fade_out: quiet(
            from_out - from_room.words_to,
            *from_speed,
            from_length / 2.0,
        ),
        tail: quiet(
            from_room.to.min(from_file.duration) - from_out,
            *from_speed,
            to_length,
        ),
    };
    (cut.lead + cut.fade_in >= CROSSFADE_LEAST || cut.fade_out + cut.tail >= CROSSFADE_LEAST)
        .then_some(cut)
}

/// Per-glyph reveal state for text presets: (opacity, y offset in px, scale).
/// Shared so the preview and export animate identically.
pub fn glyph_reveal(
    animation: &TextAnimation,
    local_frame: f32,
    index: usize,
    size: f32,
) -> (f32, f32, f32) {
    let duration = animation.duration.max(1.0);
    let start = animation.stagger.max(0.0) * index as f32;
    let t = ((local_frame - start) / duration).clamp(0.0, 1.0);
    match animation.preset {
        // Words are revealed in `evaluate`, which hands the glyphs over already chosen.
        TextPreset::None | TextPreset::Words | TextPreset::Word => (1.0, 0.0, 1.0),
        TextPreset::Fade => {
            let t = (local_frame / duration).clamp(0.0, 1.0);
            (ease(Ease::Out, t), 0.0, 1.0)
        }
        TextPreset::Soft => (ease(Ease::Out, t), 0.0, 1.0),
        TextPreset::Rise => {
            let e = ease(Ease::Out, t);
            (e, (1.0 - e) * size * 0.35, 1.0)
        }
        TextPreset::Pop => {
            // Back-out overshoot.
            let c = 1.70158_f32;
            let p = t - 1.0;
            let scale = 1.0 + (c + 1.0) * p * p * p + c * p * p;
            (ease(Ease::Out, (t * 2.0).min(1.0)), 0.0, scale.max(0.0))
        }
        TextPreset::Typewriter => (if local_frame >= start { 1.0 } else { 0.0 }, 0.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn soft_reveal_only_changes_character_opacity() {
        let animation = crate::TextAnimation {
            preset: crate::TextPreset::Soft,
            duration: 10.0,
            stagger: 2.0,
        };
        let before = super::glyph_reveal(&animation, 0.0, 2, 72.0);
        let during = super::glyph_reveal(&animation, 9.0, 2, 72.0);
        let after = super::glyph_reveal(&animation, 20.0, 2, 72.0);
        assert_eq!(before, (0.0, 0.0, 1.0));
        assert!(during.0 > 0.0 && during.0 < 1.0);
        assert_eq!((during.1, during.2), (0.0, 1.0));
        assert_eq!(after, (1.0, 0.0, 1.0));
    }
    use super::*;

    /// A card that slides up 200 px and grows 1.5× over 30 frames, with a
    /// blur over a corner of it and a label beside it, both moving with it.
    fn card_with_children() -> Project {
        let mut project = project();
        project.clips.retain(|clip| clip.id == "c1");
        let [v1, v2, v3] = [0, 1, 2].map(|n| project.tracks[n].id.clone());
        let clip = |value: serde_json::Value| -> Clip { serde_json::from_value(value).unwrap() };
        project.clips[0].track = v1;
        project.clips.push(clip(serde_json::json!({
            "id": "card", "track": v2, "start": 0, "duration": 90, "type": "video", "media": "m1",
            "transform": {"x": 100.0, "y": 0.0, "scale": 0.75},
            "keyframes": {
                "y": [{"frame": 0.0, "value": 200.0, "ease": "linear"}, {"frame": 30.0, "value": 0.0, "ease": "linear"}],
                "scale": [{"frame": 0.0, "value": 0.5, "ease": "linear"}, {"frame": 30.0, "value": 0.75, "ease": "linear"}]
            }
        })));
        project.clips.push(clip(serde_json::json!({
            "id": "blur", "track": v3, "start": 0, "duration": 90, "type": "adjustment", "parent": "card",
            "blur": {"radius": 30.0, "x": 50.0, "y": 40.0, "width": 100.0, "height": 60.0, "feather": 10.0, "shape": "rect"}
        })));
        project
    }

    #[test]
    fn a_child_moves_with_its_parent() {
        let project = card_with_children();
        project.validate().unwrap();
        let blur_at = |frame: i64| {
            evaluate(&project, frame)
                .layers
                .into_iter()
                .find_map(|layer| match layer {
                    Layer::Adjustment { blur, .. } => Some(blur),
                    _ => None,
                })
                .unwrap()
        };
        // At rest (frame 30 on): where it was put.
        let rest = blur_at(60);
        assert_eq!(
            (rest.x, rest.y, rest.width, rest.radius),
            (50.0, 40.0, 100.0, 30.0)
        );
        // At frame 0 the card is 200 px lower and at 2/3 of its size: the blur's
        // offset from the card's centre (100, 0) shrinks with it.
        let start = blur_at(0);
        let k = 0.5 / 0.75;
        assert!(
            (start.x - (100.0 + (50.0 - 100.0) * k)).abs() < 1e-3,
            "{start:?}"
        );
        assert!((start.y - (200.0 + 40.0 * k)).abs() < 1e-3, "{start:?}");
        assert!((start.width - 100.0 * k).abs() < 1e-3 && (start.radius - 30.0 * k).abs() < 1e-3);
    }

    #[test]
    fn parents_chain_turn_and_refuse_circles() {
        let mut project = card_with_children();
        // The footage turns 90° about its centre and the card follows it.
        project.clips[0].keyframes.insert(
            "rotation".into(),
            vec![Keyframe {
                frame: 0.0,
                value: 90.0,
                ease: Ease::Linear,
                handle_in: None,
                handle_out: None,
            }],
        );
        project.clips[1].parent = Some("c1".into());
        project.validate().unwrap();
        let card = evaluate(&project, 60)
            .layers
            .into_iter()
            .find_map(|layer| match layer {
                Layer::Video {
                    clip, transform, ..
                } if clip == "card" => Some(transform),
                _ => None,
            })
            .unwrap();
        // (100, 0) turned a quarter clockwise (y down) about the frame's centre.
        assert!(
            card.x.abs() < 1e-3
                && (card.y - 100.0).abs() < 1e-3
                && (card.rotation - 90.0).abs() < 1e-3,
            "{card:?}"
        );
        let blur = evaluate(&project, 60)
            .layers
            .into_iter()
            .find_map(|layer| match layer {
                Layer::Adjustment { blur, .. } => Some(blur),
                _ => None,
            });
        let blur = blur.unwrap();
        assert!(
            (blur.x + 40.0).abs() < 1e-3 && (blur.y - 50.0).abs() < 1e-3,
            "{blur:?}"
        );
        // A parent that's gone holds the child where it was put.
        project.clips.retain(|clip| clip.id != "card");
        project.validate().unwrap();
        // A circle, or a parent with nothing to follow, is refused.
        let mut circle = card_with_children();
        circle.clips[1].parent = Some("blur".into());
        assert!(circle
            .validate()
            .unwrap_err()
            .contains("only a video, text or waveform"));
        circle.clips[1].parent = Some("c1".into());
        circle.clips[0].parent = Some("card".into());
        assert!(circle.validate().unwrap_err().contains("circle"));
    }

    fn project() -> Project {
        let mut project = Project::new("p1".into(), "Test".into(), Settings::default());
        project.media.push(Media {
            id: "m1".into(),
            name: "a.mp4".into(),
            path: "/tmp/a.mp4".into(),
            kind: MediaKind::Video,
            duration: 60.0,
            width: 1920,
            height: 1080,
            fps: 30.0,
            has_audio: true,
            markers: Vec::new(),
            masks: Vec::new(),
            cloud: None,
            origin: None,
            library: None,
            effect: None,
            effect_key: None,
            effect_from: None,
            stacked_alpha: false,
            cleans: None,
            cleaned_from: None,
            cleaned_ranges: None,
            moved_clips: None,
            replaced: None,
            spoken_by: None,
        });
        let v1 = project.tracks[0].id.clone();
        let v2 = project.tracks[1].id.clone();
        project.clips.push(Clip {
            id: "c1".into(),
            track: v1,
            start: 0,
            duration: 300,
            color: ClipColor::Blue,
            name: None,
            link: None,
            fade_in: 0,
            fade_out: 0,
            keyframes: Default::default(),
            person: None,
            parent: None,
            track_lost: None,
            content: ClipContent::Video {
                media: "m1".into(),
                source_in: 2.0,
                speed: 2.0,
                transform: Transform::default(),
                opacity: 1.0,
                crop: Default::default(),
                frame: None,
                blend: Default::default(),
            },
        });
        project.clips.push(Clip {
            id: "c2".into(),
            track: v2,
            start: 30,
            duration: 60,
            color: ClipColor::Pink,
            name: None,
            link: None,
            fade_in: 0,
            fade_out: 0,
            keyframes: [(
                "opacity".to_owned(),
                vec![
                    Keyframe {
                        frame: 0.0,
                        value: 0.0,
                        ease: Ease::Linear,
                        handle_in: None,
                        handle_out: None,
                    },
                    Keyframe {
                        frame: 10.0,
                        value: 1.0,
                        ease: Ease::Linear,
                        handle_in: None,
                        handle_out: None,
                    },
                ],
            )]
            .into(),
            person: None,
            parent: None,
            track_lost: None,
            content: ClipContent::Solid {
                fill: Rgba::WHITE,
                opacity: 1.0,
                gradient: None,
            },
        });
        project
    }

    #[test]
    fn media_masks_follow_their_source_time_into_the_scene() {
        let mut project = project();
        project.media[0].masks = vec![
            MediaMask {
                x: 0.5,
                y: 0.0,
                width: 0.5,
                height: 1.0,
                radius: 20.0,
                from: Some(1.0),
                to: Some(3.0),
                ..Default::default()
            },
            MediaMask {
                x: 0.0,
                y: 0.0,
                width: 0.25,
                height: 0.25,
                radius: 10.0,
                ..Default::default()
            },
        ];
        let masks_at = |frame| {
            evaluate(&project, frame)
                .layers
                .iter()
                .find_map(|layer| match layer {
                    Layer::Video { masks, .. } => Some(masks.len()),
                    _ => None,
                })
        };
        // source_in 2 at speed 2: frame 0 is source second 2 (both boxes),
        // frame 60 is source second 6 (only the timeless one).
        assert_eq!(masks_at(0), Some(2));
        assert_eq!(masks_at(60), Some(1));
    }

    #[test]
    fn blur_strength_and_region_follow_keyframes() {
        let mut project = project();
        let key = |frame: f32, value: f32| Keyframe {
            frame,
            value,
            ease: Ease::Linear,
            handle_in: None,
            handle_out: None,
        };
        let Some(clip) = project.clips.get_mut(1) else {
            panic!("no clip");
        };
        clip.content = ClipContent::Adjustment {
            grade: Grade::default(),
            shake: Shake::default(),
            glitch: Glitch::default(),
            blur: Blur {
                radius: 30.0,
                width: 200.0,
                height: 260.0,
                feather: 12.0,
                ..Blur::default()
            },
            opacity: 1.0,
        };
        clip.keyframes = [
            ("blur".to_owned(), vec![key(0.0, 0.0), key(10.0, 40.0)]),
            (
                "blur.x".to_owned(),
                vec![key(0.0, -100.0), key(20.0, 100.0)],
            ),
            ("blur.y".to_owned(), vec![key(0.0, 50.0), key(20.0, -50.0)]),
            (
                "blur.width".to_owned(),
                vec![key(0.0, 200.0), key(20.0, 300.0)],
            ),
        ]
        .into();
        assert!(project.validate().is_ok());
        let scene = evaluate(&project, 40);
        let blur = scene
            .layers
            .iter()
            .find_map(|layer| match layer {
                Layer::Adjustment { blur, .. } => Some(*blur),
                _ => None,
            })
            .unwrap();
        assert!((blur.radius - 40.0).abs() < 1e-4, "{blur:?}");
        assert!(blur.x.abs() < 1e-4 && blur.y.abs() < 1e-4, "{blur:?}");
        assert!((blur.width - 250.0).abs() < 1e-4, "{blur:?}");
        // Not keyed: as set.
        assert_eq!((blur.height, blur.feather), (260.0, 12.0));
        // Before the first key it holds the first value; keys can't make it negative.
        let Some(clip) = project.clips.get_mut(1) else {
            panic!("no clip");
        };
        clip.keyframes
            .insert("blur".to_owned(), vec![key(0.0, -5.0), key(10.0, 40.0)]);
        let scene = evaluate(&project, 30);
        assert!(scene.layers.iter().any(|layer| matches!(
            layer,
            Layer::Adjustment { blur, .. } if blur.radius == 0.0 && (blur.x + 100.0).abs() < 1e-4
        )));
    }

    #[test]
    fn layers_under_full_frame_footage_are_not_seen() {
        let mut project = project();
        let v2 = project.tracks[1].id.clone();
        let Some(over) = project.clips.get_mut(1) else {
            panic!("no clip");
        };
        // Full-frame footage over the footage on V1.
        over.track = v2;
        over.keyframes = Default::default();
        over.content = ClipContent::Video {
            media: "m1".into(),
            source_in: 0.0,
            speed: 1.0,
            transform: Transform::default(),
            opacity: 1.0,
            crop: Default::default(),
            frame: None,
            blend: Default::default(),
        };
        let seen = evaluate_seen(&project, 40);
        assert_eq!(evaluate(&project, 40).layers.len(), 2);
        assert_eq!(seen.layers.len(), 1);
        assert!(
            matches!(&seen.layers[0], Layer::Video { clip, stacked: false, .. } if clip == "c2")
        );
        // A video carrying its alpha (a coded effect with see-through parts) covers nothing.
        let mut stacked = project.clone();
        if let Some(media) = stacked.media.iter_mut().find(|one| one.id == "m1") {
            media.stacked_alpha = true;
        }
        let seen = evaluate_seen(&stacked, 40);
        assert_eq!(seen.layers.len(), 2);
        assert!(seen
            .layers
            .iter()
            .all(|layer| matches!(layer, Layer::Video { stacked: true, .. })));
        // Not quite covering: smaller, see-through, or cropped.
        let changed = |change: &dyn Fn(&mut Clip)| {
            let mut project = project.clone();
            if let Some(clip) = project.clips.get_mut(1) {
                change(clip);
            }
            evaluate_seen(&project, 40).layers.len()
        };
        fn content(clip: &mut Clip) -> Option<(&mut Transform, &mut f32, &mut Crop)> {
            match &mut clip.content {
                ClipContent::Video {
                    transform,
                    opacity,
                    crop,
                    ..
                } => Some((transform, opacity, crop)),
                _ => None,
            }
        }
        assert_eq!(
            changed(&|clip| {
                if let Some((transform, _, _)) = content(clip) {
                    transform.scale = 0.9;
                }
            }),
            2
        );
        assert_eq!(
            changed(&|clip| {
                if let Some((_, opacity, _)) = content(clip) {
                    *opacity = 0.5;
                }
            }),
            2
        );
        assert_eq!(
            changed(&|clip| {
                if let Some((_, _, crop)) = content(clip) {
                    crop.left = 0.1;
                }
            }),
            2
        );
        // Pushed in it still covers.
        assert_eq!(
            changed(&|clip| {
                if let Some((transform, _, _)) = content(clip) {
                    transform.scale = 1.2;
                    transform.x = 50.0;
                }
            }),
            1
        );
        // An image may be see-through.
        let mut still = project.clone();
        if let Some(media) = still.media.get_mut(0) {
            media.kind = MediaKind::Image;
        }
        assert_eq!(evaluate_seen(&still, 40).layers.len(), 2);
    }

    #[test]
    fn audio_segments_carry_the_volume_keys_the_preview_hears() {
        let mut project = project();
        let a1 = project
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio)
            .map(|track| track.id.clone())
            .unwrap_or_default();
        let key = |frame: f32, value: f32| Keyframe {
            frame,
            value,
            ease: Ease::Linear,
            handle_in: None,
            handle_out: None,
        };
        project.clips.push(Clip {
            id: "s1".into(),
            track: a1,
            start: 60,
            duration: 90,
            color: ClipColor::Green,
            name: None,
            link: None,
            fade_in: 0,
            fade_out: 0,
            keyframes: [(
                "volume_db".to_owned(),
                vec![key(0.0, -20.0), key(30.0, 0.0)],
            )]
            .into(),
            person: None,
            parent: None,
            track_lost: None,
            content: ClipContent::Audio {
                media: "m1".into(),
                source_in: 1.0,
                speed: 1.0,
                volume_db: -3.0,
                mutes: Vec::new(),
                channel: None,
                crossfade: 0,
                room: None,
                voice: None,
            },
        });
        let segments = audio_segments(&project);
        let [segment] = segments.as_slice() else {
            panic!("one segment: {segments:?}");
        };
        assert_eq!(segment.volume_keys.len(), 2);
        assert!((segment.fps - 30.0).abs() < 1e-9);
        // On each frame, what the waveform (and the preview) hears.
        for frame in [60, 65, 75, 89, 90, 120] {
            let heard = heard(&project, frame, Some("m1"));
            let local = (frame - 60) as f64 / 30.0;
            let gain = segment.volume_at(local);
            assert!(
                (heard.first().map_or(0.0, |source| source.gain) - gain).abs() < 1e-5,
                "frame {frame}: {gain}"
            );
        }
        // Between frames the gain ramps linearly, as the preview's automation does.
        let half = segment.volume_at(15.5 / 30.0);
        let (from, to) = (
            segment.volume_at(15.0 / 30.0),
            segment.volume_at(16.0 / 30.0),
        );
        assert!((half - (from + to) / 2.0).abs() < 1e-6);
        // Halfway up the ramp: -10 dB.
        assert!((segment.volume_at(0.5) - 10_f32.powf(-0.5)).abs() < 1e-4);
        // Unkeyed: the static volume.
        let mut still = segment.clone();
        still.volume_keys.clear();
        assert!((still.volume_at(0.5) - 10_f32.powf(-3.0 / 20.0)).abs() < 1e-6);
    }

    #[test]
    fn a_waveform_of_a_recording_hears_it_through_its_copy_with_the_music_taken_out() {
        let mut project = project();
        let a1 = project
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio)
            .map(|track| track.id.clone())
            .unwrap_or_default();
        project.media.push(
            serde_json::from_value(serde_json::json!({
                "id": "m9", "name": "clean.flac", "path": "/clean.flac", "kind": "audio", "duration": 60.0, "has_audio": true,
                "markers": [{"time": 0.0, "name": "music removed", "note": "{\"of\":\"m1\",\"stretches\":[[0,60]]}"}]
            }))
            .unwrap(),
        );
        project.clips.push(
            serde_json::from_value(serde_json::json!({
                "id": "s1", "track": a1, "start": 60, "duration": 90, "type": "audio", "media": "m9",
                "source_in": 1.0, "speed": 1.0, "volume_db": 0.0
            }))
            .unwrap(),
        );
        // A waveform of the recording, or of the copy: either hears the copy that plays.
        for wanted in ["m1", "m9"] {
            let sources = heard(&project, 75, Some(wanted));
            assert_eq!(
                sources
                    .iter()
                    .map(|one| one.media.as_str())
                    .collect::<Vec<_>>(),
                ["m9"],
                "{wanted}"
            );
        }
        // Another recording's waveform hears nothing of it.
        assert!(heard(&project, 75, Some("m2")).is_empty());
        assert_eq!(sound_of(&project, "m9"), "m1");
        assert_eq!(sound_of(&project, "m1"), "m1");
    }

    /// Frames of the crossfade the tests ask for: 0.2 s each way at 30 fps.
    const ASKED: i64 = 12;

    /// Two footage sounds on one track, back to back at frame 90 (3 s), each
    /// with `room` as given: seconds with no word before it and after it in
    /// its file, and inside it at each of its ends; the second asking for an
    /// ASKED-frame crossfade into it.
    fn cut_project(room: Option<(f64, f64, f64)>, second_in: f64) -> Project {
        let mut project = project();
        let a1 = project
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio)
            .map(|track| track.id.clone())
            .unwrap_or_default();
        let sound = |id: &str, start: i64, source_in: f64| Clip {
            id: id.into(),
            track: a1.clone(),
            start,
            duration: 90,
            color: ClipColor::Green,
            name: None,
            link: None,
            fade_in: 6,
            fade_out: 6,
            keyframes: Default::default(),
            person: None,
            parent: None,
            track_lost: None,
            content: ClipContent::Audio {
                media: "m1".into(),
                source_in,
                speed: 1.0,
                volume_db: 0.0,
                mutes: Vec::new(),
                channel: None,
                crossfade: if start > 0 { ASKED } else { 0 },
                room: room.map(|(before, after, inside)| SoundRoom {
                    from: source_in - before,
                    to: source_in + 3.0 + after,
                    words_from: source_in + inside,
                    words_to: source_in + 3.0 - inside,
                }),
                voice: None,
            },
        };
        project.clips.push(sound("s1", 0, 10.0));
        project.clips.push(sound("s2", 90, second_in));
        project
    }

    #[test]
    fn a_cut_between_footage_crossfades_its_sound_as_far_as_no_word_is_cut_into() {
        let segments = audio_segments(&cut_project(Some((1.0, 1.0, 1.0)), 30.0));
        let [first, second] = segments.as_slice() else {
            panic!("two segments: {segments:?}");
        };
        let reach = 0.2;
        // Quiet all round: the first plays on past the cut, the second starts before it, over one span centred on the cut.
        assert!((first.start - 0.0).abs() < 1e-9 && (first.duration - (3.0 + reach)).abs() < 1e-9);
        assert!((second.start - (3.0 - reach)).abs() < 1e-9);
        assert!((second.source_in - (30.0 - reach)).abs() < 1e-9);
        assert!((second.lead - reach).abs() < 1e-9);
        assert!((first.cross_out - 2.0 * reach).abs() < 1e-9);
        assert!((second.cross_in - 2.0 * reach).abs() < 1e-9);
        // The ends away from the cut keep their own fades.
        assert_eq!((first.cross_in, second.cross_out), (0.0, 0.0));
        // Equal power: the two gains' squares sum to one all through it.
        for step in 0..=10 {
            let x = step as f64 / 10.0;
            let sum = crossfade_gain(x).powi(2) + crossfade_gain(1.0 - x).powi(2);
            assert!((sum - 1.0).abs() < 1e-9, "{x}: {sum}");
        }

        // A word right after the first clip's end, cut out: the first stops at the cut, falling only before it.
        let segments = audio_segments(&cut_project(Some((1.0, 0.0, 1.0)), 30.0));
        assert!((segments[0].duration - 3.0).abs() < 1e-9);
        assert!((segments[0].cross_out - reach).abs() < 1e-9);
        assert!((segments[1].lead - reach).abs() < 1e-9);
        // Only 40 ms of quiet before the second clip: it reaches back 40 ms.
        let segments = audio_segments(&cut_project(Some((0.04, 1.0, 1.0)), 30.0));
        assert!((segments[1].lead - 0.04).abs() < 1e-9);
        assert!((segments[1].cross_in - (0.04 + reach)).abs() < 1e-9);
        // No words known: as asked, as far as the file goes.
        let segments = audio_segments(&cut_project(None, 30.0));
        assert!(
            (segments[1].lead - reach).abs() < 1e-9
                && (segments[0].cross_out - 2.0 * reach).abs() < 1e-9
        );
        // Words right up to the cut on both sides, quiet beyond: what's kept plays whole, and only what
        // was cut out fades, under it. The second is at full level from the cut, the first until it.
        let segments = audio_segments(&cut_project(Some((1.0, 1.0, 0.0)), 30.0));
        assert!(
            (segments[1].lead - reach).abs() < 1e-9 && (segments[1].cross_in - reach).abs() < 1e-9
        );
        assert!(
            (segments[0].duration - (3.0 + reach)).abs() < 1e-9
                && (segments[0].cross_out - reach).abs() < 1e-9
        );
    }

    #[test]
    fn a_cut_is_plain_unless_asked_and_without_quiet_a_take_carrying_on_or_library_sound() {
        let plain = |project: &Project| {
            audio_segments(project).iter().all(|segment| {
                segment.lead == 0.0 && segment.cross_in == 0.0 && segment.cross_out == 0.0
            })
        };
        // Not asked for: a plain cut, the clips' own fades, however quiet it is.
        let mut unasked = cut_project(Some((1.0, 1.0, 1.0)), 30.0);
        for clip in &mut unasked.clips {
            if let ClipContent::Audio { crossfade, .. } = &mut clip.content {
                *crossfade = 0;
            }
        }
        assert!(plain(&unasked));
        // Words all through the cut, kept and cut out.
        assert!(plain(&cut_project(Some((0.0, 0.0, 0.0)), 30.0)));
        // The second clip is the first one's source carrying on (a split): nothing to blend.
        assert!(plain(&cut_project(Some((1.0, 1.0, 1.0)), 13.0)));
        // Music and sound effects keep their own fades.
        let mut music = cut_project(Some((1.0, 1.0, 1.0)), 30.0);
        if let Some(media) = music.media.get_mut(0) {
            media.library = Some(LibraryKind::Music);
        }
        assert!(plain(&music));
        // A gap between them.
        let mut apart = cut_project(Some((1.0, 1.0, 1.0)), 30.0);
        if let Some(clip) = apart.clips.iter_mut().find(|clip| clip.id == "s2") {
            clip.start += 1;
        }
        assert!(plain(&apart));
    }

    #[test]
    fn evaluates_layers_bottom_up_with_speed_and_keyframes() {
        let project = project();
        project.validate().unwrap();
        let scene = evaluate(&project, 35);
        assert_eq!(scene.layers.len(), 2);
        match &scene.layers[0] {
            Layer::Video { source_time, .. } => {
                assert!((source_time - (2.0 + 35.0 / 30.0 * 2.0)).abs() < 1e-9)
            }
            other => panic!("expected video, got {other:?}"),
        }
        match &scene.layers[1] {
            Layer::Solid { opacity, .. } => assert!((opacity - 0.5).abs() < 1e-6),
            other => panic!("expected solid, got {other:?}"),
        }
        assert_eq!(evaluate(&project, 300).layers.len(), 0);
    }

    #[test]
    fn validate_rejects_overlaps_and_bad_params() {
        let mut project = project();
        project.clips[1].track = project.clips[0].track.clone();
        assert!(project.validate().unwrap_err().contains("overlap"));
        let mut project = self::project();
        project.clips[1].keyframes.insert(
            "exposure".into(),
            vec![Keyframe {
                frame: 0.0,
                value: 1.0,
                ease: Ease::Linear,
                handle_in: None,
                handle_out: None,
            }],
        );
        assert!(project.validate().unwrap_err().contains("cannot animate"));
    }

    #[test]
    fn project_round_trips_through_json() {
        let project = project();
        let json = serde_json::to_string(&project).unwrap();
        assert!(json.contains("\"type\":\"video\""));
        let back: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(back, project);
    }

    #[test]
    fn sample_eases_and_holds() {
        let keys = [
            Keyframe {
                frame: 0.0,
                value: 0.0,
                ease: Ease::Hold,
                handle_in: None,
                handle_out: None,
            },
            Keyframe {
                frame: 10.0,
                value: 10.0,
                ease: Ease::Linear,
                handle_in: None,
                handle_out: None,
            },
            Keyframe {
                frame: 20.0,
                value: 0.0,
                ease: Ease::Linear,
                handle_in: None,
                handle_out: None,
            },
        ];
        assert_eq!(sample(&keys, -5.0), Some(0.0));
        assert_eq!(sample(&keys, 9.0), Some(0.0));
        assert!((sample(&keys, 15.0).unwrap() - 5.0).abs() < 1e-3);
        assert_eq!(sample(&keys, 50.0), Some(0.0));
    }

    fn key(frame: f32, value: f32, ease: Ease) -> Keyframe {
        Keyframe {
            frame,
            value,
            ease,
            handle_in: None,
            handle_out: None,
        }
    }

    #[test]
    fn presets_follow_their_curves() {
        let close = |a: f32, b: f32| (a - b).abs() < 0.01;
        let linear = [key(0.0, 0.0, Ease::Linear), key(30.0, 90.0, Ease::Linear)];
        assert!(close(sample(&linear, 10.0).unwrap(), 30.0));
        let in_out = [key(0.0, 0.0, Ease::InOut), key(30.0, 100.0, Ease::Linear)];
        assert!(close(sample(&in_out, 15.0).unwrap(), 50.0));
        assert!(
            sample(&in_out, 3.0).unwrap() < 3.0,
            "eases out of the first key slowly"
        );
        let ease_in = [key(0.0, 0.0, Ease::In), key(10.0, 1.0, Ease::Linear)];
        assert!(close(sample(&ease_in, 5.0).unwrap(), ease(Ease::In, 0.5)));
    }

    #[test]
    fn handles_shape_the_segment() {
        // A fast start: leave at 10 units/frame, arrive flat.
        let mut keys = [key(0.0, 0.0, Ease::Linear), key(20.0, 100.0, Ease::Linear)];
        keys[0].handle_out = Some(Handle {
            speed: 10.0,
            influence: 0.3,
        });
        keys[1].handle_in = Some(Handle {
            speed: 0.0,
            influence: 0.5,
        });
        let early = sample(&keys, 4.0).unwrap();
        assert!(early > 30.0, "front-loaded: {early}");
        let mut last = f32::MIN;
        for frame in 0..=20 {
            let value = sample(&keys, frame as f32).unwrap();
            assert!(value >= last - 1e-3, "no overshoot, so it only rises");
            last = value;
        }
        assert!((sample(&keys, 20.0).unwrap() - 100.0).abs() < 1e-3);
        // Explicit handles equal to the preset's give the preset's curve.
        let preset = [key(0.0, 0.0, Ease::InOut), key(20.0, 100.0, Ease::Linear)];
        let [out, inn] = preset_handles(Ease::InOut, 5.0);
        let mut explicit = preset;
        explicit[0].handle_out = Some(out);
        explicit[1].handle_in = Some(inn);
        for frame in [2.0, 7.0, 13.0, 18.0] {
            assert!(
                (sample(&preset, frame).unwrap() - sample(&explicit, frame).unwrap()).abs() < 1e-4
            );
        }
    }

    #[test]
    fn words_appear_one_at_a_time() {
        let text = "So, did you\nget anything";
        let times = [0.0, 10.0, 12.0, 30.0, 31.0];
        assert_eq!(words_shown(text, &times, 4.0, -1.0), "");
        assert_eq!(words_shown(text, &times, 4.0, 0.0), "So,");
        assert_eq!(words_shown(text, &times, 4.0, 12.5), "So, did you");
        assert_eq!(words_shown(text, &times, 4.0, 30.0), "So, did you\nget");
        assert_eq!(words_shown(text, &times, 4.0, 99.0), text);
        // Without times, one word every `stagger` frames.
        assert_eq!(words_shown("a b c", &[], 4.0, 5.0), "a b");
    }

    #[test]
    fn capitals_are_shown_letter_for_letter_and_the_text_kept() {
        let mut project = project();
        project.clips[1].keyframes = Default::default();
        project.clips[1].content = ClipContent::Text {
            text: "Is that clear, f***? Straße".into(),
            style: TextStyle {
                uppercase: true,
                ..TextStyle::default()
            },
            transform: Transform::default(),
            animation: TextAnimation::default(),
            opacity: 1.0,
            word_times: Vec::new(),
        };
        let shown = evaluate(&project, 40)
            .layers
            .into_iter()
            .find_map(|layer| match layer {
                Layer::Text { text, .. } => Some(text),
                _ => None,
            });
        assert_eq!(shown.as_deref(), Some("IS THAT CLEAR, F***? STRAßE"));
        let kept = match &project.clips[1].content {
            ClipContent::Text { text, .. } => Some(text.as_str()),
            _ => None,
        };
        assert_eq!(kept, Some("Is that clear, f***? Straße"));
    }

    #[test]
    fn words_keep_the_whole_line_laid_out() {
        let mut project = project();
        project.clips[1].keyframes = Default::default();
        project.clips[1].content = ClipContent::Text {
            text: "So, did you".into(),
            style: TextStyle::default(),
            transform: Transform::default(),
            animation: TextAnimation {
                preset: TextPreset::Words,
                duration: 12.0,
                stagger: 4.0,
            },
            opacity: 1.0,
            word_times: vec![0.0, 10.0, 12.0],
        };
        let shown = |frame| {
            evaluate(&project, frame)
                .layers
                .into_iter()
                .find_map(|layer| match layer {
                    Layer::Text {
                        text, shown_glyphs, ..
                    } => Some((text, shown_glyphs)),
                    _ => None,
                })
        };
        // The clip starts at 30: the first word, then two, the full text throughout.
        let word = |frame| {
            let mut project = project.clone();
            if let ClipContent::Text { animation, .. } = &mut project.clips[1].content {
                animation.preset = TextPreset::Word;
            }
            evaluate(&project, frame)
                .layers
                .into_iter()
                .find_map(|layer| match layer {
                    Layer::Text { text, .. } => Some(text),
                    _ => None,
                })
        };
        assert_eq!(word(30).as_deref(), Some("So,"));
        assert_eq!(word(40).as_deref(), Some("did"));
        assert_eq!(word(45).as_deref(), Some("you"));
        assert_eq!(shown(30), Some(("So, did you".into(), Some(3))));
        assert_eq!(shown(40), Some(("So, did you".into(), Some(6))));
        assert_eq!(shown(29), None);
    }

    #[test]
    fn shake_wanders_smoothly_within_its_amount() {
        // A part split off a clip shakes as the clip did: the same take.
        assert_eq!(wobble(take_of("c1~2"), 1.0), wobble("c1", 1.0));
        assert_eq!(take_of("c1"), "c1");
        let mut last = wobble("c1", 0.0);
        for step in 1..300 {
            let now = wobble("c1", step as f32 / 30.0);
            for axis in 0..3 {
                assert!(now[axis].abs() <= 1.0);
                assert!(
                    (now[axis] - last[axis]).abs() < 0.5,
                    "no jumps between frames"
                );
            }
            last = now;
        }
        assert_ne!(
            wobble("c1", 1.0),
            wobble("c2", 1.0),
            "each clip shakes its own way"
        );
    }

    #[test]
    fn shake_presets_move_hard_with_blur_and_follow_their_envelope() {
        let frame = (1920, 1080);
        let at = |shake: &ShakeSettings, local: f32| {
            shake_offset(
                "c1",
                shake,
                ShakeTime {
                    seconds: 10.0 + local,
                    local,
                    length: 0.5,
                    frame: 1.0 / 30.0,
                },
                frame,
            )
        };
        // The vertical preset is a whip down through the cut at its middle: the
        // old shot drops away faster every frame, the new one comes in from
        // above, slowing to rest, and each frame is blurred along the drop.
        let vertical = Shake {
            preset: ShakePreset::Vertical,
            ..Shake::default()
        }
        .resolved();
        let whip = |index: u32| {
            shake_offset(
                "c1",
                &vertical,
                ShakeTime {
                    seconds: 10.0,
                    local: index as f32 / 30.0,
                    length: 6.0 / 30.0,
                    frame: 1.0 / 30.0,
                },
                frame,
            )
        };
        let mut last_step = 0.0_f32;
        for index in 0..6 {
            let shaken = whip(index);
            assert_eq!((shaken.x, shaken.from_x), (0.0, 0.0));
            assert!(shaken.mirror && shaken.zoom == 1.0);
            // The new shot settles the way the old one fell away, blur and all.
            let mirror = whip(5 - index);
            assert!((shaken.y + mirror.y).abs() < 1e-3);
            assert!((shaken.from_y + mirror.from_y).abs() < 1e-3);
            if index < 3 {
                assert!(shaken.y >= shaken.from_y, "blurred along the drop");
            }
            if (1..3).contains(&index) {
                let step = shaken.y - whip(index - 1).y;
                assert!(step > last_step, "only down, accelerating into the cut");
                last_step = step;
            }
        }
        let before = whip(2);
        let after = whip(3);
        assert!(before.y > vertical.amount * 0.5, "far down at the cut");
        assert!(whip(5).y.abs() < 5.0, "at rest by the end");
        assert!(
            before.y - before.from_y > 100.0 && after.from_y - after.y > 100.0,
            "a heavy streak either side of the cut: {}",
            before.y - before.from_y
        );
        // A wiggle lands somewhere new every frame rather than gliding.
        let earthquake = Shake {
            preset: ShakePreset::Earthquake,
            frequency: Some(30.0),
            ..Shake::default()
        }
        .resolved();
        let jumps: f32 = (1..15)
            .map(|i| {
                (at(&earthquake, i as f32 / 30.0).y - at(&earthquake, (i - 1) as f32 / 30.0).y)
                    .abs()
            })
            .sum::<f32>()
            / 14.0;
        assert!(jumps > earthquake.amount * 0.25, "{jumps}");
        // Built up, a wiggle rises into the end of the clip.
        let building = Shake {
            preset: ShakePreset::Earthquake,
            envelope: Some(ShakeEnvelope::Build),
            ..Shake::default()
        }
        .resolved();
        let early: f32 = (0..4).map(|i| at(&building, i as f32 / 30.0).y.abs()).sum();
        let late: f32 = (11..15)
            .map(|i| at(&building, i as f32 / 30.0).y.abs())
            .sum();
        assert!(late > early * 2.0);
        // An impact dies away; no motion blur means no streak.
        let impact = Shake {
            preset: ShakePreset::Impact,
            motion_blur: Some(0.0),
            ..Shake::default()
        }
        .resolved();
        let start = at(&impact, 0.02);
        assert_eq!((start.x, start.y), (start.from_x, start.from_y));
        assert!(at(&impact, 0.5).x.abs() < 1e-3);
        // A given number overrides the preset's; nothing at all is no shake.
        let custom = Shake {
            preset: ShakePreset::Vertical,
            amount: Some(4.0),
            ..Shake::default()
        };
        assert_eq!(custom.resolved().amount, 4.0);
        assert_eq!(custom.resolved().frequency, vertical.frequency);
        assert_eq!(
            at(&Shake::default().resolved(), 0.2),
            ShakeOffset::default()
        );
        // Zoomed edges cover the move.
        let handheld = Shake {
            preset: ShakePreset::Handheld,
            ..Shake::default()
        }
        .resolved();
        assert!((at(&handheld, 0.2).zoom - 1.0) * 1080.0 / 2.0 >= handheld.amount - 1e-3);
    }

    /// A clip on a sparse cleaned copy (cleaned.rs) plays the original's picture, with its boxes, wherever the copy
    /// isn't clean: trimmed out past it, the scene never asks for the copy's filler.
    #[test]
    fn a_sparse_copy_plays_its_original_where_it_is_not_clean() {
        let mut project = project();
        let mut copy = project.media[0].clone();
        copy.id = "m1c".into();
        copy.cleaned_from = Some("m1".into());
        copy.cleaned_ranges = Some(crate::CleanedRanges::Sparse {
            pictured: vec![[0.0, 10.0]],
        });
        project.media[0].masks = vec![serde_json::from_value(
            serde_json::json!({"x": 0.1, "y": 0.8, "width": 0.3, "height": 0.1}),
        )
        .unwrap()];
        project.media.push(copy);
        if let ClipContent::Video { media, .. } = &mut project.clips[0].content {
            *media = "m1c".into();
        }
        let shown = |project: &Project, frame: i64| {
            evaluate(project, frame)
                .layers
                .into_iter()
                .find_map(|layer| match layer {
                    Layer::Video {
                        clip, media, masks, ..
                    } if clip == "c1" => Some((media, masks.len())),
                    _ => None,
                })
                .unwrap()
        };
        // Source 2 s: clean in the copy. Source 12 s: past it, the original's picture and its box.
        assert_eq!(shown(&project, 0), ("m1c".to_owned(), 0));
        assert_eq!(shown(&project, 150), ("m1".to_owned(), 1));
        // A whole copy from before Dec 16 is its own picture everywhere.
        project.media[1].cleaned_ranges = Some(crate::CleanedRanges::Whole(vec![[0.0, 10.0]]));
        assert_eq!(shown(&project, 150), ("m1c".to_owned(), 0));
    }
}
