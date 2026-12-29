//! Shared state for every request.

use std::sync::Arc;

use silicon_accounts_client::{AccountsClient, AppClient, TokenChecker};
use sqlx::PgPool;

use crate::config::Config;
use crate::rooms::Rooms;

#[derive(Clone)]
pub struct AppState(pub Arc<Inner>);

pub struct Inner {
    pub config: Config,
    pub db: PgPool,
    pub files: crate::files::Files,
    pub converter: crate::convert::Converting,
    pub accounts: AccountsClient,
    pub tokens: TokenChecker,
    pub rooms: Rooms,
    pub http: reqwest::Client,
    pub voice_slots: tokio::sync::Semaphore,
    pub ting: crate::ting::Ting,
    /// Says when this copy was asked to stop. Anything that stays open longer than a request ends then.
    pub stopping: crate::stopping::Stopping,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl Inner {
    /// Silicon Write acting as itself at Silicon Accounts.
    pub fn app(&self) -> AppClient<'_> {
        self.accounts.as_app(self.config.app_id.clone(), self.config.app_secret.clone())
    }
}
