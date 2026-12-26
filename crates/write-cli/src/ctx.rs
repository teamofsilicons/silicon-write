//! What every command needs: URLs, the session, the API client and output.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use silicon_write_client::Client;

use crate::error::{CliError, CliResult};
use crate::session::{SessionProvider, Store};
use crate::settings::Settings;

pub struct Ctx {
    pub json: bool,
    /// Silicon Write's service.
    pub api_url: String,
    /// Silicon Accounts' service.
    pub accounts_url: String,
    /// Silicon Write's pages, only for links.
    pub web_url: String,
    pub store: Store,
    pub provider: Arc<SessionProvider>,
    pub client: Client,
    pub signed_in: bool,
}

pub struct Options {
    pub dangerously_use_em_dash: bool,
    pub json: bool,
    /// From a flag or the environment, as are the next two.
    pub api_url: Option<String>,
    pub accounts_url: Option<String>,
    pub web_url: Option<String>,
    pub home: Option<PathBuf>,
}

pub fn home_dir(explicit: Option<PathBuf>) -> CliResult<PathBuf> {
    if let Some(home) = explicit.filter(|h| !h.as_os_str().is_empty()) {
        return Ok(home);
    }
    std::env::home_dir().ok_or_else(|| {
        CliError::invalid(
            "Could not find your home directory.",
            "Pass --home DIR or set SILICON_HOME.",
        )
    })
}

fn checked(app: &str, flag: &str, url: &str) -> CliResult<String> {
    write_endpoints::check(url).map_err(|problem| {
        CliError::invalid(
            format!("The {app} address {problem}"),
            format!("Pass {flag} with the whole address, or see the saved one with `write config`."),
        )
    })
}

/// Prints a result: JSON on stdout with `--json`, otherwise the readable text.
pub fn emit<T: Serialize + ?Sized>(json: bool, value: &T, readable: impl FnOnce() -> String) {
    let mut out = std::io::stdout().lock();
    if json {
        let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".into());
        let _ = writeln!(out, "{text}");
    } else {
        let text = readable();
        if !text.is_empty() {
            let _ = if text.ends_with('\n') {
                write!(out, "{text}")
            } else {
                writeln!(out, "{text}")
            };
        }
    }
}

impl Ctx {
    pub fn new(options: Options) -> CliResult<Self> {
        let home = home_dir(options.home)?;
        let settings = Settings::load(&home)?;
        // A flag or environment variable wins, then a saved setting, then the default.
        let accounts_url = options
            .accounts_url
            .or(settings.accounts_backend_url)
            .unwrap_or_else(|| write_endpoints::ACCOUNTS_BACKEND.to_owned());
        let accounts_url = checked("Silicon Accounts", "--accounts-backend-url", &accounts_url)?;
        let api_url = options
            .api_url
            .or(settings.write_backend_url)
            .unwrap_or_else(|| write_endpoints::WRITE_BACKEND.to_owned());
        let api_url = checked("Silicon Write", "--write-backend-url", &api_url)?;
        // Only a sign-in made at this Accounts: its tokens never go to another.
        let store = Store::new(&home, &accounts_url);
        let session = store.load()?;
        let web_url = options
            .web_url
            .or(settings.write_url)
            .unwrap_or_else(|| write_endpoints::WRITE_PAGES.to_owned());
        let web_url = web_url.trim().trim_end_matches('/').to_owned();
        let signed_in = session.is_some();
        let replace_em_dashes = session.as_ref().is_some_and(|s| s.account.kind == "silicon")
            && !options.dangerously_use_em_dash;
        let provider = Arc::new(SessionProvider::new(store.clone(), session));
        let client = Client::builder()
            .base_url(&api_url)
            .user_agent(format!("write/{}", env!("CARGO_PKG_VERSION")))
            .build()?
            .with_token_provider(provider.clone())
            .with_em_dash_replacement(replace_em_dashes);
        Ok(Self {
            json: options.json,
            api_url,
            accounts_url,
            web_url,
            store,
            provider,
            client,
            signed_in,
        })
    }

    /// Prints the result: JSON on stdout with `--json`, otherwise the readable text.
    pub fn emit<T: Serialize + ?Sized>(&self, value: &T, readable: impl FnOnce() -> String) {
        emit(self.json, value, readable);
    }

    /// The command-line guide.
    pub fn docs_url(&self) -> String {
        format!("{}/docs", self.web_url)
    }

    pub fn require_session(&self) -> CliResult<()> {
        if self.signed_in {
            Ok(())
        } else {
            Err(self.store.signed_out_error())
        }
    }
}
