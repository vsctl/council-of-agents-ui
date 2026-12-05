//! Configuration (from the environment) + the serial LLM client.
//!
//! LLM calls are **strictly serial**: [`LLMClient::chat`] holds the global LLM
//! lock for the whole request so exactly one request hits llama.cpp at a time.
//! The single model is fastest with a warm shared KV cache and our prompts share
//! long common prefixes (system + early transcript), so letting calls queue and
//! reuse that prefix beats any concurrency. Do **not** parallelize this.

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use arc_swap::ArcSwap;
use serde_json::{json, Value};

use crate::state::ServerState;

/// The live LLM provider: where to send chat requests, how to authenticate,
/// and which model id to name. **Hot-swappable at runtime** (see
/// [`Config::provider`] / `LlmClient::set_provider`) so the UI can point the
/// council at a different endpoint (OpenAI, Hugging Face, a local proxy, …)
/// without a restart. `api_key` is secret: it is never serialized into the
/// public state, only sent as an `Authorization: Bearer` header when set.
#[derive(Clone, Debug)]
pub struct LlmProvider {
    /// chat-completions endpoint, e.g. `http://host.docker.internal:8020/v1/chat/completions`
    pub url: String,
    /// base of the LLM (everything before `/v1/`), used for `/slots` and `/v1/models`.
    pub base: String,
    pub model: String,
    /// Optional bearer token. Empty → no auth header (local llama.cpp).
    pub api_key: String,
}

impl LlmProvider {
    /// Derive the base (everything before `/v1/`) from a full endpoint.
    fn derive_base(url: &str) -> String {
        url.split_once("/v1/")
            .map(|(before, _)| before.to_string())
            .unwrap_or_else(|| url.trim_end_matches('/').to_string())
    }

    /// Build a provider from the parts the UI/env supply. `url` is the full
    /// chat-completions endpoint; `model` and `api_key` may be empty.
    pub fn from_parts(url: &str, model: &str, api_key: &str) -> Self {
        let url = url.trim().trim_end_matches('/').to_string();
        let base = Self::derive_base(&url);
        LlmProvider {
            url,
            base,
            model: model.trim().to_string(),
            api_key: api_key.trim().to_string(),
        }
    }

    /// The `Authorization` header value, if a key is configured.
    fn auth_header(&self) -> Option<String> {
        if self.api_key.is_empty() {
            None
        } else {
            Some(format!("Bearer {}", self.api_key))
        }
    }
}

/// A single chat message in the OpenAI wire format.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LlmMsg {
    pub role: String,
    pub content: String,
}

impl LlmMsg {
    pub fn new(role: &str, content: String) -> Self {
        LlmMsg {
            role: role.to_string(),
            content,
        }
    }
}

