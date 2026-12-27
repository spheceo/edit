//! Several pages drawing one render at once. A frame is drawn from its time alone (effect_runtime.html), so any page
//! can draw any chunk: the render's own page and its spares each take the next chunk nobody has, and the own page's
//! thread puts what they made together in order (`Capture::put_together`).
//!
//! A spare is a browser of its own, on a place of the machine's nobody else wants (`slots::Slots::try_take`). It draws
//! only while no edit plays, there's memory for it and nothing waits for a browser: an agent's look at an effect closes
//! it at its next frame, and it's opened again later. It's the same browser on the same hardware as the render's own,
//! so the video is the same whoever drew what.
//!
//! A page that counts its seeks instead of drawing its time would show at the join of two pages, so each says what the
//! frame before its chunk looks like (`Pieces::seam`), and that's looked for in the video of the chunk before. One that
//! differs is drawn again whole by one page alone (`ALONE`).
//!
//! A map is never shared out: its tiles come over one line, on one allowance of Google's (#243).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex, RwLock};

use super::chunks::{Made, Pieces};
use super::prints::Known;

/// In a render's chunks: its page draws by its seeks, not its time, so one page draws all of it.
pub(super) const ALONE: &str = "alone";

/// What's being drawn: over when a frame turns out see-through, or names turn out wrong, and all of it starts again.
pub(super) struct Round {
    pub pieces: Pieces,
    pub stacked: bool,
    /// Its pictures have names that are believed.
    pub named: bool,
    pub known: RwLock<Known>,
}

#[derive(Default)]
struct State {
    round: Option<Arc<Round>>,
    /// Chunks nobody has yet.
    left: BTreeSet<u64>,
    drawing: usize,
    made: HashMap<u64, Result<Made, String>>,
    over: bool,
}

/// Who draws which chunk.
#[derive(Default)]
pub(super) struct Line {
    state: Mutex<State>,
    changed: Condvar,
    /// Encoders of the graphics card's are few, so pages whose pictures are encoded after they're drawn share one.
    pub encoder: Mutex<()>,
}

/// A chunk someone draws. Dropped without `made`, it's back in the line.
pub(super) struct Claim<'a> {
    line: &'a Line,
    pub round: Arc<Round>,
    pub index: u64,
    made: bool,
}

impl Claim<'_> {
    pub fn made(mut self, made: Result<Made, String>) {
        self.made = true;
        self.line.state.lock().made.insert(self.index, made);
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut state = self.line.state.lock();
        state.drawing -= 1;
        if !self.made {
            state.left.insert(self.index);
        }
        drop(state);
        self.line.changed.notify_all();
    }
}

impl Line {
    /// Everything of `round` is there to be drawn.
    pub fn start(&self, round: &Arc<Round>) {
        let mut state = self.state.lock();
        state.left = (0..round.pieces.count()).collect();
        state.made.clear();
        state.round = Some(Arc::clone(round));
        drop(state);
        self.changed.notify_all();
    }

    /// Nobody starts another chunk of the round; back once those being drawn are. Each ends with its page's own limits
    /// on a seek, or the render's cancel.
    pub fn end(&self) {
        let mut state = self.state.lock();
        state.round = None;
        state.left.clear();
        while state.drawing > 0 {
            self.changed.wait(&mut state);
        }
        state.made.clear();
    }

    /// No more is drawn.
    pub fn finish(&self) {
        let mut state = self.state.lock();
        state.over = true;
        state.round = None;
        state.left.clear();
        drop(state);
        self.changed.notify_all();
    }

    pub fn over(&self) -> bool {
        self.state.lock().over
    }

    /// The next chunk nobody has.
    pub fn claim(&self) -> Option<Claim<'_>> {
        let mut state = self.state.lock();
        let round = Arc::clone(state.round.as_ref()?);
        let index = state.left.pop_first()?;
        state.drawing += 1;
        Some(Claim {
            line: self,
            round,
            index,
            made: false,
        })
    }

    pub fn has_left(&self) -> bool {
        !self.state.lock().left.is_empty()
    }

    /// Whether a chunk turned out see-through in a round that was to be plain.
    pub fn see_through(&self) -> bool {
        let state = self.state.lock();
        state
            .made
            .values()
            .any(|made| matches!(made, Ok(Made::SeeThrough)))
    }

    /// What came of chunk `index`, once.
    pub fn take(&self, index: u64) -> Option<Result<Made, String>> {
        self.state.lock().made.remove(&index)
    }

    /// Until something changes here, `most` at the longest.
    pub fn wait(&self, most: Duration) {
        let mut state = self.state.lock();
        self.changed.wait_for(&mut state, most);
    }
}

/// Ends the line however its owner leaves it, so no spare is waited for that waits itself.
pub(super) struct Finish<'a>(pub &'a Line);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}
