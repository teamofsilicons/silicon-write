//! Stopping without anybody noticing. A copy can be asked to stop at any moment (SIGTERM, or Ctrl-C on a
//! developer's machine). From then on:
//!
//! 1. `/readyz` answers 503 and no new timed work starts. New requests are still served for
//!    [`keep_serving`], because it takes a moment until nobody sends any here.
//! 2. Then no new connection is taken, and running requests get until [`AT_MOST`] to finish.
//!
//! Whatever stays open longer than a request (WebSockets, event streams) watches [`Stopping::wait`] and
//! tells its other side to connect again, which lands on another copy.

use std::time::Duration;

use tokio::sync::watch;

/// Five seconds, or `WRITE_KEEP_SERVING_SECONDS` (none on a developer's machine, where nothing stands in
/// front). It counts into [`AT_MOST`].
pub fn keep_serving() -> Duration {
    let set = std::env::var("WRITE_KEEP_SERVING_SECONDS").ok().and_then(|n| n.trim().parse::<u64>().ok());
    let default = if std::env::var("WRITE_ENVIRONMENT").as_deref() == Ok("development") { 0 } else { 5 };
    Duration::from_secs(set.unwrap_or(default).min(20))
}

/// Everything together, counted from the signal. A pod is killed after 30 seconds.
pub const AT_MOST: Duration = Duration::from_secs(25);

pub struct Stopping(watch::Sender<bool>);

impl Default for Stopping {
    fn default() -> Self {
        Stopping(watch::Sender::new(false))
    }
}

impl Stopping {
    /// Whether this copy was asked to stop.
    pub fn begun(&self) -> bool {
        *self.0.borrow()
    }

    pub fn begin(&self) {
        self.0.send_replace(true);
    }

    /// Refuses what would stay open longer than a request, once this copy was asked to stop.
    pub fn refuse(&self) -> Result<(), crate::error::ApiError> {
        if self.begun() {
            return Err(crate::error::ApiError::unavailable("Silicon Write is restarting.").hint("Connect again in a moment."));
        }
        Ok(())
    }

    /// Ends when this copy is asked to stop; at once if it already was.
    pub async fn wait(&self) {
        let _ = self.0.subscribe().wait_for(|stopping| *stopping).await;
    }
}

/// Ends when the system asks this program to stop.
pub async fn signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
