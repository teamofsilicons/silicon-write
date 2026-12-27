//! Ephemeral Ting receivers for open Write pages. The gateway owns an anonymous
//! Ting socket; a random binding capability proves that an HTTP subscriber owns
//! that socket, on whichever copy of the service each of them arrives.
//! Write authorization (including email gates) is checked separately.
//! No account tokens or document content cross Ting's live notification channel.
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{
    Path, State,
    ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
};
use axum::http::HeaderMap;
use axum::response::Response;
use futures::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::access::{self, Role};
use crate::auth::{Caller, MaybeAuth};
use crate::error::{ApiError, ApiResult};
use crate::rooms::shared::Person;
use crate::sealed::{self, Use};
use crate::state::AppState;

const LEASE: Duration = Duration::from_secs(60);
const MAX_SESSIONS: usize = 2048;
const MAX_DOCS: i64 = 100;

/// Docs one session can ever have watched.
const MAX_KNOWN: i64 = 512;

/// One page that wants to hear about one doc.
struct Subscription {
    session: String,
    doc_id: String,
    caller: Option<Caller>,
    gate_version: i64,
}

#[derive(Default)]
struct Inner {
    /// The sessions whose browser socket is on this copy, with the binding each browser was given. Subscriptions are in
    /// Postgres, because the request that makes one can reach any copy; this copy alone can open the callers in them.
    receivers: HashMap<String, String>,
    dirty: HashMap<String, BTreeSet<String>>,
}
#[derive(Default)]
pub struct Sessions {
    inner: Mutex<Inner>,
    wake: Notify,
}

impl Sessions {
    /// A doc changed, on this copy or on another one.
    pub fn changed(&self, doc: &str, change: &str) {
        if !matches!(change, "meta" | "threads" | "document") {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.receivers.is_empty() {
            return;
        }
        inner
            .dirty
            .entry(doc.into())
            .or_default()
            .insert(change.into());
        self.wake.notify_one();
    }

    fn insert(&self, session: &str, binding: &str) -> ApiResult<()> {
        let mut inner = self.inner.lock().unwrap();
        if inner.receivers.len() >= MAX_SESSIONS {
            return Err(ApiError::unavailable(
                "Live notifications are busy. Try again shortly.",
            ));
        }
        inner.receivers.insert(session.into(), binding.into());
        Ok(())
    }

    fn remove(&self, session: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.receivers.remove(session);
        if inner.receivers.is_empty() {
            inner.dirty.clear();
        }
    }

    /// What changed since the last time, and who might want to know.
    fn take(&self) -> (HashMap<String, BTreeSet<String>>, HashMap<String, String>) {
        let mut inner = self.inner.lock().unwrap();
        (std::mem::take(&mut inner.dirty), inner.receivers.clone())
    }
}

/// What a session has about a doc already: the number of the last request, and whether it still watches.
type Known = Option<(i64, bool)>;

/// Whether a request still changes anything. `Ok(None)` when a newer one was here first (its answer is what is known).
fn accept(request: &Watch, known: Known, docs: i64, watching: i64) -> ApiResult<Option<()>> {
    if known.is_some_and(|(revision, _)| revision >= request.revision as i64) {
        return Ok(None);
    }
    if known.is_none() && docs >= MAX_KNOWN {
        return Err(ApiError::conflict(
            "Reconnect the notification session to open more documents.",
        ));
    }
    if !request.remove && !known.is_some_and(|(_, active)| active) && watching >= MAX_DOCS {
        return Err(ApiError::invalid(
            "Too many documents in this notification session.",
        ));
    }
    Ok(Some(()))
}

/// Stores what a page wants to hear, for whichever copy has its socket.
async fn bind(state: &AppState, request: &Watch, doc: &str, wanted: Option<(Option<Vec<u8>>, i64)>) -> ApiResult<bool> {
    let mut tx = state.db.begin().await?;
    // The binding proves that whoever asks owns the socket. The lock keeps requests of one session apart.
    let session: Option<String> = sqlx::query_scalar("select session_id from ting_receivers where session_id = $1 and binding = $2 for update")
        .bind(&request.session_id)
        .bind(sealed::hash(&request.binding, Use::Notifications))
        .fetch_optional(&mut *tx)
        .await?;
    if session.is_none() {
        return Err(ApiError::conflict(
            "The live notification session ended. Reconnect to receive updates.",
        ));
    }
    let known: Known = sqlx::query_as("select revision, coalesce(expires_at > now(), false) from ting_watches where session_id = $1 and doc_id = $2")
        .bind(&request.session_id)
        .bind(doc)
        .fetch_optional(&mut *tx)
        .await?;
    let (docs, watching): (i64, i64) = sqlx::query_as("select count(*), count(*) filter (where expires_at > now()) from ting_watches where session_id = $1")
        .bind(&request.session_id)
        .fetch_one(&mut *tx)
        .await?;
    if accept(request, known, docs, watching)?.is_none() {
        return Ok(known.is_some_and(|(_, active)| active));
    }
    let active = wanted.is_some();
    let (caller, gate_version) = wanted.unwrap_or_default();
    sqlx::query(
        "insert into ting_watches (session_id, doc_id, revision, caller, gate_version, expires_at)
         values ($1, $2, $3, $4, $5, case when $6 then now() + make_interval(secs => $7) end)
         on conflict (session_id, doc_id) do update
            set revision = excluded.revision, caller = excluded.caller, gate_version = excluded.gate_version, expires_at = excluded.expires_at",
    )
    .bind(&request.session_id)
    .bind(doc)
    .bind(request.revision as i64)
    .bind(caller)
    .bind(gate_version)
    .bind(active)
    .bind(LEASE.as_secs_f64())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(active)
}

/// The pages on this copy that want to hear about these docs.
async fn subscriptions(state: &AppState, docs: &[String], receivers: &HashMap<String, String>) -> sqlx::Result<Vec<Subscription>> {
    let sessions: Vec<&str> = receivers.keys().map(String::as_str).collect();
    let rows: Vec<(String, String, Option<Vec<u8>>, i64)> = sqlx::query_as(
        "select session_id, doc_id, caller, gate_version from ting_watches where session_id = any($1) and doc_id = any($2) and expires_at > now()",
    )
    .bind(&sessions)
    .bind(docs)
    .fetch_all(&state.db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(session, doc_id, sealed_caller, gate_version)| {
            let caller = match sealed_caller {
                // Someone without an account, not someone whose account can't be read.
                None => None,
                Some(sealed_caller) => Some(sealed::open(receivers.get(&session)?, Use::Notifications, &sealed_caller)?),
            };
            Some(Subscription { session, doc_id, caller, gate_version })
        })
        .collect())
}