/// Environment-derived configuration. The static parts (timeouts, agent
/// ceiling, ports) are frozen at startup; the **LLM provider** (endpoint, key,
/// model) is an [`ArcSwap`] so it can be hot-swapped at runtime from the UI
/// without a restart.
pub struct Config {
    /// Live, hot-swappable LLM provider (endpoint / key / model).
    pub provider: ArcSwap<LlmProvider>,
    pub max_agents: u32,
    pub turn_timeout: std::time::Duration,
    /// compact when an agent's prompt reaches this fraction of the context
    /// window. Runtime-mutable from the UI (stored as fraction × 1000).
    pub compaction_trigger: std::sync::atomic::AtomicU64,
    /// if set, OVERRIDES the live `/slots` query (a manual context-size
    /// override from the UI, or the `COMPACTION_CONTEXT` env at startup).
    pub ctx_override: std::sync::atomic::AtomicU64, // 0 = none, else token count
    pub tts_worker_url: String,
    pub port: u16,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let p = self.provider.load();
        f.debug_struct("Config")
            .field("provider", &format_args!("{} model={} key={}", p.url, p.model, if p.api_key.is_empty() { "<none>" } else { "<set>" }))
            .field("max_agents", &self.max_agents)
            .field("turn_timeout", &self.turn_timeout)
            .field("compaction_trigger", &self.trigger())
            .field("ctx_override", &self.ctx_override())
            .field("tts_worker_url", &self.tts_worker_url)
            .field("port", &self.port)
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Self {
        let llm_url = std::env::var("LLM_URL")
            .unwrap_or_else(|_| "http://host.docker.internal:8020/v1/chat/completions".to_string());
        let model = std::env::var("LLM_MODEL").unwrap_or_else(|_| "local-model".to_string());
        let api_key = std::env::var("LLM_API_KEY").unwrap_or_default();
        let provider = ArcSwap::from(Arc::new(LlmProvider::from_parts(
            &llm_url,
            &model,
            &api_key,
        )));
        let max_agents: u32 = std::env::var("MAX_AGENTS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(12);
        let turn_timeout_secs: u64 = std::env::var("TURN_TIMEOUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(180);
        let compaction_trigger: f64 = std::env::var("COMPACTION_TRIGGER")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.75);
        let ctx_override: Option<u32> = std::env::var("COMPACTION_CONTEXT")
            .ok()
            .and_then(|v| v.parse::<u32>().ok());
        let tts_worker_url = std::env::var("TTS_WORKER_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8094".to_string());
        let port: u16 = std::env::var("PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8131);
        Config {
            provider,
            max_agents,
            turn_timeout: std::time::Duration::from_secs(turn_timeout_secs),
            compaction_trigger: std::sync::atomic::AtomicU64::new(
                (compaction_trigger * 1000.0).round() as u64,
            ),
            ctx_override: std::sync::atomic::AtomicU64::new(ctx_override.map(|n| n as u64).unwrap_or(0)),
            tts_worker_url,
            port,
        }
    }

    /// The compaction trigger as a fraction of the context window (0.0–1.0).
    pub fn trigger(&self) -> f64 {
        self.compaction_trigger
            .load(std::sync::atomic::Ordering::Relaxed) as f64
            / 1000.0
    }

    /// Set the compaction trigger fraction (clamped 0.0–1.0).
    pub fn set_trigger(&self, frac: f64) {
        let frac = frac.clamp(0.05, 0.99);
        self.compaction_trigger
            .store((frac * 1000.0).round() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// The manual context-size override, if any.
    pub fn ctx_override(&self) -> Option<u32> {
        let n = self.ctx_override.load(std::sync::atomic::Ordering::Relaxed);
        (n > 0).then(|| n as u32)
    }

    /// Set (or clear with `None`) the manual context-size override.
    pub fn set_ctx_override(&self, size: Option<u32>) {
        self.ctx_override
            .store(size.map(|n| n as u64).unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Global kill-switch flag: when `POST /api/stop` fires it, the in-flight LLM
/// request's stream is torn down and the call returns `Err("cancelled")`.
/// (A non-streaming request can't be interrupted mid-flight, so `chat` always
/// streams and checks this flag between chunks — see `chat` below.)
static CANCELLED: AtomicBool = AtomicBool::new(false);
/// Monotonic generation counter for the LLM worker thread.
static LLM_THREAD_ID: AtomicU64 = AtomicU64::new(0);

/// Shared, cheap-to-clone handle to the LLM + its serial lock.
pub struct LlmClient {
    cfg: Arc<Config>,
    /// Serial guard: exactly one chat call runs at a time.
    pub lock: Mutex<()>,
    /// Context-window cache: (size, timestamp_secs). 60s TTL.
    ctx_cache: Mutex<(Option<u32>, u64)>,
    /// Reasoning-capability cache: (is_reasoning, timestamp_secs). 60s TTL.
    reasoning_cache: Mutex<(Option<bool>, u64)>,
    /// Monotonic clock source for the cache timestamp.
    started: std::time::Instant,
}

/// Parse the `TITLE:` / `TOPIC:` lines out of a topic-invention reply.
/// Both are optional (either one may be missing); `None` means "not in the
/// reply". Shared by the roll-topic handler and the topic-gate auto-draw so
/// they validate the model's output identically.
pub fn pick_topic_fields(raw: &str) -> (Option<String>, Option<String>) {
    let pick = |key: &str| -> Option<String> {
        for line in raw.lines() {
            let upper = line.to_uppercase();
            if let Some(idx) = upper.find(&format!("{key}:")) {
                let rest = line[idx + key.len() + 1..].trim();
                if !rest.is_empty() {
                    return Some(rest.to_string());
                }
            }
        }
        None
    };
    (
        pick("TITLE").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        pick("TOPIC").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
    )
}

impl LlmClient {
    pub fn new(cfg: Arc<Config>) -> Arc<Self> {
        Arc::new(LlmClient {
            cfg,
            lock: Mutex::new(()),
            ctx_cache: Mutex::new((None, 0)),
            reasoning_cache: Mutex::new((None, 0)),
            started: std::time::Instant::now(),
        })
    }

    /// A 5-second-timeout probe client (for /slots and /v1/models health).
    fn short_probe(&self) -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("probe client")
    }

    fn now_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Hold the serial LLM lock for the duration. Returns a guard; drop it to release.
    pub fn llm_locked(&self) -> MutexGuard<'_, ()> {
        // Poisoned lock is fine to recover: a panicked holder leaves no meaningful state.
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fire the kill-switch: the in-flight `chat` call returns
    /// `Err("cancelled")` at the next chunk boundary (or immediately, if it
    /// hasn't started reading yet). No-op if nothing is in flight — the next
    /// call clears the flag.
    pub fn cancel(&self) {
        CANCELLED.store(true, Ordering::SeqCst);
    }

    /// True if a stop is currently requested (independent of whether a call is
    /// in flight). Callers (e.g. the reroll loop) use this to stop starting
    /// *new* work.
    pub fn stop_requested(&self) -> bool {
        CANCELLED.load(Ordering::SeqCst)
    }

    /// The currently-active provider (a stable Arc for the duration of the
    /// call). Every network method snapshots this once so a mid-call swap
    /// can't change the endpoint under an in-flight request.
    pub fn provider(&self) -> Arc<LlmProvider> {
        self.cfg.provider.load_full()
    }

    /// Hot-swap the active provider (endpoint / key / model). Returns the new
    /// provider's url + model for logging/confirmation.
    pub fn set_provider(&self, url: &str, model: &str, api_key: &str) -> (String, String) {
        let p = Arc::new(LlmProvider::from_parts(url, model, api_key));
        let (u, m) = (p.url.clone(), p.model.clone());
        // invalidate the context-size + reasoning caches: a new endpoint may
        // have a different window and a different model.
        *self.ctx_cache.lock().unwrap_or_else(|e| e.into_inner()) = (None, 0);
        *self.reasoning_cache.lock().unwrap_or_else(|e| e.into_inner()) = (None, 0);
        self.cfg.provider.store(p);
        (u, m)
    }

    /// Set (or clear) the manual context-size override. Invalidates the cached
    /// `/slots` probe so the next read reflects the change immediately.
    pub fn set_override(&self, size: Option<u32>) {
        self.cfg.set_ctx_override(size);
        // If we're clearing back to live detection, force a fresh probe.
        if size.is_none() {
            *self.ctx_cache.lock().unwrap_or_else(|e| e.into_inner()) = (None, 0);
        }
    }

    /// Is the active model a reasoning model (thinks in a separate channel
    /// before answering)? Probes `/slots` for a non-empty `reasoning_format`;
    /// cached 60s; provider swap invalidates. Defaults to `false` (non-reasoning)
    /// on probe failure — the caller then sends `max_tokens`, the safe fallback.
    pub fn is_reasoning_model(&self) -> bool {
        let now = self.now_secs();
        {
            let c = self.reasoning_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(r), ts) = (c.0, c.1) {
                if now.saturating_sub(ts) < 60 {
                    return r;
                }
            }
        }
        let prov = self.provider();
        let probe = self.short_probe();
        let mut is_reasoning = false;
        if let Ok(r) = probe.get(format!("{}/slots", prov.base)).send() {
            if r.status().is_success() {
                if let Ok(slots) = r.json::<Value>() {
                    let arr = if slots.is_object() {
                        slots
                            .get("slots")
                            .cloned()
                            .unwrap_or_else(|| serde_json::Value::Array(vec![slots]))
                    } else {
                        slots
                    };
                    if let Some(list) = arr.as_array() {
                        for s in list {
                            // `reasoning_format` lives under `params` in the
                            // /slots payload; fall back to the top level.
                            let fmt = s
                                .get("params")
                                .and_then(|p| p.get("reasoning_format"))
                                .and_then(Value::as_str)
                                .or_else(|| s.get("reasoning_format").and_then(Value::as_str))
                                .unwrap_or("");
                            if !fmt.is_empty() && fmt != "none" {
                                is_reasoning = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
        *self.reasoning_cache.lock().unwrap_or_else(|e| e.into_inner()) = (Some(is_reasoning), now);
        is_reasoning
    }

    /// Chat completion. Returns the assistant's text, stripped. Errors on HTTP
    /// failure, a malformed response, **or `Err("cancelled")`** when a Stop
    /// fires mid-call (the kill-switch — see `cancel` above). **Caller must
    /// hold the serial lock** (via [`Self::llm_locked`]).
    ///
    /// The blocking request runs on a dedicated worker thread that reads the
    /// response as a **byte stream** and checks the cancel flag after every
    /// chunk — a non-streaming request can't be interrupted once it's in
    /// flight, but a streamed one gives us chunk boundaries to stop at. The
    /// caller polls that thread; when Stop fires the poll returns
    /// `Err("cancelled")` immediately and the worker tears the stream down at
    /// its next chunk (it keeps the LLM lock until then, which is fine — Stop
    /// means "stop everything" and the next call clears the stale flag).
    pub fn chat(&self, messages: &[LlmMsg], max_tokens: u32, temperature: f64) -> Result<String, String> {
        let _id = LLM_THREAD_ID.fetch_add(1, Ordering::SeqCst) + 1;
        let prov = self.provider();
        // A reasoning model streams its thinking in `reasoning_content` (not
        // `content`) and its budget would be spent on thinking, so it is NOT
        // sent `max_tokens`: the app counts only the content tokens itself and
        // cancels the stream when the budget is exhausted. A non-reasoning
        // model gets `max_tokens` directly (the server enforces it).
        let reasoning = self.is_reasoning_model();
        let body = if reasoning {
            json!({
                "model": prov.model,
                "messages": messages,
                "temperature": temperature,
                "top_p": 0.95,
                "stream": true,
            })
        } else {
            json!({
                "model": prov.model,
                "messages": messages,
                "max_tokens": max_tokens,
                "temperature": temperature,
                "top_p": 0.95,
                "stream": true,
            })
        };
        let timeout = self.cfg.turn_timeout;
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        std::thread::spawn(move || {
            // A Stop from a *previous* call must not poison this one: clear it.
            if CANCELLED.swap(false, Ordering::SeqCst) {
                crate::log("llm: cleared stale cancel flag for new call");
            }
            let result = (|| -> Result<String, String> {
                let client = reqwest::blocking::Client::builder()
                    .timeout(timeout)
                    .build()
                    .expect("llm blocking client");
                let mut req = client.post(&prov.url).json(&body);
                if let Some(auth) = prov.auth_header() {
                    req = req.header("Authorization", auth);
                }
                let mut resp = req
                    .send()
                    .map_err(|e| format!("llm request failed: {e}"))?;
                let status = resp.status();
                if !status.is_success() {
                    let text = resp.text().unwrap_or_default();
                    return Err(format!("llm returned {status}: {text}"));
                }
                let mut out = String::new();
                let mut buf = [0u8; 8192];
                let r = resp.by_ref();
                loop {
                    match r.read(&mut buf) {
                        Ok(0) => break, // EOF
                        Ok(n) => {
                            out.push_str(&String::from_utf8_lossy(&buf[..n]));
                        }
                        // Connection dropped mid-stream (server closed it):
                        // stop reading; whatever text we have is what we have.
                        Err(_) => break,
                    }
                    if CANCELLED.load(Ordering::SeqCst) {
                        return Err("cancelled".to_string());
                    }
                    if reasoning {
                        // The model streams thinking in `reasoning_content` first,
                        // so a *thinking-heavy* stream can keep growing with
                        // zero `content` — counting content alone would never
                        // fire and the stream (sent with no `max_tokens`) would
                        // run to EOS. Cap the **total** stream instead:
                        //   - content (non-thinking) budget of `max_tokens`
                        //     tokens, counted in `content_chars`
                        //   - plus a ceiling on thinking (reasoning) chars, so
                        //     a runaway thinker stops at ~32k reasoning tokens.
                        // Either limit ending the stream returns whatever
                        // partial content we have (possibly empty → the caller
                        // writes the "(no reply)" placeholder).
                        let content_chars = streamed_content_chars(&out);
                        if content_chars / CHARS_PER_TOKEN as usize >= max_tokens as usize {
                            return Ok(extract_streamed_content(&out));
                        }
                        let thinking_chars = streamed_reasoning_chars(&out);
                        if thinking_chars > THINKING_CHAR_CEILING {
                            return Ok(extract_streamed_content(&out));
                        }
                    }
                }
                Ok(extract_streamed_content(&out))
            })();
            let _ = tx.send(result);
        });
        // Poll the worker: return its result when it's ready, or
        // `Err("cancelled")` the instant Stop fires (whichever comes first).
        // `recv_timeout` keeps this non-blocking so a Stop never waits for a
        // slow model — the worker keeps running until it hits the flag and
        // drops its lock, after which the next call proceeds.
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(r) => return r,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if CANCELLED.load(Ordering::SeqCst) {
                        return Err("cancelled".to_string());
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("llm worker thread died".to_string());
                }
            }
        }
    }
}

/// Pull the assistant's text out of a raw SSE stream (OpenAI / llama.cpp
/// chat-completions, `stream: true`). Lines look like
/// `data: {"choices":[{"delta":{"content":"..."}}],...}` until
/// `data: [DONE]`. Deltas are concatenated in order. A non-streaming body
/// (some servers ignore `stream`) is handled as a fallback so this works even
/// if the endpoint refuses to stream.
fn extract_streamed_content(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let line = line.trim();
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload == "[DONE]" {
            break;
        }
        if let Ok(v) = serde_json::from_str::<Value>(payload) {
            if let Some(content) = v
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
            {
                out.push_str(content);
            }
        }
    }
    if out.is_empty() {
        // Fallback: the server sent a non-streaming JSON body (it ignored
        // `stream: true`). Parse it the old way.
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            if let Some(content) = v
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
            {
                out.push_str(content);
            }
        }
    }
    out.trim().to_string()
}

/// Raw (untrimmed) length of everything streamed in `delta.content` so far.
/// Used for the app-side content budget: it counts only the non-thinking
/// tokens, so a long thinking preamble never eats the reply budget.
fn streamed_content_chars(raw: &str) -> usize {
    raw.lines().fold(0usize, |acc, line| {
        let line = line.trim();
        let Some(payload) = line.strip_prefix("data:").map(str::trim) else {
            return acc;
        };
        if payload == "[DONE]" {
            return acc;
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else { return acc };
        match v.pointer("/choices/0/delta/content").and_then(Value::as_str) {
            Some(s) => acc + s.chars().count(),
            None => acc,
        }
    })
}

/// Raw length of everything streamed in `delta.reasoning_content` (the
/// thinking channel) so far. `0` for servers that don't emit it.
fn streamed_reasoning_chars(raw: &str) -> usize {
    raw.lines().fold(0usize, |acc, line| {
        let line = line.trim();
        let Some(payload) = line.strip_prefix("data:").map(str::trim) else {
            return acc;
        };
        if payload == "[DONE]" {
            return acc;
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else { return acc };
        match v.pointer("/choices/0/delta/reasoning_content").and_then(Value::as_str) {
            Some(s) => acc + s.chars().count(),
            None => acc,
        }
    })
}

impl LlmClient {
    /// Model context window (tokens). `$COMPACTION_CONTEXT` overrides it
    /// (testing). Otherwise from `GET {base}/slots`, cached 60s; falls back to
    /// 32768 if the server can't be reached or reports no slots.
    /// Cached, I/O-free read of the model context size: the last probe result
    /// if it's still fresh (or any result at all), else the override, else 0.
    /// Used by the SSE broadcast path, which must never hit the network while
    /// holding the state lock. A 0 here just means `ctx_frac` reports 0 for
    /// that snapshot — the next `GET /api/state` re-probes and corrects it.
    pub fn last_context_size(&self) -> u32 {
        if let Some(ov) = self.cfg.ctx_override() {
            return ov;
        }
        let c = self.ctx_cache.lock().unwrap_or_else(|e| e.into_inner());
        c.0.unwrap_or(0)
    }

    pub fn context_size(&self) -> u32 {
        if let Some(ov) = self.cfg.ctx_override() {
            return ov;
        }
        let now = self.now_secs();
        {
            let c = self.ctx_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let (Some(size), ts) = (c.0, c.1) {
                if size > 0 && now.saturating_sub(ts) < 60 {
                    return size;
                }
            }
        }
        let prov = self.provider();
        let mut size: Option<u32> = None;
        let probe = self.short_probe();
        if let Ok(r) = probe.get(format!("{}/slots", prov.base)).send() {
            if r.status().is_success() {
                if let Ok(slots) = r.json::<Value>() {
                    let arr = if slots.is_object() {
                        slots
                            .get("slots")
                            .cloned()
                            .unwrap_or_else(|| serde_json::Value::Array(vec![slots]))
                    } else {
                        slots
                    };
                    if let Some(list) = arr.as_array() {
                        for s in list {
                            if let Some(n) = s.get("n_ctx").and_then(Value::as_u64) {
                                if n > 0 {
                                    size = Some(n as u32);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let final_size = size.unwrap_or(32768);
        *self.ctx_cache.lock().unwrap_or_else(|e| e.into_inner()) = (Some(final_size), now);
        final_size
    }

    /// LLM health + model list (for the frontend badge). Sends the bearer key
    /// if configured. Never includes the key itself in the response.
    pub fn health(&self) -> Value {
        let prov = self.provider();
        let url = format!("{}/v1/models", prov.base);
        let probe = self.short_probe();
        let mut req = probe.get(&url);
        if let Some(auth) = prov.auth_header() {
            req = req.header("Authorization", auth);
        }
        match req.send() {
            Ok(r) if r.status().is_success() => match r.json::<Value>() {
                Ok(v) => {
                    let models: Vec<String> = v
                        .get("data")
                        .and_then(Value::as_array)
                        .map(|d| {
                            d.iter()
                                .map(|m| m.get("id").and_then(Value::as_str).unwrap_or("?").to_string())
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({ "up": true, "models": models, "url": prov.url, "model": prov.model })
                }
                Err(_) => json!({ "up": false, "error": "bad json", "url": prov.url, "model": prov.model }),
            },
            Ok(r) => json!({ "up": false, "error": format!("status {}", r.status()), "url": prov.url, "model": prov.model }),
            Err(e) => json!({ "up": false, "error": e.to_string(), "url": prov.url, "model": prov.model }),
        }
    }
}

/// Shared handle to everything a turn/worker/API handler needs. Cloning is
/// cheap (it's `Arc`s + a cheap mutex handle).
#[derive(Clone)]
pub struct Ctx {
    pub state: std::sync::Arc<std::sync::Mutex<ServerState>>,
    pub llm: Arc<LlmClient>,
    pub cfg: Arc<Config>,
    /// SSE fan-out: every state change is re-broadcast here (see
    /// `crate::api::broadcast_locked`). The stream endpoint tails this; a
    /// lagging client is dropped (its EventSource reconnects and resyncs).
    pub events: tokio::sync::broadcast::Sender<String>,
}

impl Ctx {
    pub fn new(cfg: Config) -> Self {
        // Wrap the config in ONE Arc and share that same Arc with the LLM
        // client, so a runtime provider swap (ArcSwap) is visible to both the
        // chat/health paths and any handler reading cfg.provider.
        let cfg = Arc::new(cfg);
        let llm = LlmClient::new(Arc::clone(&cfg));
        // Generous capacity: during a fast turn, every agent message is a
        // broadcast; a brief stall must not wedge the sender. Lagging
        // receivers are dropped (their EventSource reconnects + resyncs).
        let (events, _) = tokio::sync::broadcast::channel(1024);
        Ctx {
            state: std::sync::Arc::new(std::sync::Mutex::new(ServerState::fresh(
                3,
                DEFAULT_COMMON_PROMPT,
            ))),
            llm,
            cfg,
            events,
        }
    }

    /// Lock the state. Panics on a poisoned lock (we never poison intentionally).
    pub fn st(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub const DEFAULT_COMMON_PROMPT: &str = "You are a member of a small council discussing a topic with the other councillors, each speaking in turn. Respond in one or two short paragraphs. Be direct, stay on topic, and react to what the others have actually said. Do not repeat yourself. Do not mention being an AI or mentioning stances. Write in Canadian English.";

/// ~4 chars/token (conservative for English prose + JSON labels).
pub const CHARS_PER_TOKEN: u32 = 4;
/// Ceiling on the *thinking* (reasoning) channel for a reasoning model, in
/// chars (~32k tokens). Thinking itself is never budgeted like content, but
/// the stream is sent with no `max_tokens`, so a runaway thinker needs a cap.
const THINKING_CHAR_CEILING: usize = 128_000;
/// Rough token allowance for the reply an agent is about to generate, so we
/// trigger compaction slightly early rather than after the window is blown.
pub const REPLY_BUDGET: u32 = 1500;

/// The 26 built-in pocket-tts voices. Each agent is assigned one (random, unique
/// via a mask, recycled once exhausted) at identity time. The `council-tts`
/// service resolves each name to its bundled voice embedding.
pub const TTS_VOICES: &[&str] = &[
    "cosette", "marius", "javert", "alba", "jean", "anna", "vera", "fantine",
    "charles", "paul", "eponine", "azelma", "george", "mary", "jane", "michael",
    "eve", "bill_boerst", "peter_yearsley", "stuart_bell", "caro_davy",
    "giovanni", "lola", "juergen", "rafael", "estelle",
];

/// Default avatar colours, indexed by slot (matches the frontend palette).
pub const AGENT_DEFAULT_COLORS: &[&str] = &[
    "#58a6ff", "#bc8cff", "#3fb950", "#db6d28",
    "#f85149", "#d29922", "#2ea043", "#db61a2",
    "#39c5cf", "#a371f7",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn sse(deltas: &[(&str, &str)]) -> String {
        // deltas: (kind, text) where kind is "content" or "reasoning"
        let mut out = String::new();
        for (kind, text) in deltas {
            let field = if *kind == "content" { "content" } else { "reasoning_content" };
            out.push_str(&format!(
                "data: {{\"choices\":[{{\"delta\":{{\"{}\":{}}}}}]}}\n\n",
                field,
                serde_json::to_string(text).unwrap()
            ));
        }
        out.push_str("data: [DONE]\n\n");
        out
    }

    #[test]
    fn content_chars_counts_only_content() {
        let raw = sse(&[("reasoning", "thinking hard about this"), ("content", "hello world")]);
        assert_eq!(streamed_content_chars(&raw), "hello world".chars().count());
        assert_eq!(streamed_reasoning_chars(&raw), "thinking hard about this".chars().count());
    }

    #[test]
    fn thinking_heavy_stream_has_zero_content() {
        let raw = sse(&[
            ("reasoning", "a"),
            ("reasoning", "b"),
            ("reasoning", "c"),
        ]);
        assert_eq!(streamed_content_chars(&raw), 0);
        assert_eq!(streamed_reasoning_chars(&raw), 3);
    }

    #[test]
    fn empty_stream_counts_zero() {
        let raw = "data: [DONE]\n\n";
        assert_eq!(streamed_content_chars(raw), 0);
        assert_eq!(streamed_reasoning_chars(raw), 0);
    }

    #[test]
    fn content_budget_triggers_at_threshold() {
        // max_tokens = 10 → 40 chars of content. 39 chars < 40/4=10, 40 ≥ 10.
        let c = CHARS_PER_TOKEN as usize;
        let s39: String = "a".repeat(39);
        let s40: String = "a".repeat(40);
        let short = sse(&[("content", &s39[..])]);
        assert!(streamed_content_chars(&short) / c < 10);
        let at = sse(&[("content", &s40[..])]);
        assert!(streamed_content_chars(&at) / c >= 10);
    }

    #[test]
    fn thinking_ceiling_is_above_normal_reasoning() {
        // A normal thinker stays well under the ceiling; a runaway one hits it.
        assert!(THINKING_CHAR_CEILING / (CHARS_PER_TOKEN as usize) >= 32_000);
        let big = "x".repeat(130_000);
        let runaway = sse(&[("reasoning", &big[..])]);
        assert!(streamed_reasoning_chars(&runaway) > THINKING_CHAR_CEILING);
    }

    #[test]
    fn extract_still_works_with_reasoning_interleaved() {
        let raw = sse(&[
            ("reasoning", "think"),
            ("content", "Hi, "),
            ("content", "world"),
        ]);
        assert_eq!(extract_streamed_content(&raw), "Hi, world");
    }
}
