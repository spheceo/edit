//! The "desktop" profile screen: a person's photo in a dark Photo Viewer
//! window and a few lines about them typed into a Notepad window beside it,
//! on a blue desktop with light beams, the whole screen slowly pushing in.
//! It's how the team's videos show someone when the only picture is a
//! mugshot or a still (a lone still never sits on black).
//!
//! The wallpaper and the two windows' frames (title bar, menus, buttons)
//! are pictures Edit draws itself (nothing of Microsoft's is shipped: the
//! wallpaper is a lookalike made of gradients and soft beams), written once
//! per size and title to `~/.edit/graphics/`. The photo and the lines are
//! ordinary clips over them, so the preview and the export draw it alike.
//! This is the drawing (and the layout and text measures it shares with
//! the profile); laying the profile out on the timeline is the server's.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use edit_render::text::{FontBook, GlyphCache, TextSpec};

/// A new look is a new version: its files get new names, so projects using
/// the old ones keep them.
const VERSION: u32 = 2;

/// Where things sit at 1080p (pixels from the frame's top-left), measured
/// off the team's reference frame.
const PHOTO_VIEWER: [f64; 4] = [190.0, 160.0, 575.0, 800.0];
const NOTEPAD: [f64; 4] = [824.0, 230.0, 972.0, 658.0];
const TITLE_BAR: f64 = 43.0;
const MENU_BAR: f64 = 31.0;
/// The content area's inset from the window's sides and bottom.
const INSET: f64 = 10.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Window {
    PhotoViewer,
    Notepad,
    VideoPlayer,
    /// The references' floating window over a map or a scene: a thin dark
    /// frame with "File Viewer" small in its top strip, no menus.
    FileViewer,
    /// Horror's XP windows for what the story's people saw (the horror Doc of
    /// Nov 8, Animation 1: "retro Internet Explorer window opening his blog
    /// post… slow scroll", "retro Windows XP dialog box popping up: 'This
    /// account has been terminated'", "retro email window (Outlook Express
    /// style), new message from 'Jonathan'", "retro instant-messenger chat
    /// window", "retro forum window"). The page in Internet Explorer is a
    /// picture; the words in the others are typed on by the server.
    Browser,
    Dialog,
    Email,
    Messenger,
    Forum,
}

/// Internet Explorer's address bar (and the forum's), and the email's toolbar, under the menus (1080p pixels).
pub const ADDRESS_BAR: f64 = 34.0;
/// A dialog box's OK button band under its message.
pub const DIALOG_BOTTOM: f64 = 64.0;
/// The messenger's typing box and Send button under the chat.
pub const MESSENGER_BOTTOM: f64 = 70.0;

/// The File Viewer's top strip (1080p pixels).
pub const FILE_STRIP: f64 = 22.0;
/// Its border.
pub const FILE_BORDER: f64 = 3.0;

/// The height of the Video Player's controls under its picture (1080p pixels).
pub const CONTROLS: f64 = 46.0;

impl Window {
    fn rect(self) -> [f64; 4] {
        match self {
            Window::Notepad => NOTEPAD,
            _ => PHOTO_VIEWER,
        }
    }

    /// Its title, as the team names it on screen.
    pub fn title(self) -> &'static str {
        match self {
            Window::PhotoViewer => "Photo Viewer",
            Window::Notepad => "Notepad",
            Window::VideoPlayer => "Video Player",
            Window::FileViewer => "File Viewer",
            Window::Browser => "Windows Internet Explorer",
            Window::Dialog => "Windows",
            Window::Email => "Outlook Express",
            Window::Messenger => "Messenger",
            Window::Forum => "Message Board - Windows Internet Explorer",
        }
    }

    /// Drawn only in the XP look (horror's), whichever look is asked.
    fn xp_only(self) -> bool {
        matches!(
            self,
            Window::Browser | Window::Dialog | Window::Email | Window::Messenger | Window::Forum
        )
    }

    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "photo_viewer" => Some(Window::PhotoViewer),
            "notepad" => Some(Window::Notepad),
            "video_player" => Some(Window::VideoPlayer),
            "file_viewer" => Some(Window::FileViewer),
            "browser" => Some(Window::Browser),
            "dialog" => Some(Window::Dialog),
            "email" => Some(Window::Email),
            "messenger" => Some(Window::Messenger),
            "forum" => Some(Window::Forum),
            _ => None,
        }
    }

    fn menus(self) -> &'static [&'static str] {
        match self {
            Window::PhotoViewer => &["File", "Edit", "Image", "View", "Help"],
            Window::Notepad => &["File", "Edit", "Search", "View", "Help"],
            Window::VideoPlayer => &["File", "Edit", "Playback", "Audio", "Video", "View", "Help"],
            Window::FileViewer | Window::Dialog => &[],
            Window::Browser | Window::Forum => {
                &["File", "Edit", "View", "Favorites", "Tools", "Help"]
            }
            Window::Email => &["File", "Edit", "View", "Tools", "Message", "Help"],
            Window::Messenger => &["File", "Actions", "Tools", "Help"],
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Window::PhotoViewer => "photo-viewer",
            Window::Notepad => "notepad",
            Window::VideoPlayer => "video-player",
            Window::FileViewer => "file-viewer",
            Window::Browser => "browser",
            Window::Dialog => "dialog",
            Window::Email => "email",
            Window::Messenger => "messenger",
            Window::Forum => "forum",
        }
    }
}

/// The 1080p layout on a frame of `width` × `height`: scaled to fit and centred.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub width: f64,
    pub height: f64,
    pub k: f64,
    left: f64,
    top: f64,
}

impl Layout {
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (f64::from(width), f64::from(height));
        let k = (width / 1920.0).min(height / 1080.0);
        Layout {
            width,
            height,
            k,
            left: (width - 1920.0 * k) / 2.0,
            top: (height - 1080.0 * k) / 2.0,
        }
    }

    /// A 1080p rect [x, y, w, h] in project pixels.
    fn place(&self, [x, y, w, h]: [f64; 4]) -> [f64; 4] {
        [
            self.left + x * self.k,
            self.top + y * self.k,
            w * self.k,
            h * self.k,
        ]
    }

    /// The window's rect in project pixels.
    pub fn window(&self, window: Window) -> [f64; 4] {
        self.place(window.rect())
    }

    /// The window's content area (under its menus) in project pixels.
    pub fn content(&self, window: Window) -> [f64; 4] {
        let [x, y, w, h] = window.rect();
        let top = TITLE_BAR + MENU_BAR + 2.0;
        self.place([x + INSET, y + top, w - 2.0 * INSET, h - top - INSET])
    }

    /// A point (project pixels from the top-left) as a transform offset from the centre.
    pub fn centred(&self, x: f64, y: f64) -> (f64, f64) {
        (x - self.width / 2.0, y - self.height / 2.0)
    }
}

fn fonts() -> &'static FontBook {
    static BOOK: OnceLock<FontBook> = OnceLock::new();
    BOOK.get_or_init(|| {
        let mut book = FontBook::default();
        for (family, weight, file) in edit_render::text::BUNDLED_FONTS {
            if let Some(bytes) = edit_render::text::bundled_font_bytes(file) {
                let _ = book.add(family, *weight, bytes);
            }
        }
        book
    })
}

fn spec<'a>(
    text: &'a str,
    px: f64,
    weight: u16,
    color: [f32; 4],
    line_height: f64,
) -> TextSpec<'a> {
    static STILL: OnceLock<edit_core::TextAnimation> = OnceLock::new();
    TextSpec {
        text,
        align: edit_core::TextAlign::Left,
        family: "Geist",
        weight,
        px: px as f32,
        color: edit_core::Rgba(color),
        tracking: 0.0,
        line_height: line_height as f32,
        animation: STILL.get_or_init(edit_core::TextAnimation::default),
        local_frame: 0.0,
        shown_glyphs: None,
        pad: 2.0,
        max_width: None,
        label: None,
    }
}

