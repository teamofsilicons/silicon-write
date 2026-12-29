//! Who is calling: a Silicon Accounts access token issued to `write`, verified and cached by
//! [`TokenChecker`](silicon_accounts_client::TokenChecker), which listens to Accounts' sign-out
//! feed so sign-outs arrive within seconds (and at most 3 minutes if the feed is down). Irreversible
//! actions (deleting for good, handing over ownership) use [`LiveAuth`] to ask Accounts live.

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use silicon_accounts_client::types::{AccountKind, Introspection};

use crate::accounts;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Clone, Default)]
pub struct Caller {
    pub uuid: String,
    pub id: String,
    pub kind: String,
    pub token: String,
    pub organizations: std::sync::Arc<tokio::sync::OnceCell<crate::organizations::Context>>,
}

/// A caller who must be signed in.
pub struct Auth(pub Caller);

/// A caller verified live against Silicon Accounts right now, before actions that cannot be undone.
pub struct LiveAuth(pub Caller);

/// A caller who may be anonymous (public docs).
pub struct MaybeAuth(pub Option<Caller>);

fn bearer(parts: &Parts) -> Result<Option<String>, ApiError> {
    let Some(value) = parts.headers.get(axum::http::header::AUTHORIZATION) else { return Ok(None) };
    let (scheme, token) = value.to_str().ok().and_then(|v| v.split_once(' ')).ok_or_else(ApiError::unauthorized)?;
    if !scheme.eq_ignore_ascii_case("Bearer") || token.trim().is_empty() {
        return Err(ApiError::unauthorized());
    }
    Ok(Some(token.trim().to_owned()))
}

#[derive(serde::Deserialize)]
struct JwtIdentity {
    id: Option<String>,
    kind: Option<AccountKind>,
}

/// Reads `id` and `kind` from an access token whose signature `TokenChecker` has already verified,
/// as a fallback when an introspection stand-in omits those fields.
fn jwt_identity(token: &str) -> (Option<String>, Option<AccountKind>) {
    let Some(payload) = token.split('.').nth(1) else { return (None, None) };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload) else { return (None, None) };
    let Ok(parsed) = serde_json::from_slice::<JwtIdentity>(&bytes) else { return (None, None) };
    (parsed.id, parsed.kind)
}

async fn check_token(state: &AppState, token: &str, live: bool) -> Result<Introspection, ApiError> {
    let checked = if live {
        state.tokens.check_live(token).await
    } else {
        state.tokens.check(token).await
    };
    checked.map_err(|_| {
        ApiError::unavailable("Silicon Accounts could not verify this session. Try again shortly.")
    })
}

fn validate_introspection(
    state: &AppState,
    info: &Introspection,
    expected_uuid: Option<&str>,
) -> Result<String, ApiError> {
    let bad = || {
        ApiError::unauthorized().hint(
            "The access token isn't valid for Silicon Write (expired, or issued to another app). Sign in again.",
        )
    };
    if !info.active
        || info.token_type.as_deref() != Some("access_token")
        || info.client_id.as_deref() != Some(&state.config.app_id)
        || info.exp.is_none_or(|exp| exp <= time::OffsetDateTime::now_utc().unix_timestamp())
    {
        return Err(bad());
    }
    let Some(sub) = info.sub.as_deref().filter(|s| !s.is_empty()) else {
        return Err(bad());
    };
    if expected_uuid.is_some_and(|uuid| uuid != sub) {
        return Err(bad());
    }
    Ok(sub.to_owned())
}

pub async fn active(state: &AppState, token: &str, uuid: &str) -> Result<(), ApiError> {
    let info = check_token(state, token, false).await?;
    validate_introspection(state, &info, Some(uuid))?;
    Ok(())
}

