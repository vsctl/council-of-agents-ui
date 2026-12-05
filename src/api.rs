//! HTTP API handlers (axum) + the public state serializer.
//!
//! The **public state shape** is the contract the frontend relies on. The
//! confidentiality boundary is enforced here: `stance` and the avatar `formula`
//! are never serialized — only a context fraction, a compacted flag, a voice, a
//! colour, and an avatar URL.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use tokio::sync::broadcast::error::RecvError;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;

use crate::llm::{Ctx, LlmMsg};
use crate::tts::TtsEngine;

// ── Public state shape ─────────────────────────────────────────────────────

#[derive(Serialize, serde::Deserialize)]
pub struct PublicAgent {
    pub slot: u32,
    pub name: Option<String>,
    pub named: bool,
    /// The councillor's private *principle* (a topic-agnostic value/disposition
    /// that shapes how they argue — not a position on the current topic).
    /// Deliberately exposed to the *human* (the left-rail peek) — it is still
    /// never in the agent's own prompt, so the councillor can't reason about or
    /// leak its bias; only the human can read it, on purpose, by clicking the
    /// councillor. The field is named `stance` for historical reasons.
    pub stance: Option<String>,
    pub ctx_frac: f64,
    pub compacted: bool,
    pub voice: Option<String>,
    pub color: Option<String>,
    pub avatar: Option<String>,
}

#[derive(Serialize, serde::Deserialize)]
pub struct PublicState {
    pub title: String,
    pub topic: String,
    pub common_prompt: String,
    pub agents: Vec<PublicAgent>,
    pub messages: Vec<crate::state::Message>,
    pub running: bool,
    pub turning: bool,
    pub error: Option<String>,
    pub user_name: String,
    pub voices_on: bool,
    pub max_agents: u32,
    pub context: PublicContext,
}

#[derive(Serialize, serde::Deserialize)]
pub struct PublicContext {
    pub size: u32,
    pub trigger: f64,
    pub max_frac: f64,
    pub compaction_count: usize,
}

/// Build the public state view (the only thing the frontend ever sees).
/// **May do I/O**: `context_size()` probes llama.cpp (cached 60s). Only call
/// from a request handler where a network round-trip is acceptable.
fn public_state(ctx: &Ctx) -> PublicState {
    let ctx_size = ctx.llm.context_size();
    let st = ctx.st();
    snapshot_with(ctx, &st, ctx_size)
}

/// Cheap, I/O-free snapshot built **while holding the state lock** — used by
/// the SSE broadcast. `ctx_size` is passed in (already-probed value, or 0) so
/// this never touches the network and can't wedge the worker. `ctx_frac` is
/// computed against it (0 ⇒ fraction 0, harmless).
fn snapshot_with(ctx: &Ctx, st: &crate::state::ServerState, ctx_size: u32) -> PublicState {
    let trigger = ctx.cfg.trigger();
    let compaction_count = st.compactions.len();

    let mut agent_view: Vec<PublicAgent> = Vec::new();
    let mut max_frac = 0.0f64;
    for a in &st.agents {
        // prompt_tokens = (system + transcript chars) / CHARS_PER_TOKEN
        let tokens = crate::turn::prompt_tokens_for(a, &st) as f64;
        let frac = if ctx_size > 0 { tokens / ctx_size as f64 } else { 0.0 };
        max_frac = max_frac.max(frac);
        let named = a.named;
        agent_view.push(PublicAgent {
            slot: a.slot,
            name: a.name.clone(),
            named,
            stance: if a.named {
                a.stance.clone()
            } else {
                None
            },
            ctx_frac: (frac * 1000.0).round() / 1000.0,
            compacted: st.compactions.contains_key(&format!("slot-{}", a.slot)),
            voice: a.voice.clone(),
            color: a.color.clone(),
            avatar: if named {
                Some(format!("/api/avatar/{}.png", a.slot))
            } else {
                None
            },
        });
    }

    PublicState {
        title: st.title.clone(),
        topic: st.topic.clone(),
        common_prompt: st.common_prompt.clone(),
        agents: agent_view,
        messages: st.messages.clone(),
        running: st.running,
        turning: st.turning,
        error: st.error.clone(),
        user_name: st.user_name.clone(),
        voices_on: st.voices_on,
        max_agents: ctx.cfg.max_agents,
        context: PublicContext {
            size: ctx_size,
            trigger,
            max_frac: (max_frac * 1000.0).round() / 1000.0,
            compaction_count,
        },
    }
}

fn json_state(ctx: &Ctx) -> Response {
    (StatusCode::OK, Json(public_state(ctx))).into_response()
}

/// Re-broadcast the current public state on the SSE channel.
/// **Caller holds the state lock** (so the snapshot is coherent). This is
/// I/O-free — it builds a cheap snapshot against the last-known context size
/// (no llama.cpp probe) so it can never wedge the worker. Lagging clients are
/// dropped and resync on reconnect.
pub fn broadcast_locked(ctx: &Ctx, st: &crate::state::ServerState) {
    // The caller ALREADY holds the state lock (that's the contract of the
    // `_locked` suffix) — take it as a parameter, never re-lock (a std Mutex
    // is not reentrant; re-locking here deadlocks the whole server).
    let ctx_size = ctx.llm.last_context_size(); // cached, no I/O
    let snap = snapshot_with(ctx, st, ctx_size);
    let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
    let _ = ctx.events.send(json);
}

// ── Handlers ───────────────────────────────────────────────────────────────

/// `GET /` — the page. Served from the embedded `index.html` (see main.rs).
pub async fn index() -> impl IntoResponse {
    // The frontend is embedded as a string constant at build time (build.rs) so
    // the binary is self-contained (FROM scratch). Fall back to a notice if it
    // wasn't embedded.
    (
        StatusCode::OK,
        [("Content-Type", "text/html; charset=utf-8")],
        crate::INDEX_HTML,
    )
        .into_response()
}

pub async fn api_state(State(ctx): State<Ctx>) -> Response {
    json_state(&ctx)
}

