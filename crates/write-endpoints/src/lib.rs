//! Every address Silicon Write's Rust programs call. Nothing else spells one out.
//!
//! `<app>.teamofsilicons.com` is pages for people; `backend.<app>.teamofsilicons.com` is the app's
//! service. Programs call backends only; page addresses are only ever put in links.
//!
//! Each address can be changed without a new build. The first of these that is set wins: a
//! command-line flag, `SILICON_<APP>_BACKEND_URL` (or `SILICON_<APP>_URL` for pages), a saved
//! setting, the default below.

use url::{Host, Url};

/// Silicon Write's own service.
pub const WRITE_BACKEND: &str = "https://backend.write.teamofsilicons.com";
/// Silicon Write's pages: the editor, the library and the guide.
pub const WRITE_PAGES: &str = "https://write.teamofsilicons.com";
/// Silicon Accounts. This is where to call it, not the issuer (`iss`) named in its tokens.
pub const ACCOUNTS_BACKEND: &str = "https://backend.accounts.teamofsilicons.com";
/// Silicon Contacts.
pub const CONTACTS_BACKEND: &str = "https://backend.contacts.teamofsilicons.com";
/// Silicon Organizations.
pub const ORGANIZATIONS_BACKEND: &str = "https://backend.organizations.teamofsilicons.com";
// Silicon Ting has no default: without its address, Write keeps notifications in the outbox.

/// The environment variable that sets each address.
pub mod env {
    pub const WRITE_BACKEND: &str = "SILICON_WRITE_BACKEND_URL";
    pub const WRITE_PAGES: &str = "SILICON_WRITE_URL";
    pub const ACCOUNTS_BACKEND: &str = "SILICON_ACCOUNTS_BACKEND_URL";
    pub const CONTACTS_BACKEND: &str = "SILICON_CONTACTS_BACKEND_URL";
    pub const ORGANIZATIONS_BACKEND: &str = "SILICON_ORGANIZATIONS_BACKEND_URL";
    pub const TING_BACKEND: &str = "SILICON_TING_BACKEND_URL";
}

/// The address Write's service had until December 2026. Nothing calls it. Docs and pulled folders
/// saved before then hold it, and are still read, so nobody loses an image or an unsent edit.
pub const SAVED_BEFORE_2027: &str = "https://api.write.teamofsilicons.com";

/// Whether an address saved in a file or a doc is the backend at `now`.
pub fn saved_is(saved: &str, now: &str) -> bool {
    let trim = |url: &str| url.trim().trim_end_matches('/').to_owned();
    let (saved, now) = (trim(saved), trim(now));
    saved == now || (now == WRITE_BACKEND && saved == SAVED_BEFORE_2027)
}

/// The environment variable `name`, if it is set and not blank.
pub fn from_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

/// Checks a backend address before anything is sent to it: `https`, or `http` on this machine,
/// because sign-in tokens travel with the requests. Returns it without a trailing slash; the error
/// finishes the sentence "`<setting>` …".
pub fn check(url: &str) -> Result<String, String> {
    let url = url.trim().trim_end_matches('/');
    let parsed = Url::parse(url).map_err(|e| format!("is `{url}`, which is not a valid absolute URL ({e})."))?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("must be an address alone, without a user name, a password, a query or a #fragment.".into());
    }
    match parsed.scheme() {
        "https" => Ok(url.to_owned()),
        "http" if is_this_machine(&parsed) => Ok(url.to_owned()),
        _ => Err(format!("is `{url}`; it must use https (http is only for this machine, such as http://127.0.0.1:4371).")),
    }
}

fn is_this_machine(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_saved_under_the_earlier_address_is_still_ours() {
        assert!(saved_is("https://api.write.teamofsilicons.com/", WRITE_BACKEND));
        assert!(saved_is("http://127.0.0.1:4371/", "http://127.0.0.1:4371"));
        // Another company's backend is only ever itself.
        assert!(!saved_is(SAVED_BEFORE_2027, "https://backend.write.example.com"));
        assert!(!saved_is("https://api.write.teamofsilicons.com.example.com", WRITE_BACKEND));
        assert!(!saved_is(ACCOUNTS_BACKEND, WRITE_BACKEND));
    }

    #[test]
    fn plain_http_is_only_for_this_machine() {
        for ok in ["https://backend.write.example.com/", "http://localhost:9889", "http://127.0.0.1:4371", "http://[::1]:4371"] {
            assert_eq!(check(ok).unwrap(), ok.trim_end_matches('/'));
        }
        for refused in [
            "http://backend.write.example.com",
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "ftp://127.0.0.1",
            "backend.write.example.com",
            "https://user:pw@backend.write.example.com",
            "https://backend.write.example.com?x=1",
        ] {
            assert!(check(refused).is_err(), "{refused}");
        }
        assert!(!check("https://user:hunter2@example.com").unwrap_err().contains("hunter2"));
    }
}