pub async fn config(State(state): State<AppState>) -> Json<Value> {
    Json(
        json!({"enabled": state.config.ting_url.is_some(), "url": format!("{}/v1/ting/live", state.config.api_url.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1))}),
    )
}

pub async fn connect(State(state): State<AppState>, ws: WebSocketUpgrade) -> ApiResult<Response> {
    state.stopping.refuse()?;
    if state.config.ting_url.is_none() {
        return Err(ApiError::unavailable(
            "Live notifications are not configured.",
        ));
    }
    Ok(ws
        .max_message_size(4096)
        .on_upgrade(move |socket| async move {
            if let Err(error) = relay(state, socket).await {
                tracing::debug!(error = %error, "live notification session ended");
            }
        }))
}

/// Cleanup also runs when the browser disconnects, a task is cancelled, or Ting fails.
struct Connection {
    state: AppState,
    id: String,
    /// Keeps this copy listening to the others.
    _person: Person,
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.state.rooms.notifications.remove(&self.id);
        let (state, id) = (self.state.clone(), std::mem::take(&mut self.id));
        // If this doesn't get through, the row goes with this copy, and expires before that.
        tokio::spawn(async move {
            let _ = sqlx::query("delete from ting_receivers where session_id = $1").bind(&id).execute(&state.db).await;
        });
    }
}