/// `GET /api/stream` — Server-Sent Events. The client receives one full
/// snapshot as soon as it connects, then a fresh snapshot every time state
/// changes (every change point broadcasts; the stream is the single source of
/// truth for the UI). A `: ping` keep-alive keeps proxies and browsers honest
/// on idle. The frontend keeps `/api/state` polling as a fallback for the
/// window between a dropped connection and its reconnect.
pub async fn api_stream(State(ctx): State<Ctx>) -> Response {
    use axum::response::sse::{Event, KeepAlive, Sse};

    // Baseline snapshot: probe the context size (I/O is fine here, it's a
    // request handler), then build the snapshot while holding the lock so it's
    // coherent, then subscribe in the same critical section so no broadcast
    // lands in the gap.
    let ctx_size = ctx.llm.context_size();
    let initial = {
        let st = ctx.st();
        snapshot_with(&ctx, &st, ctx_size)
    };
    let mut rx = ctx.events.subscribe();
    let ctx = ctx.clone();

    fn sse_event(ps: &PublicState) -> Event {
        Event::default().data(serde_json::to_string(ps).expect("serialize"))
    }

    let stream = async_stream::stream! {
        let mut hb = tokio::time::interval(std::time::Duration::from_secs(15));
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        hb.tick().await; // consume the immediate first tick
        // First event: the baseline snapshot, so the client starts coherent.
        yield Ok::<Event, String>(sse_event(&initial));
        loop {
            tokio::select! {
                _ = hb.tick() => {
                    yield Ok(Event::default().comment("ping"));
                }
                r = rx.recv() => {
                    match r {
                        Ok(snap) => {
                            // snap is a PublicState serialized under the lock.
                            match serde_json::from_str::<PublicState>(&snap) {
                                Ok(ps) => yield Ok(sse_event(&ps)),
                                Err(_) => {
                                    // Unparsable: resync from a fresh (cheap, I/O-free)
                                    // snapshot. Build it, drop the lock, THEN yield
                                    // (a MutexGuard is !Send and can't cross a yield).
                                    let ev = {
                                        let cs = ctx.llm.last_context_size();
                                        let st = ctx.st();
                                        sse_event(&snapshot_with(&ctx, &st, cs))
                                    };
                                    yield Ok(ev);
                                }
                            }
                        }
                        Err(RecvError::Lagged(n)) => {
                            crate::log(&format!("stream lagged {n}; resyncing"));
                            let ev = {
                                let cs = ctx.llm.last_context_size();
                                let st = ctx.st();
                                sse_event(&snapshot_with(&ctx, &st, cs))
                            };
                            yield Ok(ev);
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            }
        }
    };

    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(15)))
        .into_response()
}

#[derive(serde::Deserialize)]
pub struct ConfigBody {
    title: Option<String>,
    topic: Option<String>,
    common_prompt: Option<String>,
    user_name: Option<String>,
    num_agents: Option<Value>,
    remove_slot: Option<Value>,
    /// Compaction trigger as a fraction 0.0–1.0 (e.g. 0.75). Runtime-mutable.
    compaction_trigger: Option<Value>,
    /// Manual context-window override in tokens (a non-zero number); send `0`
    /// or null to clear and go back to auto-detecting from `/slots`.
    ctx_override: Option<Value>,
}

/// `POST /api/config` — set title/topic/prompt/user_name, add or remove agents.
pub async fn api_config(
    State(ctx): State<Ctx>,
    Json(d): Json<ConfigBody>,
) -> Response {
    {
        let mut st = ctx.st();
        if let Some(title) = d.title {
            let t = title.chars().take(120).collect::<String>().trim().to_string();
            st.title = if t.is_empty() {
                UNNAMED_TITLE.to_string()
            } else {
                t
            };
        }
        if let Some(topic) = d.topic {
            st.topic = topic.chars().take(2000).collect::<String>().trim().to_string();
        }
        if let Some(cp) = d.common_prompt {
            let cp = cp.chars().take(4000).collect::<String>().trim().to_string();
            st.common_prompt = if cp.is_empty() {
                crate::llm::DEFAULT_COMMON_PROMPT.to_string()
            } else {
                cp
            };
        }
        if let Some(un) = d.user_name {
            st.user_name = un.chars().take(40).collect::<String>().trim().to_string();
        }
        // Remove a specific agent by slot (per-councillor − in the rail).
        if let Some(rs) = d.remove_slot {
            if let Some(slot) = rs.as_u64() {
                remove_slot(&mut st, slot as u32);
            }
        }
        if let Some(na) = d.num_agents {
            // Mirror Python: `int(n)` then `max(1, min(MAX_AGENTS, n))` —
            // clamp in the i64 domain first (a u32 cast of a negative wraps),
            // then negatives land on 1 and non-integers are ignored.
            if let Some(n) = na.as_i64() {
                let n = n.clamp(1, ctx.cfg.max_agents as i64) as u32;
                apply_num_agents(&mut st, n);
            }
        }
    }
    // Context / compaction knobs live on the (Arc-shared) config, not the
    // per-state struct, so they're applied outside the state lock.
    if let Some(ct) = d.compaction_trigger {
        if let Some(f) = ct.as_f64() {
            ctx.cfg.set_trigger(f);
            crate::log(&format!("config: compaction trigger → {:.2}", ctx.cfg.trigger()));
        }
    }
    if let Some(co) = d.ctx_override {
        let n = co.as_u64().unwrap_or(0) as u32;
        ctx.llm.set_override((n > 0).then_some(n));
        crate::log(&format!(
            "config: context override → {}",
            ctx.cfg.ctx_override().map(|v| format!("{v} tokens")).unwrap_or_else(|| "auto".into())
        ));
    }
    {
        let st = ctx.st();
        broadcast_locked(&ctx, &st);
    }
    crate::log(&format!(
        "config: {} agents",
        {
            let st = ctx.st();
            st.agents.len()
        }
    ));
    json_state(&ctx)
}

/// The default title for a fresh council. Used as the empty-title sentinel:
/// the config handler stores this for a blank title input, and the roll-topic
/// mode decision treats it as "no title" (so a bare placeholder doesn't
/// trigger the "invent a topic for this title" path).
pub const UNNAMED_TITLE: &str = "Untitled council";

/// The roll-topic modes, decided from the current (title, topic) pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RollMode {
    /// No title, no topic → invent both (original behaviour).
    Both,
    /// Title set, no topic → invent a topic grounded in the title.
    TopicFromTitle,
    /// Topic set, no title → invent a title for the existing topic.
    TitleFromTopic,
}

impl RollMode {
    fn from(title: &str, topic: &str) -> Self {
        // The placeholder title counts as no title.
        let title_empty = title.trim().is_empty() || title.trim() == UNNAMED_TITLE;
        match (title_empty, topic.trim().is_empty()) {
            (true, true) => Self::Both,
            (false, true) => Self::TopicFromTitle,
            (false, false) => Self::Both, // both set → regenerate both
            (true, false) => Self::TitleFromTopic,
        }
    }

