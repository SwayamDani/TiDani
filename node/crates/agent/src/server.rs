// The agent's API, on 127.0.0.1 only, for the desktop app's main process. Every call carries
// the token from agent.json, which only this user can read. A browser page can't be the caller:
// a call naming any other host (DNS rebinding) or carrying an Origin is refused.

use axum::{
    body::Bytes,
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::Notify;

use crate::config::AppConfig;
use crate::supervisor::{Status, Supervisor};
use crate::{aligner, device, login, process, sources};

pub struct Agent {
    pub supervisor: Supervisor,
    pub token: String,
    /// `127.0.0.1:<port>`: the only Host a call may name.
    pub host: String,
    /// Set by POST /quit.
    pub quit: Notify,
}

type Shared = Arc<Agent>;

pub fn router(agent: Shared) -> Router {
    Router::new()
        .route(
            "/health",
            get(|| async {
                Json(serde_json::json!({ "agent": "tidani-node-agent", "version": env!("CARGO_PKG_VERSION") }))
            }),
        )
        .route("/status", get(status))
        .route("/identity", get(identity).put(set_identity))
        .route("/start", post(start))
        .route("/stop", post(stop))
        .route("/pause", post(pause))
        .route("/sources", get(list_sources).post(add_source).delete(remove_source))
        .route("/settings", get(get_settings).put(settings))
        .route("/autostart", get(autostart).post(set_autostart))
        .route("/app-opened", post(app_opened))
        .route("/quit", post(quit))
        .route("/aligner/{*rest}", any(forward))
        .layer(middleware::from_fn_with_state(agent.clone(), guard))
        .with_state(agent)
}

fn detail(status: StatusCode, text: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "detail": text.into() }))).into_response()
}

/// Equal without saying how much of it was.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn guard(State(agent): State<Shared>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host_ok = headers.get(header::HOST).is_some_and(|h| h.as_bytes() == agent.host.as_bytes());
    let token_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| same(t.as_bytes(), agent.token.as_bytes()));
    if !host_ok || headers.contains_key(header::ORIGIN) {
        return detail(StatusCode::FORBIDDEN, "Not allowed");
    }
    if !token_ok {
        return detail(StatusCode::UNAUTHORIZED, "Not signed in to the agent");
    }
    next.run(request).await
}

async fn status(State(agent): State<Shared>) -> Response {
    let status: Status = agent.supervisor.status().await;
    let config = AppConfig::load();
    let mut body = serde_json::to_value(status).unwrap_or_default();
    body["name"] = config.node_name.into();
    body["sharing"] = config.sharing.into();
    body["keep_sharing"] = config.keep_sharing.into();
    body["start_with_app"] = config.start_with_app.into();
    body["server_url"] = config.server_url.into();
    let (path, built) = process::aligner_info();
    body["aligner_path"] = path.into();
    body["aligner_built"] = built.into();
    Json(body).into_response()
}

