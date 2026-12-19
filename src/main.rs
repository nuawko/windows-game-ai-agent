mod agent;
mod ai;
mod geometry;
mod model;
mod orchestrator;
mod platform;
mod state;
mod store;
mod updater;

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, Result};
use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{delete, get},
    Json, Router,
};
use model::{ConfigUpdate, ConfigView, MemoryEntry, StateResponse};
use serde::Deserialize;
use serde_json::{json, Value};
use state::AppState;

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        let message = error.to_string();
        tracing::error!(%message, "request failed");
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message,
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.message}))).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

async fn index() -> Html<&'static str> {
    Html(include_str!("../web/index.html"))
}

async fn app_js() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../web/app.js"),
    )
        .into_response()
}

async fn styles_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../web/styles.css"),
    )
        .into_response()
}

async fn health(State(_state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"ok": true, "platform": AppState::platform_name()}))
}

async fn state_handler(State(state): State<Arc<AppState>>) -> ApiResult<Json<StateResponse>> {
    let snapshot = state.store.snapshot()?;
    let run = state.run_snapshot()?;
    let mut update = state.update_snapshot()?;
    update.enabled = snapshot.config.auto_update;
    Ok(Json(StateResponse {
        config: ConfigView::from(&snapshot.config),
        run,
        memories: snapshot.memories,
        events: snapshot.events,
        platform: AppState::platform_name().to_string(),
        update,
    }))
}

async fn screen_handler(State(_state): State<Arc<AppState>>) -> ApiResult<Response> {
    let captured = tokio::task::spawn_blocking(platform::capture_screen)
        .await
        .map_err(|error| ApiError::internal(format!("задача захвата прервана: {error}")))?
        .map_err(ApiError::internal)?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        captured.png,
    )
        .into_response())
}

async fn config_get(State(state): State<Arc<AppState>>) -> ApiResult<Json<ConfigView>> {
    Ok(Json(state.store.config_view()?))
}

async fn config_update(
    State(state): State<Arc<AppState>>,
    Json(update): Json<ConfigUpdate>,
) -> ApiResult<Json<ConfigView>> {
    let config = state
        .store
        .update_config(update)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    Ok(Json(config))
}

async fn update_check(State(state): State<Arc<AppState>>) -> ApiResult<Json<model::UpdateStatus>> {
    updater::request_check(state.clone());
    Ok(Json(state.update_snapshot()?))
}

async fn test_ai(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let config = state.store.config()?;
    let message = ai::test_connection(&config)
        .await
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(Json(json!({"ok": true, "message": message})))
}

#[derive(Debug, Deserialize)]
struct StartRequest {
    task: String,
}

async fn start_agent(
    State(state): State<Arc<AppState>>,
    Json(request): Json<StartRequest>,
) -> ApiResult<Json<model::RunState>> {
    agent::start(state.clone(), request.task)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    Ok(Json(agent::run_snapshot(&state)?))
}

async fn pause_agent(State(state): State<Arc<AppState>>) -> ApiResult<Json<model::RunState>> {
    let run = agent::pause(&state).map_err(|error| ApiError::internal(error))?;
    Ok(Json(run))
}

async fn stop_agent(State(state): State<Arc<AppState>>) -> ApiResult<Json<model::RunState>> {
    let run = agent::stop(&state).map_err(|error| ApiError::internal(error))?;
    Ok(Json(run))
}

#[derive(Debug, Deserialize)]
struct ProposalRequest {
    #[serde(alias = "proposal_id")]
    id: String,
}

async fn approve_agent(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ProposalRequest>,
) -> ApiResult<Json<model::RunState>> {
    let run = agent::approve(state, &request.id)
        .await
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(Json(run))
}

async fn reject_agent(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ProposalRequest>,
) -> ApiResult<Json<model::RunState>> {
    let run = agent::reject(&state, &request.id)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    Ok(Json(run))
}

#[derive(Debug, Deserialize)]
struct MemoryRequest {
    key: String,
    value: String,
}

async fn create_memory(
    State(state): State<Arc<AppState>>,
    Json(request): Json<MemoryRequest>,
) -> ApiResult<Json<MemoryEntry>> {
    let entry = state
        .store
        .add_memory(request.key.clone(), request.value)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    state
        .store
        .add_event("memory", format!("Память обновлена: {}", entry.key), None)
        .map_err(ApiError::internal)?;
    Ok(Json(entry))
}

async fn delete_memory(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    state
        .store
        .delete_memory(&key)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    state
        .store
        .add_event("memory", format!("Запись памяти удалена: {key}"), None)
        .map_err(ApiError::internal)?;
    Ok(Json(json!({"ok": true})))
}

async fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": "endpoint not found"})),
    )
        .into_response()
}

fn data_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("GAME_AI_AGENT_DATA_DIR") {
        return PathBuf::from(path);
    }
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("windows-game-ai-agent")
}

fn bind_address() -> Result<SocketAddr> {
    let host = std::env::var("GAME_AI_AGENT_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port = std::env::var("GAME_AI_AGENT_PORT")
        .unwrap_or_else(|_| "8765".to_string())
        .parse::<u16>()
        .context("GAME_AI_AGENT_PORT must be a valid port")?;
    let ip = host
        .parse::<IpAddr>()
        .context("invalid GAME_AI_AGENT_HOST")?;
    Ok(SocketAddr::new(ip, port))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("windows_game_ai_agent=info")
            }),
        )
        .init();
    let state = AppState::new(data_dir())?;
    let app = Router::new()
        .route("/", get(index))
        .route("/index.html", get(index))
        .route("/app.js", get(app_js))
        .route("/styles.css", get(styles_css))
        .route("/api/health", get(health))
        .route("/api/state", get(state_handler))
        .route("/api/screen", get(screen_handler))
        .route("/api/config", get(config_get).post(config_update))
        .route("/api/ai/test", get(test_ai))
        .route("/api/update/check", axum::routing::post(update_check))
        .route("/api/agent/start", axum::routing::post(start_agent))
        .route("/api/agent/pause", axum::routing::post(pause_agent))
        .route("/api/agent/stop", axum::routing::post(stop_agent))
        .route("/api/agent/approve", axum::routing::post(approve_agent))
        .route("/api/agent/reject", axum::routing::post(reject_agent))
        .route("/api/memories", axum::routing::post(create_memory))
        .route("/api/memories/:key", delete(delete_memory))
        .fallback(not_found)
        .with_state(state.clone());
    let address = bind_address()?;
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("не удалось открыть {address}"))?;
    tracing::info!(%address, "windows-game-ai-agent is running");
    updater::spawn_background(state);
    axum::serve(listener, app)
        .await
        .context("HTTP server failed")?;
    Ok(())
}