    /// System + user messages for the mode. The "both" prompt is the original
    /// one, verbatim.
    fn messages(&self, title: &str, topic: &str) -> Vec<LlmMsg> {
        match self {
            Self::Both => vec![
                LlmMsg::new(
                    "system",
                    "Invent one fresh, specific, genuinely compelling discussion \
                     topic for a group of intellectuals. Pick it from one of these \
                     categories: Geography & nature; Sports, entertainment & \
                     leisure; History, news & culture; Literature & philosophy; \
                     Science & technology. State it as a concrete, genuinely open \
                     question or claim — not generic filler. It must be a fair \
                     question with NO built-in answer: a reasonable person could \
                     argue either side, so do not load it toward a conclusion (no \
                     \"even if\", \"despite\", \"although\", or \"whether it is wise \
                     to\" framing that pre-judges the outcome — present the tension \
                     neutrally so the debate has to earn its conclusion). \
                     Reply in exactly two lines: \
                     TITLE: <a short name for this topic, one or two words> \
                     TOPIC: <a clear, specific, genuinely open question, one sentence>"
                        .to_string(),
                ),
                LlmMsg::new("user", "Give me a topic to discuss.".to_string()),
            ],
            Self::TopicFromTitle => vec![
                LlmMsg::new(
                    "system",
                    format!(
                        "The council already has a working title. Invent one fresh, \
                         specific, genuinely compelling discussion topic for a group \
                         of intellectuals that genuinely fits this title: \
                         \
                         TITLE: {title} \
                         \
                         State it as a concrete, genuinely open question or claim — \
                         not generic filler. It must be a fair question with NO \
                         built-in answer: a reasonable person could argue either \
                         side, so do not load it toward a conclusion (no \"even if\", \
                         \"despite\", \"although\", or \"whether it is wise to\" framing \
                         that pre-judges the outcome — present the tension neutrally \
                         so the debate has to earn its conclusion). \
                         Reply in exactly one line: \
                         TOPIC: <a clear, specific, genuinely open question, one sentence>"
                    ),
                ),
                LlmMsg::new(
                    "user",
                    format!("Invent a discussion topic for the title “{title}”."),
                ),
            ],
            Self::TitleFromTopic => vec![
                LlmMsg::new(
                    "system",
                    format!(
                        "The council already has a discussion topic. Invent a short \
                         council title — one or two words, a crisp name — that \
                         captures this topic: \
                         \
                         TOPIC: {topic} \
                         \
                         Reply in exactly one line: \
                         TITLE: <a short name for this topic, one or two words>"
                    ),
                ),
                LlmMsg::new(
                    "user",
                    format!("Give a short title for the topic “{topic}”."),
                ),
            ],
        }
    }

    /// Which field of the LLM reply is authoritative for this mode.
    fn requires(&self) -> &'static str {
        match self {
            Self::Both | Self::TopicFromTitle => "TOPIC",
            Self::TitleFromTopic => "TITLE",
        }
    }
}

/// `POST /api/roll-topic` — ask the LLM to invent a fresh, specific discussion
/// topic and a short council title for it, then save both. Serial LLM call
/// (held on a blocking thread so the state lock is never held across it).
///
/// The mode is decided from what's already in the rail: no title and no topic
/// → invent both (original behaviour); title only → invent a topic grounded in
/// the title (title kept); topic only → invent a title for the topic (topic
/// kept); both set → regenerate both.
pub async fn api_roll_topic(State(ctx): State<Ctx>) -> Response {
    let (title_now, topic_now) = {
        let st = ctx.st();
        (st.title.clone(), st.topic.clone())
    };
    let mode = RollMode::from(&title_now, &topic_now);
    let msgs = mode.messages(&title_now, &topic_now);
    let llm = ctx.llm.clone();
    let out = tokio::task::spawn_blocking(move || {
        let _guard = llm.llm_locked();
        llm.chat(&msgs, 80, 0.9)
    })
    .await;
    let raw = match out {
        Ok(Ok(r)) => r,
        Ok(Err(e)) if e == "cancelled" => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": "cancelled by stop"})),
            )
                .into_response();
        }
        Ok(Err(e)) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": format!("LLM call failed: {e}")})),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": format!("LLM worker died: {e}")})),
            )
                .into_response();
        }
    };
    let (title_in, topic_in) = crate::llm::pick_topic_fields(&raw);
    let need = mode.requires();
    if !matches!(mode, RollMode::TitleFromTopic) && topic_in.is_none() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "LLM did not return a topic"})),
        )
            .into_response();
    }
    let (title, topic) = match mode {
        // Both: a missing title falls back to the first few words of the topic.
        RollMode::Both => {
            let title = title_in
                .unwrap_or_else(|| topic_in.as_ref().unwrap().split_whitespace().take(4).collect::<Vec<_>>().join(" "));
            (title, topic_in.unwrap())
        }
        // Title only: keep the existing title, adopt the generated topic.
        RollMode::TopicFromTitle => (title_now, topic_in.unwrap()),
        // Topic only: keep the existing topic, adopt the generated title.
        RollMode::TitleFromTopic => (title_in.unwrap(), topic_now),
    };
    let title = title.chars().take(60).collect::<String>();
    {
        let mut st = ctx.st();
        st.title = title;
        st.topic = topic;
        broadcast_locked(&ctx, &st);
    }
    crate::log(&format!("roll-topic ({need}): {}", st_topic(&ctx)));
    json_state(&ctx)
}

