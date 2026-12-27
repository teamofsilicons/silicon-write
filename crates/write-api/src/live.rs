//! Joining a doc live: the web editor asks for a short-lived ticket (with its signed-in session,
//! or none for a public doc), then opens a WebSocket with it. The ticket names the doc, the
//! account and the role, and is signed so it can't be altered.

use axum::Json;
use axum::http::HeaderMap;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use time::OffsetDateTime;

use crate::access::{self, DocRow, Role};
use crate::accounts;
use crate::auth::{Auth, Caller, MaybeAuth};
use crate::error::{ApiError, ApiResult};
use crate::sealed::{self, Use};
use crate::state::AppState;

const TICKET_TTL: i64 = 600;
const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

#[derive(Serialize, Deserialize)]
struct Ticket {
    d: String,
    a: Option<String>,
    r: Role,
    e: i64,
    #[serde(default)]
    g: i64,
    #[serde(default)]
    session: Option<String>,
    /// What the ticket is for when it isn't the live connection. Neither kind works as the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p: Option<String>,
}

/// The purpose of a ticket that lets the site read one doc to draw its PDF.
const PDF: &str = "pdf";
/// The purpose of a ticket for one upload; its `d` is the path it may be sent to.
const UPLOAD: &str = "upload";
/// How long both of those last.
const ONE_CALL_TTL: i64 = 120;

fn sign(state: &AppState, payload: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(&state.config.ticket_secret).expect("hmac accepts any key");
    mac.update(payload.as_bytes());
    B64.encode(mac.finalize().into_bytes())
}

fn issue(state: &AppState, ticket: &Ticket) -> String {
    let payload = B64.encode(serde_json::to_vec(ticket).unwrap());
    format!("{payload}.{}", sign(state, &payload))
}

fn check(state: &AppState, token: &str) -> ApiResult<Ticket> {
    let (payload, signature) = token.split_once('.').ok_or_else(|| ApiError::unauthorized().hint("That live ticket isn't valid."))?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&state.config.ticket_secret).expect("hmac accepts any key");
    mac.update(payload.as_bytes());
    let expected = B64.decode(signature).map_err(|_| ApiError::unauthorized())?;
    mac.verify_slice(&expected).map_err(|_| ApiError::unauthorized().hint("That live ticket isn't valid."))?;
    let ticket: Ticket = serde_json::from_slice(&B64.decode(payload).map_err(|_| ApiError::unauthorized())?).map_err(|_| ApiError::unauthorized())?;
    if ticket.e < OffsetDateTime::now_utc().unix_timestamp() {
        return Err(ApiError::unauthorized().hint("That live ticket expired; ask for a new one."));
    }
    Ok(ticket)
}

/// Keeps who asked for a ticket until it expires, for whichever copy it comes back to. Only the ticket has the secret
/// that finds and opens it.
async fn remember(state: &AppState, caller: &Caller, expires: i64) -> ApiResult<String> {
    let secret = sealed::secret()?;
    sqlx::query("insert into live_tickets (id, caller, expires_at) values ($1, $2, to_timestamp($3))")
        .bind(sealed::hash(&secret, Use::Ticket))
        .bind(sealed::seal(&secret, Use::Ticket, caller)?)
        .bind(expires as f64)
        .execute(&state.db)
        .await?;
    Ok(secret)
}

/// Who a ticket's secret was made for. With `once`, nobody can use it again.
async fn remembered(state: &AppState, secret: Option<&String>, once: bool) -> ApiResult<Option<Caller>> {
    let Some(secret) = secret else { return Ok(None) };
    let sql = if once {
        "delete from live_tickets where id = $1 and expires_at > now() returning caller"
    } else {
        "select caller from live_tickets where id = $1 and expires_at > now()"
    };
    let kept: Option<Vec<u8>> = sqlx::query_scalar(sql).bind(sealed::hash(secret, Use::Ticket)).fetch_optional(&state.db).await?;
    Ok(kept.and_then(|kept| sealed::open(secret, Use::Ticket, &kept)))
}

/// The doc a ticket names and the caller it was issued to, with their access as it is now.
async fn redeem(state: &AppState, ticket: &Ticket) -> ApiResult<(Option<Caller>, Role)> {
    let doc = access::load_doc(state, &ticket.d).await?;
    let caller = match &ticket.a {
        Some(uuid) => {
            let mut c = remembered(state, ticket.session.as_ref(), false).await?
                .filter(|c| c.uuid == *uuid).ok_or_else(ApiError::unauthorized)?;
            crate::auth::active(state, &c.token, uuid).await?;
            c.organizations = Default::default();
            Some(c)
        }
        None => None,
    };
    let role = access::doc_role(state, caller.as_ref(), &doc).await?.ok_or_else(|| ApiError::not_found("This doc"))?;
    if doc.require_email && doc.public_access != "none" && ticket.g != doc.email_gate_version {
        return Err(crate::visitors::required());
    }
    Ok((caller, role))
}

/// A ticket for the site to read this doc once more, as `caller`, and draw its PDF.
pub async fn pdf_ticket(state: &AppState, caller: Option<&Caller>, doc: &DocRow) -> ApiResult<String> {
    let e = OffsetDateTime::now_utc().unix_timestamp() + ONE_CALL_TTL;
    let session = match caller {
        Some(c) => Some(remember(state, c, e).await?),
        None => None,
    };
    Ok(issue(state, &Ticket { d: doc.id.clone(), a: caller.map(|c| c.uuid.clone()), r: Role::Viewer, e, g: doc.email_gate_version, session, p: Some(PDF.into()) }))
}

