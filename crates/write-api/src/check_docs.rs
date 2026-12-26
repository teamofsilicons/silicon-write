//! `write-api check-docs`: checks that every doc loads completely from its stored changes.
//!
//! It needs only the database, and only reads: one connection on which Postgres refuses changes, one moment of the
//! database for everything, and one doc at a time in memory. It works on older databases too, because it asks only for
//! columns that were always there. It prints numbers, and with `--list` ids; never a text or a name.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;

use anyhow::{Context, ensure};
use futures::FutureExt;
use sqlx::postgres::PgConnectOptions;
use sqlx::{ConnectOptions, Connection, Executor};
use time::OffsetDateTime;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;
use yrs::updates::decoder::Decode;
use yrs::{ReadTxn, StateVector, Transact, Update};

use crate::config::Database;
use crate::error::{ApiError, ApiResult};
use crate::rooms;

pub const USAGE: &str = "write-api check-docs [--list] [--backups TIME,TIME,...]
    checks that every doc loads completely from its stored changes, and only reads.
    It ends with 1 when it found something, and with 2 when it couldn't check. That search is behind doesn't count.
    --list: also the ids of the docs it found
    --backups: when older backups were made, in seconds since 1970. It doesn't open them. It counts the docs whose
    hidden words must be in one of them";

#[derive(Default, PartialEq, Debug)]
pub struct Asked {
    /// Whether the ids are wanted.
    list: bool,
    /// When older backups were made, in seconds since 1970.
    backups: Vec<i64>,
}

pub fn asked(mut args: impl Iterator<Item = String>) -> Result<Asked, String> {
    let mut asked = Asked::default();
    while let Some(name) = args.next() {
        match name.as_str() {
            "--list" => asked.list = true,
            "--backups" => {
                let times = args.next().ok_or("--backups needs times")?;
                asked.backups = times.split(',').map(|t| t.trim().parse::<i64>().map_err(|_| format!("{t} is not a time in seconds"))).collect::<Result<_, _>>()?;
            }
            _ => return Err(format!("there is no option {name}")),
        }
    }
    Ok(asked)
}

/// Search follows a doc within seconds. This many changes back is far more than it can be behind.
const LATELY: i64 = 500;

/// Search is written some seconds after a change, and a backup takes a moment. This many seconds around are not counted.
const AROUND: i64 = 120;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Search {
    /// Knows the text of the doc.
    Same,
    /// Knows a text the doc had a moment before, or the same words written differently.
    Behind,
    /// Knows words that the doc doesn't have, and lately didn't have either.
    MoreWords,
}

/// The stored changes of a doc that people can't see, because something they build on was never stored.
#[derive(Default, Clone, PartialEq, Debug)]
struct Hidden {
    changes: usize,
    /// When the first and the last of them were stored, and the first change after them, in seconds since 1970.
    first: Option<i64>,
    last: Option<i64>,
    next: Option<i64>,
}

impl Hidden {
    /// Search knew all hidden words from the last hidden change on, because the doc in memory still had everything. Only
    /// a change after it can have replaced them.
    fn surely_in(&self, backups: &[i64]) -> bool {
        let (Some(last), Some(next)) = (self.last, self.next) else { return false };
        backups.iter().any(|at| last + AROUND <= *at && *at <= next - AROUND)
    }
}

enum Found {
    Loaded { hidden: Option<Hidden>, history_gap: bool, search: Search },
    NotLoaded,
}

/// The words of a text, without the signs around them: how a list or a table is written has changed over time.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty())
}

/// Whether `known` has words, or more of them, that `text` doesn't have.
fn more_words(known: &str, text: &str) -> bool {
    let mut left: HashMap<&str, i64> = HashMap::new();
    for word in words(text) {
        *left.entry(word).or_default() += 1;
    }
    words(known).any(|word| {
        let left = left.entry(word).or_default();
        *left -= 1;
        *left < 0
    })
}

