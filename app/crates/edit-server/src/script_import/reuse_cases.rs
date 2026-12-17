//! Locate a numbered case in a finished video. Keep the old version 2 answers
//! so importing a project again does not incur another model call.

use crate::{
    ask_claude::{self, Question, OPUS},
    transcribe::Word,
    App,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;
use tokio::sync::Mutex;

const SYSTEM: &str = r#"You find where each case starts and ends in a finished true-crime compilation video of ours, from its transcript.

The video tells several cases, one after another. A narrator opens each with a transition ("We begin with the case of…", "Up next, we have a case where…", "Moving on to the next case…", "Last up…"): the narrator's teaser line or two that announces the case. Then the case itself plays: first, usually, its hook, a few of the case's own strongest moments from the footage (the people's voices, before any date is given); then the narrator's setup of the facts ("On August 28th, 2023, officers from…"); then the footage's own voices with narration cut in between. After the last case comes an outro (thanks for watching, subscribe, other videos). The video may open on a hook or intro before the first case's transition.

For each case, in order, give:
- first_line: the case's first line, just after the narrator's transition ends: usually the first line of the case's hook (footage voices), not the "On <date>" setup after it. The transition is never part of the case (it's replaced by a new one); the case's hook and its setup narration are.
- last_line: the case's last line, just before the next case's transition, or before the outro after the last case.
- about: a few words naming the case.
- sure: false when the transcript leaves either edge unclear.

Number the cases from 1 in the order they play. A hook or intro before the first transition, the transitions and the outro belong to no case."#;

#[derive(Debug, Serialize, Deserialize)]
struct Case {
    number: u64,
    start: f64,
    end: f64,
    about: String,
    sure: bool,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    version: u32,
    cases: Vec<Case>,
}

fn lines_of(words: &[Word]) -> Vec<&[Word]> {
    let mut lines: Vec<&[Word]> = Vec::new();
    let mut first = 0;
    for (i, word) in words.iter().enumerate() {
        if let Some(prev) = words.get(i.wrapping_sub(1)).filter(|_| i > first) {
            if word.start - prev.end >= 0.8 || word.speaker != prev.speaker || i - first >= 40 {
                lines.extend(words.get(first..i));
                first = i;
            }
        }
        if word
            .text
            .trim()
            .trim_end_matches(['"', '\'', '”', '’', ')', ']'])
            .ends_with(['.', '!', '?', '…'])
        {
            lines.extend(words.get(first..=i));
            first = i + 1;
        }
    }
    if first < words.len() {
        lines.extend(words.get(first..));
    }
    lines
}

fn stamp(seconds: f64) -> String {
    let t = (seconds * 10.).round() as u64;
    format!("{}:{:02}.{}", t / 600, t % 600 / 10, t % 10)
}

fn read_answer(answer: &Value, lines: &[&[Word]]) -> Result<Vec<Case>, String> {
    let mut cases = Vec::new();
    let mut previous = 0.;
    for (index, one) in answer["cases"]
        .as_array()
        .ok_or("no cases in the answer")?
        .iter()
        .enumerate()
    {
        let number = index as u64 + 1;
        let line = |key: &str| {
            one[key]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .and_then(|n| lines.get(n))
                .ok_or_else(|| format!("case {number}'s lines aren't in the transcript"))
        };
        let start = line("first_line")?.first().ok_or("empty line")?.start;
        let end = line("last_line")?.last().ok_or("empty line")?.end;
        if one["number"].as_u64() != Some(number)
            || start < previous
            || start >= end
            || one["first_line"].as_u64() > one["last_line"].as_u64()
        {
            return Err("the cases aren't in order".to_owned());
        }
        cases.push(Case {
            number,
            start,
            end,
            about: one["about"].as_str().unwrap_or_default().to_owned(),
            sure: one["sure"] == true,
        });
        previous = end;
    }
    Ok(cases)
}

type Lanes = Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>;
static ASKING: LazyLock<Lanes> = LazyLock::new(Lanes::default);

async fn cases_of(app: &App, file: &str, words: &[Word], length: f64) -> Result<Vec<Case>, String> {
    let name: String = file
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let dir = app.store.home().join("reuse-cases");
    let path = dir.join(format!("{name}.json"));
    let lane = {
        let mut lanes = ASKING.lock().await;
        lanes.retain(|_, lane| lane.strong_count() > 0);
        let lane = lanes.get(&path).and_then(Weak::upgrade).unwrap_or_default();
        lanes.insert(path.clone(), Arc::downgrade(&lane));
        lane
    };
    let _hold = lane.lock().await;
    if let Some(answer) = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Answer>(&bytes).ok())
        .filter(|a| {
            a.version == 2
                && a.cases.iter().enumerate().all(|(index, case)| {
                    case.number == index as u64 + 1
                        && case.start >= 0.
                        && case.start < case.end
                        && case.end <= length + 0.05
                })
                && a.cases
                    .windows(2)
                    .all(|pair| matches!(pair,[a,b] if a.end<=b.start))
        })
    {
        return Ok(answer.cases);
    }
    let lines = lines_of(words);
    let transcript = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let first = line.first()?;
            let text = line
                .iter()
                .map(|w| w.text.trim())
                .collect::<Vec<_>>()
                .join(" ");
            Some(format!(
                "{i} [{}] {}: {text}",
                stamp(first.start),
                first.speaker.as_deref().unwrap_or("?")
            ))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let prompt=format!("The video runs {}. Its transcript, one line per sentence or stretch of speech, as <line> [<time>] <voice>: <words>:\n\n{transcript}",stamp(length));
    let question=Question::new(OPUS,SYSTEM,prompt,"Claude opus finding a reused video's cases").with_schema(json!({
        "type":"object","additionalProperties":false,"required":["cases"],"properties":{"cases":{"type":"array","items":{
            "type":"object","additionalProperties":false,"required":["number","first_line","last_line","about","sure"],
            "properties":{"number":{"type":"integer"},"first_line":{"type":"integer"},"last_line":{"type":"integer"},"about":{"type":"string"},"sure":{"type":"boolean"}}
        }}}
    }));
    let answer = tokio::time::timeout(
        Duration::from_secs(300),
        ask_claude::ask_json(app, question),
    )
    .await
    .map_err(|_| "finding cases timed out")??;
    let saved = Answer {
        version: 2,
        cases: read_answer(&answer, &lines)?,
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    crate::files::write_atomic(
        &path,
        &serde_json::to_vec(&saved).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(saved.cases)
}

pub(super) fn quiet(peaks: &[u8], from: f64, to: f64, near: f64) -> f64 {
    if from > to || !from.is_finite() || !to.is_finite() {
        return near;
    }
    let rate = f64::from(crate::media::PEAKS_PER_SECOND);
    let first = (from * rate).ceil() as usize;
    let last = ((to * rate).floor() as usize)
        .saturating_add(1)
        .min(peaks.len());
    (first..last)
        .filter_map(|i| Some((*peaks.get(i)?, i as f64 / rate)))
        .min_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| (a.1 - near).abs().total_cmp(&(b.1 - near).abs()))
        })
        .map_or_else(|| near.clamp(from, to), |(_, at)| at)
}

