//! The converter as a program of its own: Write's backend asks it over HTTP, nobody else can reach it.
//! It has no secrets and needs no settings.
//!
//! `POST /v1/<operation>` takes a parcel and gives one back (`parcel.rs`; the operations are in `lib.rs`).
//! While it is full or stopping it answers 503, and the backend asks again.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::watch;
use write_converter::{Converter, Failure, OPERATIONS, Parcel, Programs};

/// The most one parcel may hold: an upload, or a doc's pictures.
const LARGEST: usize = 200 * 1024 * 1024;
/// How long a request waits here for a free place before the backend is told to come back.
const WAIT: Duration = Duration::from_secs(10);
/// After the signal to stop: how long requests are still taken, and when what still runs is cut off. The
/// backend asks again for what was cut off.
const KEEP_SERVING: Duration = Duration::from_secs(5);
const AT_MOST: Duration = Duration::from_secs(25);

struct App {
    converter: Converter,
    stopping: watch::Receiver<bool>,
}

fn number(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|n| n.trim().parse().ok()).filter(|n| (1..=64).contains(n)).unwrap_or(default)
}

#[tokio::main]
async fn main() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("CONVERTER_LOG").unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).json().flatten_event(true).init();
    std::panic::set_hook(Box::new(|panic| {
        tracing::error!(at = panic.location().map(|l| l.to_string()), "a part of the program broke off");
    }));
    #[cfg(target_os = "linux")]
    match confine::check().await {
        Ok(()) => tracing::info!(landlock = confine::landlock_version(), "the box around the converters works"),
        // Nothing runs without the box: each conversion fails when it can't be set up.
        Err(error) => tracing::error!(%error, landlock = confine::landlock_version(), "THE BOX AROUND THE CONVERTERS DOES NOT WORK HERE. No file is converted."),
    }
    let (stop, stopping) = watch::channel(false);
    // In the box LibreOffice can't be started through its starter `soffice` (see crates/confine).
    let programs = Programs { soffice: "/usr/lib/libreoffice/program/soffice.bin".into(), ..Programs::default() };
    let app = Arc::new(App { converter: Converter::new(programs, true, number("CONVERTER_AT_ONCE", 1)), stopping: stopping.clone() });
    let routes = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/v1/{operation}", post(convert))
        .with_state(app);
    let bind = std::env::var("CONVERTER_BIND").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let listener = match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%error, bind, "can't listen");
            std::process::exit(1);
        }
    };
    tracing::info!(bind, "the converter is listening");
    tokio::spawn(async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        tracing::info!("asked to stop");
        let _ = stop.send(true);
        std::future::pending::<()>().await;
    });
    let stopped = |after: Duration| {
        let mut stopping = stopping.clone();
        async move {
            let _ = stopping.wait_for(|stopping| *stopping).await;
            tokio::time::sleep(after).await;
        }
    };
    tokio::select! {
        result = std::future::IntoFuture::into_future(axum::serve(listener, routes).with_graceful_shutdown(stopped(KEEP_SERVING))) => result.expect("server"),
        () = stopped(AT_MOST) => tracing::warn!("stopped with a conversion still running"),
    }
    tracing::info!("stopped");
}

async fn ready(State(app): State<Arc<App>>) -> Response {
    if *app.stopping.borrow() { refused(StatusCode::SERVICE_UNAVAILABLE, "stopping", "") } else { "ready".into_response() }
}

fn refused(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

async fn convert(State(app): State<Arc<App>>, Path(operation): Path<String>, request: Request) -> Response {
    // Only names from the list get into the log.
    let Some(operation) = OPERATIONS.iter().find(|name| **name == operation) else {
        return refused(StatusCode::NOT_FOUND, "asked", "There is no such operation.");
    };
    // The place comes first, and only then the file: what waits uses no memory and no space.
    let Some(_slot) = app.converter.slot(WAIT).await else {
        return refused(StatusCode::SERVICE_UNAVAILABLE, "busy", "Another file is being converted.");
    };
    let Ok(body) = axum::body::to_bytes(request.into_body(), LARGEST).await else {
        return refused(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "That is too large to convert.");
    };
    let (size, begun) = (body.len(), std::time::Instant::now());
    let Some(parcel) = Parcel::unpack(&body) else {
        return refused(StatusCode::BAD_REQUEST, "asked", "That isn't a whole parcel.");
    };
    drop(body);
    let result = app.converter.convert(operation, parcel).await;
    let ms = begun.elapsed().as_millis() as u64;
    match result {
        Ok(parcel) => {
            let parcel = parcel.pack();
            tracing::info!(operation, size, made = parcel.len(), ms, "converted");
            parcel.into_response()
        }
        Err(Failure::Unreadable(why)) => {
            // The reason can quote the file, so it goes to the person and not into the log.
            tracing::info!(operation, size, ms, "the file couldn't be read");
            refused(StatusCode::UNPROCESSABLE_ENTITY, "unreadable", &why)
        }
        Err(Failure::TooLarge) => {
            tracing::warn!(operation, size, ms, "a file needs too much memory");
            refused(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "That is too large to convert.")
        }
        Err(Failure::Busy) => refused(StatusCode::SERVICE_UNAVAILABLE, "busy", "Another file is being converted."),
        Err(Failure::TooLong) => {
            tracing::warn!(operation, size, ms, "a conversion took too long");
            refused(StatusCode::GATEWAY_TIMEOUT, "too_long", "The conversion took too long.")
        }
        Err(Failure::Off(why)) => {
            tracing::error!(operation, why, "nothing can be converted");
            refused(StatusCode::NOT_IMPLEMENTED, "off", "Files can't be converted here.")
        }
        Err(Failure::Asked(why)) => refused(StatusCode::BAD_REQUEST, "asked", &why),
        Err(Failure::Internal(why)) => {
            tracing::error!(operation, why, "a conversion went wrong");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "internal", "The conversion went wrong.")
        }
    }
}
