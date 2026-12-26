//! A change that Postgres hasn't taken yet. It is made on a copy of the doc, so that nothing has to be undone when the
//! database refuses it: the doc in memory moves on only after the commit.

use std::sync::{Arc, Mutex};

use write_doc::ydoc;
use yrs::updates::decoder::Decode;
use yrs::{ReadTxn, StateVector, Transact, Update};

use super::Origin;
use crate::error::{ApiError, ApiResult};

/// A checkpoint is stored by whichever copy writes a number that passes a multiple of this.
const CHECKPOINT_EVERY: i64 = 200;

/// One row for `doc_updates`.
pub(super) struct Row {
    pub seq: i64,
    pub origin: Origin,
    pub update: Vec<u8>,
}

pub(super) struct Draft {
    pub doc: yrs::Doc,
    captured: Arc<Mutex<Vec<Vec<u8>>>>,
    /// The number the change starts from.
    from: i64,
    pub rows: Vec<Row>,
    /// Yjs client numbers that become this author's.
    pub claims: Vec<u64>,
}

impl Draft {
    /// `state` is the whole doc as it is at `seq`.
    pub fn new(state: &[u8], seq: i64) -> ApiResult<Draft> {
        let doc = ydoc::new_ydoc(1);
        doc.transact_mut()
            .apply_update(Update::decode_v1(state).map_err(ApiError::internal)?)
            .map_err(ApiError::internal)?;
        let captured = Arc::new(Mutex::new(vec![]));
        let sink = captured.clone();
        doc.observe_update_v1("store", move |_: &yrs::TransactionMut, e: &yrs::UpdateEvent| {
            sink.lock().unwrap().push(e.update.clone());
        })
        .map_err(ApiError::internal)?;
        Ok(Draft { doc, captured, from: seq, rows: vec![], claims: vec![] })
    }

    /// Merges an update in. What it really changed becomes the next row; an update with nothing new adds none.
    pub fn merge(&mut self, update: &[u8], origin: Origin) -> ApiResult<()> {
        self.merge_all(&[update], origin)
    }

    /// Merges updates in that came one after the other, as one row.
    pub fn merge_all(&mut self, updates: &[impl AsRef<[u8]>], origin: Origin) -> ApiResult<()> {
        {
            let mut txn = self.doc.transact_mut();
            for update in updates {
                txn.apply_update(Update::decode_v1(update.as_ref()).map_err(ApiError::internal)?).map_err(ApiError::internal)?;
            }
        }
        for update in std::mem::take(&mut *self.captured.lock().unwrap()) {
            let seq = self.seq() + 1;
            self.rows.push(Row { seq, origin, update });
        }
        Ok(())
    }

    /// The doc's number after this change.
    pub fn seq(&self) -> i64 {
        self.rows.last().map_or(self.from, |row| row.seq)
    }

    pub fn state(&self) -> Vec<u8> {
        self.doc.transact().encode_state_as_update_v1(&StateVector::default())
    }

    /// Whether this change is the one that brings a checkpoint along. It depends on the numbers only, so the copies
    /// don't each store their own.
    pub fn wants_checkpoint(&self) -> bool {
        self.seq() / CHECKPOINT_EVERY > self.from / CHECKPOINT_EVERY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::{Text, WriteTxn};

    fn typed(client: u64, base: &[u8], text: &str) -> Vec<u8> {
        let doc = ydoc::new_ydoc(client);
        doc.transact_mut().apply_update(Update::decode_v1(base).unwrap()).unwrap();
        let before = doc.transact().state_vector();
        {
            let mut txn = doc.transact_mut();
            let shared = txn.get_or_insert_text("t");
            shared.push(&mut txn, text);
        }
        doc.transact().encode_state_as_update_v1(&before)
    }

    fn empty() -> Vec<u8> {
        ydoc::new_ydoc(9).transact().encode_state_as_update_v1(&StateVector::default())
    }

    fn text(doc: &yrs::Doc) -> String {
        use yrs::GetString;
        let shared = doc.get_or_insert_text("t");
        shared.get_string(&doc.transact())
    }

    #[test]
    fn rows_follow_the_doc_without_a_gap_and_rebuild_it() {
        let mut draft = Draft::new(&empty(), 41).unwrap();
        assert_eq!(draft.seq(), 41);
        draft.merge(&typed(5, &draft.state(), "one "), Origin::Live).unwrap();
        draft.merge(&typed(6, &draft.state(), "two "), Origin::Suggestion).unwrap();
        assert_eq!(draft.rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [42, 43]);
        assert_eq!(draft.seq(), 43);
        let again = ydoc::new_ydoc(1);
        for row in &draft.rows {
            again.transact_mut().apply_update(Update::decode_v1(&row.update).unwrap()).unwrap();
        }
        assert_eq!(text(&again), "one two ");
        assert_eq!(text(&again), text(&draft.doc));
    }

    /// Letters that waited together are one row, and it holds all of them.
    #[test]
    fn updates_that_waited_together_become_one_row() {
        let author = ydoc::new_ydoc(5);
        let shared = author.get_or_insert_text("t");
        let sent = Arc::new(Mutex::new(vec![]));
        let sink = sent.clone();
        author.observe_update_v1("test", move |_: &yrs::TransactionMut, e: &yrs::UpdateEvent| sink.lock().unwrap().push(e.update.clone())).unwrap();
        for letter in ["o", "n", "e", " ", "t", "w", "o"] {
            shared.push(&mut author.transact_mut(), letter);
        }
        shared.remove_range(&mut author.transact_mut(), 0, 2);
        let sent = sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 8);
        let mut draft = Draft::new(&empty(), 7).unwrap();
        draft.merge_all(&sent, Origin::Live).unwrap();
        assert_eq!(draft.rows.len(), 1);
        assert_eq!(draft.seq(), 8);
        let again = ydoc::new_ydoc(1);
        again.transact_mut().apply_update(Update::decode_v1(&draft.rows[0].update).unwrap()).unwrap();
        assert_eq!(text(&again), "e two");
        // Sent again after a lost connection, partly new.
        let mut next = Draft::new(&draft.state(), draft.seq()).unwrap();
        next.merge_all(&sent[3..], Origin::Live).unwrap();
        assert!(next.rows.is_empty());
    }

    /// Browsers send again what they aren't sure about. Only what is new may be stored.
    #[test]
    fn an_update_sent_twice_is_stored_once() {
        let mut draft = Draft::new(&empty(), 0).unwrap();
        let update = typed(5, &empty(), "hello");
        draft.merge(&update, Origin::Live).unwrap();
        draft.merge(&update, Origin::Live).unwrap();
        assert_eq!(draft.rows.len(), 1);
        let mut next = Draft::new(&draft.state(), draft.seq()).unwrap();
        next.merge(&update, Origin::Live).unwrap();
        assert!(next.rows.is_empty());
        assert_eq!(text(&next.doc), "hello");
    }

    #[test]
    fn exactly_one_change_brings_the_checkpoint() {
        let base = empty();
        let made = |from: i64, changes: usize| {
            let mut draft = Draft::new(&base, from).unwrap();
            for client in 0..changes {
                draft.merge(&typed(10 + client as u64, &draft.state(), "x"), Origin::Live).unwrap();
            }
            draft.wants_checkpoint()
        };
        assert!(!made(198, 1));
        assert!(made(199, 1));
        assert!(!made(200, 1));
        assert!(made(198, 3));
        assert!(!made(0, 3));
    }
}