/// `POST /api/reroll-identities` — re-roll the councillors' identities.
///
/// Rule: if **every** councillor already has an identity, re-roll **all** of
/// them (each gets a fresh name/stance; since every identity changed, each
/// councillor's past messages are tagged `gone-N` = "left"). If **some** are
/// still unnamed, only the unnamed ones get new identities (the named ones keep
/// theirs; nothing is marked "left"). In both cases the council keeps the same
/// number of councillors and all of them end up named.
///
/// Serial LLM calls, never held across the state lock (same discipline as the
/// per-turn naming). Refused while the council is running or a pass is in
/// flight (re-rolling mid-conversation would race the worker).
pub async fn api_reroll_identities(State(ctx): State<Ctx>) -> Response {
    // 1) Decide the mode + which slots need a fresh identity, under the lock.
    let (mode, slots) = {
        let st = ctx.st();
        if st.running || st.turning {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": "the council is busy — stop it first"})),
            )
                .into_response();
        }
        let all_named = st.agents.iter().all(|a| a.named);
        let slots: Vec<u32> = if all_named {
            st.agents.iter().map(|a| a.slot).collect()
        } else {
            st.agents.iter().filter(|a| !a.named).map(|a| a.slot).collect()
        };
        if slots.is_empty() {
            return Json(json!({"ok": true, "rerolled": 0})).into_response();
        }
        (all_named, slots)
    };

    // 2) For a full re-roll, mark every councillor as "left" (their identity is
    //    changing) and clear the identities so the fresh ones are drawn fresh.
    //    Redraw the round-robin start letter so the new names feel fresh.
    if mode {
        let mut st = ctx.st();
        // First: re-tag every live agent's messages to a stable gone-N marker.
        let slots_now: Vec<u32> = st.agents.iter().map(|a| a.slot).collect();
        for &slot in &slots_now {
            let gone_tag = format!("gone-{slot}");
            let old = format!("slot-{slot}");
            for m in st.messages.iter_mut() {
                if m.who == old {
                    m.who = gone_tag.clone();
                }
            }
        }
        // Then: clear each identity + drop its hidden compaction.
        for a in st.agents.iter_mut() {
            a.name = None;
            a.stance = None;
            a.formula = None;
            a.color = None;
            a.voice = None;
            a.named = false;
        }
        for &slot in &slots_now {
            st.compactions.remove(&format!("slot-{slot}"));
        }
        // Fresh names: also free up the voice mask + redraw the name start.
        st.voice_mask.clear();
        st.name_start = crate::names::random_start();
        crate::api::broadcast_locked(&ctx, &st);
    }

    // 3) Draw a fresh identity for each target slot, serially (LLM serial,
    //    state lock not held across the call). Each draw uses the round-robin
    //    letter for its position and the names already taken this pass, and the
    //    principles already drawn this pass (to nudge toward a different one).
    for &slot in &slots {
        // Stop fired mid-re-roll? The in-flight draw was cancelled (choose_identity
        // returns safe defaults for it); don't start any further draws.
        if ctx.llm.stop_requested() {
            crate::log(&format!("reroll: stop requested — {}/{} identities drawn", slots.iter().position(|s| *s == slot).unwrap_or(0), slots.len()));
            break;
        }
        let (draw, taken, name_start, principles) = {
            let st = ctx.st();
            let draw = st.agents.iter().filter(|a| a.slot < slot && a.named).count() as u32;
            let taken: HashSet<String> = st.agents.iter().filter_map(|a| a.name.clone()).collect();
            // Principles already drawn this pass (other slots that completed).
            let principles: Vec<String> = st
                .agents
                .iter()
                .filter(|a| a.slot != slot && a.named)
                .filter_map(|a| a.stance.clone())
                .collect();
            (draw, taken, st.name_start, principles)
        };
        let letter = crate::names::letter_for(name_start, draw);
        // `choose_identity` makes a serial LLM call; run it on a blocking
        // thread with a cheap clone of the Ctx (Arcs + a mutex handle). The
        // state lock is NOT held across the call.
        let ctx_clone = ctx.clone();
        let out = tokio::task::spawn_blocking(move || {
            let _guard = ctx_clone.llm.llm_locked();
            crate::identity::choose_identity(&ctx_clone, letter, &taken, &principles)
        })
        .await;
        match out {
            Ok((name, stance, formula, color)) => {
                let mut st = ctx.st();
                let voice = crate::identity::assign_voice(&mut st);
                if let Some(a) = st.agents.iter_mut().find(|a| a.slot == slot) {
                    a.name = Some(name.clone());
                    a.stance = Some(stance);
                    a.formula = Some(formula);
                    a.color = Some(color);
                    a.voice = Some(voice);
                    a.named = true;
                }
                crate::api::broadcast_locked(&ctx, &st);
                crate::log(&format!("reroll: slot {slot} -> {name:?}"));
            }
            _ => {
                crate::log(&format!("reroll: slot {slot} identity draw failed"));
            }
        }
    }

    Json(json!({"ok": true, "rerolled": slots.len()})).into_response()
}

/// Helper: a short one-line description of the current topic for the log.
pub(crate) fn st_topic(ctx: &Ctx) -> String {
    let st = ctx.st();
    st.topic.chars().take(60).collect()
}

/// Body for `POST /api/llm-config`. All fields optional: an empty string means
/// "clear this field", `null`/absent means "leave it unchanged".
#[derive(serde::Deserialize)]
pub struct LlmConfigBody {
    url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
}

/// `POST /api/llm-config` — point the council at a different LLM provider.
/// Updates the in-memory provider (hot-swap, no restart). Persistence is the
/// frontend's job (a page-local cookie); the server never touches disk, so it
/// stays sandboxed. Returns the post-change health probe. The key is **never**
/// returned to the client — only `up`/`url`/`model`/`models`.
pub async fn api_llm_config(State(ctx): State<Ctx>, Json(d): Json<LlmConfigBody>) -> Response {
    // Merge the requested fields over the current provider.
    let cur = ctx.llm.provider();
    let url = d.url.unwrap_or_else(|| cur.url.clone());
    let model = d.model.unwrap_or_else(|| cur.model.clone());
    let api_key = match d.api_key {
        Some(k) => k, // empty string → clear the key
        None => cur.api_key.clone(),
    };
    // Basic sanity: must be an http(s) URL with a host.
    let url = url.trim().to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "endpoint must be an http:// or https:// URL"})),
        )
            .into_response();
    }
    let (new_url, new_model) = ctx.llm.set_provider(&url, &model, &api_key);
    crate::log(&format!(
        "llm-config: → {new_url} model={new_model} key={}",
        if api_key.is_empty() { "none" } else { "set" }
    ));
    // Probe the new endpoint so the UI can confirm it worked. The serial lock
    // keeps this from racing a live turn; the probe client is short-timeout.
    let health = ctx.llm.health();
    Json(json!({
        "applied": { "url": new_url, "model": new_model, "has_key": !api_key.is_empty() },
        "health": health,
    }))
    .into_response()
}

/// Append fresh unnamed agents until there are exactly `count` (>= current).
/// **Caller holds the state lock.**
fn apply_num_agents(st: &mut crate::state::ServerState, count: u32) {
    if count > st.agents.len() as u32 {
        let cur = st.agents.len();
        for slot in cur..count as usize {
            st.agents.push(crate::state::Agent {
                slot: slot as u32,
                name: None,
                stance: None,
                named: false,
                voice: None,
                formula: None,
                color: None,
            });
        }
    } else if count < st.agents.len() as u32 {
        // trim from the tail (the most recently added agents)
        let sorted: Vec<_> = {
            let mut v = std::mem::take(&mut st.agents);
            v.sort_by_key(|a| a.slot);
            v
        };
        let keep: Vec<_> = sorted.into_iter().take(count as usize).collect();
        st.agents = keep;
        reindex_agents(st);
    }
}

/// After agents are added/removed, renumber slots to a dense 0..n-1 and follow
/// the remap across messages + hidden compactions. **Caller holds the lock.**
fn reindex_agents(st: &mut crate::state::ServerState) {
    st.agents.sort_by_key(|a| a.slot);
    for (i, a) in st.agents.iter_mut().enumerate() {
        if a.slot != i as u32 {
            let old = format!("slot-{}", a.slot);
            let new = format!("slot-{i}");
            for m in st.messages.iter_mut() {
                if m.who == old {
                    m.who = new.clone();
                }
            }
            if let Some(comp) = st.compactions.remove(&old) {
                st.compactions.insert(new, comp);
            }
            a.slot = i as u32;
        }
    }
    let kept: HashSet<String> = (0..st.agents.len()).map(|i| format!("slot-{i}")).collect();
    st.compactions
        .retain(|k, _| kept.contains(k));
}