async fn shots(path: &str, from: f64, to: f64) -> Vec<f64> {
    let at = (from - 0.1).max(0.);
    let args = vec![
        super::tool("ffmpeg"),
        "-hide_banner".into(),
        "-loglevel".into(),
        "info".into(),
        "-ss".into(),
        format!("{at:.3}"),
        "-t".into(),
        format!("{:.3}", to - at + 0.1),
        "-i".into(),
        path.into(),
        "-an".into(),
        "-vf".into(),
        "scale=160:-2,select='gte(scene,0.25)',metadata=print".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let Ok(output) = crate::process::run_async(args, Duration::from_secs(30)).await else {
        return Vec::new();
    };
    output
        .stderr_text()
        .split_whitespace()
        .filter_map(|s| Some(at + s.strip_prefix("pts_time:")?.parse::<f64>().ok()?))
        .filter(|t| *t >= from && *t <= to)
        .collect()
}

async fn snap(case: &Case, words: &[Word], peaks: &[u8], length: f64, path: &str) -> [f64; 2] {
    let first = words.partition_point(|w| w.start < case.start - 0.01);
    let last = words.iter().rposition(|w| w.end <= case.end + 0.01);
    let Some(last) = last.filter(|&i| i >= first) else {
        return [case.start, case.end];
    };
    let mut start = words.get(first).map_or(case.start, |w| w.start);
    let mut end = words.get(last).map_or(case.end, |w| w.end);
    let lo = first
        .checked_sub(1)
        .and_then(|i| words.get(i))
        .map_or(0., |w| w.end)
        .max(start - 2.);
    let hi = words
        .get(last + 1)
        .map_or(length, |w| w.start)
        .min(end + 2.);
    if lo < start {
        start = shots(path, lo, start)
            .await
            .last()
            .copied()
            .unwrap_or_else(|| quiet(peaks, lo.max(start - 0.4), start, start - 0.12));
    }
    if hi > end {
        end = shots(path, end, hi)
            .await
            .first()
            .copied()
            .unwrap_or_else(|| quiet(peaks, end, hi.min(end + 0.4), end + 0.12));
    }
    [start.max(0.), end.min(length)]
}

pub(super) async fn find(
    app: &App,
    file: &str,
    number: u64,
    media: &edit_core::Media,
    words: &[Word],
) -> Result<[f64; 2], String> {
    if words.is_empty() {
        return Err("its words couldn't be heard".into());
    }
    let cases = cases_of(app, file, words, media.duration).await?;
    let found = cases
        .iter()
        .find(|one| one.number == number)
        .ok_or_else(|| format!("the video has {} case(s)", cases.len()))?;
    if !found.sure
        || found.start < 0.
        || found.end <= found.start
        || found.end > media.duration + 0.05
        || found.start >= media.duration
    {
        return Err("where it starts and ends isn't clear".into());
    }
    let peaks = std::fs::read(app.media.paths(&media.path).peaks).unwrap_or_default();
    let span = snap(found, words, &peaks, media.duration, &media.path).await;
    if span[0] >= span[1] {
        return Err("its range is outside the video".into());
    }
    Ok(span)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn sentences_pauses_speakers_and_case_order() {
        let word = |text: &str, start: f64, speaker: &str| Word {
            text: text.into(),
            start,
            end: start + 0.4,
            speaker: Some(speaker.into()),
            confidence: None,
        };
        let words = [
            word("First.", 0., "A"),
            word("Second", 0.5, "A"),
            word("voice", 1., "B"),
            word("after", 3., "B"),
            word("pause", 3.5, "B"),
        ];
        let lines = lines_of(&words);
        assert_eq!(lines.len(), 4);
        let one = json!({"number":1,"first_line":1,"last_line":2,"sure":true,"about":"second"});
        let mut answer = json!({"cases":[one]});
        let cases = read_answer(&answer, &lines).unwrap();
        let case = cases.first().unwrap();
        assert_eq!((case.start, case.end), (0.5, 1.4));
        answer["cases"][0]["number"] = json!(2);
        assert!(read_answer(&answer, &lines).is_err());
        answer["cases"][0]["number"] = json!(1);
        answer["cases"][0]["last_line"] = json!(4);
        assert!(read_answer(&answer, &lines).is_err());
    }

    #[test]
    fn quiet_cut_never_enters_the_previous_word() {
        let rate = crate::media::PEAKS_PER_SECOND as usize;
        let mut peaks = vec![100; rate * 2];
        *peaks.get_mut(rate).unwrap() = 0;
        assert_eq!(quiet(&peaks, 0.9, 1.2, 1.1), 1.);
        assert_eq!(quiet(&[], 1.05, 1.1, 1.0), 1.05);
        assert_eq!(stamp(59.99), "1:00.0");
    }
    #[tokio::test]
    async fn version_two_answers_survive_reimport_and_duplicate_requests() {
        let home = tempfile::tempdir().unwrap();
        let app = App::open(&crate::Config::new(home.path())).unwrap();
        app.asks.stand_in(Arc::new(|q|{
            assert!(q.prompt.contains("0 [0:01.0] ?: Start."));
            Ok(json!({"cases":[{"number":1,"first_line":0,"last_line":0,"about":"first","sure":true},
                {"number":2,"first_line":1,"last_line":1,"about":"second","sure":false}]}).to_string())
        }));
        let words = [
            Word {
                text: "Start.".into(),
                start: 1.,
                end: 2.,
                speaker: None,
                confidence: None,
            },
            Word {
                text: "End.".into(),
                start: 3.,
                end: 4.,
                speaker: None,
                confidence: None,
            },
        ];
        let file = "youtube:video";
        let (a, b) = tokio::join!(
            cases_of(&app, file, &words, 5.),
            cases_of(&app, file, &words, 5.)
        );
        assert_eq!(a.unwrap().len(), 2);
        assert!(!b.unwrap().last().unwrap().sure);
        assert_eq!(app.asks.asked().len(), 1);
        let path = home.path().join("reuse-cases/youtube_video.json");
        let saved: Answer = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.version, 2);
        std::fs::write(&path, br#"{"version":1,"cases":[]}"#).unwrap();
        assert_eq!(cases_of(&app, file, &words, 5.).await.unwrap().len(), 2);
        assert_eq!(app.asks.asked().len(), 2);
    }
}
