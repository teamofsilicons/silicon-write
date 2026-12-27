//! Silicon Write's service: the API behind the web editor and the `write` CLI (docs/api.md).
//!
//! `write-api serve` (or no command) is the server. `write-api migrate` brings the database to the version
//! this program needs; run it once before an update. `write-api move-data` copies the uploaded files of an
//! old server into the bucket (`move_data.rs`). `write-api check-docs` checks that every doc loads completely
//! from its stored changes (`check_docs.rs`).

mod access;
mod archive;
mod check_docs;
mod accounts;
mod people;
mod organizations;
mod activity;
mod auth;
mod comments;
mod config;
mod content;
mod convert;
mod database;
mod error;
mod events;
mod files;
mod ids;
mod library;
mod live;
mod mail;
mod move_data;
mod notify;
mod rooms;
mod sealed;
mod service;
mod sharing;
mod state;
mod stopping;
mod timed;
mod ting;
mod versions;
mod views;
mod visitors;
mod voice;

use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post, put};
use silicon_accounts_client::AccountsClient;

use crate::config::Config;
use crate::state::{AppState, Inner};

fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(service::health))
        .route("/healthz", get(service::healthz))
        .route("/openapi.json", get(service::openapi))
        .route("/interface-api", get(service::interface_guide))
        .route("/readyz", get(service::readyz))
        .route("/me", get(library::me))
        .route("/organizations", get(organizations::me))
        .route("/organizations/{id}/settings", get(organizations::settings).put(organizations::update))
        .route("/people", get(people::list))
        .route("/people/lookup", get(people::lookup))
        .route("/contacts/connection", get(people::connection).put(people::set_connection))
        .route("/contacts", post(people::save))
        .route("/contacts/photos/{id}", get(people::photo))
        .route("/ting", get(ting::sessions::config))
        .route("/ting/live", get(ting::sessions::connect))
        .route("/docs/{id}/notifications", post(ting::sessions::watch))
        .route("/library", get(library::library))
        .route("/docs", get(library::all_docs).post(library::new_doc))
        .route("/docs/import", post(content::import_new))
        .route("/docs/{id}", get(library::get_doc).patch(library::patch_doc).delete(library::trash_doc))
        .route("/docs/{id}/archive", put(archive::doc))
        .route("/docs/{id}/restore", post(library::restore_doc))
        .route("/docs/{id}/permanently", delete(library::purge_doc))
        .route("/docs/{id}/copy", post(library::copy_doc))
        .route("/docs/{id}/convert", post(content::convert_pdf))
        .route("/docs/{id}/original", get(content::original))
        .route("/docs/{id}/import", post(content::import_into))
        .route("/docs/{id}/markdown", get(content::get_markdown).put(content::put_markdown))
        .route("/docs/{id}/prosemirror", get(content::get_prosemirror))
        .route("/docs/{id}/edits", post(content::post_edits))
        .route("/docs/{id}/export", get(content::export))
        .route("/docs/{id}/beautiful-pdf", get(content::beautiful_pdf))
        .route("/docs/{id}/beautiful-pdf/source", get(content::pdf_source))
        .route("/docs/{id}/assets", post(content::upload_asset))
        .route("/docs/{id}/backlinks", get(content::backlinks))
        .route("/docs/{id}/authorship", get(content::authorship))
        .route("/docs/{id}/live", post(live::ticket))
        .route("/docs/{id}/context", get(events::context))
        .route("/docs/{id}/events", get(events::watch))
        .route("/docs/{id}/join", get(events::join))
        .route("/docs/{id}/sharing", get(sharing::doc_members).post(sharing::share_doc))
        .route("/docs/{id}/sharing/{member}", patch(sharing::change_doc_member).delete(sharing::remove_doc_member))
        .route("/docs/{id}/public", put(sharing::set_public))
        .route("/docs/{id}/visits", post(visitors::visit).layer(DefaultBodyLimit::max(1024)))
        .route("/docs/{id}/viewers", get(visitors::list))
        .route("/docs/{id}/transfer", post(library::transfer_doc))
        .route("/docs/{id}/threads", get(comments::list).post(comments::create))
        .route("/docs/{id}/recordings", post(voice::upload).layer(DefaultBodyLimit::max(3 * 1024 * 1024 + 16384)))
        .route("/docs/{id}/recording-uploads", post(voice::begin_upload))
        .route("/recording-uploads/{id}", put(voice::upload_part).delete(voice::cancel_upload).layer(DefaultBodyLimit::max(3 * 1024 * 1024)))
        .route("/recording-uploads/{id}/finish", post(voice::finish_upload))
        .route("/recordings/{id}", get(voice::audio))
        .route("/recordings/{id}/transcribe", post(voice::transcribe))
        .route("/docs/{id}/suggestions", get(versions::suggestions))
        .route("/docs/{id}/suggestions/{action}", post(versions::decide_all))
        .route("/docs/{id}/suggestions/{sid}/{action}", post(versions::decide))
        .route("/docs/{id}/versions", get(versions::list))
        .route("/docs/{id}/versions/{seq}/markdown", get(versions::version_markdown))
        .route("/docs/{id}/versions/{seq}/name", put(versions::name_version).delete(versions::unname_version))
        .route("/docs/{id}/compare", get(versions::compare))
        .route("/docs/{id}/restore-version", post(versions::restore))
        .route("/docs/{id}/undo", post(versions::undo_account))
        .route("/docs/{id}/activity", get(activity::doc_activity))
        .route("/links", get(content::resolve_link))
        .route("/folders", get(library::all_folders).post(library::new_folder))
        .route("/folders/{id}", get(library::get_folder).patch(library::patch_folder).delete(library::trash_folder))
        .route("/folders/{id}/archive", put(archive::folder))
        .route("/folders/{id}/restore", post(library::restore_folder))
        .route("/folders/{id}/permanently", delete(library::purge_folder))
        .route("/folders/{id}/sharing", get(sharing::folder_members).post(sharing::share_folder))
        .route("/folders/{id}/sharing/{member}", patch(sharing::change_folder_member).delete(sharing::remove_folder_member))
        .route("/folders/{id}/transfer", post(library::transfer_folder))
        .route("/folders/{id}/activity", get(activity::folder_activity))
        .route("/transfers", get(library::transfers))
        .route("/transfers/{id}/{action}", post(library::decide_transfer))
        .route("/threads/{id}/comments", post(comments::reply))
        .route("/threads/{id}/read", post(comments::mark_read))
        .route("/threads/{id}/resolve", post(comments::resolve))
        .route("/threads/{id}/reopen", post(comments::reopen))
        .route("/comments/{id}", patch(comments::edit).delete(comments::delete))
        .route("/comments/{id}/reactions", post(comments::react))
        .route("/activity/{id}/undo", post(activity::undo))
        .route("/search", get(content::search))
        .route("/assets/{id}", get(content::get_asset))
        .route("/uploads", post(live::upload_ticket))
        .route("/live/{id}", get(live::connect))
        .route("/webhooks/accounts", post(service::accounts_webhook))
        .route("/dev/outbox", get(service::dev_outbox))
        .layer(DefaultBodyLimit::max(60 * 1024 * 1024))
        .layer(axum::middleware::map_response(error::plain_rejections))
        .layer(axum::middleware::from_fn(|request: axum::extract::Request, next: axum::middleware::Next| async move {
            let private = request.headers().contains_key(axum::http::header::AUTHORIZATION)
                || request.headers().contains_key("x-write-view-grants");
            let mut response = next.run(request).await;
            if private {
                response.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("private, no-store"));
            }
            response
        }))
        // The route as it is written above, never the address asked for: that can hold a ticket or an id.
        .layer(tower_http::trace::TraceLayer::new_for_http().make_span_with(|request: &axum::extract::Request| {
            let route = request.extensions().get::<axum::extract::MatchedPath>().map_or("", |path| path.as_str());
            tracing::info_span!("request", method = %request.method(), route)
        }))
        .layer(tower_http::cors::CorsLayer::new()
            .allow_origin(tower_http::cors::Any)
            .allow_methods([axum::http::Method::GET, axum::http::Method::HEAD, axum::http::Method::POST,
                axum::http::Method::PUT, axum::http::Method::PATCH, axum::http::Method::DELETE])
            .allow_headers([axum::http::header::AUTHORIZATION, axum::http::header::CONTENT_TYPE,
                axum::http::header::RANGE, axum::http::HeaderName::from_static("last-event-id"),
                axum::http::HeaderName::from_static("x-write-view-grants")])
            .expose_headers([axum::http::header::CONTENT_DISPOSITION, axum::http::header::CONTENT_RANGE,
                axum::http::header::ACCEPT_RANGES, axum::http::header::RETRY_AFTER]))
        .layer(axum::middleware::from_fn_with_state(state.clone(), service::count_requests))
        .with_state(state)
}

