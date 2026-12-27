//! Keeping a sign-in in the database for a short time without the database being able to use it.
//!
//! Whoever comes back for it brings a secret (a live ticket's, or the binding of a notification session). The table
//! keeps a hash of that secret to find the row, and the caller encrypted with a key made from the secret (HKDF, then
//! AES-256-GCM). A copy of the table is worth nothing without the secrets, and they are stored nowhere.

use aws_lc_rs::{aead, digest, hkdf, rand};
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// What a sealed caller is for. One made for one purpose can't be opened for the other.
#[derive(Clone, Copy)]
pub enum Use {
    Ticket,
    Notifications,
}

impl Use {
    fn name(self) -> &'static [u8] {
        match self {
            Use::Ticket => b"silicon-write live ticket",
            Use::Notifications => b"silicon-write notification session",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Kept {
    uuid: String,
    id: String,
    kind: String,
    token: String,
}

/// A new secret nobody can guess (256 random bits).
pub fn secret() -> ApiResult<String> {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes).map_err(ApiError::internal)?;
    Ok(B64.encode(bytes))
}

/// What the table knows a secret by.
pub fn hash(secret: &str, purpose: Use) -> String {
    let mut context = digest::Context::new(&digest::SHA256);
    context.update(purpose.name());
    context.update(b"\0");
    context.update(secret.as_bytes());
    B64.encode(context.finish().as_ref())
}

fn key(secret: &str, purpose: Use) -> ApiResult<aead::LessSafeKey> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"silicon-write sealed caller 1").extract(secret.as_bytes());
    let info = [purpose.name()];
    let okm = prk.expand(&info, &aead::AES_256_GCM).map_err(ApiError::internal)?;
    Ok(aead::LessSafeKey::new(aead::UnboundKey::from(okm)))
}

pub fn seal(secret: &str, purpose: Use, caller: &Caller) -> ApiResult<Vec<u8>> {
    let kept = Kept { uuid: caller.uuid.clone(), id: caller.id.clone(), kind: caller.kind.clone(), token: caller.token.clone() };
    let mut text = serde_json::to_vec(&kept).map_err(ApiError::internal)?;
    let mut nonce = [0u8; aead::NONCE_LEN];
    rand::fill(&mut nonce).map_err(ApiError::internal)?;
    key(secret, purpose)?
        .seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(purpose.name()), &mut text)
        .map_err(ApiError::internal)?;
    let mut sealed = nonce.to_vec();
    sealed.append(&mut text);
    Ok(sealed)
}

/// The caller, or nothing when the secret, the purpose or the bytes aren't the ones it was sealed with.
pub fn open(secret: &str, purpose: Use, sealed: &[u8]) -> Option<Caller> {
    let (nonce, text) = sealed.split_at_checked(aead::NONCE_LEN)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).ok()?;
    let mut text = text.to_vec();
    let text = key(secret, purpose).ok()?.open_in_place(nonce, aead::Aad::from(purpose.name()), &mut text).ok()?;
    let kept: Kept = serde_json::from_slice(text).ok()?;
    Some(Caller { uuid: kept.uuid, id: kept.id, kind: kept.kind, token: kept.token, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller() -> Caller {
        Caller { uuid: "u-1".into(), id: "c:ada".into(), kind: "carbon".into(), token: "the.access.token".into(), ..Default::default() }
    }

    #[test]
    fn only_the_secret_it_was_sealed_with_opens_a_caller() {
        let secret = secret().unwrap();
        let sealed = seal(&secret, Use::Ticket, &caller()).unwrap();
        let opened = open(&secret, Use::Ticket, &sealed).unwrap();
        assert_eq!((opened.uuid.as_str(), opened.id.as_str(), opened.token.as_str()), ("u-1", "c:ada", "the.access.token"));
        assert!(open(&super::secret().unwrap(), Use::Ticket, &sealed).is_none());
        assert!(open(&secret, Use::Notifications, &sealed).is_none());
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(open(&secret, Use::Ticket, &changed).is_none());
        assert!(open(&secret, Use::Ticket, &sealed[..5]).is_none());
        assert!(open(&secret, Use::Ticket, &[]).is_none());
    }

    #[test]
    fn what_is_stored_shows_neither_the_token_nor_the_secret() {
        let secret = secret().unwrap();
        let sealed = seal(&secret, Use::Ticket, &caller()).unwrap();
        for hidden in ["the.access.token", "c:ada", "u-1"] {
            assert!(!sealed.windows(hidden.len()).any(|w| w == hidden.as_bytes()));
        }
        let name = hash(&secret, Use::Ticket);
        assert!(!name.contains(&secret));
        assert_ne!(name, hash(&secret, Use::Notifications));
        // The same caller sealed twice looks different each time.
        assert_ne!(sealed, seal(&secret, Use::Ticket, &caller()).unwrap());
    }
}
