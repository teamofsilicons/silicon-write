//! Work that runs by the clock and must happen once, however many copies of this program run.
//!
//! - Work from a table (notifications, emails, files to delete) is taken with `for update skip locked`
//!   and moved into the future by a short lease in the same statement. No transaction stays open while a
//!   neighbour is asked. If a copy stops in the middle, the lease ends and another copy takes the work.
//! - Work that must not run twice at the same time, but has no table of its own, takes a [`Lease`].

use std::future::Future;
use std::time::Duration;

use crate::state::AppState;

/// Runs `work` again and again until this copy is asked to stop. Work that has begun is finished.
pub async fn every<F: Future<Output = anyhow::Result<()>>>(state: &AppState, pause: Duration, what: &str, work: impl Fn() -> F) {
    while !state.stopping.begun() {
        if let Err(error) = work().await {
            tracing::warn!(%error, "{what} failed");
        }
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = state.stopping.wait() => {}
        }
    }
}

/// The right to do something that only one copy may do at a time. Dropping it gives it back; if this copy
/// is killed, it ends by itself.
pub struct Lease {
    state: AppState,
    name: String,
    holder: String,
}

impl Lease {
    /// Takes the lease, or None while somebody else has it.
    pub async fn take(state: &AppState, name: &str, lasts: Duration) -> sqlx::Result<Option<Lease>> {
        let holder = crate::ids::new_id("lease");
        let taken = sqlx::query(
            "insert into leases (name, holder, until) values ($1, $2, now() + make_interval(secs => $3))
             on conflict (name) do update set holder = excluded.holder, until = excluded.until where leases.until < now()",
        )
        .bind(name)
        .bind(&holder)
        .bind(lasts.as_secs_f64())
        .execute(&state.db)
        .await?
        .rows_affected();
        Ok((taken == 1).then(|| Lease { state: state.clone(), name: name.to_owned(), holder }))
    }

    /// Takes the lease, waiting up to `wait` for whoever has it.
    pub async fn wait(state: &AppState, name: &str, lasts: Duration, wait: Duration) -> sqlx::Result<Option<Lease>> {
        let end = tokio::time::Instant::now() + wait;
        loop {
            if let Some(lease) = Lease::take(state, name, lasts).await? {
                return Ok(Some(lease));
            }
            if tokio::time::Instant::now() >= end {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (state, name, holder) = (self.state.clone(), std::mem::take(&mut self.name), std::mem::take(&mut self.holder));
        runtime.spawn(async move {
            let _ = sqlx::query("delete from leases where name = $1 and holder = $2").bind(&name).bind(&holder).execute(&state.db).await;
        });
    }
}