async fn relay(state: AppState, mut browser: WebSocket) -> anyhow::Result<()> {
    // No browser cookie or Accounts credential is forwarded to Ting. Only Write
    // subscribes this anonymous receiver, so its inbox cannot attach other accounts.
    let client = ting_client::Client::new(state.config.ting_url.as_deref().unwrap())?;
    let mut ting = ting_client::websocket::WebSocket::connect(&client).await?;
    ting.register(&[state.config.app_id.clone()], None).await?;
    let id = ting.session_id().to_owned();
    let binding = sealed::secret().map_err(|e| anyhow::anyhow!(e.message))?;
    state
        .rooms
        .notifications
        .insert(&id, &binding)
        .map_err(|e| anyhow::anyhow!(e.message))?;
    let connection = Connection {
        _person: state.rooms.shared.person(),
        state: state.clone(),
        id: id.clone(),
    };
    state.rooms.shared.sign_of_life(&state).await?;
    sqlx::query("insert into ting_receivers (session_id, binding, copy) values ($1, $2, $3)")
        .bind(&connection.id)
        .bind(sealed::hash(&binding, Use::Notifications))
        .bind(&state.rooms.shared.copy)
        .execute(&state.db)
        .await?;
    browser
        .send(Message::Text(
            json!({"op":"ready","session_id":id,"binding":binding,"lease_seconds":LEASE.as_secs()})
                .to_string()
                .into(),
        ))
        .await?;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
    let mut last_pong = Instant::now();
    loop {
        tokio::select! {
            // The page connects again, to another copy.
            () = state.stopping.wait() => {
                let restarting = CloseFrame { code: 1012, reason: "Restarting. Connect again.".into() };
                let _ = tokio::time::timeout(Duration::from_secs(1), browser.send(Message::Close(Some(restarting)))).await;
                return Ok(());
            }
            _ = heartbeat.tick() => {
                // Browsers automatically pong. A vanished browser must not leave
                // an otherwise healthy upstream Ting receiver alive indefinitely.
                if last_pong.elapsed() > Duration::from_secs(10) { return Ok(()); }
                tokio::time::timeout(Duration::from_secs(5), browser.send(Message::Ping(Vec::new().into()))).await??;
            }
            message = browser.next() => {
                // Receiver-only endpoint: browser messages cannot publish tings or attach identities.
                match message {
                    Some(Ok(Message::Ping(bytes))) => browser.send(Message::Pong(bytes)).await?,
                    Some(Ok(Message::Pong(_))) => { last_pong = Instant::now(); },
                    _ => return Ok(()),
                }
            }
            event = ting.next_event() => {
                let event = event?;
                tokio::time::timeout(Duration::from_secs(5), browser.send(Message::Text(serde_json::to_string(&event)?.into()))).await??;
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    session_id: String,
    binding: String,
    revision: u64,
    #[serde(default)]
    remove: bool,
}

pub async fn watch(
    State(state): State<AppState>,
    MaybeAuth(caller): MaybeAuth,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<Watch>,
) -> ApiResult<Json<Value>> {
    if request.session_id.len() > 200
        || request.binding.len() > 200
        || request.revision == 0
        || request.revision > 9_007_199_254_740_991
    {
        return Err(ApiError::invalid("Invalid notification session."));
    }
    let subscription = if request.remove {
        None
    } else {
        let (doc, _) = access::require_doc(&state, caller.as_ref(), &id, Role::Viewer).await?;
        crate::visitors::ensure(&state, caller.as_ref(), &doc, &headers, false).await?;
        // Write keeps the caller for this lease, encrypted with the binding, so every
        // delivery can check revocation and current group membership. Ting receives only
        // the receiver ID and the content-free document hint.
        let caller = caller.as_ref().map(|caller| sealed::seal(&request.binding, Use::Notifications, caller)).transpose()?;
        Some((caller, doc.email_gate_version))
    };
    let active = bind(&state, &request, &id, subscription).await?;
    Ok(Json(
        json!({"active": active, "lease_seconds":LEASE.as_secs()}),
    ))
}

pub async fn worker(state: AppState) {
    loop {
        state.rooms.notifications.wake.notified().await;
        // What happens in one moment goes out as one hint.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (dirty, receivers) = state.rooms.notifications.take();
        if dirty.is_empty() || receivers.is_empty() {
            continue;
        }
        let docs: Vec<String> = dirty.keys().cloned().collect();
        let due = match subscriptions(&state, &docs, &receivers).await {
            Ok(due) => due,
            Err(error) => {
                tracing::debug!(%error, "live notification hints unavailable");
                continue;
            }
        };
        if due.is_empty() {
            continue;
        }
        if let Err(error) = dispatch(&state, due, &dirty).await {
            // Hints are expendable. Never put a dead session in the durable outbox
            // or reroute its notification to another session/account.
            tracing::debug!(%error, "live notification hints unavailable");
        }
    }
}

async fn dispatch(
    state: &AppState,
    due: Vec<Subscription>,
    dirty: &HashMap<String, BTreeSet<String>>,
) -> anyhow::Result<()> {
    super::ensure_types(state).await?;
    let proof = super::send_proof(state).await?;
    let base = state
        .config
        .ting_url
        .as_deref()
        .unwrap()
        .trim_end_matches('/');
    stream::iter(due).for_each_concurrent(8, |mut sub| {
        let proof = &proof;
        async move {
            let mut changes: Vec<&String> = dirty.get(&sub.doc_id).into_iter().flatten().collect();
            if let Some(caller) = sub.caller.as_mut() {
                if crate::auth::active(state, &caller.token, &caller.uuid).await.is_err() { return; }
                caller.organizations = Default::default();
            }
            let Ok((doc, role)) = access::require_doc(state, sub.caller.as_ref(), &sub.doc_id, Role::Viewer).await else { return };
            if doc.email_gate_version != sub.gate_version { return; }
            if role < Role::Commenter { changes.retain(|c| *c != "threads"); }
            if changes.is_empty() { return; }
            let body = json!({"type":"write.documentChanged","session_id":sub.session,"key":crate::ids::new_id("hint"),"data":{"doc_id":sub.doc_id,"changes":changes},"metadata":{}});
            // A fresh key denotes one new coalesced hint, never a retry of an uncertain send.
            if let Ok(response) = state.http.post(format!("{base}/v1/tings")).bearer_auth(proof).json(&body).timeout(Duration::from_secs(5)).send().await {
                if response.status() == reqwest::StatusCode::UNAUTHORIZED || response.status() == reqwest::StatusCode::FORBIDDEN {
                    *state.ting.send_proof.lock().await = None;
                }
            }
        }
    }).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn watch(revision: u64, remove: bool) -> Watch {
        Watch {
            session_id: "session".into(),
            binding: "secret".into(),
            remove,
            revision,
        }
    }

    #[test]
    fn changes_are_coalesced_and_kept_only_while_a_page_listens_here() {
        let sessions = Sessions::default();
        sessions.changed("doc", "threads");
        assert!(sessions.take().0.is_empty());
        sessions.insert("a", "secret-a").unwrap();
        sessions.changed("doc", "threads");
        sessions.changed("doc", "threads");
        sessions.changed("doc", "meta");
        sessions.changed("doc", "access");
        let (dirty, receivers) = sessions.take();
        assert_eq!(dirty.len(), 1);
        assert_eq!(dirty["doc"], BTreeSet::from(["meta".to_owned(), "threads".to_owned()]));
        assert_eq!(receivers["a"], "secret-a");
        assert!(sessions.take().0.is_empty());
        sessions.changed("doc", "meta");
        sessions.remove("a");
        assert!(sessions.take().0.is_empty());
    }

    #[test]
    fn an_older_request_never_brings_back_what_a_newer_one_ended() {
        assert!(accept(&watch(1, false), None, 0, 0).unwrap().is_some());
        assert!(accept(&watch(2, true), Some((1, true)), 1, 1).unwrap().is_some());
        for late in [1, 2] {
            assert!(accept(&watch(late, false), Some((2, false)), 1, 0).unwrap().is_none());
        }
        assert!(accept(&watch(3, false), Some((2, false)), 1, 0).unwrap().is_some());
    }

    #[test]
    fn a_session_watches_a_limited_number_of_docs() {
        assert!(accept(&watch(1, false), None, 100, MAX_DOCS).is_err());
        // One it watches already can be renewed, and any can be given up.
        assert!(accept(&watch(2, false), Some((1, true)), 100, MAX_DOCS).unwrap().is_some());
        assert!(accept(&watch(2, true), Some((1, true)), 100, MAX_DOCS).unwrap().is_some());
        assert!(accept(&watch(1, true), None, MAX_KNOWN, 0).is_err());
    }
}
