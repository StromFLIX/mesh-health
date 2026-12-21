mod config;
mod incidents;
mod status;
mod store;
mod timeline;

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use mesh_health_core::{MAX_REPORT_BYTES, Report, load_config, unix_ms, valid_id};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use store::Db;
use subtle::ConstantTimeEq;

const FRONTEND: &str = include_str!("../../../frontend/index.html");
const STYLES: &str = include_str!("../../../frontend/assets/dashboard.css");
const SCRIPT: &str = include_str!("../../../frontend/assets/dashboard.js");
const QR_SCRIPT: &str = include_str!("../../../frontend/assets/qrcode.js");
const QR_LICENSE: &str = include_str!("../../../frontend/assets/MIT-qrcode.txt");
const FONT: &[u8] = include_bytes!("../../../frontend/assets/public-sans.woff2");
const FONT_LICENSE: &str = include_str!("../../../frontend/assets/OFL-Public-Sans.txt");
const ICON: &str = include_str!("../../../frontend/assets/icon.svg");
const BASIC_CHALLENGE: &str = "Basic realm=\"Mesh Health\", charset=\"UTF-8\"";

struct Vault {
    db: Db,
    servers: Vec<config::Server>,
    collector_tokens: HashMap<String, String>,
    read_credential: String,
    retention_ms: u64,
    dashboard_refresh_seconds: u64,
    dashboard_history_window: timeline::Window,
}

type AppState = Arc<Vault>;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let mut args = std::env::args_os().skip(1);
    let path = args.next().unwrap_or_else(|| "config/vault.toml".into());
    if path == "--help" || path == "-h" {
        println!("Usage: health-vault [path/to/vault.toml]");
        return Ok(());
    }
    if args.next().is_some() {
        bail!("expected one configuration path");
    }
    let config: config::Config = load_config(std::path::Path::new(&path))?;
    let config = config.prepare()?;
    let db = Db::open(&config.database)?;
    let app = Arc::new(Vault {
        db: db.clone(),
        servers: config.servers,
        collector_tokens: config.collector_tokens,
        read_credential: STANDARD.encode(format!("{}:{}", config.read_user, config.read_token)),
        retention_ms: config.retention_ms,
        dashboard_refresh_seconds: config.dashboard_refresh_seconds,
        dashboard_history_window: config.dashboard_history_window,
    });
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("listen on {}", config.listen))?;
    let prune = tokio::spawn(maintain(db, config.retention_ms));
    tracing::info!(listen = %listener.local_addr()?, dashboard = config.dashboard_enabled,
        collectors = app.servers.len(), "vault started");
    let result = axum::serve(listener, router(app, config.dashboard_enabled))
        .with_graceful_shutdown(shutdown_signal())
        .await;
    prune.abort();
    result.context("serve vault")
}

fn router(state: AppState, frontend: bool) -> Router {
    let mut read = Router::new()
        .route("/api/v1/status", get(snapshot))
        .route("/api/v1/incidents", get(past_incidents))
        .route("/api/v1/history/{collector}/{check}", get(history));
    if frontend {
        read = read
            .route(
                "/",
                get(|| async { asset("text/html; charset=utf-8", FRONTEND) }),
            )
            .route(
                "/assets/dashboard.css",
                get(|| async { asset("text/css; charset=utf-8", STYLES) }),
            )
            .route(
                "/assets/dashboard.js",
                get(|| async { asset("text/javascript; charset=utf-8", SCRIPT) }),
            )
            .route(
                "/assets/qrcode.js",
                get(|| async { asset("text/javascript; charset=utf-8", QR_SCRIPT) }),
            )
            .route(
                "/assets/MIT-qrcode.txt",
                get(|| async { asset("text/plain; charset=utf-8", QR_LICENSE) }),
            )
            .route(
                "/assets/public-sans.woff2",
                get(|| async { asset("font/woff2", FONT) }),
            )
            .route(
                "/assets/OFL-Public-Sans.txt",
                get(|| async { asset("text/plain; charset=utf-8", FONT_LICENSE) }),
            )
            .route(
                "/assets/icon.svg",
                get(|| async { asset("image/svg+xml", ICON) }),
            );
    }
    Router::new()
        .merge(read.route_layer(middleware::from_fn_with_state(state.clone(), require_read)))
        .route("/healthz", get(healthz))
        .route("/api/v1/collectors/{collector}/report", post(ingest))
        .layer(DefaultBodyLimit::max(MAX_REPORT_BYTES))
        .layer(middleware::from_fn(headers))
        .with_state(state)
}

