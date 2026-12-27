//! Follow-ups for conversations whose turns live in team documents or script jobs.
//! A chat keeps only the request and uploaded references. Claim before dispatch:
//! after a crash a request with an unknown outcome needs a person's decision.
//! No credentials, binary files or permissions are saved with it.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::http::error::{bad, ApiResult};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct File {
    pub name: String,
    pub kind: String,
    pub size: u64,
    pub landed: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct Message {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub files: Vec<File>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<Value>,
    #[serde(default)]
    pub sending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub(crate) enum Action {
    Add { message: Message },
    Cancel { id: String },
    Steer { id: String },
    Retry { id: String },
}

#[derive(Default, Deserialize, Serialize, PartialEq, Clone)]
pub(crate) struct Queue {
    pub pending: Vec<Message>,
    // A lost response can arrive again once the message is already out of the queue.
    recent: Vec<String>,
}

impl Queue {
    pub fn recover(&mut self) {
        if let Some(first) = self.pending.first_mut().filter(|m| m.sending) {
            first.sending = false;
            first.failure =
                Some("Edit restarted while sending. Check the chat before retrying.".into());
        }
    }

    pub fn ready(&self) -> bool {
        self.pending
            .first()
            .is_some_and(|m| !m.sending && m.failure.is_none())
    }

    fn remove(&mut self, at: usize) {
        self.recent.push(self.pending.remove(at).id);
        self.recent.drain(..self.recent.len().saturating_sub(64));
    }

    /// Returns whether to interrupt the current turn after the new order is saved.
    pub fn apply(&mut self, action: Action) -> ApiResult<bool> {
        let id = match &action {
            Action::Add { message } => &message.id,
            Action::Cancel { id } | Action::Retry { id } | Action::Steer { id } => id,
        };
        let at = self.pending.iter().position(|m| &m.id == id);
        if let Action::Add { mut message } = action {
            if at.is_some() || self.recent.contains(&message.id) {
                return Ok(false);
            }
            if message.id.len() != 24 || !message.id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad("Missing message id."));
            }
            if message.text.trim().is_empty() && message.files.is_empty() {
                return Err(bad("Write a message first."));
            }
            message.sending = false;
            message.failure = None;
            self.pending.push(message);
            return Ok(false);
        }
        let at = at.ok_or_else(|| bad("That message has already left the queue."))?;
        if self.pending.get(at).is_some_and(|m| m.sending) {
            return Err(bad("That message is already starting."));
        }
        match action {
            Action::Steer { .. } => {
                if self.pending.first().is_some_and(|m| m.sending) {
                    return Err(bad("A message is already starting. Steer once it starts."));
                }
                let mut next = self.pending.remove(at);
                next.failure = None;
                self.pending.insert(0, next);
                return Ok(true);
            }
            Action::Retry { .. } => {
                if let Some(item) = self.pending.get_mut(at) {
                    item.failure = None;
                }
            }
            Action::Cancel { .. } => self.remove(at),
            Action::Add { .. } => {}
        }
        Ok(false)
    }

    pub fn claim(&mut self) -> Option<Message> {
        if !self.ready() {
            return None;
        }
        let first = self.pending.first_mut()?;
        first.sending = true;
        Some(first.clone())
    }

    pub fn settle(&mut self, id: &str, failure: Option<String>) {
        let Some(first) = self.pending.first_mut().filter(|m| m.sending && m.id == id) else {
            return;
        };
        if failure.is_some() {
            first.sending = false;
            first.failure = failure;
        } else {
            self.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(n: u8) -> Action {
        Action::Add {
            message: Message {
                id: format!("{n:024x}"),
                text: "again".into(),
                files: vec![],
                focus: Some(serde_json::json!({"selected":["a"]})),
                version: Some("v2".into()),
                sending: false,
                failure: None,
            },
        }
    }

    #[test]
    fn steering_preserves_context_and_a_repeat_or_late_reply_never_sends_twice() {
        let mut q = Queue::default();
        q.apply(add(1)).unwrap();
        q.apply(add(2)).unwrap();
        q.apply(add(2)).unwrap();
        let id = format!("{:024x}", 2);
        assert!(q.apply(Action::Steer { id: id.clone() }).unwrap());
        let first = q.claim().unwrap();
        assert_eq!(first.id, id);
        assert_eq!(first.version.as_deref(), Some("v2"));
        assert_eq!(first.focus.unwrap()["selected"][0], "a");
        assert!(q.apply(Action::Cancel { id: id.clone() }).is_err());
        assert!(q.claim().is_none());
        q.settle(&id, None);
        q.apply(add(2)).unwrap();
        let next = q.claim().unwrap();
        q.settle(&id, None);
        assert!(q.claim().is_none());
        q.settle(&next.id, None);
        assert!(q.pending.is_empty());
    }

    #[test]
    fn an_interrupted_or_refused_delivery_holds_its_place_for_retry_or_removal() {
        let mut q = Queue::default();
        q.apply(add(1)).unwrap();
        q.apply(add(2)).unwrap();
        let id = q.claim().unwrap().id;
        let mut q: Queue = serde_json::from_slice(&serde_json::to_vec(&q).unwrap()).unwrap();
        q.recover();
        assert!(!q.ready());
        q.apply(Action::Retry { id: id.clone() }).unwrap();
        assert_eq!(q.claim().unwrap().id, id);
        q.settle(&id, Some("offline".into()));
        assert!(q.claim().is_none());
        q.apply(Action::Cancel { id: id.clone() }).unwrap();
        q.apply(add(1)).unwrap();
        assert_ne!(q.claim().unwrap().id, id);
        assert_eq!(q.pending.len(), 1);
    }
}