async fn verify_with(state: &AppState, token: &str, live: bool) -> Result<Caller, ApiError> {
    let info = check_token(state, token, live).await?;
    let uuid = validate_introspection(state, &info, None)?;
    let (jwt_id, jwt_kind) = if info.id.is_some() && info.kind.is_some() {
        (None, None)
    } else {
        jwt_identity(token)
    };
    let kind = match info.kind.or(jwt_kind) {
        Some(AccountKind::Silicon) => "silicon",
        _ => "carbon",
    }
    .to_owned();
    let caller = Caller {
        uuid,
        id: info.id.or(jwt_id).unwrap_or_default(),
        kind,
        token: token.to_owned(),
        ..Default::default()
    };
    accounts::seen(state, &caller).await?;
    Ok(caller)
}

pub async fn verify(state: &AppState, token: &str) -> Result<Caller, ApiError> {
    verify_with(state, token, false).await
}

pub async fn verify_live(state: &AppState, token: &str) -> Result<Caller, ApiError> {
    verify_with(state, token, true).await
}

impl<S> FromRequestParts<S> for Auth
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let token = bearer(parts)?.ok_or_else(ApiError::unauthorized)?;
        let caller = verify(&state, &token).await?;
        crate::visitors::guard(&state, Some(&caller), parts.uri.path(), &parts.headers, &parts.method).await?;
        Ok(Auth(caller))
    }
}

impl<S> FromRequestParts<S> for LiveAuth
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let token = bearer(parts)?.ok_or_else(ApiError::unauthorized)?;
        let caller = verify_live(&state, &token).await?;
        crate::visitors::guard(&state, Some(&caller), parts.uri.path(), &parts.headers, &parts.method).await?;
        Ok(LiveAuth(caller))
    }
}

/// Someone sending a file: signed in, or sent here with a ticket for this one upload.
pub struct Uploader(pub Caller);

#[derive(serde::Deserialize)]
struct UploadTicket {
    ticket: Option<String>,
}

impl<S> FromRequestParts<S> for Uploader
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let query = axum::extract::Query::<UploadTicket>::try_from_uri(&parts.uri).ok();
        if let Some(ticket) = query.and_then(|q| q.0.ticket) {
            let state = AppState::from_ref(state);
            return Ok(Uploader(crate::live::upload_caller(&state, parts.uri.path(), &ticket).await?));
        }
        Ok(Uploader(Auth::from_request_parts(parts, state).await?.0))
    }
}