/// The laid-out size (width, height) of `text` in Geist at `px`, as the
/// renderer lays it out.
pub fn text_block(text: &str, px: f64, weight: u16, line_height: f64) -> (f64, f64) {
    text_block_wrapped(text, "Geist", px, weight, line_height, 0.0, None)
}

/// `text_block` in a text clip's own `family`, with its `tracking` and its
/// `max_width` wrap (both in the same pixels as `px`): what a translation's
/// words take on screen (Dec 10: Rookie Cop's Montserrat captions were measured
/// as Geist, and never kept inside the frame).
pub fn text_block_wrapped(
    text: &str,
    family: &str,
    px: f64,
    weight: u16,
    line_height: f64,
    tracking: f64,
    max_width: Option<f64>,
) -> (f64, f64) {
    let mut cache = GlyphCache::default();
    let spec = TextSpec {
        family,
        tracking: tracking as f32,
        max_width: max_width.map(|width| width as f32),
        ..spec(text, px, weight, [1.0; 4], line_height)
    };
    edit_render::text::rasterize(fonts(), &mut cache, &spec).map_or((0.0, 0.0), |image| {
        (f64::from(image.block[0]), f64::from(image.block[1]))
    })
}

/// Straight-alpha RGBA, drawn on with "over".
struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Self {
        Canvas {
            width,
            height,
            pixels: vec![[0.0; 4]; width * height],
        }
    }

    /// Paints `color` (straight alpha) over a pixel with `coverage` 0..1.
    fn blend(&mut self, x: i64, y: i64, color: [f32; 4], coverage: f32) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let Some(pixel) = self.pixels.get_mut(y as usize * self.width + x as usize) else {
            return;
        };
        let a = (color[3] * coverage).clamp(0.0, 1.0);
        let out = a + pixel[3] * (1.0 - a);
        if out <= 0.0 {
            return;
        }
        let below = pixel[3];
        for (channel, new) in pixel.iter_mut().zip(color).take(3) {
            *channel = (new * a + *channel * below * (1.0 - a)) / out;
        }
        pixel[3] = out;
    }

    /// A rectangle with anti-aliased edges (fractional pixels).
    fn rect(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, color: [f32; 4]) {
        for y in (y0.floor() as i64)..(y1.ceil() as i64) {
            let cy = ((y as f64 + 1.0).min(y1) - (y as f64).max(y0)).clamp(0.0, 1.0);
            for x in (x0.floor() as i64)..(x1.ceil() as i64) {
                let cx = ((x as f64 + 1.0).min(x1) - (x as f64).max(x0)).clamp(0.0, 1.0);
                self.blend(x, y, color, (cx * cy) as f32);
            }
        }
    }

    /// The outline of a rectangle, `width` thick, inside its edges.
    fn frame(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, width: f64, color: [f32; 4]) {
        self.rect(x0, y0, x1, y0 + width, color);
        self.rect(x0, y1 - width, x1, y1, color);
        self.rect(x0, y0 + width, x0 + width, y1 - width, color);
        self.rect(x1 - width, y0 + width, x1, y1 - width, color);
    }

    /// An anti-aliased line `width` thick.
    fn line(&mut self, from: (f64, f64), to: (f64, f64), width: f64, color: [f32; 4]) {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx.hypot(dy).max(1e-6);
        let reach = width / 2.0 + 1.0;
        let (x0, x1) = (from.0.min(to.0) - reach, from.0.max(to.0) + reach);
        let (y0, y1) = (from.1.min(to.1) - reach, from.1.max(to.1) + reach);
        for y in (y0.floor() as i64)..=(y1.ceil() as i64) {
            for x in (x0.floor() as i64)..=(x1.ceil() as i64) {
                let (px, py) = (x as f64 + 0.5 - from.0, y as f64 + 0.5 - from.1);
                let along = ((px * dx + py * dy) / length).clamp(0.0, length);
                let (nx, ny) = (from.0 + dx * along / length, from.1 + dy * along / length);
                let distance = (x as f64 + 0.5 - nx).hypot(y as f64 + 0.5 - ny);
                let coverage = (width / 2.0 + 0.5 - distance).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend(x, y, color, coverage as f32);
                }
            }
        }
    }

    /// Text with its block's left edge at `x` and its middle at `y`.
    fn text(&mut self, text: &str, x: f64, y: f64, px: f64, color: [f32; 4]) -> f64 {
        self.text_weight(text, x, y, px, 400, color)
    }

    /// Text as `text`, in Geist of `weight`.
    fn text_weight(
        &mut self,
        text: &str,
        x: f64,
        y: f64,
        px: f64,
        weight: u16,
        color: [f32; 4],
    ) -> f64 {
        let mut cache = GlyphCache::default();
        let Some(image) =
            edit_render::text::rasterize(fonts(), &mut cache, &spec(text, px, weight, color, 1.2))
        else {
            return 0.0;
        };
        let block = f64::from(image.block[0]);
        let left = (x + block / 2.0 - f64::from(image.width) / 2.0).round() as i64;
        let top = (y - f64::from(image.height) / 2.0).round() as i64;
        for row in 0..image.height as usize {
            for column in 0..image.width as usize {
                let at = (row * image.width as usize + column) * 4;
                let Some(&[r, g, b, a]) = image.pixels.get(at..at + 4) else {
                    continue;
                };
                if a == 0 {
                    continue;
                }
                // Premultiplied to straight.
                let alpha = f32::from(a) / 255.0;
                let color = [
                    f32::from(r) / 255.0 / alpha,
                    f32::from(g) / 255.0 / alpha,
                    f32::from(b) / 255.0 / alpha,
                    1.0,
                ];
                self.blend(left + column as i64, top + row as i64, color, alpha);
            }
        }
        block
    }

    fn png(&self, alpha: bool) -> Result<Vec<u8>, String> {
        let channels = if alpha { 4 } else { 3 };
        let mut bytes = Vec::with_capacity(self.width * self.height * channels);
        // A whisper of noise so the gradients never band.
        let mut seed = 0x2545_f491_u32;
        for pixel in &self.pixels {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let dither = (f32::from((seed & 0xff) as u8) / 255.0 - 0.5) / 255.0 * 1.5;
            for channel in pixel.iter().take(3) {
                bytes.push(((channel + dither).clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            if alpha {
                bytes.push((pixel[3].clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width as u32, self.height as u32);
            encoder.set_color(if alpha {
                png::ColorType::Rgba
            } else {
                png::ColorType::Rgb
            });
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
            writer
                .write_image_data(&bytes)
                .map_err(|error| error.to_string())?;
        }
        Ok(out)
    }
}

fn hex(value: u32) -> [f32; 4] {
    [
        ((value >> 16) & 0xff) as f32 / 255.0,
        ((value >> 8) & 0xff) as f32 / 255.0,
        (value & 0xff) as f32 / 255.0,
        1.0,
    ]
}

/// The wallpaper: dark navy at the edges, lit blue through the middle by a
/// light off the right edge that throws broad soft beams across the whole
/// picture (one across the top, one along the bottom, a thin bright streak
/// between, with crisp bright edges), brightest near the light, like light
/// through a window. Drawn, not copied: no logo, no Microsoft artwork.
pub fn wallpaper(width: u32, height: u32) -> Result<Vec<u8>, String> {
    let (w, h) = (width as usize, height as usize);
    let mut canvas = Canvas::new(w, h);
    let aspect = f64::from(width) / f64::from(height);
    // The light: well off the right edge, a little below the middle (units
    // of the frame's height).
    let source = (1.25 * aspect, 0.55);
    // Beams, by where their middle crosses the left edge and how wide they
    // are there (frame heights), and how strong.
    let beams: [(f64, f64, f64); 4] = [
        (-0.08, 0.24, 1.1),
        (0.74, 0.07, 0.22),
        (1.34, 0.26, 1.0),
        (0.36, 0.05, 0.18),
    ];
    // Crisp bright lines along some of their edges.
    let edges: [(f64, f64, f64); 5] = [
        (0.155, 0.006, 0.55),
        (0.472, 0.004, 0.75),
        (0.53, 0.01, 0.2),
        (0.99, 0.008, 0.45),
        (-0.33, 0.01, 0.3),
    ];
    let smooth = |edge0: f64, edge1: f64, x: f64| {
        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    for y in 0..h {
        let v = (y as f64 + 0.5) / h as f64;
        for x in 0..w {
            let u = (x as f64 + 0.5) / h as f64;
            // Where the line from the light through this pixel crosses the
            // left edge: beams are straight lines from the light.
            let along = (source.0 - u).max(1e-3);
            let left = source.1 + (v - source.1) * source.0 / along;
            // Stronger near the light.
            let near = (u / aspect).clamp(0.0, 1.0);
            let reach = 0.3 + 0.7 * near.powf(1.4);
            let mut light = 0.0;
            for (middle, half, strength) in beams {
                let off = (left - middle).abs() / half;
                light += strength * (1.0 - smooth(0.35, 1.0, off)) * reach;
            }
            for (at, sharp, strength) in edges {
                // Sharper near the light, where the lines converge.
                let off = (left - at) / (sharp * (0.4 + 0.6 * (1.0 - near)) + 0.002);
                light += strength * (-off * off).exp() * (0.25 + 0.75 * near);
            }
            // The light itself, just off the right edge: panes of white.
            let (gx, gy) = (aspect - u, (v - source.1) * 1.6);
            light += 1.5 * (-(gx.hypot(gy) / 0.24).powi(2)).exp();
            // The base: dark at the edges and corners, deep blue in the middle.
            let middle = (-((u / aspect - 0.55) / 0.42).powi(2)).exp();
            let band = (-((v - 0.4) / 0.42).powi(2)).exp();
            let base_light = 0.25 + 0.75 * middle * band;
            let base = [
                0.008 + 0.03 * base_light,
                0.035 + 0.15 * base_light,
                0.06 + 0.27 * base_light,
            ];
            let light = light.min(2.2);
            // Light is cyan-blue, turning white where it's strongest.
            let white = smooth(0.8, 1.8, light);
            let tint = [0.08 + 0.85 * white, 0.42 + 0.55 * white, 0.70 + 0.3 * white];
            let pixel = canvas.pixels.get_mut(y * w + x).ok_or("wallpaper pixel")?;
            for ((channel, base), tint) in pixel.iter_mut().zip(base).zip(tint) {
                let lit = base + tint * light * 0.6;
                // A soft shoulder so the brightest light rolls off to white.
                *channel = (1.0 - (-lit * 1.3).exp()) as f32;
            }
            pixel[3] = 1.0;
        }
    }
    canvas.png(false)
}

/// A window's frame at the layout's scale: a dark window with a title bar
/// (icon, title, minimise / maximise / close), a menu bar, a 1 px border
/// and its content area (the photo or the lines go over it).
pub fn window(window: Window, title: &str, layout: &Layout) -> Result<Vec<u8>, String> {
    let [_, _, w, h] = layout.window(window);
    frame(window, title, w.round(), h.round(), layout.k)
}

/// A window's content area inside a `w` × `h` frame at scale `k` (frame
/// pixels from its top-left): under the title and menu bars, inset from the
/// sides and bottom, and over the Video Player's controls.
pub fn content_in(window: Window, w: f64, h: f64, k: f64) -> [f64; 4] {
    if window == Window::FileViewer {
        let (border, strip) = (FILE_BORDER * k, FILE_STRIP * k);
        return [border, strip, w - 2.0 * border, h - strip - border];
    }
    let top = match window {
        Window::Dialog => (TITLE_BAR + 2.0) * k,
        Window::Browser | Window::Forum | Window::Email => {
            (TITLE_BAR + MENU_BAR + ADDRESS_BAR + 2.0) * k
        }
        _ => (TITLE_BAR + MENU_BAR + 2.0) * k,
    };
    let bottom = match window {
        Window::VideoPlayer => (CONTROLS + INSET) * k,
        Window::Dialog => DIALOG_BOTTOM * k,
        Window::Messenger => MESSENGER_BOTTOM * k,
        _ => INSET * k,
    };
    [INSET * k, top, w - 2.0 * INSET * k, h - top - bottom]
}

/// A window's frame of any size `w` × `h` (pixels) at scale `k`.
pub fn frame(window: Window, title: &str, w: f64, h: f64, k: f64) -> Result<Vec<u8>, String> {
    if window.xp_only() {
        return xp_frame(window, w, h, k);
    }
    let words = Words {
        title: title.to_string(),
        menus: window
            .menus()
            .iter()
            .map(|one| (*one).to_string())
            .collect(),
    };
    frame_in(window, &words, w, h, k)
}

/// The words a window's frame is drawn with: its title and its menus. An edit in another language draws its windows
/// with them translated (the server's languages.ts), as that language's Windows would say them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    pub title: String,
    pub menus: Vec<String>,
}

/// The words `kind`'s frame is drawn with (`xp_<kind>` for horror's era), as `window_file` draws it.
pub fn window_words(kind: &str) -> Option<Words> {
    let (xp, name) = match kind.strip_prefix("xp_") {
        Some(rest) => (true, rest),
        None => (false, kind),
    };
    let window = Window::parse(name)?;
    let (title, menus): (&str, &[&str]) = if xp && window != Window::FileViewer {
        xp_words(window)
    } else {
        (window.title(), window.menus())
    };
    Some(Words {
        title: title.to_string(),
        menus: menus.iter().map(|one| (*one).to_string()).collect(),
    })
}

/// What a frame `window_file` drew is, from its file name: its kind (`xp_` before it for horror's era) and size.
pub fn window_of(name: &str) -> Option<(String, u32, u32)> {
    let rest = name.strip_prefix("desktop-window-")?.strip_suffix(".png")?;
    let (xp, rest) = match rest.strip_prefix("xp-") {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    // By its slug as a prefix: "file-viewer" and "video-player" have a "-v" of their own.
    let (window, rest) = ALL.iter().find_map(|one| {
        let after = rest.strip_prefix(one.slug())?.strip_prefix("-v")?;
        Some((*one, after))
    })?;
    let size = rest.split('-').nth(1)?;
    let (w, h) = size.split_once('x')?;
    let kind = format!(
        "{}{}",
        if xp { "xp_" } else { "" },
        window.slug().replace('-', "_")
    );
    Some((kind, w.parse().ok()?, h.parse().ok()?))
}

const ALL: [Window; 9] = [
    Window::PhotoViewer,
    Window::Notepad,
    Window::VideoPlayer,
    Window::FileViewer,
    Window::Browser,
    Window::Dialog,
    Window::Email,
    Window::Messenger,
    Window::Forum,
];

fn frame_in(window: Window, words: &Words, w: f64, h: f64, k: f64) -> Result<Vec<u8>, String> {
    if window.xp_only() {
        return xp_frame_in(window, words, w, h, k);
    }
    let title = words.title.as_str();
    let mut canvas = Canvas::new(w as usize, h as usize);
    if window == Window::FileViewer {
        // A thin near-black frame, the title small and grey in its top strip.
        canvas.rect(0.0, 0.0, w, h, hex(0x161616));
        let [cx, cy, cw, ch] = content_in(window, w, h, k);
        canvas.rect(cx, cy, cx + cw, cy + ch, hex(0x0b0b0b));
        canvas.text(
            title,
            8.0 * k,
            FILE_STRIP * k / 2.0,
            11.0 * k,
            hex(0xb4b4b4),
        );
        return canvas.png(true);
    }
    let body = hex(0x302f2e);
    canvas.rect(0.0, 0.0, w, h, body);
    canvas.rect(0.0, 0.0, w, (TITLE_BAR + MENU_BAR) * k, hex(0x393837));
    // The content area.
    let [cx, cy, cw, ch] = content_in(window, w, h, k);
    match window {
        Window::PhotoViewer => canvas.rect(cx, cy, cx + cw, cy + ch, hex(0x2a2928)),
        Window::VideoPlayer => {
            canvas.rect(cx, cy, cx + cw, cy + ch, hex(0x000000));
            controls(&mut canvas, cx, cy + ch, cw, k);
        }
        // Drawn above, whole; the XP-only kinds never get here.
        Window::FileViewer
        | Window::Browser
        | Window::Dialog
        | Window::Email
        | Window::Messenger
        | Window::Forum => {}
        Window::Notepad => {
            canvas.rect(cx, cy, cx + cw, cy + ch, hex(0x3b3937));
            // A little darker towards the bottom, as on a real screen.
            let rows = ch.ceil() as i64;
            for row in 0..rows {
                let shade = 0.2 * row as f64 / rows.max(1) as f64;
                let y = cy + row as f64;
                canvas.rect(
                    cx,
                    y,
                    cx + cw,
                    (y + 1.0).min(cy + ch),
                    [0.0, 0.0, 0.0, shade as f32],
                );
            }
            canvas.frame(cx, cy, cx + cw, cy + ch, k.max(1.0), hex(0x4a4846));
        }
    }
    canvas.frame(0.0, 0.0, w, h, k.max(1.0), hex(0x5a5856));
    // The icon.
    let middle = TITLE_BAR * k / 2.0;
    let icon = 22.0 * k;
    let (ix, iy) = (17.0 * k, middle - icon / 2.0);
    let light = hex(0xc8c8c8);
    let stroke = 1.6 * k;
    match window {
        Window::PhotoViewer => {
            // A picture frame with a person in it.
            canvas.frame(ix, iy, ix + icon, iy + icon, stroke, light);
            let head = (ix + icon / 2.0, iy + icon * 0.42);
            for step in 0..24 {
                let (a, b) = (
                    f64::from(step) / 24.0 * std::f64::consts::TAU,
                    f64::from(step + 1) / 24.0 * std::f64::consts::TAU,
                );
                let r = icon * 0.17;
                canvas.line(
                    (head.0 + r * a.cos(), head.1 + r * a.sin()),
                    (head.0 + r * b.cos(), head.1 + r * b.sin()),
                    stroke * 0.9,
                    light,
                );
            }
            canvas.line(
                (ix + icon * 0.24, iy + icon * 0.86),
                (ix + icon * 0.5, iy + icon * 0.66),
                stroke,
                light,
            );
            canvas.line(
                (ix + icon * 0.5, iy + icon * 0.66),
                (ix + icon * 0.76, iy + icon * 0.86),
                stroke,
                light,
            );
        }
        Window::FileViewer
        | Window::Browser
        | Window::Dialog
        | Window::Email
        | Window::Messenger
        | Window::Forum => {}
        Window::VideoPlayer => {
            // A play button in a frame.
            canvas.frame(
                ix,
                iy + icon * 0.12,
                ix + icon,
                iy + icon * 0.88,
                stroke,
                light,
            );
            let (left, right) = (ix + icon * 0.38, ix + icon * 0.68);
            let (top, bottom) = (iy + icon * 0.32, iy + icon * 0.68);
            canvas.line((left, top), (right, iy + icon / 2.0), stroke, light);
            canvas.line((right, iy + icon / 2.0), (left, bottom), stroke, light);
            canvas.line((left, bottom), (left, top), stroke, light);
        }
        Window::Notepad => {
            // A notepad: a page with lines on it.
            canvas.frame(
                ix,
                iy + icon * 0.12,
                ix + icon,
                iy + icon * 0.88,
                stroke,
                light,
            );
            canvas.rect(ix, iy + icon * 0.12, ix + icon, iy + icon * 0.3, light);
            for line in 0..3 {
                let y = iy + icon * (0.45 + 0.13 * f64::from(line));
                canvas.line(
                    (ix + icon * 0.22, y),
                    (ix + icon * 0.78, y),
                    stroke * 0.7,
                    light,
                );
            }
        }
    }
    canvas.text(title, 52.0 * k, middle, 19.0 * k, hex(0xcfcfcf));
    // Minimise, maximise, close.
    let glyph = 7.5 * k;
    let grey = hex(0x9a9a9a);
    let thin = 1.2 * k;
    for (index, centre) in [w - 152.0 * k, w - 92.0 * k, w - 32.0 * k]
        .into_iter()
        .enumerate()
    {
        match index {
            0 => canvas.line(
                (centre - glyph, middle),
                (centre + glyph, middle),
                thin,
                grey,
            ),
            1 => canvas.frame(
                centre - glyph * 0.85,
                middle - glyph * 0.85,
                centre + glyph * 0.85,
                middle + glyph * 0.85,
                thin,
                grey,
            ),
            _ => {
                canvas.line(
                    (centre - glyph * 0.8, middle - glyph * 0.8),
                    (centre + glyph * 0.8, middle + glyph * 0.8),
                    thin,
                    grey,
                );
                canvas.line(
                    (centre - glyph * 0.8, middle + glyph * 0.8),
                    (centre + glyph * 0.8, middle - glyph * 0.8),
                    thin,
                    grey,
                );
            }
        }
    }
    // The menus.
    let menu_middle = (TITLE_BAR + MENU_BAR / 2.0) * k;
    let mut x = 18.0 * k;
    for item in &words.menus {
        let drawn = canvas.text(item, x, menu_middle, 18.0 * k, hex(0xd6d6d6));
        x += drawn + 22.0 * k;
    }
    canvas.png(true)
}

/// The XP look's version: a new look, new file names.
const XP_VERSION: u32 = 2;

/// A window as on a Windows XP desktop (horror's guide, Animation 1: "the
/// background acts as a sort of Windows desktop where elements can pop up,
/// such as the retro YouTube player… an old Notepad window, Windows XP-style
/// dialog boxes, the old Internet Explorer"): the same sizes as the modern
/// window, so its content sits where the layout puts it, drawn the old way,
/// a blue title bar rounded at the top with its three buttons, a beige
/// menu bar and a blue border. The Video Player is Internet Explorer on an
/// old YouTube page, its controls the old player's (a red progress bar).
/// Drawn, not copied: no Microsoft or YouTube artwork.
pub fn xp_frame(window: Window, w: f64, h: f64, k: f64) -> Result<Vec<u8>, String> {
    let words =
        window_words(&format!("xp_{}", window.slug().replace('-', "_"))).ok_or("no such window")?;
    xp_frame_in(window, &words, w, h, k)
}

/// Its title and menus in horror's era: Internet Explorer, Paint and Notepad as XP named them.
fn xp_words(window: Window) -> (&'static str, &'static [&'static str]) {
    match window {
        Window::VideoPlayer => (
            "YouTube - Windows Internet Explorer",
            &["File", "Edit", "View", "Favorites", "Tools", "Help"],
        ),
        Window::PhotoViewer => (
            "untitled - Paint",
            &["File", "Edit", "View", "Image", "Colors", "Help"],
        ),
        Window::Notepad => (
            "Untitled - Notepad",
            &["File", "Edit", "Format", "View", "Help"],
        ),
        other => (other.title(), other.menus()),
    }
}

fn xp_frame_in(window: Window, words: &Words, w: f64, h: f64, k: f64) -> Result<Vec<u8>, String> {
    if window == Window::FileViewer {
        return frame_in(window, words, w, h, k);
    }
    let mut canvas = Canvas::new(w as usize, h as usize);
    let beige = hex(0xece9d8);
    let blue = hex(0x0a3fd6);
    let radius = 8.0 * k;
    let bar = TITLE_BAR * k;
    // The window's blue edge, then the beige inside.
    canvas.rect(0.0, radius, w, h, blue);
    let border = 4.0 * k;
    canvas.rect(border, bar, w - border, h - border, beige);
    // The title bar: lit at the top, deep blue down, rounded top corners.
    let rows = bar.ceil() as i64;
    for row in 0..rows {
        let y = row as f64;
        let t = (y / bar.max(1.0)) as f32;
        let mix = |a: [f32; 4], b: [f32; 4], t: f32| {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
                1.0,
            ]
        };
        let color = if t < 0.12 {
            mix(hex(0x3d95ff), hex(0x0a5ee8), t / 0.12)
        } else if t < 0.85 {
            mix(hex(0x0a5ee8), hex(0x0047d5), (t - 0.12) / 0.73)
        } else {
            mix(hex(0x0047d5), hex(0x003bc0), (t - 0.85) / 0.15)
        };
        let inset = if y < radius {
            let dy = radius - y - 0.5;
            radius - (radius * radius - dy * dy).max(0.0).sqrt()
        } else {
            0.0
        };
        canvas.rect(inset, y, w - inset, (y + 1.0).min(bar), color);
    }
    // A thin highlight under the top edge.
    canvas.rect(radius, 1.0 * k, w - radius, 2.0 * k, [1.0, 1.0, 1.0, 0.35]);
    let middle = bar / 2.0;
    let (title, menus) = (words.title.as_str(), &words.menus);
    // The window's icon: a little page, a picture or a globe.
    let (ix, icon) = (12.0 * k, 20.0 * k);
    let iy = middle - icon / 2.0;
    match window {
        Window::VideoPlayer => {
            disc(
                &mut canvas,
                ix + icon / 2.0,
                middle,
                icon / 2.0,
                hex(0x2f8fe8),
            );
            canvas.rect(
                ix + icon * 0.15,
                middle - 1.5 * k,
                ix + icon * 0.85,
                middle + 1.5 * k,
                hex(0xf2c94c),
            );
        }
        _ => {
            canvas.rect(
                ix + icon * 0.15,
                iy,
                ix + icon * 0.85,
                iy + icon,
                hex(0xfafafa),
            );
            for line in 0..3 {
                let y = iy + icon * (0.3 + 0.2 * f64::from(line));
                canvas.rect(
                    ix + icon * 0.28,
                    y,
                    ix + icon * 0.72,
                    y + 1.2 * k,
                    hex(0x6b7fa8),
                );
            }
        }
    }
    // The title in white over a dark shadow.
    canvas.text_weight(
        title,
        40.0 * k + 1.2 * k,
        middle + 1.2 * k,
        18.0 * k,
        700,
        hex(0x0a1e6e),
    );
    canvas.text_weight(title, 40.0 * k, middle, 18.0 * k, 700, hex(0xffffff));
    // Minimise and maximise in blue, close in red, each with a white rim.
    let size = 27.0 * k;
    for (index, right) in [w - 70.0 * k, w - 40.0 * k, w - 8.0 * k]
        .into_iter()
        .enumerate()
    {
        let (x0, y0) = (right - size, middle - size / 2.0);
        let fill = if index == 2 {
            hex(0xe0532f)
        } else {
            hex(0x2c6cf2)
        };
        canvas.rect(x0, y0, x0 + size, y0 + size, hex(0xffffff));
        canvas.rect(
            x0 + 1.5 * k,
            y0 + 1.5 * k,
            x0 + size - 1.5 * k,
            y0 + size - 1.5 * k,
            fill,
        );
        let (cx, cy, g) = (x0 + size / 2.0, middle, 6.5 * k);
        let white = hex(0xffffff);
        match index {
            0 => canvas.rect(cx - g, cy + g * 0.4, cx + g * 0.2, cy + g * 0.8, white),
            1 => {
                canvas.frame(cx - g, cy - g, cx + g, cy + g, 1.6 * k, white);
                canvas.rect(cx - g, cy - g, cx + g, cy - g + 3.0 * k, white);
            }
            _ => {
                canvas.line(
                    (cx - g * 0.8, cy - g * 0.8),
                    (cx + g * 0.8, cy + g * 0.8),
                    2.4 * k,
                    white,
                );
                canvas.line(
                    (cx - g * 0.8, cy + g * 0.8),
                    (cx + g * 0.8, cy - g * 0.8),
                    2.4 * k,
                    white,
                );
            }
        }
    }
    // The menus, black on beige (a dialog box has none).
    if window != Window::Dialog {
        let menu_middle = (TITLE_BAR + MENU_BAR / 2.0) * k;
        let mut x = 14.0 * k;
        for item in menus {
            let drawn = canvas.text(item, x, menu_middle, 16.0 * k, hex(0x111111));
            x += drawn + 18.0 * k;
        }
        canvas.rect(
            border,
            (TITLE_BAR + MENU_BAR) * k,
            w - border,
            (TITLE_BAR + MENU_BAR) * k + 1.0 * k,
            hex(0xaca899),
        );
    }
    // Under the menus: Internet Explorer's address bar (the address itself is
    // the server's text over it), or the email's toolbar.
    let strip = (TITLE_BAR + MENU_BAR + 1.0) * k;
    match window {
        Window::Browser | Window::Forum => {
            let middle = strip + ADDRESS_BAR * k / 2.0;
            let label = canvas.text("Address", 14.0 * k, middle, 15.0 * k, hex(0x555555));
            let (left, right) = (24.0 * k + label, w - 70.0 * k);
            canvas.rect(
                left,
                middle - 11.0 * k,
                right,
                middle + 11.0 * k,
                hex(0xffffff),
            );
            canvas.frame(
                left,
                middle - 11.0 * k,
                right,
                middle + 11.0 * k,
                k.max(1.0),
                hex(0x7f9db9),
            );
            // The little page icon at the field's start, and Go.
            canvas.rect(
                left + 5.0 * k,
                middle - 7.0 * k,
                left + 17.0 * k,
                middle + 7.0 * k,
                hex(0x2f8fe8),
            );
            let go = right + 10.0 * k;
            disc(&mut canvas, go + 11.0 * k, middle, 10.0 * k, hex(0x2fa84f));
            canvas.text_weight("Go", go + 26.0 * k, middle, 14.0 * k, 700, hex(0x222222));
        }
        Window::Email => {
            let middle = strip + ADDRESS_BAR * k / 2.0;
            let mut x = 16.0 * k;
            for (item, colour) in [
                ("Reply", 0x2f8fe8),
                ("Reply All", 0x2f8fe8),
                ("Forward", 0x2fa84f),
                ("Print", 0x6b7fa8),
                ("Delete", 0xd2402a),
            ] {
                canvas.rect(
                    x,
                    middle - 8.0 * k,
                    x + 16.0 * k,
                    middle + 8.0 * k,
                    hex(colour),
                );
                let drawn = canvas.text(item, x + 22.0 * k, middle, 15.0 * k, hex(0x111111));
                x += drawn + 44.0 * k;
            }
        }
        _ => {}
    }
    if matches!(window, Window::Browser | Window::Forum | Window::Email) {
        let line = strip + ADDRESS_BAR * k;
        canvas.rect(border, line, w - border, line + 1.0 * k, hex(0xaca899));
    }
    // The content area: a white page, Paint's canvas, the player's black.
    let [cx, cy, cw, ch] = xp_content_in(window, w, h, k);
    match window {
        Window::PhotoViewer => paint_tools(&mut canvas, w, h, k, [cx, cy, cw, ch]),
        Window::VideoPlayer => {
            canvas.rect(cx, cy, cx + cw, cy + ch, hex(0x000000));
            youtube_controls(&mut canvas, cx, cy + ch, cw, k);
        }
        Window::Notepad | Window::Browser | Window::Email => {
            canvas.rect(cx, cy, cx + cw, cy + ch, hex(0xffffff));
            canvas.frame(cx, cy, cx + cw, cy + ch, k.max(1.0), hex(0x7f9db9));
        }
        Window::Forum => {
            // A plain old message board: a pale page under a dark blue banner.
            canvas.rect(cx, cy, cx + cw, cy + ch, hex(0xeef1f6));
            let banner = 44.0 * k;
            canvas.rect(cx, cy, cx + cw, cy + banner, hex(0x2b4a7e));
            canvas.text_weight(
                "Message Board",
                cx + 16.0 * k,
                cy + banner / 2.0,
                20.0 * k,
                700,
                hex(0xffffff),
            );
            canvas.frame(cx, cy, cx + cw, cy + ch, k.max(1.0), hex(0x7f9db9));
        }
        Window::Messenger => {
            canvas.rect(cx, cy, cx + cw, cy + ch, hex(0xffffff));
            canvas.frame(cx, cy, cx + cw, cy + ch, k.max(1.0), hex(0x7f9db9));
            // The typing box and Send under the chat.
            let (top, bottom) = (cy + ch + 10.0 * k, h - INSET * k - 4.0 * k);
            let send = 84.0 * k;
            canvas.rect(cx, top, cx + cw - send - 10.0 * k, bottom, hex(0xffffff));
            canvas.frame(
                cx,
                top,
                cx + cw - send - 10.0 * k,
                bottom,
                k.max(1.0),
                hex(0x7f9db9),
            );
            let (sx, sy) = (cx + cw - send, top + (bottom - top) / 2.0);
            canvas.rect(sx, top + 6.0 * k, cx + cw, bottom - 6.0 * k, hex(0xf4f3ee));
            canvas.frame(
                sx,
                top + 6.0 * k,
                cx + cw,
                bottom - 6.0 * k,
                k.max(1.0),
                hex(0x003c74),
            );
            canvas.text_weight("Send", sx + 20.0 * k, sy, 16.0 * k, 700, hex(0x111111));
        }
        Window::Dialog => {
            // XP's error: a red disc with a white cross by the message, OK under it.
            let r = 22.0 * k;
            let (ix, iy) = (cx + 18.0 * k + r, cy + 20.0 * k + r);
            disc(&mut canvas, ix, iy, r, hex(0xd2402a));
            let g = r * 0.42;
            canvas.line((ix - g, iy - g), (ix + g, iy + g), 4.0 * k, hex(0xffffff));
            canvas.line((ix - g, iy + g), (ix + g, iy - g), 4.0 * k, hex(0xffffff));
            let (bw, bh) = (110.0 * k, 34.0 * k);
            let (bx, by) = (
                w / 2.0 - bw / 2.0,
                h - DIALOG_BOTTOM * k / 2.0 - bh / 2.0 - 4.0 * k,
            );
            canvas.rect(bx, by, bx + bw, by + bh, hex(0xf4f3ee));
            canvas.frame(bx, by, bx + bw, by + bh, 1.6 * k, hex(0x003c74));
            canvas.text_weight(
                "OK",
                bx + bw / 2.0 - 11.0 * k,
                by + bh / 2.0,
                16.0 * k,
                700,
                hex(0x111111),
            );
        }
        _ => canvas.rect(cx, cy, cx + cw, cy + ch, hex(0xf3f5f9)),
    }
    canvas.png(true)
}

/// Paint's toolbox down its left and colour box along its bottom (1080p pixels).
pub const PAINT_LEFT: f64 = 62.0;
pub const PAINT_BOTTOM: f64 = 58.0;

/// An XP window's content area: as `content_in`, but Paint's canvas sits
/// between its toolbox and its colour box (the team, Nov 6: a profile
/// picture "in another pop up, a old windows-xp styled photo editor, or maybe
/// just the old paint app").
pub fn xp_content_in(window: Window, w: f64, h: f64, k: f64) -> [f64; 4] {
    let [x, y, cw, ch] = content_in(window, w, h, k);
    if window != Window::PhotoViewer {
        return [x, y, cw, ch];
    }
    let left = (PAINT_LEFT - INSET) * k;
    let bottom = (PAINT_BOTTOM - INSET) * k;
    [x + left, y, cw - left, ch - bottom]
}

/// Paint's toolbox (two columns of tool buttons) and its colour box (two rows of colours and the current pair).
fn paint_tools(canvas: &mut Canvas, w: f64, h: f64, k: f64, [cx, cy, cw, ch]: [f64; 4]) {
    // The canvas's grey surround, then the white canvas itself.
    canvas.rect(INSET * k, cy, w - INSET * k, h - INSET * k, hex(0x808080));
    canvas.rect(cx, cy, cx + cw, cy + ch, hex(0xffffff));
    canvas.rect(INSET * k, cy, cx - 2.0 * k, h - INSET * k, hex(0xece9d8));
    let size = 20.0 * k;
    let ink = hex(0x404040);
    for row in 0..8 {
        for col in 0..2 {
            let x = INSET * k + 6.0 * k + f64::from(col) * (size + 4.0 * k);
            let y = cy + 8.0 * k + f64::from(row) * (size + 4.0 * k);
            canvas.rect(x, y, x + size, y + size, hex(0xffffff));
            canvas.frame(x, y, x + size, y + size, k.max(1.0), hex(0x9d9d9d));
            // A small mark for each tool: a dot, a line, a square.
            match (row + col) % 3 {
                0 => disc(canvas, x + size / 2.0, y + size / 2.0, 3.0 * k, ink),
                1 => canvas.line(
                    (x + 5.0 * k, y + size - 5.0 * k),
                    (x + size - 5.0 * k, y + 5.0 * k),
                    1.6 * k,
                    ink,
                ),
                _ => canvas.frame(
                    x + 5.0 * k,
                    y + 5.0 * k,
                    x + size - 5.0 * k,
                    y + size - 5.0 * k,
                    1.4 * k,
                    ink,
                ),
            }
        }
    }
    let colours = [
        0x000000, 0x808080, 0x800000, 0x808000, 0x008000, 0x008080, 0x000080, 0x800080, 0x808040,
        0x004040, 0x0080ff, 0x004080, 0x8000ff, 0x804000, 0xffffff, 0xc0c0c0, 0xff0000, 0xffff00,
        0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff, 0xffff80, 0x00ff80, 0x80ffff, 0x8080ff, 0xff0080,
        0xff8040,
    ];
    let top = cy + ch + 10.0 * k;
    let swatch = 16.0 * k;
    let left = INSET * k + 46.0 * k;
    canvas.rect(
        INSET * k,
        cy + ch,
        w - INSET * k,
        h - INSET * k,
        hex(0xece9d8),
    );
    canvas.rect(
        INSET * k + 8.0 * k,
        top,
        INSET * k + 38.0 * k,
        top + 2.0 * swatch + 2.0 * k,
        hex(0xffffff),
    );
    canvas.rect(
        INSET * k + 12.0 * k,
        top + 4.0 * k,
        INSET * k + 26.0 * k,
        top + 18.0 * k,
        hex(0x000000),
    );
    for (index, colour) in colours.iter().enumerate() {
        let (col, row) = (index % 14, index / 14);
        let x = left + col as f64 * (swatch + 2.0 * k);
        let y = top + row as f64 * (swatch + 2.0 * k);
        if x + swatch > w - INSET * k {
            continue;
        }
        canvas.rect(x, y, x + swatch, y + swatch, hex(*colour));
        canvas.frame(x, y, x + swatch, y + swatch, k.max(1.0), hex(0x808080));
    }
}

/// The old YouTube player's controls under its picture: a red progress bar
/// across the top (part played, its knob), play, the time, a speaker, "HQ"
/// and full screen, light on a dark band.
fn youtube_controls(canvas: &mut Canvas, x: f64, y: f64, w: f64, k: f64) {
    let band = CONTROLS * k;
    let rows = band.ceil() as i64;
    for row in 0..rows {
        let t = row as f32 / rows.max(1) as f32;
        let v = 0.2 - 0.12 * t;
        canvas.rect(
            x,
            y + row as f64,
            x + w,
            (y + row as f64 + 1.0).min(y + band),
            [v, v, v, 1.0],
        );
    }
    let bar = y + 7.0 * k;
    let played = w * 0.62;
    canvas.rect(x, bar - 2.0 * k, x + w, bar + 2.0 * k, hex(0x5a5a5a));
    canvas.rect(x, bar - 2.0 * k, x + played, bar + 2.0 * k, hex(0xcc0000));
    disc(canvas, x + played, bar, 5.5 * k, hex(0xf2f2f2));
    let middle = y + 28.0 * k;
    let size = 7.0 * k;
    let light = hex(0xeeeeee);
    let px = x + 16.0 * k;
    triangle(
        canvas,
        (px, middle - size),
        (px, middle + size),
        (px + size * 1.6, middle),
        light,
    );
    // A speaker.
    let sx = px + 34.0 * k;
    canvas.rect(sx, middle - 3.0 * k, sx + 4.0 * k, middle + 3.0 * k, light);
    triangle(
        canvas,
        (sx + 10.0 * k, middle - 7.0 * k),
        (sx + 10.0 * k, middle + 7.0 * k),
        (sx + 4.0 * k, middle),
        light,
    );
    canvas.text(
        "1:28 / 1:54",
        sx + 26.0 * k,
        middle,
        14.0 * k,
        hex(0xdddddd),
    );
    // HQ and full screen on the right.
    let right = x + w - 14.0 * k;
    canvas.text_weight("HQ", right - 74.0 * k, middle, 13.0 * k, 700, hex(0xdddddd));
    let f = 8.0 * k;
    canvas.frame(
        right - 2.0 * f,
        middle - f,
        right,
        middle + f,
        1.8 * k,
        light,
    );
}

/// The Video Player's controls along the bottom of its picture: a progress
/// bar (green, part played, with its knob), then play, previous, stop and next
/// as filled glyphs, the time, and a speaker with its volume slider.
fn controls(canvas: &mut Canvas, x: f64, y: f64, w: f64, k: f64) {
    let light = hex(0xe6e6e6);
    let dim = hex(0x8c8c8c);
    let track = hex(0x4d4a47);
    let green = hex(0x3ccf55);
    // The progress bar and its knob.
    let bar = y + 10.0 * k;
    let played = w * 0.38;
    canvas.rect(x, bar - 1.5 * k, x + w, bar + 1.5 * k, track);
    canvas.rect(x, bar - 1.5 * k, x + played, bar + 1.5 * k, green);
    disc(canvas, x + played, bar, 5.0 * k, light);
    let middle = y + 31.0 * k;
    let size = 7.0 * k;
    // Play: a filled triangle.
    let px = x + 18.0 * k;
    triangle(
        canvas,
        (px, middle - size),
        (px, middle + size),
        (px + size * 1.6, middle),
        light,
    );
    // Previous: a bar and a triangle pointing left.
    let mut cx = px + 34.0 * k;
    canvas.rect(
        cx,
        middle - size * 0.8,
        cx + 2.0 * k,
        middle + size * 0.8,
        dim,
    );
    triangle(
        canvas,
        (cx + size * 1.4, middle - size * 0.8),
        (cx + size * 1.4, middle + size * 0.8),
        (cx + 2.0 * k, middle),
        dim,
    );
    // Stop: a filled square.
    cx += 28.0 * k;
    canvas.rect(
        cx,
        middle - size * 0.75,
        cx + size * 1.5,
        middle + size * 0.75,
        dim,
    );
    // Next: a triangle pointing right and a bar.
    cx += 26.0 * k;
    triangle(
        canvas,
        (cx, middle - size * 0.8),
        (cx, middle + size * 0.8),
        (cx + size * 1.2, middle),
        dim,
    );
    canvas.rect(
        cx + size * 1.2,
        middle - size * 0.8,
        cx + size * 1.2 + 2.0 * k,
        middle + size * 0.8,
        dim,
    );
    // The time.
    canvas.text(
        "00:42 / 01:57",
        cx + 30.0 * k,
        middle,
        14.0 * k,
        hex(0xbdbdbd),
    );
    // A speaker and the volume slider on the right.
    let (vx, vw) = (x + w - 92.0 * k, 70.0 * k);
    let sx = vx - 22.0 * k;
    canvas.rect(sx, middle - 3.0 * k, sx + 4.0 * k, middle + 3.0 * k, dim);
    triangle(
        canvas,
        (sx + 4.0 * k, middle - 3.0 * k),
        (sx + 4.0 * k, middle + 3.0 * k),
        (sx + 10.0 * k, middle),
        dim,
    );
    triangle(
        canvas,
        (sx + 10.0 * k, middle - 7.0 * k),
        (sx + 10.0 * k, middle + 7.0 * k),
        (sx + 4.0 * k, middle),
        dim,
    );
    canvas.rect(vx, middle - 1.5 * k, vx + vw, middle + 1.5 * k, track);
    canvas.rect(
        vx,
        middle - 1.5 * k,
        vx + vw * 0.65,
        middle + 1.5 * k,
        green,
    );
    disc(canvas, vx + vw * 0.65, middle, 4.5 * k, light);
}

/// A filled triangle, anti-aliased (each pixel by how much of it lies inside).
fn triangle(canvas: &mut Canvas, a: (f64, f64), b: (f64, f64), c: (f64, f64), color: [f32; 4]) {
    let (x0, x1) = (
        a.0.min(b.0).min(c.0).floor() as i64,
        a.0.max(b.0).max(c.0).ceil() as i64,
    );
    let (y0, y1) = (
        a.1.min(b.1).min(c.1).floor() as i64,
        a.1.max(b.1).max(c.1).ceil() as i64,
    );
    let edge = |p: (f64, f64), q: (f64, f64), x: f64, y: f64| {
        (q.0 - p.0) * (y - p.1) - (q.1 - p.1) * (x - p.0)
    };
    let area = edge(a, b, c.0, c.1);
    if area.abs() < 1e-9 {
        return;
    }
    for y in y0..=y1 {
        for x in x0..=x1 {
            let mut inside = 0;
            for (sx, sy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let (px, py) = (x as f64 + sx, y as f64 + sy);
                let (w0, w1, w2) = (edge(b, c, px, py), edge(c, a, px, py), edge(a, b, px, py));
                if (w0 * area >= 0.0) && (w1 * area >= 0.0) && (w2 * area >= 0.0) {
                    inside += 1;
                }
            }
            if inside > 0 {
                canvas.blend(x, y, color, inside as f32 / 4.0);
            }
        }
    }
}

/// A filled disc, anti-aliased.
fn disc(canvas: &mut Canvas, cx: f64, cy: f64, r: f64, color: [f32; 4]) {
    for y in (cy - r - 1.0).floor() as i64..=(cy + r + 1.0).ceil() as i64 {
        for x in (cx - r - 1.0).floor() as i64..=(cx + r + 1.0).ceil() as i64 {
            let d = (x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - cy);
            let coverage = (r + 0.5 - d).clamp(0.0, 1.0);
            if coverage > 0.0 {
                canvas.blend(x, y, color, coverage as f32);
            }
        }
    }
}

/// FNV-1a over a few strings, for file names.
fn hash(parts: &[&str]) -> u32 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash as u32
}

/// Writes `bytes` from `make` to `path` unless it's there already.
fn ensure(path: &Path, make: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<(), String> {
    if path.is_file() {
        return Ok(());
    }
    let dir = path.parent().ok_or("graphics folder")?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    crate::util::write_atomic(path, &make()?).map_err(|error| error.to_string())
}

/// A `kind` window's frame `w` × `h` pixels at scale `k` (its title the
/// team's name for it), drawn into `<home>/graphics/` if missing.
pub fn window_file(
    home: &Path,
    kind: &str,
    w: u32,
    h: u32,
    k: f64,
    words: Option<&Words>,
) -> Result<PathBuf, String> {
    // `xp_<kind>`: the same window in horror's era (an XP desktop, its guide's Animation 1).
    let (xp, name) = match kind.strip_prefix("xp_") {
        Some(rest) => (true, rest),
        None => (false, kind),
    };
    let window = Window::parse(name).ok_or_else(|| {
        format!("no window {kind}: photo_viewer, notepad, video_player, file_viewer, browser, dialog, email, messenger or forum (xp_ before one for the XP look)")
    })?;
    if w < 40 || h < 40 || w > 8000 || h > 8000 {
        return Err(format!("a window {w} × {h} is out of range"));
    }
    let own = window_words(kind).ok_or_else(|| format!("no window {kind}"))?;
    let words = words.unwrap_or(&own);
    // Its own words keep the name it always had; other words (another language's) add theirs.
    let said = if *words == own {
        String::new()
    } else {
        let mut parts = vec![words.title.as_str()];
        parts.extend(words.menus.iter().map(String::as_str));
        format!("-{:08x}", hash(&parts))
    };
    let path = home.join("graphics").join(format!(
        "desktop-window-{}{}-v{}-{w}x{h}-{:08x}{said}.png",
        if xp { "xp-" } else { "" },
        window.slug(),
        if xp { XP_VERSION } else { VERSION },
        hash(&[&format!("{k:.4}")])
    ));
    ensure(&path, || {
        if xp {
            xp_frame_in(window, words, f64::from(w), f64::from(h), k)
        } else {
            frame_in(window, words, f64::from(w), f64::from(h), k)
        }
    })?;
    Ok(path)
}

/// The files a desktop profile on a `width` × `height` frame needs, made
/// if missing: [wallpaper, photo viewer, notepad].
pub fn files(
    home: &Path,
    width: u32,
    height: u32,
    photo_title: &str,
    notepad_title: &str,
) -> Result<[PathBuf; 3], String> {
    let dir = home.join("graphics");
    let layout = Layout::new(width, height);
    let wallpaper_path = dir.join(format!("desktop-wallpaper-v{VERSION}-{width}x{height}.png"));
    ensure(&wallpaper_path, || wallpaper(width, height))?;
    let mut windows = Vec::new();
    for (kind, title) in [
        (Window::PhotoViewer, photo_title),
        (Window::Notepad, notepad_title),
    ] {
        let path = dir.join(format!(
            "desktop-{}-v{VERSION}-{width}x{height}-{:08x}.png",
            kind.slug(),
            hash(&[title])
        ));
        ensure(&path, || window(kind, title, &layout))?;
        windows.push(path);
    }
    let [photo_viewer, notepad]: [PathBuf; 2] = windows
        .try_into()
        .map_err(|_| "desktop windows".to_owned())?;
    Ok([wallpaper_path, photo_viewer, notepad])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_matches_the_reference_and_scales() {
        let hd = Layout::new(1920, 1080);
        assert_eq!(hd.window(Window::PhotoViewer), PHOTO_VIEWER);
        let [x, y, w, h] = hd.content(Window::Notepad);
        assert!(x > NOTEPAD[0] && y > NOTEPAD[1] + TITLE_BAR && w < NOTEPAD[2] && h < NOTEPAD[3]);
        let uhd = Layout::new(3840, 2160);
        assert_eq!(uhd.window(Window::Notepad)[2], NOTEPAD[2] * 2.0);
        // Text measures as the renderer lays it out.
        let (one, height) = text_block("- Aggravated burglary", 42.0, 400, 1.76);
        let (two, taller) = text_block(
            "- Aggravated burglary\n- Aggravated assault",
            42.0,
            400,
            1.76,
        );
        assert!(
            one > 300.0 && (one - two).abs() < 1e-6 && taller > height * 1.8,
            "{one} {two} {height} {taller}"
        );
    }

    #[test]
    fn a_window_frame_is_drawn_at_its_size() {
        let layout = Layout::new(960, 540);
        let png = window(Window::Notepad, "Notepad", &layout).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let reader = decoder.read_info().unwrap();
        let info = reader.info();
        assert_eq!((info.width, info.height), (486, 329));
    }

    /// `EDIT_DESKTOP_SAMPLES=<dir>` writes each window at 2× for eyeballing.
    #[test]
    fn samples_for_eyeballing() {
        let Ok(dir) = std::env::var("EDIT_DESKTOP_SAMPLES") else {
            return;
        };
        for (kind, w, h) in [
            (Window::VideoPlayer, 1600.0, 1040.0),
            (Window::FileViewer, 800.0, 600.0),
            (Window::Notepad, 1000.0, 600.0),
            (Window::Browser, 1400.0, 1000.0),
            (Window::Dialog, 760.0, 340.0),
            (Window::Email, 1200.0, 800.0),
            (Window::Messenger, 900.0, 900.0),
            (Window::Forum, 1300.0, 900.0),
        ] {
            let png = frame(kind, kind.title(), w, h, 2.0).unwrap();
            std::fs::write(format!("{dir}/{}.png", kind.slug()), png).unwrap();
        }
    }

    /// Horror's windows for what the story's people saw (the Doc of Nov 8):
    /// each drawn at any size in the XP look, its content area where the
    /// server puts the page or the words.
    #[test]
    fn the_story_windows_draw_with_their_content_where_the_server_puts_it() {
        for (name, kind) in [
            ("browser", Window::Browser),
            ("dialog", Window::Dialog),
            ("email", Window::Email),
            ("messenger", Window::Messenger),
            ("forum", Window::Forum),
        ] {
            assert_eq!(Window::parse(name), Some(kind));
            let png = frame(kind, kind.title(), 700.0, 420.0, 1.0).unwrap();
            let decoder = png::Decoder::new(std::io::Cursor::new(png));
            let reader = decoder.read_info().unwrap();
            assert_eq!((reader.info().width, reader.info().height), (700, 420));
            let [_, y, _, h] = content_in(kind, 700.0, 420.0, 1.0);
            let (top, bottom) = match kind {
                Window::Dialog => (TITLE_BAR + 2.0, DIALOG_BOTTOM),
                Window::Messenger => (TITLE_BAR + MENU_BAR + 2.0, MESSENGER_BOTTOM),
                _ => (TITLE_BAR + MENU_BAR + ADDRESS_BAR + 2.0, INSET),
            };
            assert!((y - top).abs() < 1e-9, "{name}: content top {y}");
            assert!(
                (420.0 - (y + h) - bottom).abs() < 1e-9,
                "{name}: content bottom"
            );
        }
    }

    #[test]
    fn a_frame_in_another_language_is_its_own_file_and_says_what_it_is() {
        let home = std::env::temp_dir().join(format!("edit-desktop-words-{}", std::process::id()));
        let own = window_file(&home, "notepad", 400, 300, 1.0, None).unwrap();
        let mut words = window_words("notepad").unwrap();
        assert_eq!(words.title, "Notepad");
        words.title = "Bloc de notas".into();
        words.menus = vec!["Archivo".into(), "Edición".into()];
        let other = window_file(&home, "notepad", 400, 300, 1.0, Some(&words)).unwrap();
        assert_ne!(own, other);
        for path in [&own, &other] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert_eq!(window_of(name), Some(("notepad".into(), 400, 300)));
        }
        let viewer = window_file(&home, "file_viewer", 500, 400, 1.0, Some(&words)).unwrap();
        let name = viewer.file_name().unwrap().to_str().unwrap();
        assert_eq!(window_of(name), Some(("file_viewer".into(), 500, 400)));
        let xp = window_file(&home, "xp_video_player", 500, 400, 1.0, None).unwrap();
        let name = xp.file_name().unwrap().to_str().unwrap();
        assert_eq!(window_of(name), Some(("xp_video_player".into(), 500, 400)));
        assert_eq!(
            window_words("xp_video_player").unwrap().title,
            "YouTube - Windows Internet Explorer"
        );
        assert_eq!(window_of("desktop-wallpaper-v2-1920x1080.png"), None);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_video_player_of_any_size_has_its_controls_under_the_picture() {
        let png = frame(Window::VideoPlayer, "Video Player", 800.0, 520.0, 1.0).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let reader = decoder.read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (800, 520));
        let [_, y, _, h] = content_in(Window::VideoPlayer, 800.0, 520.0, 1.0);
        assert!((520.0 - (y + h) - (CONTROLS + INSET)).abs() < 1e-9);
        assert_eq!(
            Window::parse("video_player").map(Window::title),
            Some("Video Player")
        );
    }
}