/// Who a ticket from [`pdf_ticket`] stands for, if it is for this doc and they can still open it.
pub async fn pdf_caller(state: &AppState, id: &str, token: &str) -> ApiResult<Option<Caller>> {
    let ticket = check(state, token)?;
    if ticket.d != id || ticket.p.as_deref() != Some(PDF) {
        return Err(ApiError::forbidden("That ticket is for something else."));
    }
    Ok(redeem(state, &ticket).await?.0)
}

#[derive(Deserialize)]
pub struct UploadTo {
    path: String,
}

/// Lets a browser send one file here itself. Its site's server asks for this address as the person
/// signed in there, so the file doesn't pass through the site and the browser never holds a token.
pub async fn upload_ticket(State(state): State<AppState>, Auth(caller): Auth, headers: HeaderMap, Json(to): Json<UploadTo>) -> ApiResult<Json<Value>> {
    let parts: Vec<_> = to.path.split('/').collect();
    let known = match parts[..] {
        ["", "v1", "docs", "import"] => true,
        ["", "v1", "docs", id, "import" | "assets"] => id.starts_with("d_") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        _ => false,
    };
    if !known {
        return Err(ApiError::invalid("That path doesn't take an upload.").hint("Use /v1/docs/import, /v1/docs/{id}/import or /v1/docs/{id}/assets."));
    }
    crate::visitors::guard(&state, Some(&caller), &to.path, &headers, &axum::http::Method::POST).await?;
    let e = OffsetDateTime::now_utc().unix_timestamp() + ONE_CALL_TTL;
    let session = Some(remember(&state, &caller, e).await?);
    let ticket = issue(&state, &Ticket { d: to.path.clone(), a: Some(caller.uuid), r: Role::Viewer, e, g: 0, session, p: Some(UPLOAD.into()) });
    Ok(Json(json!({ "url": format!("{}{}?ticket={ticket}", state.config.api_url.trim_end_matches('/'), to.path), "expires_in": ONE_CALL_TTL })))
}

/// Who a ticket from [`upload_ticket`] was given to, if it is for this path. It works once.
pub async fn upload_caller(state: &AppState, path: &str, token: &str) -> ApiResult<Caller> {
    let ticket = check(state, token)?;
    if ticket.p.as_deref() != Some(UPLOAD) || ticket.d != path {
        return Err(ApiError::forbidden("That ticket is for something else."));
    }
    let used = || ApiError::unauthorized().hint("That upload address was already used; ask for a new one.");
    let caller = remembered(state, ticket.session.as_ref(), true).await?.ok_or_else(used)?;
    crate::auth::active(state, &caller.token, &caller.uuid).await?;
    Ok(Caller { organizations: Default::default(), ..caller })
}

pub async fn ticket(State(state): State<AppState>, MaybeAuth(caller): MaybeAuth, Path(id): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let (doc, role) = access::require_doc(&state, caller.as_ref(), &id, Role::Viewer).await?;
    crate::visitors::ensure(&state, caller.as_ref(), &doc, &headers, false).await?;
    if doc.kind == "pdf" {
        return Err(ApiError::conflict("A PDF shown as it is has no live text.").hint("Turn it into a doc to edit it."));
    }
    let expires = OffsetDateTime::now_utc().unix_timestamp() + TICKET_TTL;
    let session = match &caller {
        Some(c) => Some(remember(&state, c, expires).await?),
        None => None,
    };
    let token = issue(&state, &Ticket { d: id.clone(), a: caller.as_ref().map(|c| c.uuid.clone()), r: role, e: expires, g: doc.email_gate_version, session, p: None });
    let base = state.config.api_url.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1);
    let account = match &caller {
        Some(c) => Some(accounts::one(&state, &c.uuid).await?),
        None => None,
    };
    Ok(Json(json!({
        "url": format!("{base}/v1/live/{id}"),
        "ticket": token,
        "expires_at": OffsetDateTime::from_unix_timestamp(expires).ok().and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok()),
        "role": role,
        "account": account,
    })))
}

#[derive(Deserialize)]
pub struct LiveQuery {
    ticket: String,
}

pub async fn connect(State(state): State<AppState>, Path(id): Path<String>, Query(q): Query<LiveQuery>, ws: WebSocketUpgrade) -> ApiResult<Response> {
    // Before anything is looked at: the ticket stays good for the next try, which reaches another copy.
    state.stopping.refuse()?;
    let ticket = check(&state, &q.ticket)?;
    if ticket.d != id {
        return Err(ApiError::forbidden("That ticket is for another doc."));
    }
    if ticket.p.is_some() {
        return Err(ApiError::forbidden("That ticket isn't for the live connection."));
    }
    let account = match &ticket.a {
        Some(uuid) => Some(accounts::one(&state, uuid).await?),
        None => None,
    };
    // The role may have changed since the ticket was issued.
    let (caller, _) = redeem(&state, &ticket).await?;
    let _ = ticket.r;
    Ok(ws
        .max_message_size(32 * 1024 * 1024)
        .on_upgrade(move |socket| crate::rooms::serve(state, id, account, caller, ticket.g, socket)))
}
