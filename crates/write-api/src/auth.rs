//! Who is calling: a Silicon Accounts access token issued to `write`, checked locally against the
//! Accounts signing keys. The first time an account is seen it is registered with Silicon Ting,
//! and pending email invitations are matched to it.

use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;

use crate::accounts;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Clone)]
pub struct Caller {
    pub uuid: String,
    pub id: String,
    pub kind: String,
    pub token: String,
}

/// A caller who must be signed in.
pub struct Auth(pub Caller);

/// A caller who may be anonymous (public docs).
pub struct MaybeAuth(pub Option<Caller>);

fn bearer(parts: &Parts) -> Option<String> {
    let value = parts.headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ").or_else(|| value.strip_prefix("bearer "))?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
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
        let token = bearer(parts).ok_or_else(ApiError::unauthorized)?;
        let caller = verify(&state, &token).await?;
        crate::visitors::guard(&state, Some(&caller), parts.uri.path(), &parts.headers, &parts.method).await?;
        Ok(Auth(caller))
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
        let caller = match bearer(parts) {
            Some(token) => Some(verify(&state, &token).await?),
            None => None,
        };
        crate::visitors::guard(&state, caller.as_ref(), parts.uri.path(), &parts.headers, &parts.method).await?;
        Ok(MaybeAuth(caller))
    }
}

#[cfg(test)]
mod access_token_tests {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use ed25519_dalek::{Signer as _, SigningKey};
    use serde_json::json;
    use silicon_accounts_client::{Jwks, VerifyOptions, verify_access_token};

    #[test]
    fn pinned_verifier_rejects_id_token_for_write() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let jwks: Jwks = serde_json::from_value(json!({"keys":[{"kty":"OKP","crv":"Ed25519",
            "kid":"test-key","x":URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes())}]})).unwrap();
        let issuer = "https://accounts.example.test";
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let header = json!({"alg":"EdDSA", "kid":"test-key", "typ":"JWT"});
        let mut claims = json!({"iss":issuer,"sub":"11111111-1111-4111-8111-111111111111",
            "aud":"write","iat":now,"exp":now+600});
        let sign = |claims: &serde_json::Value| {
            let input = format!("{}.{}",URL_SAFE_NO_PAD.encode(header.to_string()),URL_SAFE_NO_PAD.encode(claims.to_string()));
            format!("{input}.{}",URL_SAFE_NO_PAD.encode(key.sign(input.as_bytes()).to_bytes()))
        };
        let id = sign(&claims);
        claims["nbf"] = json!(now); claims["jti"] = json!("test");
        claims["mid"] = json!("write:test"); claims["fid"] = json!("test-family");
        let access = sign(&claims);
        let options = VerifyOptions::for_app("write").with_issuer(issuer);
        assert!(verify_access_token(&jwks,&access,&options).is_ok());
        assert!(verify_access_token(&jwks,&id,&options).is_err());
    }
}