impl<S> FromRequestParts<S> for MaybeAuth
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let caller = match bearer(parts)? {
            Some(token) => Some(verify(&state, &token).await?),
            None => None,
        };
        crate::visitors::guard(&state, caller.as_ref(), parts.uri.path(), &parts.headers, &parts.method).await?;
        Ok(MaybeAuth(caller))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::response::sse::{Event, Sse};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use ed25519_dalek::{Signer as _, SigningKey};
    use futures::StreamExt;
    use serde_json::{Value, json};
    use silicon_accounts_client::types::Jwks;
    use silicon_accounts_client::{AccountsClient, TokenChecker, TokenCheckerOptions};
    use tokio::sync::{Mutex, broadcast};

    const ACCOUNTS: &str = "https://accounts.example.test";

    fn token(key: &SigningKey, claims: &Value) -> String {
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let input = format!("{}.{}", part(&json!({"alg": "EdDSA", "kid": "k1", "typ": "JWT"})), part(claims));
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(key.sign(input.as_bytes()).to_bytes()))
    }

    struct MockAccounts {
        issuer: String,
        key: SigningKey,
        introspects: AtomicUsize,
        revoked: Mutex<HashSet<String>>,
        unavailable: AtomicBool,
        stream_enabled: AtomicBool,
        sign_outs: broadcast::Sender<(i64, String)>,
        seq: AtomicUsize,
    }

    impl MockAccounts {
        async fn start(stream_enabled: bool) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let issuer = format!("http://{addr}");
            let (tx, _) = broadcast::channel(32);
            let mock = Arc::new(Self {
                issuer,
                key: SigningKey::from_bytes(&[7; 32]),
                introspects: AtomicUsize::new(0),
                revoked: Mutex::new(HashSet::new()),
                unavailable: AtomicBool::new(false),
                stream_enabled: AtomicBool::new(stream_enabled),
                sign_outs: tx,
                seq: AtomicUsize::new(1),
            });
            let router = Router::new()
                .route("/.well-known/openid-configuration", get(Self::discovery))
                .route("/.well-known/jwks.json", get(Self::jwks))
                .route("/v1/oauth/introspect", post(Self::introspect))
                .route("/v1/events/stream", get(Self::stream))
                .route("/v1/events/ack", post(|| async { StatusCode::OK }))
                .with_state(mock.clone());
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });
            (mock, task)
        }

        fn issue(&self, sub: &str, aud: &str, exp_offset: i64) -> String {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            token(&self.key, &json!({
                "iss": self.issuer,
                "sub": sub,
                "id": format!("c:{sub}"),
                "kind": "carbon",
                "aud": aud,
                "iat": now,
                "nbf": now,
                "exp": now + exp_offset,
                "jti": format!("j_{sub}_{exp_offset}"),
                "fid": format!("f_{sub}"),
                "mid": format!("{aud}:m_{sub}"),
            }))
        }

        async fn revoke(&self, sub: &str, push: bool) {
            self.revoked.lock().await.insert(sub.to_owned());
            if push {
                let id = self.seq.fetch_add(1, Ordering::SeqCst) as i64 + 1;
                let _ = self.sign_outs.send((id, sub.to_owned()));
            }
        }

        fn client(&self) -> AccountsClient {
            AccountsClient::builder()
                .base_url(&self.issuer)
                .allow_insecure_http(true)
                .max_retries(0)
                .build()
                .unwrap()
        }

        async fn discovery(State(mock): State<Arc<Self>>) -> impl IntoResponse {
            if mock.unavailable.load(Ordering::SeqCst) {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "down"}))).into_response();
            }
            Json(json!({
                "issuer": mock.issuer,
                "jwks_uri": format!("{}/.well-known/jwks.json", mock.issuer),
                "authorization_endpoint": format!("{}/authorize", mock.issuer),
                "token_endpoint": format!("{}/v1/oauth/token", mock.issuer),
            }))
            .into_response()
        }

        async fn jwks(State(mock): State<Arc<Self>>) -> impl IntoResponse {
            if mock.unavailable.load(Ordering::SeqCst) {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "down"}))).into_response();
            }
            Json(json!({
                "issuer": mock.issuer,
                "keys": [{
                    "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": "k1",
                    "x": URL_SAFE_NO_PAD.encode(mock.key.verifying_key().as_bytes()),
                }]
            }))
            .into_response()
        }

        async fn introspect(State(mock): State<Arc<Self>>, body: String) -> impl IntoResponse {
            mock.introspects.fetch_add(1, Ordering::SeqCst);
            if mock.unavailable.load(Ordering::SeqCst) {
                return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "down"}))).into_response();
            }
            let tok = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v["token"].as_str().map(str::to_owned))
                .or_else(|| {
                    body.split('&')
                        .filter_map(|pair| pair.split_once('='))
                        .find(|(k, _)| *k == "token")
                        .map(|(_, v)| v.to_owned())
                })
                .unwrap_or_default();
            let claims = tok
                .split('.')
                .nth(1)
                .and_then(|p| URL_SAFE_NO_PAD.decode(p).ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let Some(claims) = claims else {
                return Json(json!({"active": false})).into_response();
            };
            let sub = claims["sub"].as_str().unwrap_or_default();
            let revoked = mock.revoked.lock().await.contains(sub);
            if revoked {
                return Json(json!({"active": false})).into_response();
            }
            Json(json!({
                "active": true,
                "sub": sub,
                "id": claims["id"],
                "kind": claims["kind"],
                "aud": claims["aud"],
                "client_id": claims["aud"],
                "exp": claims["exp"],
                "token_type": "access_token",
            }))
            .into_response()
        }

        async fn stream(State(mock): State<Arc<Self>>) -> impl IntoResponse {
            if !mock.stream_enabled.load(Ordering::SeqCst) {
                return (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"}))).into_response();
            }
            let rx = mock.sign_outs.subscribe();
            let init = futures::stream::iter([
                Ok::<Event, std::convert::Infallible>(Event::default().id("1").event("reset").data("{}")),
                Ok(Event::default().event("ready").data("{}")),
            ]);
            let live = futures::stream::unfold(rx, |mut rx| async move {
                loop {
                    match rx.recv().await {
                        Ok((id, account_uuid)) => {
                            let ev = Ok::<Event, std::convert::Infallible>(
                                Event::default()
                                    .id(id.to_string())
                                    .event("signed_out")
                                    .data(json!({"account_uuid": account_uuid}).to_string()),
                            );
                            return Some((ev, rx));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            });
            Sse::new(init.chain(live)).into_response()
        }
    }

    /// Accounts signs ID tokens with the same key and for the same app. Only an access token, which names its
    /// sign-in (`fid`) and membership (`mid`), may reach the API.
    #[test]
    fn only_access_tokens_for_write_are_accepted() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let jwks: Jwks = serde_json::from_value(json!({"issuer": ACCOUNTS, "keys": [{
            "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": "k1",
            "x": URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes()),
        }]})).unwrap();
        let accounts = AccountsClient::builder().base_url(ACCOUNTS).build().unwrap();
        let app = accounts.as_app("write", "unused");
        let check = |claims: &Value| app.verify_access_token_locally(&jwks, &token(&key, claims));

        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let access = json!({
            "iss": ACCOUNTS, "sub": "11111111-1111-4111-8111-111111111111", "aud": "write",
            "iat": now, "nbf": now, "exp": now + 600, "jti": "j1", "fid": "f1", "mid": "write:m1",
        });
        assert!(check(&access).is_ok());

        let with = |name: &str, value: Value| {
            let mut claims = access.clone();
            claims[name] = value;
            claims
        };
        let without = |name: &str| {
            let mut claims = access.clone();
            claims.as_object_mut().unwrap().remove(name);
            claims
        };
        for name in ["fid", "mid"] {
            assert_eq!(check(&without(name)).unwrap_err().code(), "token_missing_claim", "{name}");
        }
        let id_token = json!({"iss": ACCOUNTS, "sub": access["sub"], "aud": "write", "iat": now, "exp": now + 600, "nonce": "n1"});
        assert!(check(&id_token).is_err());
        assert!(check(&with("aud", json!("remind"))).is_err());
        assert!(check(&with("iss", json!("https://accounts.elsewhere.test"))).is_err());
        assert!(check(&with("exp", json!(now - 600))).is_err());
        let other = SigningKey::from_bytes(&[8; 32]);
        assert!(app.verify_access_token_locally(&jwks, &token(&other, &access)).is_err());
    }

    #[tokio::test]
    async fn token_checker_asks_accounts_once_and_refuses_bad_tokens_locally() {
        let (mock, task) = MockAccounts::start(false).await;
        let checker = TokenChecker::new(mock.client(), "write", "sa_app_test");
        let good = mock.issue("11111111-1111-4111-8111-111111111111", "write", 600);

        for _ in 0..15 {
            let info = checker.check(&good).await.unwrap();
            assert!(info.active);
            assert_eq!(info.sub.as_deref(), Some("11111111-1111-4111-8111-111111111111"));
        }
        assert_eq!(mock.introspects.load(Ordering::SeqCst), 1, "one introspect for 15 checks");

        // Expired, wrong-audience, and forged tokens are refused locally without asking Accounts.
        let expired = mock.issue("11111111-1111-4111-8111-111111111111", "write", -60);
        let wrong_aud = mock.issue("11111111-1111-4111-8111-111111111111", "remind", 600);
        let forged = token(&SigningKey::from_bytes(&[9; 32]), &json!({
            "iss": mock.issuer, "sub": "u", "aud": "write",
            "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 600, "fid": "f", "mid": "write:m",
        }));
        for bad in [&expired, &wrong_aud, &forged, "not-a-jwt"] {
            assert!(!checker.check(bad).await.unwrap().active);
        }
        assert_eq!(mock.introspects.load(Ordering::SeqCst), 1, "bad tokens never ask Accounts");
        task.abort();
    }

    #[tokio::test]
    async fn check_live_always_asks_accounts_and_refuses_revoked_cached_token() {
        let (mock, task) = MockAccounts::start(false).await;
        let checker = TokenChecker::new(mock.client(), "write", "sa_app_test");
        let sub = "22222222-2222-4222-8222-222222222222";
        let tok = mock.issue(sub, "write", 600);

        assert!(checker.check(&tok).await.unwrap().active);
        assert_eq!(mock.introspects.load(Ordering::SeqCst), 1);

        // Revoke without pushing an event: cached check still returns active, but check_live asks Accounts immediately.
        mock.revoke(sub, false).await;
        assert!(checker.check(&tok).await.unwrap().active);
        assert_eq!(mock.introspects.load(Ordering::SeqCst), 1);

        assert!(!checker.check_live(&tok).await.unwrap().active);
        assert_eq!(mock.introspects.load(Ordering::SeqCst), 2);
        task.abort();
    }

    #[tokio::test]
    async fn signed_out_person_is_refused_via_stream_and_within_three_minutes_without_stream() {
        // Default fallback window is exactly 3 minutes.
        assert_eq!(TokenCheckerOptions::default().remember_for, Duration::from_secs(180));

        // 1. With the sign_outs stream connected, sign-out arrives within a second.
        let (mock, task) = MockAccounts::start(true).await;
        let checker = TokenChecker::new(mock.client(), "write", "sa_app_test");
        let sub = "33333333-3333-4333-8333-333333333333";
        let tok = mock.issue(sub, "write", 600);

        assert!(checker.check(&tok).await.unwrap().active);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !checker.hears_sign_outs() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(checker.hears_sign_outs(), "checker connected to sign_outs stream");

        mock.revoke(sub, true).await;
        let mut refused = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if !checker.check(&tok).await.unwrap().active {
                refused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(refused, "signed-out person refused immediately after sign_out push");
        task.abort();

        // 2. Without the stream (404), cached answers expire at remember_for (default 3 min).
        let (mock2, task2) = MockAccounts::start(false).await;
        let checker2 = TokenChecker::with_options(
            mock2.client(),
            "write",
            "sa_app_test",
            TokenCheckerOptions { remember_for: Duration::from_millis(120), ..Default::default() },
        );
        let tok2 = mock2.issue(sub, "write", 600);
        assert!(checker2.check(&tok2).await.unwrap().active);
        mock2.revoke(sub, false).await;
        assert!(checker2.check(&tok2).await.unwrap().active, "still cached before remember_for");
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(!checker2.check(&tok2).await.unwrap().active, "refused once remember_for elapses");
        task2.abort();
    }

    #[tokio::test]
    async fn unreachable_accounts_answers_unavailable_never_valid() {
        let (mock, task) = MockAccounts::start(false).await;
        mock.unavailable.store(true, Ordering::SeqCst);
        let checker = TokenChecker::new(mock.client(), "write", "sa_app_test");
        let tok = mock.issue("44444444-4444-4444-8444-444444444444", "write", 600);
        let err = checker.check(&tok).await.unwrap_err();
        assert!(matches!(err, silicon_accounts_client::Error::Unavailable { .. }), "got {err:?}");
        task.abort();
    }
}
