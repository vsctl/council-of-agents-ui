//! `council-tts` — the Council's self-contained text-to-speech service.
//!
//! This is the *service* the main `council` app talks to over a known local
//! API (the same shape the old sidecar had):
//!
//!     GET  /health   -> {"up": true, "voices": 26, "ready": <model loaded>}
//!     GET  /voices   -> {"voices": ["alba", ...]}
//!     POST /tts      {"text": "...", "voice": "alba"}  ->  24 kHz mono WAV
//!
//! **What's Rust here:** the whole service surface — the axum HTTP layer, the
//! voice list, the readiness state, the model-load lifecycle, and the container.
//! The one thing that is *not* Rust is the inference graph itself (Mimi decoder
//! + flow-matching LM + SEA-Net vocoder): that is ~2,500 lines of pure PyTorch
//! with no Rust port, so we drive the MIT-licensed pocket-tts engine as a thin,
//! isolated backend. We run it on **CPU** with the **same model + the 26 voice
//! embeddings**, bundled into this image — so this service is self-contained
//! and never reaches into any other checkout on the box.
//!
//! Design: the backend (pocket-tts / torch) is a separate OS process — torch is
//! not linkable into a Rust binary. We spawn it once, keep it warm, and talk to
//! it over a localhost port. The Rust service is the front door; the backend is
//! the engine. CPU-only: `TTS_NUM_THREADS` caps the backend's thread pool so it
//! doesn't grab every core (the council's LLM runs on the same box).

use std::process::{Command, Stdio};

use axum::{
    response::IntoResponse,
    extract::State,
    http::StatusCode,
    response::Response,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use tokio::sync::RwLock;

/// The 26 built-in voices (the same set the app's voice-mask tracks). The name
/// is what the app stores + shows; the backend resolves it to the bundled
/// embedding under `models/embeddings/<voice>.safetensors`.
const VOICES: &[&str] = &[
    "cosette", "marius", "javert", "alba", "jean", "anna", "vera", "fantine",
    "charles", "paul", "eponine", "azelma", "george", "mary", "jane", "michael",
    "eve", "bill_boerst", "peter_yearsley", "stuart_bell", "caro_davy",
    "giovanni", "lola", "juergen", "rafael", "estelle",
];

/// The URL the *backend* (pocket-tts process) listens on. Internal only.
const BACKEND_URL: &str = "http://127.0.0.1:8095";

/// Shared state: the model-ready flag. (The backend child is fire-and-forget;
/// if it dies, /tts returns 500 and the app's toggle disables gracefully.)
#[derive(Clone)]
struct Ctx {
    ready: std::sync::Arc<RwLock<bool>>,
}

#[derive(Deserialize)]
struct TtsBody {
    text: String,
    voice: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8094);
    let models_dir = std::env::var("TTS_MODELS_DIR").unwrap_or_else(|_| "models".to_string());

    ensure_models(&models_dir)?;

    let ready = std::sync::Arc::new(RwLock::new(false));

    // Spawn the backend (warm python process) once; it binds 8095 and stays up.
    let _backend = spawn_backend(&models_dir);

    // Preload the model in the background so the first UI click is instant.
    {
        let ready = ready.clone();
        tokio::spawn(async move { preload(ready).await });
    }

    let ctx = Ctx { ready };
    let app = Router::new()
        .route("/health", get(health))
        .route("/voices", get(voices))
        .route("/tts", post(tts))
        .with_state(ctx);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    println!("[council-tts] listening on :{port} (models: {models_dir})");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

// ── handlers ─────────────────────────────────────────────────────────────────

async fn health(State(ctx): State<Ctx>) -> Json<serde_json::Value> {
    let ready = *ctx.ready.read().await;
    Json(serde_json::json!({ "up": true, "voices": VOICES.len(), "ready": ready }))
}

async fn voices() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "voices": VOICES }))
}