fn install_tls_provider() {
    // Accounts/reqwest and Ting enable different Rustls backends. Select one
    // before the Ting WebSocket builds its TLS config; automatic selection
    // panics when both aws-lc-rs and ring are enabled.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[cfg(test)]
mod tls_tests {
    #[test]
    fn websocket_tls_config_can_use_the_process_provider() {
        super::install_tls_provider();
        let _ = rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
    }
}

const USAGE: &str = "write-api [serve]    the server
write-api migrate    bring the database to the version this program needs, once before an update";

/// One line of JSON for each message; plain text on a developer's machine.
fn start_logs() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("WRITE_LOG").unwrap_or_else(|_| "info,sqlx=warn,tower_http=warn".into());
    let logs = tracing_subscriber::fmt().with_env_filter(filter);
    let json = match std::env::var("WRITE_LOG_FORMAT").as_deref() {
        Ok("json") => true,
        Ok("text") => false,
        _ => !config::development(),
    };
    if json { logs.json().flatten_event(true).init() } else { logs.init() }
    // Only where it went wrong: the message of a panic can hold a piece of a doc.
    std::panic::set_hook(Box::new(|panic| {
        tracing::error!(at = panic.location().map(|l| l.to_string()), "a part of the program broke off");
    }));
}

/// Says what is wrong and ends the program.
fn stop(problems: impl IntoIterator<Item = String>) -> ! {
    for problem in problems {
        tracing::error!("{problem}");
    }
    std::process::exit(2);
}

