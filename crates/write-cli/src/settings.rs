//! Settings that stay between commands: `write config`, kept in `<home>/.write/config.json`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ctx::{emit, home_dir};
use crate::error::{CliError, CliResult};

/// The addresses a person can save. A flag or environment variable still wins over them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts_backend_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_backend_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_url: Option<String>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
#[allow(clippy::enum_variant_names)] // the names a person types
pub enum Key {
    /// Silicon Accounts' service: where you sign in
    AccountsBackendUrl,
    /// Silicon Write's service
    WriteBackendUrl,
    /// Silicon Write's pages, used in links
    WriteUrl,
}

impl Settings {
    fn slot(&mut self, key: Key) -> &mut Option<String> {
        match key {
            Key::AccountsBackendUrl => &mut self.accounts_backend_url,
            Key::WriteBackendUrl => &mut self.write_backend_url,
            Key::WriteUrl => &mut self.write_url,
        }
    }

    pub fn path(home: &Path) -> PathBuf {
        home.join(".write").join("config.json")
    }

    pub fn load(home: &Path) -> CliResult<Self> {
        let path = Self::path(home);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                CliError::new(
                    "settings_unreadable",
                    format!("The settings at {} could not be read ({e}).", path.display()),
                    "Fix the file, or delete it to go back to the defaults.",
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(CliError::io(format!("Could not read {}: {e}.", path.display()), e)),
        }
    }

    fn save(&self, home: &Path) -> CliResult<()> {
        let json = serde_json::to_vec_pretty(self).expect("settings serialize");
        crate::session::write_private(&Self::path(home), &json, "the settings")
    }
}

/// `write config`, `write config set KEY URL` and `write config unset KEY`.
pub enum Change {
    Set(Key, String),
    Unset(Key),
}

pub fn run(json_output: bool, home: Option<PathBuf>, change: Option<Change>) -> CliResult<()> {
    let home = home_dir(home)?;
    let mut settings = Settings::load(&home)?;
    match change {
        Some(Change::Set(key, url)) => {
            let url = write_endpoints::check(&url).map_err(|problem| {
                CliError::invalid(
                    format!("The address {problem}"),
                    "Give the whole address, such as https://backend.accounts.example.com.",
                )
            })?;
            *settings.slot(key) = Some(url);
            settings.save(&home)?;
        }
        Some(Change::Unset(key)) => {
            *settings.slot(key) = None;
            settings.save(&home)?;
        }
        None => {}
    }
    emit(json_output, &json!(settings), || {
        let lines: Vec<String> = [
            ("accounts-backend-url", &settings.accounts_backend_url),
            ("write-backend-url", &settings.write_backend_url),
            ("write-url", &settings.write_url),
        ]
        .iter()
        .map(|(name, value)| format!("{name:<22}{}", value.as_deref().unwrap_or("not set")))
        .collect();
        lines.join("\n")
    });
    Ok(())
}