fn asset(media: &'static str, body: impl IntoResponse) -> Response {
    ([(header::CONTENT_TYPE, media)], body).into_response()
}

async fn headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn authorized(headers: &HeaderMap, expected_scheme: &str, expected_secret: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .is_some_and(|(scheme, secret)| {
            scheme.eq_ignore_ascii_case(expected_scheme)
                && bool::from(secret.as_bytes().ct_eq(expected_secret.as_bytes()))
        })
}

async fn require_read(State(state): State<AppState>, request: Request, next: Next) -> Response {
    if !authorized(request.headers(), "basic", &state.read_credential) {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, BASIC_CHALLENGE)],
            "Read credentials required.",
        )
            .into_response();
    }
    next.run(request).await
}

async fn ingest(
    State(state): State<AppState>,
    Path(collector): Path<String>,
    request: Request,
) -> Response {
    let authenticated = state
        .collector_tokens
        .get(&collector)
        .is_some_and(|token| authorized(request.headers(), "bearer", token));
    if !authenticated {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    }
    let report = match Json::<Report>::from_request(request, &state).await {
        Ok(Json(report)) => report,
        Err(error) => return (error.status(), "Invalid report body.").into_response(),
    };
    if let Err(error) = report.validate() {
        return (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()).into_response();
    }
    match state
        .db
        .record(collector, report, unix_ms(), state.retention_ms)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Serialize)]
struct StatusResponse {
    #[serde(flatten)]
    snapshot: status::Snapshot,
    refresh_every_seconds: u64,
    app_history: AppHistory,
}

#[derive(Serialize)]
struct AppHistory {
    window: String,
    #[serde(flatten)]
    range: timeline::Range,
}

async fn snapshot(State(state): State<AppState>) -> Response {
    let now = unix_ms();
    let range = state.dashboard_history_window.range(now);
    let enrolled = state
        .servers
        .iter()
        .map(|server| server.id.clone())
        .collect();
    match state.db.latest(enrolled, range).await {
        Ok(reports) => Json(StatusResponse {
            snapshot: status::current(&state.servers, reports, now),
            refresh_every_seconds: state.dashboard_refresh_seconds,
            app_history: AppHistory {
                window: state.dashboard_history_window.label.clone(),
                range,
            },
        })
        .into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Serialize)]
struct IncidentResponse {
    window_days: u64,
    incidents: Vec<incidents::Incident>,
}

async fn past_incidents(State(state): State<AppState>) -> Response {
    let now = unix_ms();
    let window = incidents::WINDOW_MS.min(state.retention_ms);
    match state
        .db
        .incidents(state.servers.clone(), now.saturating_sub(window), now)
        .await
    {
        Ok(incidents) => Json(IncidentResponse {
            window_days: window / 86_400_000,
            incidents,
        })
        .into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    limit: Option<u32>,
}

async fn history(
    State(state): State<AppState>,
    Path((collector, check)): Path<(String, String)>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    if !state.collector_tokens.contains_key(&collector) || !valid_id(&check) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let limit = query.limit.unwrap_or(120);
    if !(1..=1_000).contains(&limit) {
        return (StatusCode::BAD_REQUEST, "limit must be 1–1000").into_response();
    }
    match state.db.history(collector, check, limit).await {
        Ok(samples) => Json(samples).into_response(),
        Err(error) => database_error(error),
    }
}

async fn healthz(State(state): State<AppState>) -> Response {
    match state.db.healthy().await {
        Ok(()) => (StatusCode::OK, "ok\n").into_response(),
        Err(error) => database_error(error),
    }
}

fn database_error(error: anyhow::Error) -> Response {
    tracing::error!(%error, "vault database request failed");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Vault storage is unavailable.",
    )
        .into_response()
}

async fn maintain(db: Db, retention_ms: u64) {
    let mut interval = tokio::time::interval(Duration::from_secs(900));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let now = unix_ms();
        let cutoff = now.saturating_sub(retention_ms);
        loop {
            let sweep = async {
                let raw = db.prune_batch(cutoff).await?;
                let summaries = db.prune_timeline(now).await?;
                Ok::<_, anyhow::Error>(raw >= 5_000 || summaries >= 1_000)
            };
            match sweep.await {
                Ok(false) => break,
                Ok(true) => tokio::time::sleep(Duration::from_millis(50)).await,
                Err(error) => {
                    tracing::warn!(%error, "could not enforce sample retention; will retry");
                    break;
                }
            }
        }
    }
}

async fn shutdown_signal() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("register SIGTERM handler");
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.expect("register Ctrl+C handler"),
        _ = terminate.recv() => {},
    }
}
