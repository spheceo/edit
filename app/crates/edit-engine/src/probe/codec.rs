//! What a codec's own setup says, read as FFmpeg's decoders read it while
//! ffprobe looks at a file: an H.264 or HEVC sequence parameter set (its
//! profile, level, size, pixel format and colour), an AAC
//! AudioSpecificConfig, an MP3 frame header. Only what changes what ffprobe
//! prints is kept; anything these can't read exactly is `None`, and the
//! file is then read by FFmpeg itself (`ffmpeg.rs`).

/// Reads bits most significant first, with exp-Golomb codes.
pub(super) struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    pub fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.at)
    }

    pub fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at / 8)?;
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    pub fn bits(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    pub fn skip(&mut self, count: usize) -> Option<()> {
        (self.left() >= count).then(|| self.at += count)
    }

    pub fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.bits(zeros)?;
        Some(((1u64 << zeros) - 1 + u64::from(rest)).min(u64::from(u32::MAX)) as u32)
    }

    pub fn se(&mut self) -> Option<i32> {
        let code = i64::from(self.ue()?);
        Some(if code & 1 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        } as i32)
    }
}

/// A NAL unit's payload without its emulation-prevention bytes (`00 00 03`).
pub(super) fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

/// What a video decoder sets on the stream once it has read the setup.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Picture {
    pub profile: Option<&'static str>,
    pub level: i64,
    pub width: u32,
    pub height: u32,
    pub pix_fmt: &'static str,
    /// The decoder's own aspect (VUI), 0/1 when it says none.
    pub sar: (i64, i64),
    /// Colour the stream itself says (`None`: the container's stays).
    pub full_range: Option<bool>,
    /// Primaries, transfer, matrix as their numbers (`None`: the container's stays).
    pub colours: Option<(u32, u32, u32)>,
    /// HEVC sets each colour (unspecified when the VUI has none) and a
    /// limited range when it says no range; H.264 keeps the container's.
    pub overrides_container: bool,
    /// The frame rate its timing says (`avctx->framerate`), num/den.
    pub framerate: Option<(i64, i64)>,
}

