//! Earlier templates expose a vocabulary of individual settings above the
//! canvas. Only bind known inputs. Shader strings, function bodies, frame rate,
//! measured state and internal design constants must stay out of the sheet.

pub(crate) fn field(id: &str) -> Option<String> {
    if matches!(
        id,
        "text"
            | "at"
            | "side"
            | "length"
            | "size"
            | "track"
            | "frames"
            | "avatar"
            | "name"
            | "tagline"
            | "subscribe"
            | "line"
            | "subline"
            | "handle"
            | "subscribers"
            | "videos"
            | "description"
            | "caption"
            | "y"
            | "media"
            | "role"
            | "blur"
            | "from"
            | "to"
            | "push"
            | "width"
            | "seconds"
            | "fadeIn"
            | "fadeOut"
            | "ground"
            | "centre"
            | "nodes"
            | "from_full"
    ) {
        return Some(id.to_owned());
    }
    const INPUTS: &str = "
        TEXT WORDS LINE LINES SUBS CLIP_FRAMES DATE TIME TITLE TITLE_FONT LABEL TAG TAGS HEADLINE
        NAME ROLE PERSON QUOTE POST PLACE NOTE NOTES HEADER POINTS PAGES BODY TABS CHANNEL_NAME
        PRESENTS WARNING_LINES MENU SECTION UNDER STAMP NUMBER PREFIX SUFFIX SUB CHARGES SPEAKERS
        WRITING ARROWS CHANNELS PHRASES SEGS SEGMENTS POPS REVEAL PHOTOS PHOTO PICTURE PICTURE_1
        PICTURE_2 FACE MEDIA FOOTAGE CLIP BEHIND LOGO PEOPLE ITEMS BACKDROP FROZEN CENTRE
        SOUND SOUND_START SOUND_IN CALL SCREENSHOT SHOT_B OPEN NEXT WINDOWS
        CUTS BOXES DATE_WORDS TITLES FROM TO
        LENGTH LENGTH_FRAMES DURATION DURATION_FRAMES FRAMES SECONDS SPEED START END TIMELINE_START
        FILE_START END_FRAME OUT_FRAMES HOLD HOLD_FRAMES HOLD_FROM HOLD_SPEED SOURCE_IN WORD_FRAMES
        WORDS_AT WORD_ON LINE_AT AT OFFSET_X OFFSET_Y X Y X0 Y0 PICTURE_X FACE_X FACE_ON_SCREEN
        SIDE POINT ZOOM CROP FOCUS HIGHLIGHT SCALE LAYOUT CAMERA CAM SHOT MARK MODE MOTION DIRECTION SIZE
        STRENGTH AMOUNT RAMP PEAK_FRAME OUT_INFLUENCE IN_INFLUENCE LEAD WASH TAIL DIM PUSH PUSH_IN
        PUSH_A PUSH_B FADE_IN FADE_OUT RISE STAGGER TEXT_DELAY TYPE_LEAD TYPE_RATE TEXT_FADE_OUT
        GRAIN VIGNETTE CHROMATIC SHARPEN SATURATION CONTRAST SOFT_EDGES LOOK COLOR DARKEN
        EXPOSURE TEMPERATURE ROTATION GLOW BLUR SHADOW ALPHA GAIN BOX LIGHT SPOTS SCROLL
        KEY_AT EXIT_AT JOIN_AT PICTURES_AT MARK_AT MARK_TIME PULL_AT BURN_AT DRAIN_AT
        FROM_AT TO_AT DATE_OUT LABEL_AT LABEL_OUT FOLLOW GAP ROW_DELAY SEG SHOW
        WIDTH_FRACTION SIZE_W SIZE_H FLASH CARD_AT SHOT_A FOV LINE_Y FONT_SIZE RED UPPERCASE
        ";
    if !INPUTS.split_whitespace().any(|key| key == id) {
        return None;
    }
    let mut words = id.split('_');
    let mut name = words.next()?.to_ascii_lowercase();
    for word in words {
        let mut chars = word.chars();
        name.push(chars.next()?);
        name.push_str(&chars.as_str().to_ascii_lowercase());
    }
    Some(name)
}