/// Remove one specific agent by slot and reindex. Returns true if removed.
/// **Caller holds the state lock.** Refuses to drop below one agent.
fn remove_slot(st: &mut crate::state::ServerState, slot: u32) -> bool {
    if st.agents.len() <= 1 {
        return false;
    }
    let before = st.agents.len();
    st.agents.retain(|a| a.slot != slot);
    if st.agents.len() == before {
        return false;
    }
    // The removed agent's past messages stay in the chat (part of the record),
    // but their slot is about to be renumbered to a *different* agent. Re-tag
    // them to a stable "gone-<origslot>" marker so they keep their own identity
    // and are NOT misattributed to whoever takes the slot.
    let gone_tag = format!("gone-{slot}");
    let old = format!("slot-{slot}");
    for m in st.messages.iter_mut() {
        if m.who == old {
            m.who = gone_tag.clone();
        }
    }
    if st.compactions.contains_key(&gone_tag) {
        st.compactions.remove(&gone_tag);
    }
    reindex_agents(st);
    true
}

#[derive(serde::Deserialize)]
pub struct UserMessageBody {
    text: Option<String>,
    id: Option<u64>,
}

/// `POST /api/user-message` — `{text}` new, or `{id, text}` edit a user message.
pub async fn api_user_message(
    State(ctx): State<Ctx>,
    Json(d): Json<UserMessageBody>,
) -> Response {
    let text = d.text.unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "empty message"}))).into_response();
    }
    let msg_id = d.id.unwrap_or(0);
    // A *new* message (msg_id == 0) is fresh input → it should draw a turn. An
    // edit (msg_id > 0) is a revision, not new input, so it does not trigger.
    let is_new = msg_id == 0;
    {
        let mut st = ctx.st();
        if is_new {
            st.seq += 1;
            let seq = st.seq;
            st.messages.push(crate::state::Message {
                id: seq,
                who: "user".to_string(),
                name: "You".to_string(),
                text: text.chars().take(4000).collect(),
                ts: crate::state::now_iso(),
                mine: true,
                seq,
            });
        } else {
            // Edit an existing user message (only the user's own are editable).
            for m in st.messages.iter_mut() {
                if m.id == msg_id && m.who == "user" {
                    m.text = text.chars().take(4000).collect::<String>();
                    m.ts = crate::state::now_iso();
                    break;
                }
            }
        }
        broadcast_locked(&ctx, &st);
    }
    // Fresh input draws a turn — *unless* the council is already in continuous
    // mode (`running`), in which case the worker picks the new message up on its
    // next cycle and we must not spawn a competing pass. If a pass is already in
    // flight (`turning`), start_pass declines and the new message simply lands
    // in the transcript the next agent reads. The message itself is always
    // recorded regardless (above), so the turn-trigger is best-effort here.
    if is_new && !{
        let st = ctx.st();
        st.running
    } {
        start_pass(&ctx);
    }
    json_state(&ctx)
}

#[derive(serde::Deserialize)]
pub struct DeleteQuery {
    id: Option<u64>,
}

/// `DELETE /api/user-message?id=N` — delete a user message.
pub async fn api_user_message_delete(
    State(ctx): State<Ctx>,
    Query(q): Query<DeleteQuery>,
) -> Response {
    let mid = q.id.unwrap_or(0);
    {
        let mut st = ctx.st();
        st.messages
            .retain(|m| !(m.id == mid && m.who == "user"));
        broadcast_locked(&ctx, &st);
    }
    json_state(&ctx)
}

/// `POST /api/start` — begin continuous round-robin.
///
/// Setting `running = true` is the whole operation. The single worker thread is
/// the only driver, so if a one-shot pass is in flight (`turning`), it just
/// notices `running` is now true after its current agent and keeps going
/// continuously (see `worker::worker_loop`) — the *same* thread drives on, so
/// there is never a second concurrent driver and no councillor double-speaks.
pub async fn api_start(State(ctx): State<Ctx>) -> Response {
    {
        let st = ctx.st();
        if st.agents.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "no agents — set the agent count first"})),
            )
                .into_response();
        }
    }
    // Topic gate: before the council speaks it needs a topic. A fresh council
    // (no topic) draws one first — one serial LLM call (the draw re-locks the
    // state internally). The first thing the user sees on Start is a topic,
    // never identity-draws into a void.
    if {
        let st = ctx.st();
        st.topic.trim().is_empty()
    } {
        if let Err(e) = crate::worker::ensure_topic(&ctx) {
            let status = if e == "cancelled" {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_GATEWAY
            };
            return (status, Json(json!({"error": e}))).into_response();
        }
    }
    {
        let mut st = ctx.st();
        st.running = true;
        st.stop_requested = false;
        st.error = None;
        broadcast_locked(&ctx, &st);
    }
    crate::log("start");
    json_state(&ctx)
}

/// `POST /api/stop` — the kill-switch. Stops the round-robin, aborts an
/// in-flight pass, **and cancels the LLM call in flight** (if any): the
/// blocked `chat` returns `Err("cancelled")` at its next chunk boundary and
/// the worker tears the stream down. The pass checks `stop_requested`
/// between agents and stops early; a cancelled turn appends no reply.
pub async fn api_stop(State(ctx): State<Ctx>) -> Response {
    // Fire the LLM kill-switch first: if a chat call is in flight, it returns
    // `Err("cancelled")` at its next chunk boundary. (No-op if nothing is in
    // flight — the next call clears the stale flag.)
    ctx.llm.cancel();
    {
        let mut st = ctx.st();
        st.running = false;
        st.turning = false;
        st.pass_heard.clear();
        // Abort the driver before its next agent: worker_loop checks this and
        // won't start another turn.
        st.stop_requested = true;
        broadcast_locked(&ctx, &st);
    }
    crate::log("stop");
    json_state(&ctx)
}

/// Begin one round-robin pass, if idle. Shared by the `next-turn` endpoint and
/// the "a user message triggers a turn" path so both apply the *same* gating
/// (never two passes at once, never while continuous).
///
/// The single `worker_loop` thread is the only thing that drives turns; this
/// just sets `turning` so the worker picks up the pass. **Promotion:** if Start
/// is pressed mid-pass, `running` flips and the worker keeps going continuously
/// after its current agent (one driver, no hand-off, no double-speak).
///
/// Returns `Some(err_response)` when the pass could not start; `None` when it
/// was requested. Callers already hold no lock — the helper takes it itself.
fn start_pass(ctx: &Ctx) -> Option<Response> {
    match crate::worker::request_pass(ctx) {
        Ok(()) => {
            crate::log("next-turn pass requested");
            None
        }
        Err(e) => {
            let status = if e.starts_with("already") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            Some((status, Json(json!({"error": e}))).into_response())
        }
    }
}

/// `POST /api/next-turn` — one full pass, each agent once (round-robin).
pub async fn api_next_turn(State(ctx): State<Ctx>) -> Response {
    match start_pass(&ctx) {
        Some(err) => err,
        None => json_state(&ctx),
    }
}

