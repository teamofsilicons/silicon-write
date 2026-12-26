//! `write-api move-data --from <folder>`: copies uploaded files from the old server's folder into the bucket.
//!
//! The old folder and the database are only read. Every file with a row in `assets` is copied under the
//! same name, so no row has to change. Nothing in the bucket is ever replaced: a file that is there already
//! must have the same content, or the command stops. That makes it safe to run again, after a stop or with
//! newer data. At the end every copy is read back and compared with the old file.
//!
//! It only says that all is well when the numbers fit too: a wrong database names no files, or not the ones in
//! the folder. Files in the bucket that no row names (their doc was deleted for good after an earlier copy)
//! are counted and left where they are.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, bail, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::config::Database;
use crate::files::{Files, names_in, plain};

pub const USAGE: &str = "write-api move-data --from <folder> [--known-missing <number>] [--known-extra <number>]
    copies the uploaded files of an old server into the bucket and compares them.
    --known-missing: how many files have a row and are known to be gone from the old folder
    --known-extra: how many files in the old folder are known to have no row";

/// Files copied at the same time.
const AT_ONCE: usize = 8;

pub struct Asked {
    from: PathBuf,
    known_missing: usize,
    known_extra: usize,
}

impl Asked {
    pub fn from_args(mut args: impl Iterator<Item = String>) -> Result<Asked, String> {
        let (mut from, mut known_missing, mut known_extra) = (None, 0, 0);
        while let Some(name) = args.next() {
            let value = args.next().ok_or_else(|| format!("{name} needs a value"))?;
            let number = || value.parse().map_err(|_| format!("{value} isn't a number"));
            match name.as_str() {
                "--from" => from = Some(PathBuf::from(value)),
                "--known-missing" => known_missing = number()?,
                "--known-extra" => known_extra = number()?,
                _ => return Err(format!("there is no option {name}")),
            }
        }
        Ok(Asked { from: from.ok_or("--from is missing")?, known_missing, known_extra })
    }
}

#[derive(sqlx::FromRow)]
struct Asset {
    path: String,
    content_type: String,
    size: i64,
}

fn sum(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub async fn run(asked: Asked, database: &Database, files: &Files) -> anyhow::Result<()> {
    ensure!(matches!(files, Files::Bucket { .. }), "WRITE_FILES_BUCKET is not set: there is nowhere to copy to");
    // The assets folder must be there, or a wrong --from would look like "every file is missing".
    ensure!(asked.from.join("assets").is_dir(), "{} has no folder `assets`: this isn't the old server's data", asked.from.display());
    let options: PgConnectOptions = database.url.parse().context("WRITE_DATABASE_URL")?;
    // Postgres itself refuses changes on this connection.
    let db = PgPoolOptions::new().max_connections(1).connect_with(options.options([("default_transaction_read_only", "on")])).await?;
    let rows: Vec<Asset> = sqlx::query_as("select path, content_type, size from assets order by path").fetch_all(&db).await?;
    db.close().await;
    ensure!(!rows.is_empty(), "this database names no files, so there is nothing to copy. Is WRITE_DATABASE_URL the right one?");
    tracing::info!(rows = rows.len(), "copying");

    let from = &asked.from;
    let (copied, there, bytes) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let missing: Vec<String> = stream::iter(&rows)
        .map(async |row: &Asset| -> anyhow::Result<Option<String>> {
            let Some(old) = old_file(from, row).await? else { return Ok(Some(row.path.clone())) };
            match files.read(&row.path).await? {
                Some(new) if new == old => _ = there.fetch_add(1, Ordering::Relaxed),
                Some(_) => bail!("{} is in the bucket with other content; nothing was replaced", row.path),
                None => {
                    bytes.fetch_add(old.len() as u64, Ordering::Relaxed);
                    files.save(&row.path, &row.content_type, old).await?;
                    copied.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(None)
        })
        .buffer_unordered(AT_ONCE)
        .try_filter_map(async |missing| Ok(missing))
        .try_collect()
        .await?;
    let (copied, there, bytes) = (copied.into_inner(), there.into_inner(), bytes.into_inner());
    tracing::info!(copied, there_already = there, bytes, "copied; comparing");

    // Everything again, from both places.
    let gone: HashSet<&str> = missing.iter().map(String::as_str).collect();
    let compared: usize = stream::iter(rows.iter().filter(|row| !gone.contains(row.path.as_str())))
        .map(async |row: &Asset| -> anyhow::Result<usize> {
            let old = old_file(from, row).await?.with_context(|| format!("{} disappeared from the old folder", row.path))?;
            let new = files.read(&row.path).await?.with_context(|| format!("{} is not in the bucket", row.path))?;
            ensure!(old.len() == new.len() && sum(&old) == sum(&new), "{} is different in the bucket", row.path);
            Ok(1)
        })
        .buffer_unordered(AT_ONCE)
        .try_fold(0, async |all, one| Ok(all + one))
        .await?;
    ensure!(compared + missing.len() == rows.len(), "{} rows, but {compared} files compared", rows.len());

    let known: HashSet<&str> = rows.iter().map(|row| row.path.as_str()).collect();
    let without_row = names_in(from)?.into_iter().filter(|name| !known.contains(name.as_str())).collect::<Vec<_>>();
    if !without_row.is_empty() {
        tracing::warn!(files = without_row.len(), examples = ?&without_row[..without_row.len().min(5)], "files in the old folder that this database doesn't name");
    }
    for name in missing.iter().take(20) {
        tracing::warn!(name, "this file was gone from the old folder already");
    }
    let only_in_bucket = files.names().await?.into_iter().filter(|name| !known.contains(name.as_str())).collect::<Vec<_>>();
    if !only_in_bucket.is_empty() {
        tracing::warn!(files = only_in_bucket.len(), examples = ?&only_in_bucket[..only_in_bucket.len().min(5)], "files in the bucket that this database doesn't name; nothing was deleted");
    }
    let mut open = vec![];
    if missing.len() != asked.known_missing {
        open.push(format!("{} files have a row but are not in the old folder ({} known: --known-missing)", missing.len(), asked.known_missing));
    }
    if without_row.len() != asked.known_extra {
        open.push(format!("{} files in the old folder have no row ({} known: --known-extra)", without_row.len(), asked.known_extra));
    }
    ensure!(open.is_empty(), "{compared} files are copied and compared, but {}. Is it the right database? Look at them, then name their number", open.join(", and "));
    tracing::info!(rows = rows.len(), compared, copied, there_already = there, missing = missing.len(), without_row = without_row.len(), only_in_bucket = only_in_bucket.len(), "every file is in the bucket, with the same content");
    Ok(())
}

/// The old file of a row, with the size its row says; None when it is gone.
async fn old_file(from: &Path, row: &Asset) -> anyhow::Result<Option<Vec<u8>>> {
    let bytes = match tokio::fs::read(from.join(plain(&row.path)?)).await {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading the old {}", row.path)),
    };
    ensure!(bytes.len() as i64 == row.size, "the old {} has {} bytes, and its row says {}", row.path, bytes.len(), row.size);
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_options_are_read() {
        let asked = |args: &[&str]| Asked::from_args(args.iter().map(|a| a.to_string()));
        let all = asked(&["--from", "/old", "--known-missing", "2", "--known-extra", "7"]).ok().unwrap();
        assert_eq!((all.from, all.known_missing, all.known_extra), (PathBuf::from("/old"), 2, 7));
        for wrong in [&[][..], &["--from"], &["--from", "/old", "--known-missing", "x"], &["--to", "/new"]] {
            assert!(asked(wrong).is_err(), "{wrong:?}");
        }
    }
}
