//! Who is calling: a Silicon Accounts access token issued to `write`, checked locally against the
//! Accounts signing keys. The first time an account is seen it is registered with Silicon Ting,
//! and pending email invitations are matched to it.

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;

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

pub async fn active(state: &AppState, token: &str, uuid: &str) -> Result<(), ApiError> {
    let info = state.app().introspect(token).await
        .map_err(|_| ApiError::unavailable("Silicon Accounts could not verify this session. Try again shortly."))?;
    if !info.active || info.token_type.as_deref() != Some("access_token")
        || info.client_id.as_deref() != Some(&state.config.app_id) || info.sub.as_deref() != Some(uuid)
        || info.exp.is_none_or(|exp| exp <= time::OffsetDateTime::now_utc().unix_timestamp()) {
        return Err(ApiError::unauthorized());
    }
    Ok(())
}

pub async fn verify(state: &AppState, token: &str) -> Result<Caller, ApiError> {
    let app = state.app();
    let mut keys = state.jwks(false).await.map_err(ApiError::internal)?;
    let claims = match app.verify_access_token_locally(&keys, token) {
        Ok(c) => c,
        Err(_) => {
            // A new signing key: fetch the keys again once.
            keys = state.jwks(true).await.map_err(ApiError::internal)?;
            app.verify_access_token_locally(&keys, token).map_err(|_| {
                ApiError::unauthorized().hint("The access token isn't valid for Silicon Write (expired, or issued to another app). Sign in again.")
            })?
        }
    };
    active(state, token, &claims.sub).await?;
    let kind = match claims.kind {
        Some(silicon_accounts_client::types::AccountKind::Silicon) => "silicon",
        _ => "carbon",
    }
    .to_owned();
    let caller = Caller {
        uuid: claims.sub.clone(),
        id: claims.id.clone().unwrap_or_default(),
        kind,
        token: token.to_owned(),
        ..Default::default()
    };
    accounts::seen(state, &caller).await?;
    Ok(caller)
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
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use ed25519_dalek::{Signer as _, SigningKey};
    use serde_json::{Value, json};
    use silicon_accounts_client::AccountsClient;
    use silicon_accounts_client::types::Jwks;

    const ACCOUNTS: &str = "https://accounts.example.test";

    fn token(key: &SigningKey, claims: &Value) -> String {
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let input = format!("{}.{}", part(&json!({"alg": "EdDSA", "kid": "k1", "typ": "JWT"})), part(claims));
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(key.sign(input.as_bytes()).to_bytes()))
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
}
