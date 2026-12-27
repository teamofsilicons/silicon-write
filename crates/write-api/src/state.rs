//! Shared state for every request.

use std::time::{Duration, Instant};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use serde_json::{Value, json};
use silicon_accounts_client::{AccountsClient, AppClient};
use sqlx::PgPool;
use tokio::sync::RwLock;

use crate::config::Config;
use crate::rooms::Rooms;

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

pub struct Inner {
    pub config: Config,
    pub db: PgPool,
    pub files: crate::files::Files,
    pub converter: crate::convert::Converting,
    pub accounts: AccountsClient,
    pub jwks: RwLock<Option<(silicon_accounts_client::types::Jwks, Instant)>>,
    pub rooms: Rooms,
    pub http: reqwest::Client,
    pub voice_slots: tokio::sync::Semaphore,
    pub ting: crate::ting::Ting,
    /// Says when this copy was asked to stop. Anything that stays open longer than a request ends then.
    pub stopping: crate::stopping::Stopping,
    /// Process-local request counters exposed by `/health`.
    pub health: HealthMetrics,
}

pub struct HealthMetrics {
    started: Instant,
    requests_total: AtomicU64,
    requests_by_endpoint: Mutex<HashMap<String, u64>>,
}
impl HealthMetrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            requests_total: AtomicU64::new(0),
            requests_by_endpoint: Mutex::new(HashMap::new()),
        }
    }
    pub fn record(&self, endpoint: &str) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut counts) = self.requests_by_endpoint.lock() {
            *counts.entry(endpoint.to_owned()).or_default() += 1;
        }
    }
    pub fn snapshot(&self) -> Value {
        let memory_used = proc_kb("VmRSS");
        let memory_total = proc_kb_from("/proc/meminfo", "MemTotal");
        let (storage_used, storage_total) = std::process::Command::new("df")
            .args(["-Pk", "."])
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|text| text.lines().last().map(str::to_owned))
            .and_then(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                Some((
                    fields.get(2)?.parse::<u64>().ok()? * 1024,
                    fields.get(1)?.parse::<u64>().ok()? * 1024,
                ))
            })
            .map(|(used, total)| (Some(used), Some(total)))
            .unwrap_or((None, None));
        let requests_by_endpoint = self
            .requests_by_endpoint
            .lock()
            .map(|counts| counts.clone())
            .unwrap_or_default();
        json!({"status":"ok", "service":"silicon-write", "uptime_seconds":self.started.elapsed().as_secs(), "memory":{"used_bytes":memory_used.map(|value| value * 1024),"total_bytes":memory_total.map(|value| value * 1024)}, "storage":{"used_bytes":storage_used,"total_bytes":storage_total}, "requests_total":self.requests_total.load(Ordering::Relaxed), "requests_by_endpoint":requests_by_endpoint, "process":{"pid":std::process::id()}})
    }
}
impl Default for HealthMetrics {
    fn default() -> Self {
        Self::new()
    }
}
fn proc_kb(key: &str) -> Option<u64> {
    proc_kb_from("/proc/self/status", key)
}
fn proc_kb_from(path: &str, key: &str) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name == key)
                .then(|| value.split_whitespace().next()?.parse::<u64>().ok())
                .flatten()
        })
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl Inner {
    /// Silicon Write acting as itself at Silicon Accounts.
    pub fn app(&self) -> AppClient<'_> {
        self.accounts
            .as_app(self.config.app_id.clone(), self.config.app_secret.clone())
    }

    /// The signing keys, fetched again when older than an hour or when `refresh` is set.
    pub async fn jwks(
        &self,
        refresh: bool,
    ) -> anyhow::Result<silicon_accounts_client::types::Jwks> {
        if !refresh
            && let Some((keys, at)) = self.jwks.read().await.as_ref()
            && at.elapsed() < Duration::from_secs(3600)
        {
            return Ok(keys.clone());
        }
        let keys = self.accounts.jwks().await?;
        *self.jwks.write().await = Some((keys.clone(), Instant::now()));
        Ok(keys)
    }
}
