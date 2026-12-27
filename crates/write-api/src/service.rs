//! Health, the Silicon Accounts webhook, and the development outbox.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{MatchedPath, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};

use crate::accounts;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// The published guides name Team of Silicons' addresses; readers of this service get its own.
fn with_own_addresses(state: &AppState, text: &str) -> String {
    text.replace(write_endpoints::WRITE_BACKEND, state.config.api_url.trim_end_matches('/'))
        .replace(write_endpoints::WRITE_PAGES, state.config.web_url.trim_end_matches('/'))
}

pub async fn openapi(State(state): State<AppState>) -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE,"application/json")], with_own_addresses(&state, include_str!("../../../docs/openapi.json")))
}
pub async fn interface_guide(State(state): State<AppState>) -> impl axum::response::IntoResponse {
    ([(axum::http::header::CONTENT_TYPE,"text/markdown; charset=utf-8")], with_own_addresses(&state, include_str!("../../../docs/api.md")))
}

pub async fn healthz() -> &'static str {
    "ok"
}

pub async fn health(State(state): State<AppState>) -> Json<Value> {
    Json(state.health.snapshot())
}

pub async fn count_requests(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let raw_path = request.uri().path().to_owned();
    let path = request.extensions().get::<MatchedPath>().map(|route| route.as_str().to_owned()).unwrap_or_else(|| "<unmatched>".to_owned());
    let response = next.run(request).await;
    if !matches!(raw_path.as_str(), "/health" | "/healthz" | "/readyz" | "/health/live" | "/health/ready") {
        state.health.record(&path);
    }
    response
}

/// Whether this copy can take requests. It asks only our own database: a slow neighbour must not take
/// every copy away at once.
pub async fn readyz(State(state): State<AppState>) -> ApiResult<&'static str> {
    if state.stopping.begun() {
        return Err(ApiError::unavailable("This copy is stopping."));
    }
    match tokio::time::timeout(std::time::Duration::from_secs(3), crate::database::ready(&state.db)).await {
        Ok(Ok(())) => Ok("ready"),
        Ok(Err(error)) => {
            tracing::warn!(%error, "not ready");
            Err(ApiError::unavailable("The database isn't ready."))
        }
        Err(_) => {
            tracing::warn!("not ready: the database didn't answer in time");
            Err(ApiError::unavailable("The database isn't ready."))
        }
    }
}

/// Silicon Accounts tells us when an account's id, name or photo changes, or it's deleted.
pub async fn accounts_webhook(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> ApiResult<StatusCode> {
    let Some(secret) = state.config.accounts_webhook_secret.clone() else {
        return Err(ApiError::unavailable("The Silicon Accounts webhook isn't set up here."));
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let event = silicon_accounts_client::verify_and_parse_webhook(
        &secret,
        &header(silicon_accounts_client::TIMESTAMP_HEADER),
        &header(silicon_accounts_client::SIGNATURE_HEADER),
        &body,
        silicon_accounts_client::DEFAULT_WEBHOOK_TOLERANCE,
    )
    .map_err(|e| ApiError::unauthorized().hint(format!("The delivery's signature didn't check out: {e}")))?;
    if let Some(uuid) = event.data.get("uuid").and_then(Value::as_str) {
        let _ = accounts::refresh(&state, uuid).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Local development only: the emails and notifications that would have been sent.
pub async fn dev_outbox(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    if !state.config.dev {
        return Err(ApiError::not_found("This page"));
    }
    let emails: Vec<(i64, String, String, String, String)> = sqlx::query_as("select id, to_email, subject, text_body, status from email_outbox order by id desc limit 100")
        .fetch_all(&state.db)
        .await?;
    type TingRow = (i64, String, String, String, Value, String, Option<String>);
    let tings: Vec<TingRow> =
        sqlx::query_as("select id, type, for_uuid, key, data, status, last_error from ting_outbox order by id desc limit 200").fetch_all(&state.db).await?;
    Ok(Json(json!({
        "emails": emails.into_iter().map(|(id, to, subject, body, status)| json!({ "id": id, "to": to, "subject": subject, "body": body, "status": status })).collect::<Vec<_>>(),
        "tings": tings.into_iter().map(|(id, kind, for_uuid, key, data, status, error)| json!({ "id": id, "type": kind, "for": for_uuid, "key": key, "data": data, "status": status, "error": error })).collect::<Vec<_>>(),
    })))
}