/// `POST /api/reset` — clean slate: fresh agents, empty transcript.
// ── Save / Load (JSON export + import) ───────────────────────────────────────

/// The exported conversation: everything the user sees, nothing private
/// (stances, formulas, compactions stay on the server).
#[derive(Serialize)]
pub struct Export {
    pub version: u32,
    pub exported_at: String,
    pub title: String,
    pub topic: String,
    pub common_prompt: String,
    pub user_name: String,
    pub num_agents: u32,
    pub agent_names: Vec<Option<String>>,
    pub messages: Vec<crate::state::Message>,
}

/// `GET /api/export` — download the current conversation as JSON.
pub async fn api_export(State(ctx): State<Ctx>) -> Response {
    let st = ctx.st();
    let export = Export {
        version: 1,
        exported_at: crate::state::now_iso(),
        title: st.title.clone(),
        topic: st.topic.clone(),
        common_prompt: st.common_prompt.clone(),
        user_name: st.user_name.clone(),
        num_agents: st.agents.len() as u32,
        agent_names: {
            let mut sorted = st.agents.clone();
            sorted.sort_by(|a, b| a.slot.cmp(&b.slot));
            sorted.iter().map(|a| a.name.clone()).collect()
        },
        messages: st.messages.clone(),
    };
    let json = serde_json::to_string_pretty(&export).unwrap_or_else(|_| "{}".to_string());
    let mut headers = axum::http::header::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_DISPOSITION,
        "attachment; filename=\"council-session.json\"".parse().unwrap(),
    );
    (
        StatusCode::OK,
        headers,
        [("Content-Type", "application/json".to_string())],
        json,
    )
        .into_response()
}

/// `POST /api/import` — restore a conversation from an exported JSON file.
/// Fresh agents (identities re-drawn on first turn); the transcript, settings,
/// and the human's name come from the file. Must be stopped while importing.
pub async fn api_import(State(ctx): State<Ctx>, Json(d): Json<serde_json::Value>) -> Response {
    if let Some(e) = import_state(&ctx, &d) {
        return (StatusCode::CONFLICT, e).into_response();
    }
    crate::log("import: conversation restored");
    json_state(&ctx)
}

fn import_state(ctx: &Ctx, d: &Value) -> Option<String> {
    let st = { ctx.st() };
    if st.running || st.turning {
        return Some("Stop the council before importing a saved conversation".to_string());
    }
    drop(st);
    let max = ctx.cfg.max_agents as u64;
    let na = d["num_agents"].as_u64().unwrap_or(3).clamp(1, max) as u32;
    let mut fresh = crate::state::ServerState::fresh(na, crate::llm::DEFAULT_COMMON_PROMPT);
    let title = d["title"].as_str().unwrap_or(UNNAMED_TITLE);
    fresh.title = title.chars().take(120).collect::<String>().trim().to_string();
    if fresh.title.is_empty() { fresh.title = UNNAMED_TITLE.to_string(); }
    if let Some(t) = d["topic"].as_str() {
        fresh.topic = t.chars().take(2000).collect::<String>().trim().to_string();
    }
    if let Some(cp) = d["common_prompt"].as_str() {
        let cp = cp.chars().take(4000).collect::<String>().trim().to_string();
        fresh.common_prompt = if cp.is_empty() {
            crate::llm::DEFAULT_COMMON_PROMPT.to_string()
        } else { cp };
    }
    if let Some(un) = d["user_name"].as_str() {
        fresh.user_name = un.chars().take(40).collect::<String>().trim().to_string();
    }
    // Agent names: keep the saved identities (the transcript refers to them by
    // name); stances and voices are re-drawn by the council as usual.
    if let Some(names) = d["agent_names"].as_array() {
        for (i, n) in names.iter().enumerate() {
            if let Some(slot) = fresh.agents.get_mut(i) {
                if let Some(name) = n.as_str() {
                    let name = name.chars().take(40).collect::<String>().trim().to_string();
                    if !name.is_empty() {
                        slot.name = Some(name);
                        slot.named = true;
                    }
                }
            }
        }
    }
    // Messages: accept a list of {who, name, text, ts, mine, seq}; ids are
    // re-issued locally and seq is re-derived in order.
    let mut seq: u64 = 0;
    if let Some(list) = d["messages"].as_array() {
        for m in list {
            let who = match m["who"].as_str() {
                Some(w) if !w.is_empty() => w.to_string(),
                _ => continue,
            };
            seq += 1;
            fresh.messages.push(crate::state::Message {
                id: seq,
                who,
                name: m["name"].as_str().unwrap_or("").to_string(),
                text: m["text"].as_str().unwrap_or("").to_string(),
                ts: m["ts"].as_str().unwrap_or("").to_string(),
                mine: m["mine"].as_bool().unwrap_or(false),
                seq,
            });
        }
    }
    let mut st = ctx.st();
    st.title = fresh.title;
    st.topic = fresh.topic;
    st.common_prompt = fresh.common_prompt;
    st.agents = fresh.agents;
    st.messages = fresh.messages;
    st.compactions = fresh.compactions;
    st.voice_mask = fresh.voice_mask;
    st.allowed_voices = fresh.allowed_voices;
    st.user_name = fresh.user_name;
    st.name_start = fresh.name_start;
    st.seq = fresh.seq;
    st.error = None;
    broadcast_locked(ctx, &st);
    None
}

pub async fn api_reset(State(ctx): State<Ctx>) -> Response {
    {
        let mut st = ctx.st();
        let fresh = crate::state::ServerState::fresh(3, crate::llm::DEFAULT_COMMON_PROMPT);
        st.title = fresh.title;
        st.topic = fresh.topic;
        st.common_prompt = fresh.common_prompt;
        st.agents = fresh.agents;
        st.messages = fresh.messages;
        st.compactions = fresh.compactions;
        st.voice_mask = fresh.voice_mask;
        st.allowed_voices = fresh.allowed_voices;
        st.user_name = fresh.user_name;
        st.voices_on = fresh.voices_on;
        st.name_start = fresh.name_start;
        st.seq = fresh.seq;
        st.running = fresh.running;
        st.turning = fresh.turning;
        st.error = fresh.error;
        broadcast_locked(&ctx, &st);
    }
    crate::log("reset");
    json_state(&ctx)
}

