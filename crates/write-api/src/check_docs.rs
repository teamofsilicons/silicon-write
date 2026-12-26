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
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;
use yrs::updates::decoder::Decode;
use yrs::{ReadTxn, Transact, Update};

use crate::config::Database;
use crate::error::{ApiError, ApiResult};
use crate::rooms;

pub const USAGE: &str = "write-api check-docs [--list]
    checks that every doc loads completely from its stored changes, and only reads.
    It ends with 1 when it found something, and with 2 when it couldn't check. That search is behind doesn't count.
    --list: also the ids of the docs it found";

/// Whether the ids are wanted.
pub fn asked(args: impl Iterator<Item = String>) -> Result<bool, String> {
    let mut list = false;
    for name in args {
        match name.as_str() {
            "--list" => list = true,
            _ => return Err(format!("there is no option {name}")),
        }
    }
    Ok(list)
}

/// Search follows a doc within seconds. This many changes back is far more than it can be behind.
const LATELY: i64 = 500;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Search {
    /// Knows the text of the doc.
    Same,
    /// Knows a text the doc had a moment before, or the same words written differently.
    Behind,
    /// Knows words that the doc doesn't have, and lately didn't have either.
    MoreWords,
}

enum Found {
    Loaded { part_missing: bool, search: Search },
    NotLoaded,
}

/// Whether `known` has words, or more of them, that `text` doesn't have.
fn more_words(known: &str, text: &str) -> bool {
    let mut left: HashMap<&str, i64> = HashMap::new();
    for word in text.split_whitespace() {
        *left.entry(word).or_default() += 1;
    }
    known.split_whitespace().any(|word| {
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

async fn look(db: &mut sqlx::PgConnection, id: &str) -> sqlx::Result<Found> {
    let known: String = sqlx::query_scalar("select plain_text from docs where id = $1").bind(id).fetch_one(&mut *db).await?;
    // A change that can't be read may end in a panic inside Yjs. That is one doc, not the end of the check. Nothing is
    // logged meanwhile: what an error says could contain text of the doc.
    let loading = async {
        let (ydoc, _, _) = rooms::stored(db, id).await.ok()?;
        let part_missing = ydoc.transact().has_missing_updates();
        let text = rooms::searched_text(&write_doc::ydoc::read_doc(&ydoc));
        let search = if text == known {
            Search::Same
        } else if !more_words(&known, &text) || had_lately(db, id, &known).await.unwrap_or(false) {
            Search::Behind
        } else {
            Search::MoreWords
        };
        Some(Found::Loaded { part_missing, search })
    };
    let loaded = AssertUnwindSafe(loading.with_subscriber(NoSubscriber::default())).catch_unwind().await;
    // Was it the doc, or the database? After an error this transaction answers nothing any more.
    db.execute("select 1").await?;
    Ok(loaded.ok().flatten().unwrap_or(Found::NotLoaded))
}

/// Checks all docs and prints the result. False when something was found.
pub async fn run(database: &Database, list: bool) -> anyhow::Result<bool> {
    let options: PgConnectOptions = database.url.parse().context("WRITE_DATABASE_URL")?;
    let mut db = options.options([("default_transaction_read_only", "on")]).connect().await?;
    db.execute("begin isolation level repeatable read read only").await?;
    let docs: Vec<String> = sqlx::query_scalar("select id from docs order by id").fetch_all(&mut db).await?;
    // A wrong address must not look like a good result.
    ensure!(!docs.is_empty(), "this database has no docs. Is WRITE_DATABASE_URL the right one?");
    // What a panic says could contain text of a doc.
    std::panic::set_hook(Box::new(|_| {}));
    let (mut missing, mut words, mut both, mut behind, mut not_loaded) = (0, 0, 0, 0, 0);
    let mut ids = vec![];
    for id in &docs {
        let what = match look(&mut db, id).await? {
            Found::Loaded { part_missing: false, search: Search::Same } => continue,
            Found::Loaded { part_missing: false, search: Search::Behind } => (&mut behind, "search is behind"),
            Found::Loaded { part_missing: false, search: Search::MoreWords } => (&mut words, "search has words the doc doesn't have"),
            Found::Loaded { part_missing: true, search: Search::MoreWords } => (&mut both, "both"),
            Found::Loaded { part_missing: true, .. } => (&mut missing, "a part is missing"),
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
    if words > 0 {
        println!("Words that only search has are a hint and no proof: an earlier version may have written its text differently.");
    }
    if behind > 0 {
        println!("Where search is behind, everything is stored. The next change of the doc brings search up to date.");
    }
    if list {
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
    }

    #[test]
    fn list_is_the_only_option() {
        assert_eq!(asked([].into_iter()), Ok(false));
        assert_eq!(asked(["--list".to_owned()].into_iter()), Ok(true));
        assert!(asked(["--text".to_owned()].into_iter()).is_err());
    }
}
