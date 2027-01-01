//! Silicon Ting: every notification Silicon Write sends goes through it.
//!
//! - When an account first uses Silicon Write, it is registered with Ting as a recipient, with a
//!   User verification proof (receiving app Ting, scope `subscriptions.register`) issued from that
//!   account's own access token.
//! - Notifications are written to an outbox in the same step as what caused them, and a worker
//!   sends them with Silicon Write's App verification proof (scope `tings.send`), retrying until
//!   Ting accepts them. Ting de-duplicates on each notification's key.

use std::time::Duration;

use serde_json::{Value, json};
use silicon_accounts_client::types::{IssueAppVerification, IssueUserVerification};
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::auth::Caller;
use crate::state::AppState;

pub mod sessions;

/// Ting's answer (403) when the recipient hasn't registered with it for Silicon Write.
const NOT_REGISTERED: &str = "recipient_not_registered";

#[derive(Default)]
pub struct Ting {
    send_proof: Mutex<Option<(String, OffsetDateTime)>>,
    catalog_ready: Mutex<bool>,
}

/// The catalog is checked before sending; existing definitions are never overwritten.
async fn ensure_types(state: &AppState) -> anyhow::Result<()> {
    let mut ready = state.ting.catalog_ready.lock().await;
    if *ready {
        return Ok(());
    }
    let base = state
        .config
        .ting_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Ting is not configured"))?
        .trim_end_matches('/');
    let url = format!("{base}/v1/apps/{}/types", state.config.app_id);
    let response = state.http.get(&url).send().await?.error_for_status()?;
    let catalog: Value = response.json().await?;
    let existing = catalog["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Invalid Ting catalog"))?;
    let types: Vec<Value> = serde_json::from_str(include_str!("ting/types.json"))?;
    let missing: Vec<_> = types
        .into_iter()
        .filter(|t| !existing.iter().any(|e| e["type"] == t["type"]))
        .collect();
    if !missing.is_empty() {
        let request = IssueAppVerification {
            receiving_app: state.config.ting_app_id.clone(),
            scopes: vec!["types.manage".into()],
            access_ttl_seconds: Some(300),
        };
        let proof = state
            .app()
            .issue_app_verification(&request, Some(&crate::ids::new_id("ting-types")))
            .await?;
        for definition in missing {
            state
                .http
                .post(&url)
                .bearer_auth(proof.proof_token.expose())
                .json(&definition)
                .send()
                .await?
                .error_for_status()?;
        }
    }
    *ready = true;
    Ok(())
}

/// Registers an account with Ting as a recipient of Silicon Write's notifications. A sign-in makes a burst
/// of requests, on any copy; the lease makes one registration of them.
pub async fn enroll(state: &AppState, caller: &Caller) {
    let Some(ting) = state.config.ting_url.clone() else {
        return;
    };
    let name = format!("ting recipient {}", caller.uuid);
    let Ok(Some(_lease)) = crate::timed::Lease::take(state, &name, Duration::from_secs(60)).await else {
        return;
    };
    // Another copy may have finished just before the lease was free again.
    let done: Result<bool, _> = sqlx::query_scalar("select ting_enrolled_at is not null from accounts where uuid = $1").bind(&caller.uuid).fetch_one(&state.db).await;
    if matches!(done, Ok(false)) {
        enroll_once(state, caller, &ting).await;
    }
}