/// `GET /api/avatar/<slot>.png` — render an agent's math-formula avatar.
/// `GET /fonts/{file}` — serve a self-hosted, build-time-embedded typeface.
/// The fonts are baked into the binary by `build.rs` (read from the Alpine
/// `font-dejavu` / `font-liberation` packages installed in the build stage), so
/// the page loads offline with zero external requests. Unknown file → 404.
pub async fn fonts(Path(file): Path<String>) -> Response {
    match crate::fonts::find(&file) {
        Some(bytes) => (
            StatusCode::OK,
            [
                ("Content-Type", "font/ttf"),
                ("Cache-Control", "immutable, max-age=31536000"),
            ],
            bytes.to_vec(),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

pub async fn api_avatar(State(ctx): State<Ctx>, Path(raw): Path<String>) -> Response {
    // The frontend requests /api/avatar/0.png; the route captures "0.png".
    let slot: u32 = match raw.trim_end_matches(".png").parse() {
        Ok(s) => s,
        Err(_) => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    let (formula, color) = {
        let st = ctx.st();
        match st.agent_by_slot(slot) {
            Some(a) => crate::identity::avatar_formulas_for(a),
            None => return (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    };
    // Rendering is CPU-bound but fast (128x128 grid); do it off the lock.
    match crate::avatar::render_avatar(&formula, &color, 128) {
        Some(png) => (StatusCode::OK, [("Content-Type", "image/png")], png).into_response(),
        None => {
            let png = crate::tts::transparent_png();
            (StatusCode::OK, [("Content-Type", "image/png")], png).into_response()
        }
    }
}

/// `GET /api/tts/<msg_id>.wav` — synthesize a message's audio via the worker.
/// The message must be an agent's (the user's own voice is the user's mic).
pub async fn api_tts(State(ctx): State<Ctx>, Path(raw): Path<String>) -> Response {
    // The frontend requests /api/tts/42.wav; the route captures "42.wav".
    let msg_id: u64 = match raw.trim_end_matches(".wav").parse() {
        Ok(s) => s,
        Err(_) => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    let (voice, text) = {
        let st = ctx.st();
        let Some(msg) = st.messages.iter().find(|m| m.id == msg_id) else {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        };
        if !msg.who.starts_with("slot-") {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        let slot: u32 = match msg.who.split('-').nth(1).and_then(|s| s.parse().ok()) {
            Some(s) => s,
            None => return (StatusCode::NOT_FOUND, "not found").into_response(),
        };
        let Some(agent) = st.agent_by_slot(slot) else {
            return (StatusCode::NOT_FOUND, "no voice").into_response();
        };
        let Some(voice) = agent.voice.clone() else {
            return (StatusCode::NOT_FOUND, "no voice").into_response();
        };
        (voice, msg.text.clone())
    };
    let engine = crate::tts::engine_for(&ctx);
    if !engine.available() {
        return (StatusCode::SERVICE_UNAVAILABLE, "tts engine unavailable").into_response();
    }
    match engine.synthesize(&voice, &text) {
        wav if !wav.is_empty() => (StatusCode::OK, [("Content-Type", "audio/wav")], wav).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "tts error").into_response(),
    }
}

/// `GET /api/tts/preview?voice=<name>` — synthesize a short fixed line ("Hello")
/// in the named voice, so the human can preview a voice from the right-rail
/// picker without running a conversation. The voice must be one the server
/// knows (a member of the full voice set); unknown names are a 404.
pub async fn api_tts_preview(
    State(ctx): State<Ctx>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(voice) = q.get("voice").cloned() else {
        return (StatusCode::BAD_REQUEST, "missing voice").into_response();
    };
    // Validate against the full voice set (the picker only ever offers these).
    if !crate::llm::TTS_VOICES.contains(&voice.as_str()) {
        return (StatusCode::NOT_FOUND, "unknown voice").into_response();
    }
    let engine = crate::tts::engine_for(&ctx);
    if !engine.available() {
        return (StatusCode::SERVICE_UNAVAILABLE, "tts engine unavailable").into_response();
    }
    match engine.synthesize(&voice, "Hello") {
        wav if !wav.is_empty() => (StatusCode::OK, [("Content-Type", "audio/wav")], wav).into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "tts error").into_response(),
    }
}

#[derive(serde::Deserialize)]
pub struct VoicesBody {
    on: Option<bool>,
    /// The user's allowed-voice set. Absent/null = "all voices" (clear the
    /// restriction); a list = only these voices may be drawn.
    allowed: Option<Vec<String>>,
}

/// `GET /api/voices` — voice availability, toggle state, and the allowed set.
/// `POST /api/voices` — `{on?, allowed?}` set the toggle and/or the
/// allowed-voice set. `allowed` is `null`/absent → all voices; a list → only
/// those. New agents draw from the allowed set; already-assigned voices are
/// left alone (change the set, then reset to re-draw).
pub async fn api_voices_get(State(ctx): State<Ctx>) -> Response {
    let up = crate::tts::engine_for(&ctx).available();
    let (assigned, on, allowed) = {
        let st = ctx.st();
        let mut voices: Vec<String> = st
            .agents
            .iter()
            .filter_map(|a| a.voice.clone())
            .collect();
        voices.sort();
        let allowed = st.allowed_voices.clone().unwrap_or_else(|| crate::llm::TTS_VOICES.iter().map(|s| s.to_string()).collect());
        (voices, st.voices_on, allowed)
    };
    Json(json!({
        "available": up,
        "on": on,
        "count": crate::llm::TTS_VOICES.len(),
        "assigned": assigned,
        "allowed": allowed,
        "voices": crate::llm::TTS_VOICES,
    }))
        .into_response()
}

pub async fn api_voices_post(
    State(ctx): State<Ctx>,
    Json(d): Json<VoicesBody>,
) -> Response {
    let on = d.on.unwrap_or(false);
    // allowed: null → None (all voices); Some(list) → the restricted set.
    let allowed = d.allowed.clone().map(|v| {
        // drop any names that aren't real voices (defensive)
        v.into_iter()
            .filter(|name| crate::llm::TTS_VOICES.contains(&name.as_str()))
            .collect::<Vec<_>>()
    });
    {
        let mut st = ctx.st();
        st.voices_on = on;
        st.allowed_voices = allowed.clone();
        broadcast_locked(&ctx, &st);
    }
    // Echo the effective allowed set (expanded to all when None) so the client
    // sees the same value GET returns.
    let effective = allowed
        .clone()
        .unwrap_or_else(|| crate::llm::TTS_VOICES.iter().map(|s| s.to_string()).collect());
    crate::log(&format!(
        "voices on={on} allowed={}",
        if allowed.is_none() {
            "all".to_string()
        } else {
            format!("{} voices", effective.len())
        }
    ));
    Json(json!({"ok": true, "on": on, "allowed": effective})).into_response()
}

/// `GET /api/llm` — LLM health + model id.
pub async fn api_llm(State(ctx): State<Ctx>) -> Response {
    Json(ctx.llm.health()).into_response()
}

#[cfg(test)]
mod tests {
    use super::RollMode;

    #[test]
    fn roll_mode_from_title_topic_pairs() {
        assert_eq!(RollMode::from("", ""), RollMode::Both);
        assert_eq!(RollMode::from("  ", "  \n"), RollMode::Both); // whitespace-only = empty
        assert_eq!(RollMode::from("The Chamber", ""), RollMode::TopicFromTitle);
        assert_eq!(RollMode::from("", "Should cities ban cars?"), RollMode::TitleFromTopic);
        assert_eq!(RollMode::from("The Chamber", "Should cities ban cars?"), RollMode::Both);
        // The placeholder title (stored for a blank title input) counts as no title.
        assert_eq!(RollMode::from("Untitled council", ""), RollMode::Both);
        assert_eq!(RollMode::from("Untitled council", "Should cities ban cars?"), RollMode::TitleFromTopic);
    }

    #[test]
    fn roll_mode_messages_shape() {
        // Both: original two-line contract.
        let m = RollMode::Both.messages("", "");
        assert!(m[0].content.contains("TITLE: <a short name"));
        assert!(m[0].content.contains("TOPIC: <a clear"));
        assert!(m[0].content.contains("Give me a topic to discuss.".to_uppercase().as_str()) || m[1].content.contains("Give me a topic to discuss."));
        // TopicFromTitle: one-line TOPIC contract, title quoted in the prompt.
        let m = RollMode::TopicFromTitle.messages("The Chamber", "");
        assert!(m[0].content.contains("TITLE: The Chamber"));
        assert!(m[0].content.contains("Reply in exactly one line"));
        assert!(!m[0].content.contains("TITLE: <a short name"));
        assert!(m[1].content.contains("“The Chamber”"));
        // TitleFromTopic: one-line TITLE contract, topic quoted in the prompt.
        let m = RollMode::TitleFromTopic.messages("", "Should cities ban cars?");
        assert!(m[0].content.contains("TOPIC: Should cities ban cars?"));
        assert!(m[0].content.contains("Reply in exactly one line"));
        assert!(!m[0].content.contains("TOPIC: <a clear"));
        assert!(m[1].content.contains("“Should cities ban cars?”"));
        // Required field per mode.
        assert_eq!(RollMode::Both.requires(), "TOPIC");
        assert_eq!(RollMode::TopicFromTitle.requires(), "TOPIC");
        assert_eq!(RollMode::TitleFromTopic.requires(), "TITLE");
    }

    // ── Turn-driver flag logic (single-driver design) ─────────────────────────
    // These pin the flag contracts that make the "one driver" design safe:
    // request_pass is the only thing that starts a pass, it refuses to double-
    // drive, and the active/continuous/pass-complete predicates match.

    fn fresh_ctx() -> crate::llm::Ctx {
        // from_env() only *reads* env vars (no I/O), so it's safe in tests.
        crate::llm::Ctx::new(crate::llm::Config::from_env())
    }

    #[test]
    fn request_pass_sets_turning_and_clears_pass_heard() {
        let ctx = fresh_ctx();
        {
            let mut st = ctx.st();
            st.pass_heard = vec![0, 1]; // stale from a previous pass
            // A council already has a topic — the pass gate is satisfied and
            // no topic-draw LLM call happens (0.7.29).
            st.topic = "Is the universe finite?".to_string();
        }
        assert!(crate::worker::request_pass(&ctx).is_ok());
        let st = ctx.st();
        assert!(st.turning, "pass requested → turning set");
        assert!(!st.running, "a next-turn pass is not continuous");
        assert!(st.pass_heard.is_empty(), "pass_heard cleared for the new pass");
        assert!(!st.stop_requested);
    }

    #[test]
    fn request_pass_refuses_to_double_drive() {
        let ctx = fresh_ctx();
        // Already in a pass. (Drop the guard before calling request_pass, which
        // re-locks the state — the Mutex is not reentrant.)
        {
            let mut st = ctx.st();
            st.turning = true;
        }
        assert_eq!(crate::worker::request_pass(&ctx).err(), Some("already running or in a turn"));
        // Already continuous.
        {
            let mut st = ctx.st();
            st.turning = false;
            st.running = true;
        }
        assert_eq!(crate::worker::request_pass(&ctx).err(), Some("already running or in a turn"));
    }

    #[test]
    fn request_pass_refuses_with_no_agents() {
        let ctx = fresh_ctx();
        ctx.st().agents.clear();
        assert_eq!(
            crate::worker::request_pass(&ctx).err(),
            Some("no agents — set the agent count first")
        );
    }

    /// The single-driver "active" predicate: a turn is driven when EITHER
    /// continuous (`running`) OR a pass is in flight (`turning`) — never both
    /// threads, so no double-speak.
    #[test]
    fn active_predicate_is_running_or_turning() {
        let ctx = fresh_ctx();
        let active = |ctx: &crate::llm::Ctx| -> bool {
            let st = ctx.st();
            st.running || st.turning
        };
        {
            let mut st = ctx.st();
            st.running = false;
            st.turning = false;
        }
        assert!(!active(&ctx), "idle");
        {
            let mut st = ctx.st();
            st.running = true;
            st.turning = false;
        }
        assert!(active(&ctx), "continuous");
        {
            let mut st = ctx.st();
            st.running = false;
            st.turning = true;
        }
        assert!(active(&ctx), "one-shot pass");
    }

    /// A pass is "one full round" (done) when every agent has been heard — this
    /// is the exact condition that ends a non-continuous pass. In continuous
    /// mode the driver ignores it and loops on `running`.
    #[test]
    fn pass_complete_when_every_agent_heard() {
        let ctx = fresh_ctx(); // 3 agents, slots 0,1,2
        let n = ctx.st().agents.len();
        assert_eq!(n, 3);
        let complete = |ctx: &crate::llm::Ctx| -> bool {
            let st = ctx.st();
            st.pass_heard.len() >= st.agents.len()
        };
        {
            let mut st = ctx.st();
            st.pass_heard = vec![0];
        }
        assert!(!complete(&ctx), "1 of 3 heard → not complete");
        {
            let mut st = ctx.st();
            st.pass_heard = vec![0, 1];
        }
        assert!(!complete(&ctx), "2 of 3 heard → not complete");
        {
            let mut st = ctx.st();
            st.pass_heard = vec![0, 1, 2];
        }
        assert!(complete(&ctx), "all 3 heard → complete");
    }

    #[test]
    fn num_agents_clamps_in_i64_domain() {
        // The Python contract: max(1, min(MAX_AGENTS, n)). Verify the Rust
        // clamp-in-i64 trick matches for the boundary cases.
        let max: i64 = 12;
        for n in [-5i64, -1, 0, 1, 6, 11, 12, 13, 99] {
            let got = n.clamp(1, max) as u32;
            let want = (n.max(1).min(max)) as u32;
            assert_eq!(got, want, "n={n}");
        }
        // The old bug: casting to u32 before clamping wraps negatives.
        assert_eq!((-3i64) as u32, 4294967293u32); // wraps
        assert_eq!((-3i64).clamp(1, 12), 1); // clamps correctly
    }
}