async fn identity() -> Response {
    // The keychain may prompt or block: off the async threads.
    match tokio::task::spawn_blocking(device::public_key).await {
        Ok(Ok(public)) => Json(serde_json::json!({
            "device_public_key": public,
            "name": AppConfig::load().node_name,
            "hostname": hostname(),
        }))
        .into_response(),
        Ok(Err(e)) => detail(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// This computer's own name, as a first suggestion for its name in the workspace.
pub fn hostname() -> Option<String> {
    let raw = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
    };
    raw.map(|n| n.trim().trim_end_matches(".local").to_string()).filter(|n| !n.is_empty())
}

#[derive(Deserialize)]
struct Registration {
    /// What POST /aligner/register answered, as it answered it.
    registration: serde_json::Value,
    /// The API it was registered with.
    server_url: String,
}

async fn set_identity(Json(body): Json<Registration>) -> Response {
    match device::store_identity(&body.registration, &body.server_url) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => detail(StatusCode::UNPROCESSABLE_ENTITY, e),
    }
}

async fn start(State(agent): State<Shared>) -> Response {
    if !device::registered(&AppConfig::load()) {
        return detail(StatusCode::CONFLICT, "Set this computer up first");
    }
    match agent.supervisor.start().await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn stop(State(agent): State<Shared>) -> Response {
    match agent.supervisor.stop().await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

/// Stop for now, still sharing as far as the next start is concerned: the app closing with
/// "Keep sharing" off.
async fn pause(State(agent): State<Shared>) -> Response {
    agent.supervisor.pause().await;
    StatusCode::NO_CONTENT.into_response()
}

async fn list_sources() -> Response {
    Json(AppConfig::load().aligner_sources).into_response()
}

#[derive(Deserialize)]
struct SourcePath {
    path: String,
}

async fn add_source(State(agent): State<Shared>, Json(body): Json<SourcePath>) -> Response {
    let added = match sources::add(&body.path) {
        Ok(key) => key,
        Err(e) => return detail(StatusCode::CONFLICT, e),
    };
    if let Some(aligner) = agent.supervisor.aligner().await {
        if let Err(e) = aligner.add_source(&added).await {
            return detail(StatusCode::BAD_GATEWAY, e);
        }
        // Sharing a folder means its files should be readable: start reading them now. The folder
        // is already shared at this point, so a refusal here is logged, not reported as a failure
        // (the person can still press "Read files again").
        if let Err(e) = aligner.ingest_source(&added).await {
            eprintln!("node-agent: {e}");
        }
    }
    Json(serde_json::json!({ "path": added })).into_response()
}

async fn remove_source(State(agent): State<Shared>, Json(body): Json<SourcePath>) -> Response {
    let removed = match sources::remove(&body.path) {
        Ok(key) => key,
        Err(e) => return detail(StatusCode::NOT_FOUND, e),
    };
    // Must not be swallowed: this is what takes its contents out of the index.
    if let Some(aligner) = agent.supervisor.aligner().await {
        if let Err(e) = aligner.remove_source(&removed).await {
            return detail(StatusCode::BAD_GATEWAY, e);
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct Settings {
    keep_sharing: Option<bool>,
    start_with_app: Option<bool>,
}

async fn get_settings() -> Response {
    let c = AppConfig::load();
    Json(serde_json::json!({ "keep_sharing": c.keep_sharing, "start_with_app": c.start_with_app })).into_response()
}

async fn settings(Json(body): Json<Settings>) -> Response {
    match AppConfig::update(|c| {
        if let Some(on) = body.keep_sharing {
            c.keep_sharing = on;
        }
        if let Some(on) = body.start_with_app {
            c.start_with_app = on;
        }
    }) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn autostart() -> Response {
    match tokio::task::spawn_blocking(login::enabled).await {
        Ok(enabled) => Json(serde_json::json!({ "enabled": enabled })).into_response(),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct Autostart {
    enabled: bool,
}

async fn set_autostart(Json(body): Json<Autostart>) -> Response {
    let done =
        tokio::task::spawn_blocking(move || if body.enabled { login::install() } else { login::uninstall() }).await;
    match done {
        Ok(Ok(())) => Json(serde_json::json!({ "enabled": body.enabled })).into_response(),
        Ok(Err(e)) => detail(StatusCode::INTERNAL_SERVER_ERROR, e),
        Err(e) => detail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The app opened: share, if the person wants that, this computer is set up and it isn't
/// already. An explicit Stop holds only until the next time the app opens.
async fn app_opened(State(agent): State<Shared>) -> Response {
    let config = AppConfig::load();
    let idle = matches!(agent.supervisor.status().await, Status::Stopped | Status::Revoked | Status::Failed { .. });
    let started =
        config.start_with_app && device::registered(&config) && idle && agent.supervisor.start().await.is_ok();
    Json(serde_json::json!({ "started": started })).into_response()
}

async fn quit(State(agent): State<Shared>) -> Response {
    agent.quit.notify_one();
    StatusCode::NO_CONTENT.into_response()
}

async fn forward(State(agent): State<Shared>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("").trim_start_matches("/aligner");
    if !aligner::forwardable(method.as_str(), path) {
        return detail(StatusCode::NOT_FOUND, "Not Found");
    }
    let Some(running) = agent.supervisor.aligner().await else {
        return detail(StatusCode::SERVICE_UNAVAILABLE, "This computer isn't sharing");
    };
    let json = headers.get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"application/json"));
    let body = if json && !body.is_empty() {
        match serde_json::from_slice(&body) {
            Ok(v) => Some(v),
            Err(_) => return detail(StatusCode::UNPROCESSABLE_ENTITY, "The body isn't JSON"),
        }
    } else {
        None
    };
    match running.forward(method, path, body).await {
        Ok((status, value)) => {
            (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), Json(value)).into_response()
        }
        Err(e) => detail(StatusCode::BAD_GATEWAY, e),
    }
}
