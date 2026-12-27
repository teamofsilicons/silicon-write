//! What happened to a doc, for whoever follows it, readable on every copy and after a restart.
//!
//! Changes to the text are read from `doc_updates`, everything else from `doc_events`. Each list has its own numbers
//! without gaps, given out while the doc's row is locked, so whoever sees a number has every one before it. A cursor
//! names the doc and holds the last number of both lists. That makes the order in which the two are mixed unimportant:
//! nothing is skipped and nothing is repeated, whichever copy reads on.

use std::cmp::Reverse;

use serde_json::{Value, json};
use sqlx::PgConnection;
use time::OffsetDateTime;

/// How far back a cursor may be in `doc_events`. Older rows are deleted.
pub const WINDOW: i64 = 1024;
/// The same for the changes of the text. Those are kept anyway, and after an outage many of them come at once.
pub const TEXT_WINDOW: i64 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// The last change to the text.
    pub seq: i64,
    /// The last of everything else.
    pub other: i64,
}

impl Position {
    pub fn cursor(self, doc_id: &str) -> String {
        format!("{doc_id}.{}:{}", self.seq, self.other)
    }

    /// Reads a cursor of this doc. One of another doc, or from before cursors were stored, can't be carried on.
    pub fn parse(cursor: &str, doc_id: &str) -> Result<Position, &'static str> {
        let (room, other) = cursor.rsplit_once(':').ok_or("invalid_cursor")?;
        let other: u32 = other.parse().map_err(|_| "invalid_cursor")?;
        let seq = room
            .strip_prefix(doc_id)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|seq| seq.parse::<u32>().ok())
            .ok_or("room_recreated")?;
        Ok(Position { seq: seq.into(), other: other.into() })
    }

    /// Whether everything after this position is still there, when the doc is at `now`. `Ok(true)` means there is
    /// something to read.
    pub fn behind(self, now: Position) -> Result<bool, &'static str> {
        if self.seq > now.seq || self.other > now.other {
            return Err("cursor_ahead");
        }
        if now.seq - self.seq > TEXT_WINDOW || now.other - self.other > WINDOW {
            return Err("cursor_expired");
        }
        Ok(self != now)
    }
}

type Row = (i64, OffsetDateTime, Value);

/// Both lists after `from`, oldest first, each event with the cursor that carries on after it.
fn merge(doc_id: &str, from: Position, text: Vec<Row>, others: Vec<Row>) -> Vec<Value> {
    let (mut text, mut others) = (text, others);
    text.sort_by_key(|row| Reverse(row.0));
    others.sort_by_key(|row| Reverse(row.0));
    let mut at = from;
    let mut events = Vec::with_capacity(text.len() + others.len());
    loop {
        let text_next = match (text.last(), others.last()) {
            (Some(t), Some(o)) => t.1 <= o.1,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => return events,
        };
        let (n, when, mut event) = if text_next { text.pop() } else { others.pop() }.unwrap();
        if text_next { at.seq = n } else { at.other = n }
        event["cursor"] = json!(at.cursor(doc_id));
        event["at"] = json!(when.format(&time::format_description::well_known::Rfc3339).unwrap_or_default());
        events.push(event);
    }
}

/// Everything after `from` up to `now`. `Err` when some of it is gone already.
pub async fn between(db: &mut PgConnection, doc_id: &str, from: Position, now: Position) -> sqlx::Result<Result<Vec<Value>, &'static str>> {
    let text: Vec<(i64, String, String, OffsetDateTime)> = if now.seq > from.seq {
        sqlx::query_as("select seq, origin, author_uuid, created_at from doc_updates where doc_id = $1 and seq > $2 and seq <= $3")
            .bind(doc_id)
            .bind(from.seq)
            .bind(now.seq)
            .fetch_all(&mut *db)
            .await?
    } else {
        vec![]
    };
    let others = others(db, doc_id, from.other, now.other).await?;
    if text.len() as i64 != now.seq - from.seq || others.len() as i64 != now.other - from.other {
        return Ok(Err("cursor_expired"));
    }
    let text = text
        .into_iter()
        .map(|(seq, origin, author, at)| (seq, at, json!({"type":"document", "seq":seq, "origin":origin, "author_uuid":author})))
        .collect();
    Ok(Ok(merge(doc_id, from, text, others)))
}

