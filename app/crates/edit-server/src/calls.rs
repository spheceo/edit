//! Where a transcript is a call to 911 (or a station's front desk), and not police radio (#277).
//!
//! Both are labelled "dispatch", and subtitles leave radio traffic out: it plays behind the conversation the footage
//! follows. On a call the dispatcher *is* the conversation, so half of it went unsubtitled. A call reads differently: the
//! dispatcher and a member of the public take turns, no officer says a word, and few of the dispatcher's words are unit
//! numbers and radio codes. Told by the turns, over a stretch of the source, since a compilation has calls and bodycam in
//! one file and one "dispatch" voice for both. The numbers here come from the 94 transcripts with a dispatch voice on one
//! of our computers: every call in them is found, and no radio.

use crate::subtitles::{role_of, tokens};
use crate::transcribe::Transcript;

/// Nobody speaking for this long (seconds) ends a stretch.
const QUIET: f64 = 30.0;
/// How often the talk passes between dispatcher and caller, at least.
const TURNS: usize = 3;
/// How much the dispatcher says, at least (words).
const SAID: usize = 10;
/// The share of the dispatcher's words that may be codes and unit numbers: an address read back has some.
const CODES: f64 = 0.15;
/// Said by who answers, so one turn is enough.
const ANSWERED: &str = "your emergency";
const RADIO: [&str; 14] = [
    "copy",
    "units",
    "unit",
    "respond",
    "responding",
    "dispatch",
    "en",
    "route",
    "received",
    "channel",
    "central",
    "clear",
    "10-4",
    "ten-four",
];

/// The stretches (source seconds) of a transcript that are calls.
#[derive(Debug, Default)]
pub(crate) struct Calls(Vec<(f64, f64)>);

/// People talking with no officer among them.
#[derive(Default)]
struct Stretch {
    from: f64,
    to: f64,
    /// Whether the dispatcher spoke last.
    last: Option<bool>,
    turns: usize,
    said: String,
    words: usize,
    codes: usize,
}

impl Stretch {
    fn is_call(&self) -> bool {
        let talked = self.turns >= TURNS
            && self.words >= SAID
            && (self.codes as f64) < self.words as f64 * CODES;
        talked || (self.turns >= 1 && self.said.contains(ANSWERED))
    }
}

impl Calls {
    pub fn of(transcript: &Transcript) -> Self {
        let mut calls = Vec::new();
        let mut roles = std::collections::HashMap::new();
        let mut now = Stretch::default();
        let mut end = |stretch: Stretch| {
            if stretch.is_call() {
                calls.push((stretch.from, stretch.to));
            }
        };
        for word in &transcript.words {
            if !word.text.chars().any(char::is_alphanumeric) {
                continue;
            }
            let voice = word.speaker.as_deref().unwrap_or_default();
            let role = roles.entry(voice).or_insert_with(|| {
                let name = transcript.speakers.get(voice).map_or(voice, String::as_str);
                role_of(transcript.roles.get(voice), name)
            });
            if role == "narrator" || role == crate::speakers::BACKGROUND {
                continue;
            }
            let officer = role == "officer" || role == "leader";
            if officer || (now.last.is_some() && word.start - now.to > QUIET) {
                end(std::mem::take(&mut now));
            }
            if officer {
                continue;
            }
            let dispatcher = role == "dispatch";
            match now.last {
                None => now.from = word.start,
                Some(before) if before != dispatcher => now.turns += 1,
                Some(_) => {}
            }
            now.last = Some(dispatcher);
            now.to = word.end.max(now.to);
            if dispatcher {
                let bare = tokens(&word.text);
                now.words += 1;
                let code = word.text.contains(|c: char| c.is_ascii_digit())
                    || bare.iter().any(|one| RADIO.contains(&one.as_str()));
                now.codes += usize::from(code);
                for one in bare {
                    now.said.push_str(&one);
                    now.said.push(' ');
                }
            }
        }
        end(now);
        Self(calls)
    }

    /// Whether `at` (source seconds) is in a call.
    pub fn at(&self, at: f64) -> bool {
        self.0.iter().any(|(from, to)| (*from..=*to).contains(&at))
    }

    /// Whether what a voice of `role` says at `at` (source seconds) is left out of the subtitles.
    pub fn hides(&self, role: &str, at: f64) -> bool {
        crate::subtitles::hidden_role(role) && !(role == "dispatch" && self.at(at))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::transcribe::Word;

    /// A transcript of `turns` (role, words), a word every 0.4 s and a turn every second after the last.
    pub(crate) fn heard(turns: &[(&str, &str)]) -> Transcript {
        let mut transcript = Transcript::default();
        let mut at = 0.0;
        for (role, said) in turns {
            transcript.roles.insert((*role).into(), (*role).into());
            transcript
                .speakers
                .insert((*role).into(), crate::speakers::role_title(role).into());
            for text in said.split_whitespace() {
                transcript.words.push(Word {
                    text: text.into(),
                    start: at,
                    end: at + 0.3,
                    speaker: Some((*role).into()),
                    confidence: None,
                });
                at += 0.4;
            }
            at += 1.0;
        }
        transcript
    }

    #[test]
    fn a_dispatcher_talking_with_a_caller_is_a_call() {
        let calls = Calls::of(&heard(&[
            ("dispatch", "Hi, this is 911. Can you hear me?"),
            ("witness", "Yes."),
            ("dispatch", "Are you having an emergency?"),
            ("witness", "My parents are fighting."),
        ]));
        assert!(!calls.hides("dispatch", 0.1));
        // One turn is enough from who answers the phone.
        let calls = Calls::of(&heard(&[
            ("dispatch", "911, what is your emergency?"),
            ("other", "There's a fire."),
        ]));
        assert!(!calls.hides("dispatch", 0.1));
        assert!(calls.hides("narrator", 0.1) && calls.hides(crate::speakers::BACKGROUND, 0.1));
    }

    #[test]
    fn radio_over_the_footage_is_not() {
        // Codes and unit numbers behind somebody talking in the back of a car.
        let codes = Calls::of(&heard(&[
            ("suspect", "I got you. Hold on."),
            ("dispatch", "102, 10-4, two units on the bench."),
            ("suspect", "My husband's a federal agent."),
            ("dispatch", "12 and 14, you're getting another one."),
            ("suspect", "I'm sorry."),
        ]));
        assert!(codes.hides("dispatch", 2.5));
        // An officer in the conversation: what dispatch says is to them.
        let officer = Calls::of(&heard(&[
            ("dispatch", "It's going to be the ex-wife that's on scene."),
            ("officer", "Okay."),
            ("witness", "Is she okay?"),
            ("dispatch", "She has a history of trouble with him."),
            ("officer", "Thank you."),
            ("witness", "Please."),
        ]));
        assert!(officer.hides("dispatch", 0.1));
    }

    #[test]
    fn a_call_in_a_compilation_ends_where_the_bodycam_begins() {
        let both = heard(&[
            ("dispatch", "911, what is your emergency?"),
            ("witness", "He's outside my door with a gun."),
            ("dispatch", "What's the address?"),
            ("officer", "Hands up."),
            ("dispatch", "Dispatch 167, status."),
        ]);
        let last = both.words.last().unwrap().start;
        let calls = Calls::of(&both);
        assert!(!calls.hides("dispatch", 0.1) && calls.hides("dispatch", last));
    }
}