/// Whether the doc had exactly this text after one of its latest changes.
async fn had_lately(db: &mut sqlx::PgConnection, id: &str, known: &str) -> ApiResult<bool> {
    let updates: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("select seq, update from doc_updates where doc_id = $1 order by seq").bind(id).fetch_all(db).await?;
    let last = updates.last().map_or(0, |(seq, _)| *seq);
    let ydoc = write_doc::ydoc::new_ydoc(1);
    for (seq, update) in &updates {
        ydoc.transact_mut().apply_update(Update::decode_v1(update).map_err(ApiError::internal)?).map_err(ApiError::internal)?;
        if last - seq <= LATELY && rooms::searched_text(&write_doc::ydoc::read_doc(&ydoc)) == known {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Goes through all changes of a doc from the first one on. `seen` is what people see of each writer. Returns the changes
/// that aren't in it, and whether any change builds on something that was never stored.
async fn hidden(db: &mut sqlx::PgConnection, id: &str, seen: &StateVector) -> ApiResult<(Hidden, bool)> {
    let updates: Vec<(Vec<u8>, i64)> =
        sqlx::query_as("select update, extract(epoch from created_at)::bigint from doc_updates where doc_id = $1 order by seq").bind(id).fetch_all(db).await?;
    let ydoc = write_doc::ydoc::new_ydoc(1);
    let mut hidden = Hidden::default();
    // Since when something is missing. A later change can bring it.
    let mut since = None;
    for (update, at) in &updates {
        let update = Update::decode_v1(update).map_err(ApiError::internal)?;
        if update.insertions(true).iter().any(|(writer, parts)| parts.iter().any(|part| part.end > seen.get(writer))) {
            hidden = Hidden { changes: hidden.changes + 1, first: hidden.first.or(Some(*at)), last: Some(*at), next: None };
        } else if hidden.changes > 0 && hidden.next.is_none() {
            hidden.next = Some(*at);
        }
        ydoc.transact_mut().apply_update(update).map_err(ApiError::internal)?;
        since = if ydoc.transact().has_missing_updates() { since.or(Some(*at)) } else { None };
    }
    hidden.first = hidden.first.or(since);
    Ok((hidden, since.is_some()))
}

async fn look(db: &mut sqlx::PgConnection, id: &str) -> sqlx::Result<Found> {
    let known: String = sqlx::query_scalar("select plain_text from docs where id = $1").bind(id).fetch_one(&mut *db).await?;
    // A change that can't be read may end in a panic inside Yjs. That is one doc, not the end of the check. Nothing is
    // logged meanwhile: what an error says could contain text of the doc.
    let loading = async {
        let (ydoc, _, _) = rooms::stored(db, id).await.ok()?;
        let seen = ydoc.transact().state_vector();
        let waits = ydoc.transact().has_missing_updates();
        let (hidden, gap) = hidden(db, id, &seen).await.ok()?;
        let part_missing = waits || hidden.changes > 0;
        let text = rooms::searched_text(&write_doc::ydoc::read_doc(&ydoc));
        let search = if text == known {
            Search::Same
        } else if !more_words(&known, &text) || had_lately(db, id, &known).await.unwrap_or(false) {
            Search::Behind
        } else {
            Search::MoreWords
        };
        Some(Found::Loaded { hidden: part_missing.then_some(hidden), history_gap: gap && !part_missing, search })
    };
    let loaded = AssertUnwindSafe(loading.with_subscriber(NoSubscriber::default())).catch_unwind().await;
    // Was it the doc, or the database? After an error this transaction answers nothing any more.
    db.execute("select 1").await?;
    Ok(loaded.ok().flatten().unwrap_or(Found::NotLoaded))
}

/// Checks all docs and prints the result. False when something was found.
pub async fn run(database: &Database, Asked { list, backups }: &Asked) -> anyhow::Result<bool> {
    let options: PgConnectOptions = database.url.parse().context("WRITE_DATABASE_URL")?;
    let mut db = options.options([("default_transaction_read_only", "on")]).connect().await?;
    db.execute("begin isolation level repeatable read read only").await?;
    let docs: Vec<String> = sqlx::query_scalar("select id from docs order by id").fetch_all(&mut db).await?;
    // A wrong address must not look like a good result.
    ensure!(!docs.is_empty(), "this database has no docs. Is WRITE_DATABASE_URL the right one?");
    // What a panic says could contain text of a doc.
    std::panic::set_hook(Box::new(|_| {}));
    let (mut missing, mut words, mut both, mut behind, mut not_loaded) = (0, 0, 0, 0, 0);
    let (mut changes, mut gaps, mut older, mut nowhere, mut no_words) = (0, 0, 0, 0, 0);
    let mut days: Vec<i64> = vec![];
    let mut ids = vec![];
    for id in &docs {
        let found = look(&mut db, id).await?;
        if let Found::Loaded { hidden: Some(hidden), search, .. } = &found {
            changes += hidden.changes;
            days.extend(hidden.first);
            match search {
                Search::MoreWords => {} // counted as `both`
                _ if hidden.next.is_none() => no_words += 1,
                _ if hidden.surely_in(backups) => older += 1,
                _ => nowhere += 1,
            }
        }
        let what = match found {
            Found::Loaded { hidden: None, history_gap, search } => {
                gaps += usize::from(history_gap);
                match search {
                    Search::Same => continue,
                    Search::Behind => (&mut behind, "search is behind"),
                    Search::MoreWords => (&mut words, "search has words the doc doesn't have"),
                }
            }
            Found::Loaded { search: Search::MoreWords, .. } => (&mut both, "both"),
            Found::Loaded { .. } => (&mut missing, "a part is missing"),
            Found::NotLoaded => (&mut not_loaded, "can't be loaded"),
        };
        *what.0 += 1;
        ids.push((id, what.1));
    }
    db.execute("rollback").await?;
    db.close().await?;
    println!("docs checked: {}", docs.len());
    println!("a part is missing: {missing}");
    println!("search has words the doc doesn't have: {words}");
    println!("both: {both}");
    println!("search is behind: {behind}");
    println!("can't be loaded: {not_loaded}");
    println!("stored changes that people can't see: {changes}");
    println!("complete, but the history has a gap: {gaps}");
    println!("older backups by their time: {}", backups.len());
    println!("a part is missing, an older backup must have its words: {older}");
    println!("a part is missing, maybe no backup has its words: {nowhere}");
    println!("a part is missing, but no words: {no_words}");
    let day = |at: Option<&i64>| at.and_then(|at| OffsetDateTime::from_unix_timestamp(*at).ok()).map(|at| at.date().to_string());
    if let (Some(first), Some(last)) = (day(days.iter().min()), day(days.iter().max())) {
        println!("a part is missing since: {first} in the first doc, {last} in the last");
    }
    if words > 0 {
        println!("Words that only search has are a hint and no proof: an earlier version may have written its text differently.");
    }
    if behind > 0 {
        println!("Where search is behind, everything is stored. The next change of the doc brings search up to date.");
    }
    if *list {
        for (id, what) in &ids {
            println!("{id} {what}");
        }
    }
    Ok(missing + words + both + not_loaded == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_words_that_search_has_and_the_doc_does_not_count() {
        assert!(!more_words("one two", "one two three"));
        assert!(!more_words("two  one\n", "one two"));
        assert!(more_words("one two three", "one two"));
        assert!(more_words("one one", "one"));
        assert!(!more_words("", "one"));
        assert!(!more_words("- one | two", "* one\ntwo"));
    }

    #[test]
    fn only_the_known_options() {
        let asked = |args: &[&str]| asked(args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>().into_iter());
        assert_eq!(asked(&[]), Ok(Asked::default()));
        assert_eq!(asked(&["--list", "--backups", "1,20"]), Ok(Asked { list: true, backups: vec![1, 20] }));
        for wrong in [&["--text"][..], &["--backups"], &["--backups", "yesterday"], &["--backups", ""]] {
            assert!(asked(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_backup_counts_only_between_the_last_hidden_change_and_the_next_one() {
        let hidden = Hidden { changes: 2, first: Some(1_000), last: Some(2_000), next: Some(3_000) };
        assert!(hidden.surely_in(&[500, 2_500]));
        for other in [&[][..], &[1_500], &[2_001], &[2_999], &[3_500]] {
            assert!(!hidden.surely_in(other), "{other:?}");
        }
        assert!(!Hidden { next: None, ..hidden }.surely_in(&[2_500]));
    }
}
