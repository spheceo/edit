//! A script's chapters as the Share and Export buttons put them in a file (exporting.ts `scriptChapters` and
//! `chaptersInSpan`): the intro, then one at each cut-in of the story named by its words, then the outro, none within
//! 10 s of the one before it. An export made ahead (exports/ahead.rs) is the file those buttons would make only if
//! these are the same, so what one says the other must (`tests` here, and exporting.test.ts, read the same example).

use edit_core::{Project, ScriptBlock, SectionKind};
use edit_engine::export::Chapter;
use std::collections::HashMap;

/// YouTube's rule: chapters at least this far apart (seconds).
const LEAST: f64 = 10.0;
/// Words of a cut-in its chapter is named by.
const WORDS: usize = 7;

fn title(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let head = words
        .iter()
        .take(WORDS)
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let head = head.trim_end_matches(|c: char| c.is_whitespace() || ",;:.–—-".contains(c));
    if words.len() > WORDS {
        format!("{head}…")
    } else {
        head.to_owned()
    }
}

fn spaced(mut chapters: Vec<Chapter>, fps: f64) -> Vec<Chapter> {
    chapters.sort_by_key(|chapter| chapter.start);
    let mut kept: Vec<Chapter> = Vec::new();
    for chapter in chapters {
        let far = |last: &Chapter| (chapter.start - last.start) as f64 / fps >= LEAST;
        if kept.last().is_none_or(far) {
            kept.push(chapter);
        }
    }
    kept
}

/// `project`'s chapters over its whole length: none when there would be only one.
pub fn of(project: &Project) -> Vec<Chapter> {
    let sections = edit_core::sections(project);
    let mut words: HashMap<i64, &str> = HashMap::new();
    for block in project.script.iter().flat_map(|script| &script.blocks) {
        if let ScriptBlock::Narration {
            text,
            clip: Some(clip),
            ..
        } = block
        {
            if let Some(clip) = project.clip(clip) {
                words.insert(clip.start, text);
            }
        }
    }
    let mut chapters = Vec::new();
    if sections.parts.is_empty() {
        return chapters;
    }
    let mut add = |start: i64, title: String| chapters.push(Chapter { start, title });
    if sections.intro.is_some() {
        add(0, "Intro".to_owned());
    }
    for part in &sections.parts {
        let in_story = sections.intro.is_none_or(|(_, end)| part.start >= end);
        match part.kind {
            SectionKind::Broll if in_story => {
                add(
                    part.start,
                    title(words.get(&part.start).copied().unwrap_or("Story")),
                );
            }
            SectionKind::Outro => add(part.start, "Outro".to_owned()),
            _ => {}
        }
    }
    let (fps, end) = (project.fps(), project.duration());
    let merged = spaced(chapters, fps);
    // The one already running at the start opens it.
    let opening = merged
        .iter()
        .rfind(|chapter| chapter.start <= 0)
        .map(|chapter| Chapter {
            start: 0,
            title: chapter.title.clone(),
        });
    let rest = merged
        .iter()
        .filter(|chapter| chapter.start > 0 && chapter.start < end)
        .cloned();
    let mut index = 0;
    let mut list = spaced(opening.into_iter().chain(rest).collect(), fps);
    list.retain(|chapter| {
        index += 1;
        index == 1 || (end - chapter.start) as f64 / fps >= LEAST
    });
    if list.len() < 2 {
        list.clear();
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_the_cut_ins_first_words() {
        assert_eq!(title("On  May 3,\n2021."), "On May 3, 2021");
        assert_eq!(
            title("He was gone before anyone could say, a word"),
            "He was gone before anyone could say…"
        );
    }

    /// The example exporting.test.ts reads too.
    #[test]
    fn the_same_chapters_as_the_buttons_make() {
        let project: Project =
            serde_json::from_str(include_str!("../tests/fixtures/chapters.json")).unwrap();
        let made: Vec<(i64, String)> = of(&project)
            .into_iter()
            .map(|chapter| (chapter.start, chapter.title))
            .collect();
        assert_eq!(
            made,
            [
                (0, "Intro".to_owned()),
                (600, "On May 3, 2021, a call came…".to_owned()),
                (1500, "What the officers found".to_owned()),
                (2700, "Outro".to_owned()),
            ]
        );
    }
}
