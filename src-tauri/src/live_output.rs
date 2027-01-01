//! Output that was shown but is not saved yet.
//!
//! Sessions emit their output every few milliseconds and save it about once a
//! second, so a reader that joins in between finds the database behind what
//! everyone else has seen. Each session keeps the difference here. Emitting,
//! saving and [`LiveOutput::snapshot`] exclude each other, which makes a
//! snapshot line up exactly with both the events and the queued writes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::stream::{push_coalesced, OutputItem};

type Unsaved = HashMap<String, Vec<(u64, Vec<OutputItem>)>>;

#[derive(Default)]
struct Inner {
    last_writer: u64,
    unsaved: Unsaved,
}

#[derive(Clone, Default)]
pub struct LiveOutput {
    inner: Arc<Mutex<Inner>>,
}

impl LiveOutput {
    /// For whatever produces a session's output. What it has not saved by the
    /// time it is dropped is forgotten.
    pub fn writer(&self, session_id: &str) -> LiveWriter {
        let mut inner = self.lock();
        inner.last_writer += 1;
        LiveWriter {
            all: self.clone(),
            id: inner.last_writer,
            session_id: session_id.to_string(),
            empty: true,
        }
    }

    /// The session's unsaved output, and whatever `in_step` returns. Nothing is
    /// emitted or saved while it runs, so it can mark this point in both.
    pub fn snapshot<T>(&self, session_id: &str, in_step: impl FnOnce() -> T) -> (Vec<OutputItem>, T) {
        let inner = self.lock();
        let marked = in_step();
        let unsaved = inner.unsaved.get(session_id).into_iter().flatten();
        (unsaved.flat_map(|(_, items)| items.clone()).collect(), marked)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct LiveWriter {
    all: LiveOutput,
    id: u64,
    session_id: String,
    empty: bool,
}

impl LiveWriter {
    /// Whether everything emitted so far is saved.
    pub fn is_empty(&self) -> bool {
        self.empty
    }

    /// Show `items` with `send`, and keep them until [`Self::save`].
    pub fn emit(&mut self, items: Vec<OutputItem>, send: impl FnOnce(Vec<OutputItem>)) {
        if items.is_empty() {
            return;
        }
        let mut inner = self.all.lock();
        let tails = inner.unsaved.entry(self.session_id.clone()).or_default();
        let at = match tails.iter().position(|(id, _)| *id == self.id) {
            Some(at) => at,
            None => {
                tails.push((self.id, Vec::new()));
                tails.len() - 1
            }
        };
        for item in &items {
            push_coalesced(&mut tails[at].1, item.clone());
        }
        send(items);
        self.empty = false;
    }

    /// Hand everything emitted since the last time to `write`, which queues it
    /// for the database.
    pub fn save(&mut self, write: impl FnOnce(Vec<OutputItem>)) {
        if self.empty {
            return;
        }
        let all = self.all.clone();
        let mut inner = all.lock();
        write(self.take(&mut inner.unsaved));
    }

    fn take(&mut self, unsaved: &mut Unsaved) -> Vec<OutputItem> {
        self.empty = true;
        let Some(tails) = unsaved.get_mut(&self.session_id) else {
            return Vec::new();
        };
        let mine = tails.iter().position(|(id, _)| *id == self.id);
        let items = mine.map(|at| tails.remove(at).1).unwrap_or_default();
        if tails.is_empty() {
            unsaved.remove(&self.session_id);
        }
        items
    }
}

impl Drop for LiveWriter {
    fn drop(&mut self) {
        self.save(drop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> OutputItem {
        OutputItem::Text { text: text.into() }
    }

    fn unsaved(live: &LiveOutput, session_id: &str) -> serde_json::Value {
        serde_json::to_value(live.snapshot(session_id, || ()).0).unwrap()
    }

    #[test]
    fn output_is_unsaved_from_when_it_is_shown_until_it_is_written() {
        let live = LiveOutput::default();
        let mut writer = live.writer("s1");
        let mut shown = 0;
        writer.emit(vec![text("Hel")], |items| shown += items.len());
        writer.emit(vec![text("lo")], |items| shown += items.len());
        assert_eq!(shown, 2);
        assert!(!writer.is_empty());
        assert_eq!(unsaved(&live, "s1"), serde_json::json!([{ "kind": "text", "text": "Hello" }]));
        assert_eq!(unsaved(&live, "s2"), serde_json::json!([]));

        let mut written = Vec::new();
        writer.save(|items| written = items);
        assert_eq!(serde_json::to_value(written).unwrap()[0]["text"], "Hello");
        assert!(writer.is_empty());
        assert_eq!(unsaved(&live, "s1"), serde_json::json!([]));
        writer.save(|_| panic!("there is nothing left to write"));
    }

    #[test]
    fn a_writer_that_goes_away_takes_only_its_own_output_with_it() {
        let live = LiveOutput::default();
        let mut old = live.writer("s1");
        let mut new = live.writer("s1");
        old.emit(vec![text("old")], drop);
        new.emit(vec![text("new")], drop);
        drop(old);
        assert_eq!(unsaved(&live, "s1"), serde_json::json!([{ "kind": "text", "text": "new" }]));
        drop(new);
        assert!(live.lock().unsaved.is_empty());
    }
}