#[tokio::main]
async fn main() {
    install_tls_provider();
    start_logs();
    match std::env::args().nth(1).as_deref() {
        None | Some("serve") => serve(Config::from_env().unwrap_or_else(|problems| stop(problems))).await,
        Some("migrate") => {
            let config = config::Database::from_env().unwrap_or_else(|problems| stop(problems));
            if let Err(e) = database::migrate(&config).await {
                stop([format!("changing the database failed: {e:#}")]);
            }
        }
        Some("move-data") => {
            let asked = move_data::Asked::from_args(std::env::args().skip(2)).unwrap_or_else(|problem| stop([problem, move_data::USAGE.into()]));
            let config = config::Database::from_env().unwrap_or_else(|problems| stop(problems));
            let files = files::Files::new(&config::Storage::from_env().unwrap_or_else(|problems| stop(problems))).await;
            if let Err(e) = move_data::run(asked, &config, &files).await {
                stop([format!("moving the files stopped: {e:#}")]);
            }
        }
        Some("check-docs") => {
            let asked = check_docs::asked(std::env::args().skip(2)).unwrap_or_else(|problem| stop([problem, check_docs::USAGE.into()]));
            let config = config::Database::from_env().unwrap_or_else(|problems| stop(problems));
            match check_docs::run(&config, &asked).await {
                Ok(true) => {}
                Ok(false) => std::process::exit(1),
                Err(e) => stop([format!("checking the docs stopped: {e:#}")]),
            }
        }
        Some("help" | "--help" | "-h") => println!("{USAGE}\n{}\n{}", move_data::USAGE, check_docs::USAGE),
        Some(other) => {
            eprintln!("write-api: there is no command `{other}`.\n{USAGE}\n{}\n{}", move_data::USAGE, check_docs::USAGE);
            std::process::exit(2);
        }
    }
}

async fn serve(config: Config) {
    let db = database::pool(&config.database).unwrap_or_else(|e| stop([format!("WRITE_DATABASE_URL can't be used: {e}")]));
    let accounts = AccountsClient::builder()
        .base_url(config.accounts_url.clone())
        .allow_insecure_http(config.dev)
        .user_agent(format!("silicon-write/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_else(|e| stop([format!("the Silicon Accounts client couldn't start: {e}")]));
    let files = files::Files::new(&config.storage).await;
    let converter = convert::Converting::new(&config);
    let bind = config.bind.clone();
    let state = AppState(Arc::new(Inner {
        config,
        db,
        files,
        converter,
        accounts,
        jwks: Default::default(),
        rooms: Default::default(),
        http: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30)).build().expect("http client"),
        voice_slots: tokio::sync::Semaphore::new(2),
        ting: Default::default(),
        stopping: Default::default(),
        health: Default::default(),
    }));
    // Timed work. Its tables may be newer than this copy's start, so it waits for the database.
    let timed = tokio::spawn({
        let state = state.clone();
        async move {
            database::wait(&state).await;
            tokio::join!(ting::worker(state.clone()), mail::worker(state.clone()), files::delete_worker(state.clone()));
        }
    });
    tokio::spawn(ting::sessions::worker(state.clone()));
    // What the copies share. Its tables may be newer than this copy's start too.
    tokio::spawn({
        let state = state.clone();
        async move {
            database::wait(&state).await;
            rooms::shared::start(&state);
        }
    });
    let listener = tokio::net::TcpListener::bind(&bind).await.unwrap_or_else(|e| stop([format!("can't listen on {bind}: {e}")]));
    tracing::info!(%bind, "Silicon Write is listening");
    // Asked to stop: finish what runs, within a limit.
    {
        let state = state.clone();
        tokio::spawn(async move {
            stopping::signal().await;
            tracing::info!("asked to stop");
            state.stopping.begin();
        });
    }
    let server = axum::serve(listener, router(state.clone())).with_graceful_shutdown({
        let state = state.clone();
        async move {
            state.stopping.wait().await;
            tokio::time::sleep(stopping::keep_serving()).await;
        }
    });
    tokio::select! {
        () = async {
            server.into_future().await.expect("server");
            // A message that is just being sent is sent and marked, or another copy would send it again.
            let _ = timed.await;
        } => {}
        () = async {
            state.stopping.wait().await;
            tokio::time::sleep(stopping::AT_MOST).await;
        } => tracing::warn!("stopped with work still running"),
    }
    rooms::shared::leave(&state).await;
    tracing::info!("stopped");
}