/// H.264's sample aspect ratios by `aspect_ratio_idc` (ff_h2645_pixel_aspect).
const PIXEL_ASPECT: [(i64, i64); 17] = [
    (0, 1),
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

struct Vui {
    sar: (i64, i64),
    full_range: Option<bool>,
    colours: Option<(u32, u32, u32)>,
}

/// The part of the VUI H.264 and HEVC share (ff_h2645_decode_common_vui_params).
fn common_vui(bits: &mut Bits) -> Option<Vui> {
    let mut vui = Vui {
        sar: (0, 1),
        full_range: None,
        colours: None,
    };
    if bits.bit()? == 1 {
        let idc = bits.bits(8)? as usize;
        if let Some(sar) = PIXEL_ASPECT.get(idc) {
            vui.sar = *sar;
        } else if idc == 255 {
            let (num, den) = (bits.bits(16)?, bits.bits(16)?);
            if num != 0 && den != 0 {
                vui.sar = (i64::from(num), i64::from(den));
            }
        } else {
            // FFmpeg calls it unknown and leaves the aspect as it was: not
            // something to guess at.
            return None;
        }
    }
    if bits.bit()? == 1 {
        bits.skip(1)?;
    }
    if bits.bit()? == 1 {
        bits.skip(3)?;
        vui.full_range = Some(bits.bit()? == 1);
        if bits.bit()? == 1 {
            let primaries = bits.bits(8)?;
            let transfer = bits.bits(8)?;
            let matrix = bits.bits(8)?;
            vui.colours = Some((
                if primaries == 0 || primaries == 3 || primaries_name(primaries).is_none() {
                    2
                } else {
                    primaries
                },
                if transfer == 0 || transfer == 3 || transfer_name(transfer).is_none() {
                    2
                } else {
                    transfer
                },
                if matrix == 3 || space_name(matrix).is_none() {
                    2
                } else {
                    matrix
                },
            ));
        }
    }
    if bits.bit()? == 1 {
        bits.ue()?;
        bits.ue()?;
    }
    Some(vui)
}

/// An H.264 SPS (its NAL unit, header byte first), as h264_ps.c and
/// h264_slice.c make the stream's fields from it. `container` is the size the
/// MP4 says (the decoder's "width from caller").
pub(super) fn h264_sps(nal: &[u8], container: (u32, u32)) -> Option<Picture> {
    let rbsp = unescape(nal);
    let mut bits = Bits::new(rbsp.get(1..)?);
    let profile_idc = bits.bits(8)?;
    let constraints = bits.bits(8)?;
    let level_idc = bits.bits(8)?;
    bits.ue()?; // sps id
    let (mut chroma_format_idc, mut bit_depth) = (1, 8);
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135 | 144
    ) {
        chroma_format_idc = bits.ue()?;
        if chroma_format_idc > 3 {
            return None;
        }
        if chroma_format_idc == 3 && bits.bit()? == 1 {
            // Separate colour planes: rare enough to leave to FFmpeg.
            return None;
        }
        bit_depth = bits.ue()? + 8;
        let chroma_depth = bits.ue()? + 8;
        if chroma_depth != bit_depth {
            return None;
        }
        bits.skip(1)?; // transform bypass
        if bits.bit()? == 1 {
            let lists = if chroma_format_idc == 3 { 12 } else { 8 };
            for list in 0..lists {
                if bits.bit()? == 1 {
                    let size = if list < 6 { 16 } else { 64 };
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..size {
                        if next != 0 {
                            let delta = bits.se()?;
                            next = (last + delta + 256).rem_euclid(256);
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    bits.ue()?; // log2_max_frame_num - 4
    match bits.ue()? {
        0 => {
            bits.ue()?;
        }
        1 => {
            bits.skip(1)?;
            bits.se()?;
            bits.se()?;
            let cycle = bits.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                bits.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    bits.ue()?; // ref frames
    bits.skip(1)?; // gaps in frame num
    let mb_width = bits.ue()? + 1;
    let map_height = bits.ue()? + 1;
    let frame_mbs_only = bits.bit()? == 1;
    if !frame_mbs_only {
        // Interlaced: its field order comes from its pictures. FFmpeg's.
        return None;
    }
    let mb_height = map_height;
    bits.skip(1)?; // direct 8x8
    let (width, height) = (16 * mb_width, 16 * mb_height);
    let (mut crop_left, mut crop_right, mut crop_top, mut crop_bottom) = (0, 0, 0, 0);
    if bits.bit()? == 1 {
        let (left, right, top, bottom) = (bits.ue()?, bits.ue()?, bits.ue()?, bits.ue()?);
        let vsub = u32::from(chroma_format_idc == 1);
        let hsub = u32::from(chroma_format_idc == 1 || chroma_format_idc == 2);
        let step_x = 1 << hsub;
        let step_y = 1 << vsub; // frame_mbs_only
        if (left + right) * step_x >= width || (top + bottom) * step_y >= height {
            return None;
        }
        crop_left = left * step_x;
        crop_right = right * step_x;
        crop_top = top * step_y;
        crop_bottom = bottom * step_y;
    }
    if crop_left != 0 {
        // FFmpeg may trim it for alignment, and says so: its own reading.
        return None;
    }
    let mut picture = Picture {
        profile: None,
        level: i64::from(level_idc),
        width: width - crop_left - crop_right,
        height: height - crop_top - crop_bottom,
        pix_fmt: "",
        sar: (0, 1),
        full_range: None,
        colours: None,
        overrides_container: false,
        framerate: None,
    };
    if bits.bit()? == 1 {
        let vui = common_vui(&mut bits)?;
        picture.sar = vui.sar;
        picture.full_range = vui.full_range;
        picture.colours = vui.colours;
        if bits.bit()? == 1 {
            let units = bits.bits(32)?;
            let scale = bits.bits(32)?;
            bits.skip(1)?;
            if units > 0 && scale > 0 {
                let (num, den) = reduce(i64::from(scale), 2 * i64::from(units), 1 << 30);
                picture.framerate = Some((num, den));
            }
        }
    }
    // The container's size when it only trims the coded one (h264_slice.c
    // init_dimensions, "handle container cropping").
    let (caller_w, caller_h) = container;
    if caller_w > 0
        && caller_h > 0
        && crop_top == 0
        && crop_left == 0
        && caller_w.div_ceil(16) == picture.width.div_ceil(16)
        && caller_h.div_ceil(16) == picture.height.div_ceil(16)
        && caller_w <= picture.width
        && caller_h <= picture.height
    {
        picture.width = caller_w;
        picture.height = caller_h;
    }
    picture.profile = h264_profile(profile_idc, constraints);
    picture.pix_fmt = h264_pix_fmt(bit_depth, chroma_format_idc)?;
    Some(picture)
}

/// ff_h264_get_profile, named as ffprobe names it.
fn h264_profile(profile_idc: u32, constraints: u32) -> Option<&'static str> {
    const CONSTRAINED: u32 = 1 << 9;
    const INTRA: u32 = 1 << 11;
    let mut profile = profile_idc;
    match profile_idc {
        66 if constraints & (1 << 6) != 0 => profile |= CONSTRAINED,
        110 | 122 | 244 if constraints & (1 << 4) != 0 => profile |= INTRA,
        _ => {}
    }
    Some(match profile {
        66 => "Baseline",
        p if p == 66 | CONSTRAINED => "Constrained Baseline",
        77 => "Main",
        88 => "Extended",
        100 => "High",
        110 => "High 10",
        p if p == 110 | INTRA => "High 10 Intra",
        122 => "High 4:2:2",
        p if p == 122 | INTRA => "High 4:2:2 Intra",
        144 => "High 4:4:4",
        244 => "High 4:4:4 Predictive",
        p if p == 244 | INTRA => "High 4:4:4 Intra",
        44 => "CAVLC 4:4:4",
        118 => "Multiview High",
        128 => "Stereo High",
        _ => return None,
    })
}

/// get_pixel_format for a software decode, before the range decides "j".
fn h264_pix_fmt(bit_depth: u32, chroma_format_idc: u32) -> Option<&'static str> {
    let chroma = match chroma_format_idc {
        3 => 444,
        2 => 422,
        _ => 420,
    };
    Some(match (bit_depth, chroma) {
        (8, 444) => "yuv444p",
        (8, 422) => "yuv422p",
        (8, _) => "yuv420p",
        (9, 444) => "yuv444p9le",
        (9, 422) => "yuv422p9le",
        (9, _) => "yuv420p9le",
        (10, 444) => "yuv444p10le",
        (10, 422) => "yuv422p10le",
        (10, _) => "yuv420p10le",
        (12, 444) => "yuv444p12le",
        (12, 422) => "yuv422p12le",
        (12, _) => "yuv420p12le",
        (14, 444) => "yuv444p14le",
        (14, 422) => "yuv422p14le",
        (14, _) => "yuv420p14le",
        _ => return None,
    })
}

/// H.264's 8-bit formats as a full range names them (yuvj*), which only a
/// full range and the non-RGB matrix get.
pub(super) fn jpeg_range(pix_fmt: &'static str) -> &'static str {
    match pix_fmt {
        "yuv420p" => "yuvj420p",
        "yuv422p" => "yuvj422p",
        "yuv444p" => "yuvj444p",
        other => other,
    }
}

/// An HEVC SPS (its NAL unit, two header bytes first), as hevc/ps.c reads it
/// and hevcdec.c's export_stream_params sets the stream's fields.
pub(super) fn hevc_sps(nal: &[u8]) -> Option<Picture> {
    let rbsp = unescape(nal);
    let mut bits = Bits::new(rbsp.get(2..)?);
    bits.skip(4)?; // vps id
    let max_sub_layers = bits.bits(3)? + 1;
    if max_sub_layers > 7 {
        return None;
    }
    bits.skip(1)?; // temporal id nesting
                   // profile_tier_level: the general profile, then 88 bits on to its level.
    bits.skip(3)?;
    let mut profile_idc = bits.bits(5)?;
    for i in 0..32 {
        if bits.bit()? == 1 && profile_idc == 0 && i > 0 {
            profile_idc = i;
        }
    }
    bits.skip(4 + 43 + 1)?;
    let level_idc = bits.bits(8)?;
    // Each sub-layer's profile and level present flags (up to 7 of them).
    let mut present = Vec::with_capacity(8);
    for _ in 0..(max_sub_layers - 1) {
        present.push((bits.bit()? == 1, bits.bit()? == 1));
    }
    if max_sub_layers > 1 {
        for _ in (max_sub_layers - 1)..8 {
            bits.skip(2)?;
        }
    }
    for (profile, level) in present {
        if profile {
            bits.skip(88)?;
        }
        if level {
            bits.skip(8)?;
        }
    }
    bits.ue()?; // sps id
    let mut chroma_format_idc = bits.ue()?;
    if chroma_format_idc > 3 {
        return None;
    }
    if chroma_format_idc == 3 && bits.bit()? == 1 {
        chroma_format_idc = 0;
    }
    let width = bits.ue()?;
    let height = bits.ue()?;
    let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
    if bits.bit()? == 1 {
        // chroma_format_idc is 0–3 (checked above).
        let horizontal = *[1, 2, 2, 1].get(chroma_format_idc as usize)?;
        let vertical = *[1, 2, 1, 1].get(chroma_format_idc as usize)?;
        left = bits.ue()? * horizontal;
        right = bits.ue()? * horizontal;
        top = bits.ue()? * vertical;
        bottom = bits.ue()? * vertical;
        if width <= left + right || height <= top + bottom {
            return None;
        }
    }
    let bit_depth = bits.ue()? + 8;
    let chroma_depth = bits.ue()? + 8;
    if chroma_format_idc != 0 && chroma_depth != bit_depth {
        return None;
    }
    let pix_fmt = match (bit_depth, chroma_format_idc) {
        (8, 0) => "gray",
        (8, 1) => "yuv420p",
        (8, 2) => "yuv422p",
        (8, 3) => "yuv444p",
        (9, 0) => "gray9le",
        (9, 1) => "yuv420p9le",
        (9, 2) => "yuv422p9le",
        (9, 3) => "yuv444p9le",
        (10, 0) => "gray10le",
        (10, 1) => "yuv420p10le",
        (10, 2) => "yuv422p10le",
        (10, 3) => "yuv444p10le",
        (12, 0) => "gray12le",
        (12, 1) => "yuv420p12le",
        (12, 2) => "yuv422p12le",
        (12, 3) => "yuv444p12le",
        _ => return None,
    };
    let log2_max_poc_lsb = bits.ue()? + 4;
    if log2_max_poc_lsb > 16 {
        return None;
    }
    let ordering_info = bits.bit()? == 1;
    let start = if ordering_info { 0 } else { max_sub_layers - 1 };
    for _ in start..max_sub_layers {
        bits.ue()?;
        bits.ue()?;
        bits.ue()?;
    }
    for _ in 0..6 {
        bits.ue()?; // block sizes and transform depths
    }
    if bits.bit()? == 1 && bits.bit()? == 1 {
        for size_id in 0..4 {
            let step = if size_id == 3 { 3 } else { 1 };
            let mut matrix_id = 0;
            while matrix_id < 6 {
                if bits.bit()? == 0 {
                    bits.ue()?;
                } else {
                    if size_id > 1 {
                        bits.se()?;
                    }
                    let coefficients = 64.min(1 << (4 + (size_id << 1)));
                    for _ in 0..coefficients {
                        bits.se()?;
                    }
                }
                matrix_id += step;
            }
        }
    }
    bits.skip(2)?; // amp, sao
    if bits.bit()? == 1 {
        bits.skip(8)?;
        bits.ue()?;
        bits.ue()?;
        bits.skip(1)?;
    }
    let sets = bits.ue()?;
    if sets > 64 {
        return None;
    }
    let mut deltas: Vec<u32> = Vec::with_capacity(sets as usize);
    for set in 0..sets as usize {
        let predicted = set > 0 && bits.bit()? == 1;
        if predicted {
            bits.skip(1)?;
            bits.ue()?;
            let previous = *deltas.get(set - 1)?;
            let mut count = 0;
            for _ in 0..=previous {
                let used = bits.bit()? == 1;
                let use_delta = used || bits.bit()? == 1;
                if use_delta {
                    count += 1;
                }
            }
            if count >= 32 {
                return None;
            }
            deltas.push(count);
        } else {
            let negative = bits.ue()?;
            let positive = bits.ue()?;
            if negative >= 16 || positive >= 16 {
                return None;
            }
            for _ in 0..negative + positive {
                bits.ue()?;
                bits.skip(1)?;
            }
            deltas.push(negative + positive);
        }
    }
    if bits.bit()? == 1 {
        let long_term = bits.ue()?;
        if long_term > 32 {
            return None;
        }
        for _ in 0..long_term {
            bits.skip(log2_max_poc_lsb as usize + 1)?;
        }
    }
    bits.skip(2)?; // temporal mvp, strong intra smoothing
    let mut picture = Picture {
        profile: hevc_profile(profile_idc),
        level: i64::from(level_idc),
        width: width - left - right,
        height: height - top - bottom,
        pix_fmt,
        sar: (0, 1),
        full_range: Some(false),
        colours: Some((2, 2, 2)),
        overrides_container: true,
        framerate: None,
    };
    if bits.bit()? == 1 {
        let vui = common_vui(&mut bits)?;
        picture.sar = vui.sar;
        picture.full_range = Some(vui.full_range.unwrap_or(false));
        picture.colours = Some(vui.colours.unwrap_or((2, 2, 2)));
    }
    Some(picture)
}

fn hevc_profile(profile_idc: u32) -> Option<&'static str> {
    Some(match profile_idc {
        1 => "Main",
        2 => "Main 10",
        3 => "Main Still Picture",
        4 => "Rext",
        9 => "Scc",
        _ => return None,
    })
}

/// What an AAC AudioSpecificConfig gives the stream: FFmpeg's decoder sets
/// these from it before it decodes (implicit SBR it finds only in a frame,
/// so a stream that could hide it, a low-rate AAC-LC, isn't read here).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Aac {
    pub profile: &'static str,
    pub sample_rate: u32,
    pub channels: u32,
    pub layout: &'static str,
}

const AAC_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

pub(super) fn aac_config(config: &[u8]) -> Option<Aac> {
    let mut bits = Bits::new(config);
    let mut object = bits.bits(5)?;
    if object == 31 {
        object = 32 + bits.bits(6)?;
    }
    let index = bits.bits(4)?;
    let rate = if index == 15 {
        bits.bits(24)?
    } else {
        *AAC_RATES.get(index as usize)?
    };
    let channel_config = bits.bits(4)?;
    // Only plain AAC-LC whose rate leaves no room for a hidden SBR, with a
    // channel layout of its own: everything else is FFmpeg's to read.
    if object != 2 || rate < 32000 {
        return None;
    }
    // GASpecificConfig: 960-sample frames, a core coder, an extension:
    // none of them here.
    if bits.bits(3)? != 0 {
        return None;
    }
    // After it, as ff_mpeg4audio_get_config_gb looks: a sync extension
    // (0x2b7) may say SBR is absent (FFmpeg's own encoder says so) or
    // present (HE-AAC, read by FFmpeg), and PS (0x548) likewise.
    while bits.left() > 15 {
        let mut peek = Bits::new(config);
        peek.skip(config.len() * 8 - bits.left())?;
        if peek.bits(11)? != 0x2b7 {
            bits.bit()?;
            continue;
        }
        bits.skip(11)?;
        let mut extension = bits.bits(5)?;
        if extension == 31 {
            extension = 32 + bits.bits(6)?;
        }
        if extension == 5 && bits.bit()? == 1 {
            return None;
        }
        if bits.left() > 11 && bits.bits(11)? == 0x548 && bits.bit()? == 1 {
            return None;
        }
        break;
    }
    // Mono and stereo only: wider layouts are named per decoder table.
    let (channels, layout) = match channel_config {
        1 => (1, "mono"),
        2 => (2, "stereo"),
        _ => return None,
    };
    Some(Aac {
        profile: "LC",
        sample_rate: rate,
        channels,
        layout,
    })
}

/// An MPEG audio (MP3) frame header: its rate and channels, as the decoder
/// sets them.
pub(super) fn mp3_header(header: [u8; 4]) -> Option<(u32, u32, &'static str)> {
    let word = u32::from_be_bytes(header);
    if word & 0xffe0_0000 != 0xffe0_0000 {
        return None;
    }
    let version = (word >> 19) & 3;
    let layer = (word >> 17) & 3;
    let rate_index = (word >> 10) & 3;
    if version == 1 || layer != 1 || rate_index == 3 {
        return None;
    }
    let base = *[44100, 48000, 32000].get(rate_index as usize)?;
    let rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let mode = (word >> 6) & 3;
    Some(if mode == 3 {
        (rate, 1, "mono")
    } else {
        (rate, 2, "stereo")
    })
}

/// av_reduce: num/den in lowest terms, each within `max` (else the
/// closest fraction that is, by its continued fraction).
pub(super) fn reduce(num: i64, den: i64, max: i64) -> (i64, i64) {
    let sign = (num < 0) != (den < 0);
    let (mut num, mut den) = (num.unsigned_abs() as i64, den.unsigned_abs() as i64);
    let gcd = gcd(num as u64, den as u64) as i64;
    if gcd != 0 {
        num /= gcd;
        den /= gcd;
    }
    let (mut a0, mut a1) = ((0i64, 1i64), (1i64, 0i64));
    if num <= max && den <= max {
        a1 = (num, den);
        den = 0;
    }
    while den != 0 {
        let x = num / den;
        let next_den = num - den * x;
        let a2n = x.wrapping_mul(a1.0).wrapping_add(a0.0);
        let a2d = x.wrapping_mul(a1.1).wrapping_add(a0.1);
        if a2n > max || a2d > max {
            let mut x = x;
            if a1.0 != 0 {
                x = (max - a0.0) / a1.0;
            }
            if a1.1 != 0 {
                x = x.min((max - a0.1) / a1.1);
            }
            if den.wrapping_mul(2 * x * a1.1 + a0.1) > num.wrapping_mul(a1.1) {
                a1 = (x * a1.0 + a0.0, x * a1.1 + a0.1);
            }
            break;
        }
        a0 = a1;
        a1 = (a2n, a2d);
        num = den;
        den = next_den;
    }
    (if sign { -a1.0 } else { a1.0 }, a1.1)
}

pub(super) fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

pub(super) fn range_name(full: bool) -> &'static str {
    if full {
        "pc"
    } else {
        "tv"
    }
}

pub(super) fn primaries_name(value: u32) -> Option<&'static str> {
    Some(match value {
        0 | 3 => "reserved",
        1 => "bt709",
        2 => "unknown",
        4 => "bt470m",
        5 => "bt470bg",
        6 => "smpte170m",
        7 => "smpte240m",
        8 => "film",
        9 => "bt2020",
        10 => "smpte428",
        11 => "smpte431",
        12 => "smpte432",
        22 => "ebu3213",
        _ => return None,
    })
}

pub(super) fn transfer_name(value: u32) -> Option<&'static str> {
    Some(match value {
        0 | 3 => "reserved",
        1 => "bt709",
        2 => "unknown",
        4 => "bt470m",
        5 => "bt470bg",
        6 => "smpte170m",
        7 => "smpte240m",
        8 => "linear",
        9 => "log100",
        10 => "log316",
        11 => "iec61966-2-4",
        12 => "bt1361e",
        13 => "iec61966-2-1",
        14 => "bt2020-10",
        15 => "bt2020-12",
        16 => "smpte2084",
        17 => "smpte428",
        18 => "arib-std-b67",
        _ => return None,
    })
}

pub(super) fn space_name(value: u32) -> Option<&'static str> {
    Some(match value {
        0 => "gbr",
        1 => "bt709",
        2 => "unknown",
        3 => "reserved",
        4 => "fcc",
        5 => "bt470bg",
        6 => "smpte170m",
        7 => "smpte240m",
        8 => "ycgco",
        9 => "bt2020nc",
        10 => "bt2020c",
        11 => "smpte2085",
        12 => "chroma-derived-nc",
        13 => "chroma-derived-c",
        14 => "ictcp",
        15 => "ipt-c2",
        16 => "ycgco-re",
        17 => "ycgco-ro",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_reads_as_the_spec_writes_it() {
        // 1, 010, 011, 00100 → 0, 1, 2, 3; se of 4 (00101) is -2.
        let mut bits = Bits::new(&[0b1010_0110, 0b0100_0010, 0b1000_0000]);
        assert_eq!(bits.ue(), Some(0));
        assert_eq!(bits.ue(), Some(1));
        assert_eq!(bits.ue(), Some(2));
        assert_eq!(bits.ue(), Some(3));
        assert_eq!(bits.se(), Some(-2));
    }

    #[test]
    fn emulation_prevention_bytes_are_taken_out() {
        assert_eq!(unescape(&[0, 0, 3, 1, 0, 0, 3, 0]), vec![0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn reduce_is_av_reduce() {
        assert_eq!(reduce(90000, 3003, i64::from(i32::MAX)), (30000, 1001));
        assert_eq!(reduce(48000, 1024, i64::from(i32::MAX)), (375, 8));
        assert_eq!(reduce(2, 4, 1 << 30), (1, 2));
    }

    #[test]
    fn an_aac_lc_config_says_its_rate_and_layout() {
        // 0x1190: LC, 48 kHz, mono.
        let aac = aac_config(&[0x11, 0x88]).unwrap();
        assert_eq!(
            (aac.sample_rate, aac.channels, aac.layout),
            (48000, 1, "mono")
        );
        // 0x1210: LC, 44.1 kHz, stereo.
        assert_eq!(aac_config(&[0x12, 0x10]).unwrap().layout, "stereo");
        // HE-AAC (object 5) is FFmpeg's to read.
        assert_eq!(aac_config(&[0x2b, 0x92, 0x08, 0x00]), None);
    }
}
