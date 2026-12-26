//! Postgres: the connections of this copy, and the steps in `migrations/`.
//!
//! The steps are run by `write-api migrate`, once before an update, never by a server at its start. During
//! an update the version before runs side by side with this one, so a step may only add things.

use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::config::Database;
use crate::state::AppState;

static STEPS: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");

fn options(config: &Database) -> PgPoolOptions {
    PgPoolOptions::new().max_connections(config.connections).acquire_timeout(Duration::from_secs(10))
}

/// A change holds its doc's row until it is committed. If this copy freezes or its computer is gone in between, Postgres
/// gives the row back after this long; by itself it would notice only after hours, and nobody could write in that doc.
const HOLDS_A_DOC_AT_MOST: &str = "20s";
/// For the rest of one transaction. Making a doc from 5 MB of Markdown is almost a minute of work.
pub const MAY_TAKE_LONG: &str = "set local idle_in_transaction_session_timeout = '180s'";

/// The connections of a server. It starts without the database too, and says "not ready" until it answers.
pub fn pool(config: &Database) -> sqlx::Result<PgPool> {
    let connect: PgConnectOptions = config.url.parse()?;
    Ok(options(config).connect_lazy_with(connect.options([("idle_in_transaction_session_timeout", HOLDS_A_DOC_AT_MOST)])))
}

/// Brings the database to the version this program needs. Safe to run again, and at the same time.
pub async fn migrate(config: &Database) -> anyhow::Result<()> {
    let db = options(config).connect(&config.url).await?;
    STEPS.run(&db).await?;
    tracing::info!(step = needed(), "the database is up to date");
    db.close().await;
    Ok(())
}

/// The newest step this program knows.
fn needed() -> i64 {
    STEPS.iter().map(|step| step.version).max().unwrap_or(0)
}

/// Whether the database answers and has every step this program needs. A newer one is fine.
pub async fn ready(db: &PgPool) -> anyhow::Result<()> {
    let newest: Result<Option<i64>, _> = sqlx::query_scalar("select max(version) from _sqlx_migrations where success").fetch_one(db).await;
    let newest = match newest {
        Ok(newest) => newest.unwrap_or(0),
        // The table of steps isn't there: nothing was ever run.
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42P01") => 0,
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(newest >= needed(), "the database is at step {newest} and this program needs {}; run `migrate`", needed());
    Ok(())
}

/// Ends when the database is ready, or when this copy is asked to stop.
pub async fn wait(state: &AppState) {
    while !state.stopping.begun() {
        match ready(&state.db).await {
            Ok(()) => return,
            Err(error) => tracing::warn!(%error, "waiting for the database"),
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(5)) => {}
            () = state.stopping.wait() => {}
        }
    }
}
