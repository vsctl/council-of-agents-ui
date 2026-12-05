//! Council — multi-agent chat app (Rust port).
//!
//! N "councillors" (agents) plus the user discuss a topic in round-robin order
//! in a browser. All agents hit the same llama.cpp OpenAI-compatible endpoint —
//! this box runs one model at a time, so the agents differ only in *identity*,
//! not model. Each agent picks its own name and a private stance before its
//! first reply. TTS is a separate Python sidecar (the app just talks to it over
//! a local port).
//!
//! Concurrency model (mirrors the Python original):
//!   - `std::sync::Mutex<ServerState>` — state lock, NEVER held across LLM/TTS
//!     network calls (prompt built under the lock, released, call, re-locked).
//!   - `llm.lock` — a global serial guard so exactly one LLM call runs at a time.
//!   - a long-lived worker thread drives Start mode; Next-turn spawns a thread.

mod api;
mod avatar;
mod fonts;
mod identity;
mod llm;
mod names;
mod state;
mod turn;
mod tts;
mod worker;

use tower_http::cors::CorsLayer;

/// The embedded frontend (see build.rs). Falls back to a notice if the build
/// script didn't run (e.g. `cargo test`).
const INDEX_HTML: &str = include_str!(concat!(env!("OUT_DIR"), "/index.html"));

/// A shared, cheap-to-clone handle the worker and every handler use.
type AppCtx = llm::Ctx;

#[tokio::main]
async fn main() {
    tracing_init();

    let cfg = llm::Config::from_env();
    // Provider persistence is the frontend's job (a page-local cookie re-applies
    // via POST /api/llm-config on load); the server itself never writes to disk.
    let cfg_port = cfg.port;
    let cfg_llm_url = cfg.provider.load().url.clone();

    let ctx = AppCtx::new(cfg);

    // Start the worker thread (Start mode). Mirrors Python's before_request
    // hook: it's born now, at server start, as a plain daemon-ish thread.
    let worker_ctx = ctx.clone();
    std::thread::spawn(move || crate::worker::worker_loop(worker_ctx));
    log(&format!("worker thread started"));

    let app = build_router(ctx);

    let addr = std::net::SocketAddr::from(([0, 0, 0, 0], cfg_port));
    log(&format!("council up on :{cfg_port} → {cfg_llm_url}"));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind");
    axum::serve(listener, app).await.expect("serve");
}

fn build_router(ctx: AppCtx) -> axum::Router {
    let cors = CorsLayer::permissive();
    axum::Router::new()
        .route("/", axum::routing::get(api::index))
        .route("/api/state", axum::routing::get(api::api_state))
        .route("/api/stream", axum::routing::get(api::api_stream))
        .route(
            "/api/config",
            axum::routing::post(api::api_config),
        )
        .route(
            "/api/user-message",
            axum::routing::post(api::api_user_message).delete(api::api_user_message_delete),
        )
        .route("/api/start", axum::routing::post(api::api_start))
        .route("/api/stop", axum::routing::post(api::api_stop))
        .route(
            "/api/next-turn",
            axum::routing::post(api::api_next_turn),
        )
        .route("/api/reset", axum::routing::post(api::api_reset))
        .route("/api/roll-topic", axum::routing::post(api::api_roll_topic))
        .route(
            "/api/reroll-identities",
            axum::routing::post(api::api_reroll_identities),
        )
        .route("/api/llm-config", axum::routing::post(api::api_llm_config))
        .route("/api/export", axum::routing::get(api::api_export))
        .route("/api/import", axum::routing::post(api::api_import))
        .route("/fonts/{file}", axum::routing::get(api::fonts))
        .route("/api/avatar/{slot}", axum::routing::get(api::api_avatar))
        .route("/api/tts/{msg_id}", axum::routing::get(api::api_tts))
        .route("/api/tts/preview", axum::routing::get(api::api_tts_preview))
        .route(
            "/api/voices",
            axum::routing::get(api::api_voices_get).post(api::api_voices_post),
        )
        .route("/api/llm", axum::routing::get(api::api_llm))
        .layer(cors)
        .with_state(ctx)
}

/// Minimal logging helper (matches the Python `[council HH:MM:SS] msg` shape).
/// Reachable from any module as `crate::log(...)` since it's at the crate root.
pub fn log(msg: &str) {
    let now = time::OffsetDateTime::now_utc();
    eprintln!("[council {:02}:{:02}:{:02}] {msg}", now.hour(), now.minute(), now.second());
}

/// No-op hook for optional tracing; the app uses the simple `log` helper.
fn tracing_init() {}