async fn enroll_once(state: &AppState, caller: &Caller, ting: &str) {
    let request = IssueUserVerification {
        subject_token: caller.token.clone(),
        receiving_app: state.config.ting_app_id.clone(),
        scopes: vec!["subscriptions.register".into()],
        access_ttl_seconds: Some(300),
    };
    // Each proof request has its own identity: a fresh access token changes its body.
    let key = format!("write-ting-enroll-{}", crate::ids::new_id("proof"));
    let proof = match state
        .app()
        .issue_user_verification(&request, Some(&key))
        .await
    {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(account = %caller.id, error = %e, "couldn't get a proof to register with Ting");
            return;
        }
    };
    let response = state
        .http
        .post(format!("{}/v1/subscriptions", ting.trim_end_matches('/')))
        .bearer_auth(proof.proof_token.expose())
        .json(&json!({ "app_id": state.config.app_id, "for": caller.uuid }))
        .timeout(Duration::from_secs(15))
        .send()
        .await;
    match response {
        Ok(r) if r.status().is_success() => {
            let body: Value = r.json().await.unwrap_or(Value::Null);
            let id = body
                .get("id")
                .or_else(|| body.pointer("/subscription/id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let _ = sqlx::query("update accounts set ting_subscription = $2, ting_enrolled_at = now() where uuid = $1")
                .bind(&caller.uuid)
                .bind(id)
                .execute(&state.db)
                .await;
            tracing::info!(account = %caller.id, "registered with Ting");
            // Notifications that waited for them go out now (including ones given up on before
            // waiting was a thing).
            let _ = sqlx::query(
                "update ting_outbox set status = 'pending', next_at = now(), attempts = 0
                 where for_uuid = $1 and (status = 'waiting' or (status = 'failed' and strpos(last_error, $2) > 0 and last_error not like 'Legacy Ting request%'))",
            )
            .bind(&caller.uuid)
            .bind(NOT_REGISTERED)
            .execute(&state.db)
            .await;
        }
        Ok(r) => {
            let status = r.status();
            // Only Ting's word for the reason: its sentence may repeat what was sent.
            let body: Value = r.json().await.unwrap_or_default();
            let code = body.pointer("/error/code").and_then(Value::as_str);
            tracing::warn!(account = %caller.id, %status, code, "Ting refused the registration");
        }
        Err(e) => {
            tracing::warn!(account = %caller.id, error = %e, "Ting didn't answer the registration")
        }
    }
}

/// Queues a notification. `key` makes it unique: queuing the same key twice sends it once.
pub async fn queue(
    state: &AppState,
    kind: &str,
    for_uuid: &str,
    key: &str,
    data: Value,
) -> sqlx::Result<()> {
    sqlx::query("insert into ting_outbox (type, for_uuid, key, data, from_uuid) values ($1, $2, $3, $4, $5) on conflict (key) do nothing")
        .bind(kind)
        .bind(for_uuid)
        .bind(key)
        .bind(&data)
        .bind(data.pointer("/by/uuid").and_then(Value::as_str))
        .execute(&state.db)
        .await?;
    Ok(())
}

async fn send_proof(state: &AppState) -> anyhow::Result<String> {
    let mut cached = state.ting.send_proof.lock().await;
    if let Some((token, expires)) = cached.as_ref()
        && *expires - OffsetDateTime::now_utc() > time::Duration::minutes(2)
    {
        return Ok(token.clone());
    }
    let request = IssueAppVerification {
        receiving_app: state.config.ting_app_id.clone(),
        scopes: vec!["tings.send".into()],
        access_ttl_seconds: Some(1800),
    };
    // Its own name each time: another copy may ask in the same minute, and gets its own proof.
    let key = format!("write-ting-send-{}", crate::ids::new_id("proof"));
    let proof = state
        .app()
        .issue_app_verification(&request, Some(&key))
        .await?;
    let expires = proof
        .expires_at
        .unwrap_or_else(|| OffsetDateTime::now_utc() + time::Duration::minutes(25));
    let token = proof.proof_token.expose().to_owned();
    *cached = Some((token.clone(), expires));
    Ok(token)
}

#[derive(sqlx::FromRow)]
struct Pending {
    id: i64,
    #[sqlx(rename = "type")]
    kind: String,
    for_uuid: String,
    key: String,
    data: Value,
    from_uuid: Option<String>,
    attempts: i32,
}

/// How long one notification stays with the copy that is sending it, and how long sending it may take. The
/// second is shorter, so nobody else takes a notification that is still being sent.
const LEASE_SECONDS: f64 = 60.0;
const SEND_WITHIN: Duration = Duration::from_secs(45);

/// Sends queued notifications until this copy is asked to stop.
pub async fn worker(state: AppState) {
    crate::timed::every(&state, Duration::from_millis(1500), "sending notifications", || send_due(&state)).await;
}

/// Sends what is due, one notification at a time. Taking one moves it into the future, so no other copy
/// takes it while this one asks Ting; no transaction stays open meanwhile. If this copy is killed in the
/// middle, the notification is due again when the lease ends, with the same key: Ting then knows it already.
async fn send_due(state: &AppState) -> anyhow::Result<()> {
    let Some(ting) = state.config.ting_url.clone() else {
        return Ok(());
    };
    let waiting: bool = sqlx::query_scalar("select exists(select 1 from ting_outbox where status = 'pending' and next_at <= now())").fetch_one(&state.db).await?;
    if !waiting {
        return Ok(());
    }
    // Before anything is taken: without these nothing can be sent.
    ensure_types(state).await?;
    while !state.stopping.begun() {
        let proof = send_proof(state).await?;
        let item: Option<Pending> = sqlx::query_as(
            "update ting_outbox set next_at = now() + make_interval(secs => $1)
             where id = (select id from ting_outbox where status = 'pending' and next_at <= now() order by id limit 1 for update skip locked)
             returning id, type, for_uuid, key, data, from_uuid, attempts",
        )
        .bind(LEASE_SECONDS)
        .fetch_optional(&state.db)
        .await?;
        let Some(item) = item else { break };
        tokio::time::timeout(SEND_WITHIN, send(state, &ting, &proof, item)).await.map_err(|_| anyhow::anyhow!("one notification took too long"))??;
    }
    Ok(())
}

async fn send(state: &AppState, ting: &str, proof: &str, item: Pending) -> anyhow::Result<()> {
    if item.kind == "write.transferOffered" {
        let pending: bool = sqlx::query_scalar("select exists(select 1 from transfers where id=$1 and to_uuid=$2 and status='pending')")
            .bind(item.data["transfer_id"].as_str()).bind(&item.for_uuid).fetch_one(&state.db).await?;
        if !pending {
            sqlx::query("update ting_outbox set status='failed',last_error='The transfer is no longer pending.' where id=$1")
                .bind(item.id).execute(&state.db).await?;
            return Ok(());
        }
    }
    // Access may have changed while a notification waited for registration or a retry.
    if let Some(doc_id) = item.data.pointer("/doc/id").and_then(Value::as_str) {
        let allowed = match crate::access::load_doc(state, doc_id).await {
            Ok(doc) => crate::notify::can_read(state, &doc, &item.for_uuid)
                .await
                .map_err(|e| anyhow::anyhow!(e.message))?,
            Err(e) if e.status == axum::http::StatusCode::NOT_FOUND => false,
            Err(e) => return Err(anyhow::anyhow!(e.message)),
        };
        if !allowed {
            sqlx::query("update ting_outbox set status = 'failed', last_error = 'The recipient no longer has access to this doc.' where id = $1")
                .bind(item.id).execute(&state.db).await?;
            return Ok(());
        }
    }
    if item.kind == "write.docShared"
        && let Some(id) = item.data["id"].as_str()
        && !still_shared(state, id, &item.for_uuid).await?
    {
        sqlx::query("update ting_outbox set status = 'failed', last_error = 'This is no longer shared with the recipient.' where id = $1")
            .bind(item.id).execute(&state.db).await?;
        return Ok(());
    }
    let response = state
        .http
        .post(format!("{}/v1/tings", ting.trim_end_matches('/')))
        .bearer_auth(proof)
        .json(&json!({ "type": item.kind, "for": item.for_uuid, "from": item.from_uuid, "key": item.key, "data": item.data, "metadata": {} }))
        .timeout(Duration::from_secs(15))
        .send()
        .await;
    let attempts = item.attempts + 1;
    match response {
        Ok(r) if r.status().is_success() => {
            let receipt: Value = r.json().await?;
            let status = if receipt["status"] == "blocked" {
                "blocked"
            } else {
                "sent"
            };
            sqlx::query("update ting_outbox set status = $3, sent_at = now(), attempts = $2, last_error = null where id = $1")
                .bind(item.id)
                .bind(attempts)
                .bind(status)
                .execute(&state.db)
                .await?;
        }
        Ok(r) => {
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            let code = serde_json::from_str::<Value>(&body).ok().and_then(|v| {
                v.pointer("/error/code")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
            // Someone who hasn't used Silicon Write yet: the notification waits for them, and goes out once they
            // do (see `enroll`). If we thought they were registered, Ting knows better, so their next request
            // registers them again. Both in one statement: a notification never waits for a registration that
            // nobody will make.
            if code.as_deref() == Some(NOT_REGISTERED) {
                sqlx::query(
                    "with again as (update accounts set ting_enrolled_at = null where uuid = $4 and ting_enrolled_at is not null)
                     update ting_outbox set status = 'waiting', attempts = $2, last_error = $3 where id = $1 and status = 'pending'",
                )
                .bind(item.id)
                .bind(attempts)
                .bind(format!("{status}: {}", body.chars().take(500).collect::<String>()))
                .bind(&item.for_uuid)
                .execute(&state.db)
                .await?;
                return Ok(());
            }
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                *state.ting.send_proof.lock().await = None;
            }
            // Trying again doesn't help with what Ting refuses; keep the record and stop after a while.
            let give_up = code.as_deref() == Some("idempotency_conflict")
                || (status.is_client_error()
                    && status != reqwest::StatusCode::TOO_MANY_REQUESTS
                    && attempts >= 6);
            let delay = backoff(attempts);
            sqlx::query("update ting_outbox set status = $2, attempts = $3, last_error = $4, next_at = now() + make_interval(secs => $5) where id = $1 and status = 'pending'")
                .bind(item.id)
                .bind(if give_up { "failed" } else { "pending" })
                .bind(attempts)
                .bind(format!("{status}: {}", body.chars().take(500).collect::<String>()))
                .bind(delay)
                .execute(&state.db)
                .await?;
        }
        Err(e) => {
            sqlx::query("update ting_outbox set attempts = $2, last_error = $3, next_at = now() + make_interval(secs => $4) where id = $1 and status = 'pending'")
                .bind(item.id)
                .bind(attempts)
                .bind(e.to_string())
                .bind(backoff(attempts))
                .execute(&state.db)
                .await?;
        }
    }
    Ok(())
}

/// Whether this doc or folder is still shared with this account. A share can wait for weeks until its recipient
/// first uses Silicon Write.
async fn still_shared(state: &AppState, id: &str, uuid: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "select exists(select 1 from shares s left join docs d on d.id = s.doc_id left join folders f on f.id = s.folder_id
         where s.account_uuid = $2 and (s.doc_id = $1 or s.folder_id = $1) and d.deleted_at is null and f.deleted_at is null)",
    )
    .bind(id)
    .bind(uuid)
    .fetch_one(&state.db)
    .await
}

fn backoff(attempts: i32) -> f64 {
    (2f64.powi(attempts.min(16))).min(3600.0)
}