async fn tts(State(ctx): State<Ctx>, Json(d): Json<TtsBody>) -> Result<Response, StatusCode> {
    let voice = d.voice.trim().to_string();
    let text = d.text.trim().to_string();
    if text.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !VOICES.contains(&voice.as_str()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !*ctx.ready.read().await {
        return Err(StatusCode::SERVICE_UNAVAILABLE); // model still loading
    }
    match synth(&voice, &text) {
        Some(wav) => {
            if *ctx.ready.read().await == false {
                *ctx.ready.write().await = true;
            }
            Ok((StatusCode::OK, [("Content-Type", "audio/wav")], wav).into_response())
        }
        None => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// Ask the backend for WAV bytes. Returns None on any failure.
fn synth(voice: &str, text: &str) -> Option<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .ok()?;
    let r = client
        .post(format!("{BACKEND_URL}/tts"))
        .json(&serde_json::json!({ "text": text, "voice": voice }))
        .send()
        .ok()?;
    if r.status().is_success() {
        r.bytes().ok().map(|b| b.to_vec())
    } else {
        None
    }
}

// ── backend control ──────────────────────────────────────────────────────────

/// Spawn the pocket-tts backend (a warm python process) pointed at our models.
/// It binds BACKEND_PORT and stays up for the life of the service.
fn spawn_backend(models_dir: &str) -> Option<std::process::Child> {
    let py = std::env::var("TTS_PY").unwrap_or_else(|_| "python3".to_string());
    let mut cmd = Command::new(&py);
    cmd.arg("-c")
        .arg(build_backend_code())
        .env("TTS_NUM_THREADS", std::env::var("TTS_NUM_THREADS").unwrap_or_else(|_| "4".into()))
        .env("TTS_MODEL", format!("{models_dir}/model.safetensors"))
        .env("TTS_TOKENIZER", format!("{models_dir}/tokenizer.model"))
        .env("TTS_VOICE_DIR", format!("{models_dir}/embeddings"))
        .env("HF_HUB_OFFLINE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    match cmd.spawn() {
        Ok(c) => {
            println!("[council-tts] backend spawned (pid {})", c.id());
            Some(c)
        }
        Err(e) => {
            eprintln!("[council-tts] failed to spawn backend: {e}");
            None
        }
    }
}

/// The inline backend program. All of it is owned by this service (no separate
/// python file to ship). It patches the stock config (in the pocket-tts package
/// CONFIGS_DIR) to point at the bundled no-voice-cloning weights, loads the
/// model once, caches per-voice states, and serves /tts → 24 kHz WAV.
fn build_backend_code() -> String {
    r#"
import os, json, wave, io, yaml
import numpy as np, torch
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
os.environ.setdefault("HF_HUB_OFFLINE", "1")
torch.set_num_threads(int(os.environ.get("TTS_NUM_THREADS", "4")))
from pocket_tts import TTSModel
from pocket_tts.models.tts_model import CONFIGS_DIR

cfgp = CONFIGS_DIR / "english.yaml"
stock = yaml.safe_load(cfgp.read_text())
stock["weights_path"] = os.environ.get("TTS_MODEL", stock.get("weights_path"))
# Point the text tokenizer at the bundled LOCAL file (pocket-tts resolves a
# local path directly, no Hub fetch). This makes the service fully offline.
tok = os.environ.get("TTS_TOKENIZER")
if tok and os.path.exists(tok):
    def _point_tokenizer(node):
        if isinstance(node, dict):
            for k, v in node.items():
                if k == "tokenizer_path":
                    node[k] = tok
                else:
                    _point_tokenizer(v)
        elif isinstance(node, list):
            for item in node:
                _point_tokenizer(item)
    _point_tokenizer(stock)
cfgp.write_text(yaml.safe_dump(stock))
model = TTSModel.load_model()
print("[council-tts] model loaded (sr=%d)" % model.sample_rate, flush=True)
model_states = {}
# Map each voice name -> its bundled LOCAL embedding. Loading a .safetensors
# path bypasses the named-voice lookup (which would hit the HF cache), so the
# service is fully offline. TTS_VOICE_DIR = dir holding <voice>.safetensors.
VOICE_DIR = os.environ.get("TTS_VOICE_DIR", "")
def voice_path(name):
    if VOICE_DIR:
        p = os.path.join(VOICE_DIR, name + ".safetensors")
        if os.path.exists(p):
            return p
    return name  # fall back to the name (named-voice path)

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def _send(self, code, body, ctype):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path == "/health":
            self._send(200, json.dumps({"up": True, "ready": True}).encode(), "application/json")
        else:
            self._send(404, b"{}", "application/json")
    def do_POST(self):
        if self.path != "/tts":
            self._send(404, b"{}", "application/json"); return
        try:
            d = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))) or b"{}")
        except Exception:
            self._send(400, b"{}", "application/json"); return
        text = str(d.get("text", "")).strip(); voice = str(d.get("voice", ""))
        if not text:
            self._send(400, b"{}", "application/json"); return
        st = model_states.get(voice)
        if st is None:
            try:
                st = model.get_state_for_audio_prompt(voice_path(voice))
                model_states[voice] = st
            except Exception as e:
                print("[council-tts] voice state failed for %r: %r" % (voice, e), flush=True)
                self._send(400, b"{}", "application/json"); return
        try:
            a = model.generate_audio(st, text)
            a = np.asarray(a, dtype=np.float32).flatten()
            if a.size == 0:
                self._send(500, b"{}", "application/json"); return
            peak = np.abs(a).max(); a = a * (0.95 / peak if peak > 0 else 1.0)
            pcm = (a * 32767).astype(np.int16)
            buf = io.BytesIO()
            with wave.open(buf, "wb") as w:
                w.setnchannels(1); w.setsampwidth(2)
                w.setframerate(model.sample_rate); w.writeframes(pcm.tobytes())
            self._send(200, buf.getvalue(), "audio/wav")
        except Exception as e:
            print("[council-tts] synth failed for %r: %r" % (voice, e), flush=True)
            self._send(500, b"{}", "application/json")