/// The rows of `doc_events` after `from`, up to `to`.
pub async fn others(db: &mut PgConnection, doc_id: &str, from: i64, to: i64) -> sqlx::Result<Vec<Row>> {
    if to <= from {
        return Ok(vec![]);
    }
    sqlx::query_as("select n, at, event from doc_events where doc_id = $1 and n > $2 and n <= $3 order by n")
        .bind(doc_id)
        .bind(from)
        .bind(to)
        .fetch_all(db)
        .await
}

/// Adds an event. In a transaction it comes last: it locks the doc's row until the transaction ends.
pub async fn record(db: &mut PgConnection, doc_id: &str, event: &Value) -> sqlx::Result<()> {
    sqlx::query(
        "with next as (update docs set event_seq = event_seq + 1 where id = $1 returning event_seq as n),
              gone as (delete from doc_events e using next where e.doc_id = $1 and e.n <= next.n - $3)
         insert into doc_events (doc_id, n, event) select $1, n, $2 from next",
    )
    .bind(doc_id)
    .bind(event)
    .bind(WINDOW)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "d_one";

    fn at(seq: i64, other: i64) -> Position {
        Position { seq, other }
    }

    fn row(n: i64, second: i64, kind: &str) -> Row {
        (n, OffsetDateTime::from_unix_timestamp(second).unwrap(), json!({"type": kind}))
    }

    #[test]
    fn resumes_document_and_comment_events_in_one_order_without_repeating_cursor() {
        let from = at(3, 7);
        let all = merge(DOC, from, vec![row(4, 10, "document"), row(5, 30, "document")], vec![row(8, 20, "comments")]);
        let kinds: Vec<_> = all.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["document", "comments", "document"]);
        let cursors: Vec<_> = all.iter().map(|e| Position::parse(e["cursor"].as_str().unwrap(), DOC).unwrap()).collect();
        assert_eq!(cursors, [at(4, 7), at(4, 8), at(5, 8)]);
        assert_eq!(cursors[2].behind(at(5, 8)), Ok(false));
    }

    /// Two copies may mix the same two lists differently (a row's time is when its transaction began). Changing to
    /// the other copy anywhere in between still gives every event exactly once.
    #[test]
    fn carrying_on_after_any_event_gives_the_rest_exactly_once() {
        let text: Vec<Row> = (1..=6).map(|n| row(n, 100 - n % 3, "document")).collect();
        let others: Vec<Row> = (1..=5).map(|n| row(n, 99 + n % 2, "comments")).collect();
        let all = merge(DOC, at(0, 0), text.clone(), others.clone());
        assert_eq!(all.len(), 11);
        for taken in 0..=all.len() {
            let from = if taken == 0 { at(0, 0) } else { Position::parse(all[taken - 1]["cursor"].as_str().unwrap(), DOC).unwrap() };
            let rest = merge(
                DOC,
                from,
                text.iter().filter(|r| r.0 > from.seq).cloned().collect(),
                others.iter().filter(|r| r.0 > from.other).cloned().collect(),
            );
            assert_eq!(rest.len(), all.len() - taken);
            assert_eq!(rest.last().map(|e| e["cursor"].clone()), all.last().map(|e| e["cursor"].clone()).filter(|_| taken < all.len()));
        }
    }

    #[test]
    fn overflow_requires_reset_but_last_retained_boundary_can_resume() {
        assert_eq!(at(0, 0).behind(at(TEXT_WINDOW, WINDOW)), Ok(true));
        assert_eq!(at(0, 0).behind(at(TEXT_WINDOW + 1, 0)), Err("cursor_expired"));
        assert_eq!(at(0, 0).behind(at(0, WINDOW + 1)), Err("cursor_expired"));
    }

    #[test]
    fn different_doc_older_kind_future_and_invalid_cursors_never_silently_resume() {
        let cursor = at(4, 2).cursor(DOC);
        assert_eq!(Position::parse(&cursor, DOC), Ok(at(4, 2)));
        for other in [at(4, 2).cursor("d_two"), at(4, 2).cursor("d_on"), at(4, 2).cursor("d_onee"), "e_abcdefgh:12".into(), "expired-room:10".into(), format!("{DOC}.x:1"), format!("{DOC}.-1:1")] {
            assert_eq!(Position::parse(&other, DOC), Err("room_recreated"), "{other}");
        }
        assert_eq!(at(5, 2).behind(at(4, 2)), Err("cursor_ahead"));
        assert_eq!(at(4, 3).behind(at(4, 2)), Err("cursor_ahead"));
        for bad in ["", "anything", "e:wrong", "e:-1"] {
            assert_eq!(Position::parse(bad, DOC), Err("invalid_cursor"));
        }
    }
}
