//! An opt-in effort trial, confined to the trial server and one script.
//! In <home>/script-effort-trial/<id>/mode, set baseline, outline or fresh,
//! then start a build through Edit. This folder is outside script sync.
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

use super::{asking, audit, revise, store};
use crate::{files::write_atomic, App};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Baseline,
    Outline,
    Fresh,
}

pub(super) struct Trial {
    pub mode: Mode,
    dir: PathBuf,
}

impl Trial {
    pub fn of(app: &App, id: &str) -> Option<Self> {
        Self::in_home(
            app.store.home(),
            id,
            std::env::var("EDIT_TRIALS").as_deref() == Ok("1"),
        )
    }

    fn in_home(home: &Path, id: &str, enabled: bool) -> Option<Self> {
        if !enabled || !store::id_ok(id) {
            return None;
        }
        let dir = home.join("script-effort-trial").join(id);
        let value = std::fs::read_to_string(dir.join("mode")).ok()?;
        let mode = match value.trim() {
            "baseline" => Mode::Baseline,
            "outline" => Mode::Outline,
            "fresh" => Mode::Fresh,
            _ => return None,
        };
        Some(Self { mode, dir })
    }

    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Result<T, String> {
        let path = self.dir.join(name);
        let read = std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
        serde_json::from_slice(&read).map_err(|err| format!("{}: {err}", path.display()))
    }

    pub fn keep(&self, name: &str, value: &impl Serialize) -> Result<(), String> {
        self.write(
            name,
            &serde_json::to_vec(value).map_err(|err| err.to_string())?,
        )
    }

    pub fn write(&self, name: &str, value: &[u8]) -> Result<(), String> {
        write_atomic(&self.dir.join(name), value).map_err(|err| err.to_string())
    }

    pub fn output(&self, script: &Value) -> Result<(), String> {
        let name = match self.mode {
            Mode::Baseline => "baseline.md",
            Mode::Outline => "outline.md",
            Mode::Fresh => "fresh.md",
        };
        let body = revise::current(script, &audit::format_of(script), revise::Words::All);
        self.write(
            name,
            format!("# {}\n\n{body}\n", store::text(script, "title")).as_bytes(),
        )
    }
}

/// Give the second full build the same transcript and corrections before its
/// new cuts are refined and reviewed. Keep the live revision and cloud data.
pub(super) fn restore_evidence(script: &mut Value, frozen: &Value) {
    let live = store::object(script);
    for field in [
        "captions",
        "corrections",
        "exact",
        "exactKeyterms",
        "parts",
        "reuses",
        "rough",
        "speakers",
        "suspects",
        "words",
    ] {
        if let Some(value) = frozen.get(field) {
            live.insert(field.to_owned(), value.clone());
        } else {
            live.remove(field);
        }
    }
}

/// Reserve the CLI's per-turn allowance before starting each paid attempt.
/// An interrupted attempt keeps its full reservation since no price came back.
const LIMIT: f64 = 75.0;
static LEDGER: Mutex<()> = Mutex::new(());

pub(super) struct Budget {
    path: PathBuf,
    pub cap: f64,
}

fn spent_at(path: &Path) -> Result<f64, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => text.parse::<f64>().map_err(|err| err.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0.0),
        Err(err) => Err(err.to_string()),
    }
}

impl Budget {
    pub fn reserve(trial: &Trial, label: &str) -> Result<Self, asking::Trouble> {
        let path = trial.dir.join("reserved-usd");
        let cap = if label.contains("outlining") || label.contains("fresh eyes") {
            11.0
        } else if label.contains("section") {
            4.0
        } else {
            7.0
        };
        let budget = Self { path, cap };
        budget.adjust(cap, true).map_err(asking::Trouble::new)?;
        Ok(budget)
    }

    pub fn settle(self, spent: f64) -> Result<(), String> {
        self.adjust(spent - self.cap, false)
    }

    fn adjust(&self, change: f64, reserving: bool) -> Result<(), String> {
        let _guard = LEDGER.lock();
        let next = spent_at(&self.path)? + change;
        if reserving && next > LIMIT {
            return Err("The script effort trial reached its spending limit.".into());
        }
        write_atomic(&self.path, next.to_string().as_bytes()).map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn experiment_requires_trial_mode_and_an_explicit_arm() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("script-effort-trial/a123");
        std::fs::create_dir_all(&dir).unwrap();
        let control = dir.join("mode");
        let find = |enabled| Trial::in_home(home.path(), "a123", enabled).map(|trial| trial.mode);
        assert_eq!(find(true), None);
        write_atomic(&control, b"baseline\n").unwrap();
        assert_eq!(find(false), None);
        assert_eq!(find(true), Some(Mode::Baseline));
        write_atomic(&control, b"outline").unwrap();
        assert_eq!(find(true), Some(Mode::Outline));
        write_atomic(&control, b"fresh").unwrap();
        assert_eq!(find(true), Some(Mode::Fresh));
    }

    #[test]
    fn concurrent_turns_reserve_before_the_price_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let trial = Trial {
            mode: Mode::Baseline,
            dir: dir.path().into(),
        };
        let spent = dir.path().join("reserved-usd");
        write_atomic(&spent, b"68").unwrap();
        let budget = Budget::reserve(&trial, "section 1").unwrap();
        assert!(Budget::reserve(&trial, "section 2").is_err());
        budget.settle(0.5).unwrap();
        assert!(Budget::reserve(&trial, "section 2").is_ok());
        assert_eq!(spent_at(&spent).unwrap(), 72.5);
    }

    #[test]
    fn second_build_reuses_the_transcript_without_rewinding_the_live_revision() {
        use serde_json::json;

        let frozen = json!({"revision": 4, "words": ["raw"], "corrections": {}});
        let mut live = json!({"revision": 7, "words": ["refined"], "corrections": {"w1": "name"}, "exact": true});
        restore_evidence(&mut live, &frozen);
        assert_eq!(
            live,
            json!({"revision": 7, "words": ["raw"], "corrections": {}})
        );
    }
}