ThreadingHTTPServer(("127.0.0.1", 8095), H).serve_forever()
"#
    .to_string()
}

/// Ensure the model + 26 voice embeddings are present under `models_dir`. If
/// they're already there (the image ships them), do nothing. If a fresh
/// checkout ran it, copy from the standard local HF cache (best-effort).
fn ensure_models(models_dir: &str) -> anyhow::Result<()> {
    let model = std::path::Path::new(models_dir).join("model.safetensors");
    if model.exists() {
        return Ok(());
    }
    let cache = std::env::var("HF_HOME")
        .ok()
        .map(|h| std::path::PathBuf::from(h).join("hub"))
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".cache/huggingface/hub")
        });
    let repo = cache.join("models--kyutai--pocket-tts-without-voice-cloning");
    if repo.exists() {
        println!("[council-tts] model not bundled; copying from local HF cache");
        copy_tree(&repo, std::path::Path::new(models_dir))
            .map_err(|e| anyhow::anyhow!("failed to copy model from cache: {e}"))?;
    } else {
        anyhow::bail!(
            "model weights not found at {} (and no local HF cache). \
             Bundle them under models/ (see council-tts/README.md).",
            model.display()
        );
    }
    Ok(())
}

/// Recursive copy (follows symlinks → real files). Minimal, std-only.
fn copy_tree(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let dest = dst.join(entry.file_name());
        let _ = entry.file_type()?;
        let real = std::fs::canonicalize(entry.path())?;
        if real.is_dir() {
            copy_tree(&real, &dest)?;
        } else if real.is_file() {
            let mut f = std::fs::File::open(&real)?;
            let mut o = std::fs::File::create(&dest)?;
            std::io::copy(&mut f, &mut o)?;
        }
    }
    Ok(())
}

/// Background preload: poll the backend until the model is loaded, then flip
/// the shared readiness flag.
async fn preload(ready: std::sync::Arc<RwLock<bool>>) {
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    for _ in 0..1200 {
        match client.get(format!("{BACKEND_URL}/health")).send() {
            Ok(r) if r.status().is_success() => {
                if let Ok(v) = r.json::<serde_json::Value>() {
                    if v.get("ready").and_then(|x| x.as_bool()).unwrap_or(false) {
                        *ready.write().await = true;
                        println!("[council-tts] model ready (preload done)");
                        return;
                    }
                }
            }
            _ => {}
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    eprintln!("[council-tts] preload: model not ready after 10 min");
}
