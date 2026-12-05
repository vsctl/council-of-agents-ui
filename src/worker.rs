//! The continuous worker (Start mode) and the one-pass (Next-turn) driver.
//!
//! Mirrors the Python concurrency model: the worker polls the `running` flag
//! and drives one agent at a time, round-robin (least-recently-heard first,
//! tie-break by slot). LLM calls happen **outside** the state lock.

use crate::llm::Ctx;

/// Pick the next agent to speak: least recently heard first (no turn → 0 →
/// goes first), tie-break by slot so the first pass is strictly 0, 1, 2, ….
/// **Caller holds the state lock.**
fn next_agent_locked(st: &crate::state::ServerState) -> Option<u32> {
    use std::collections::HashMap;
    let mut last_turn: HashMap<String, u64> = HashMap::new();
    for m in &st.messages {
        if m.who.starts_with("slot-") {
            last_turn.insert(m.who.clone(), m.seq);
        }
    }
    let mut agents: Vec<u32> = st.agents.iter().map(|a| a.slot).collect();
    if agents.is_empty() {
        return None;
    }
    agents.sort_by_key(|&s| {
        let lt = *last_turn.get(&format!("slot-{s}")).unwrap_or(&0);
        (lt, s)
    });
    agents.first().copied()
}

/// Drive one agent (by slot) through a full turn + post-turn compaction +
/// voice pacing. All sub-calls take the slot and re-lock the state themselves,
/// so no borrows cross the lock boundary.
fn drive_turn(ctx: &Ctx, slot: u32) {
    crate::turn::agent_turn(ctx, slot);
    crate::turn::maybe_compact_slot(ctx, slot);
    crate::tts::pace_to_voice(ctx, slot);
}
/// The single turn driver. There is exactly **one** driver thread for the whole
/// process (spawned once at startup), so there is never a second concurrent
/// driver and no councillor can double-speak. It reads three flags each cycle:
///
/// - **`running`** (Start/Stop) — continuous mode: drive the next agent and
///   loop, forever, until Stop.
/// - **`turning`** (Next-turn) — one-shot pass: drive agents until every one has
///   spoken exactly once (tracked in `pass_heard`), then stop.
/// - **`stop_requested`** (kill-switch) — abort before the next agent.
///
/// **Start while a pass is in flight** is the whole point of this design: the
/// pass is driven by *this same* loop, so pressing Start mid-pass just flips
/// `running = true`; after the pass's current agent the loop sees `running` and
/// keeps going continuously instead of ending the pass. One driver, no hand-off,
/// no race.
///
/// A turn that fails (LLM unreachable, empty reply, panic) is not retried
/// immediately (that used to spin the loop at full speed, spamming the log and
/// hammering the SSE stream). The driver backs off with a short, growing delay
/// and, after a few consecutive failures, stops itself so the user sees the
/// error and can Start again once the LLM is back. A user Stop (kill-switch)
/// ends the loop without counting against the failure budget.
pub fn worker_loop(ctx: Ctx) {
    crate::log("worker loop started");
    let mut consecutive_failures = 0u32;
    loop {
        // The kill-switch is highest priority: it clears the stale flag so the
        // next Start/next-turn begins clean, then we fall through to the
        // (now-inactive) state and idle.
        if {
            let st = ctx.st();
            st.stop_requested
        } {
            let mut st = ctx.st();
            st.stop_requested = false;
            crate::api::broadcast_locked(&ctx, &st);
            consecutive_failures = 0;
            std::thread::sleep(std::time::Duration::from_millis(150));
            continue;
        }
        // Decide whether (and how) to drive this cycle.
        let (active, continuous, has_agents) = {
            let st = ctx.st();
            let active = st.running || st.turning;
            (active, st.running, !st.agents.is_empty())
        };
        if !active {
            consecutive_failures = 0;
            std::thread::sleep(std::time::Duration::from_millis(150));
            continue;
        }
        if !has_agents {
            std::thread::sleep(std::time::Duration::from_millis(300));
            continue;
        }
        // One-shot pass already complete? (Every agent has spoken once and we
        // are not in continuous mode.) End the pass.
        if !continuous && {
            let st = ctx.st();
            st.pass_heard.len() >= st.agents.len()
        } {
            let mut st = ctx.st();
            st.turning = false;
            st.pass_heard.clear();
            crate::api::broadcast_locked(&ctx, &st);
            continue;
        }

        let slot = {
            let st = ctx.st();
            next_agent_locked(&st)
        };
        let Some(slot) = slot else {
            std::thread::sleep(std::time::Duration::from_millis(300));
            continue;
        };
        let seq_before = {
            let st = ctx.st();
            st.seq
        };
        // A stop fired while this turn was in flight: the LLM call returns
        // "cancelled" and appends no message. That is a *user* stop, not a
        // failure — never count it against the backoff budget.
        let user_stopped = {
            let st = ctx.st();
            st.stop_requested
        };
        let panicked = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive_turn(&ctx, slot)
        })) {
            Ok(()) => false,
            Err(e) => {
                let msg = if let Some(s) = e.downcast_ref::<String>() {
                    s.clone()
                } else if let Some(s) = e.downcast_ref::<&str>() {
                    s.to_string()
                } else {
                    "unknown panic".to_string()
                };
                crate::log(&format!("worker exception: {msg}"));
                let mut st = ctx.st();
                st.error = Some(format!("worker: {msg}"));
                crate::api::broadcast_locked(&ctx, &st);
                true
            }
        };
        let produced = {
            let st = ctx.st();
            st.seq > seq_before
        };
        // A user Stop also leaves no new message — the expected outcome, not a
        // failure. Just sleep and re-evaluate (stop already set running=false /
        // turning=false via the kill-switch path above on the next cycle).
        if user_stopped {
            std::thread::sleep(std::time::Duration::from_millis(150));
            continue;
        }
        if panicked || !produced {
            consecutive_failures += 1;
            let delay_secs = (2u64 << consecutive_failures.min(3).saturating_sub(1)).min(15);
            crate::log(&format!(
                "turn produced no reply (failure #{consecutive_failures}) — backing off {delay_secs}s"
            ));
            if consecutive_failures >= 3 {
                let mut st = ctx.st();
                st.running = false;
                st.turning = false;
                st.pass_heard.clear();
                crate::api::broadcast_locked(&ctx, &st);
                crate::log("worker stopping after consecutive failures");
                consecutive_failures = 0;
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
            std::thread::sleep(std::time::Duration::from_secs(delay_secs));
        } else {
            consecutive_failures = 0;
            // Record this agent for the one-shot pass count. In continuous mode
            // the pass_heard set is irrelevant (we loop on `running`), so only
            // track it in one-shot mode to keep it bounded.
            {
                let mut st = ctx.st();
                if !st.running && !st.pass_heard.contains(&slot) {
                    st.pass_heard.push(slot);
                }
            }
        }
    }
}

/// The topic-invention messages for the "no title + no topic" mode (fresh
/// load / clean slate). Identical to the roll-topic `RollMode::Both` prompt —
/// the gate auto-draw uses the same question, so the topic chosen by
/// Start-with-no-topic is the same kind of topic 🔀 would have invented.
fn topic_invent_msgs() -> Vec<crate::llm::LlmMsg> {
    vec![
        crate::llm::LlmMsg::new(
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
        crate::llm::LlmMsg::new("user", "Give me a topic to discuss.".to_string()),
    ]
}

/// Draw a topic (and a title) when the council has none — the *first* thing
/// that happens before any councillor speaks. One serial LLM call, run
/// outside the state lock (held on the blocking thread). On success the
/// title + topic are stored and broadcast. On failure nothing is stored and
/// the error is returned for the caller to surface. `Err("cancelled")` when
/// a Stop fires mid-call (kill-switch).
fn request_topic_in_place(ctx: &Ctx) -> Result<(), String> {
    let msgs = topic_invent_msgs();
    let llm = ctx.llm.clone();
    let raw = std::thread::scope(|s| {
        s.spawn(move || {
            let _guard = llm.llm_locked();
            llm.chat(&msgs, 80, 0.9)
        })
        .join()
    });
    let raw = match raw {
        Ok(r) => r,
        Err(_) => return Err("LLM worker died".to_string()),
    };
    match raw {
        Ok(text) => {
            let (title_in, topic_in) = crate::llm::pick_topic_fields(&text);
            let topic = match topic_in {
                Some(t) => t,
                None => return Err("LLM did not return a topic".to_string()),
            };
            // A missing title falls back to the first few words of the topic
            // (same fallback as roll-topic's `Both` mode).
            let title = title_in.unwrap_or_else(|| topic.split_whitespace().take(4).collect::<Vec<_>>().join(" "));
            let title = title.chars().take(60).collect::<String>();
            {
                let mut st = ctx.st();
                st.title = title;
                st.topic = topic;
                crate::api::broadcast_locked(ctx, &st);
            }
            crate::log(&format!("topic drawn: {}", crate::api::st_topic(ctx)));
            return Ok(());
        }
        Err(e) => return Err(e),
    }
}

/// Topic gate: before the council may take a turn, it needs a topic.
///
/// - Topic already set → `Ok(true)`, the caller proceeds.
/// - No topic, nothing in flight → draw one via the serial LLM call
///   (`request_topic_in_place`), then `Ok(true)`.
/// - No topic but a Stop fired while drawing (or a prior draw is in flight) →
///   `Err("cancelled")` so the caller surfaces "cancelled by stop".
///
/// Callers must hold no state lock (the draw locks it internally).
pub fn ensure_topic(ctx: &Ctx) -> Result<(), &'static str> {
    {
        let st = ctx.st();
        if !st.topic.trim().is_empty() {
            return Ok(());
        }
    }
    match request_topic_in_place(ctx) {
        Ok(()) => Ok(()),
        Err(e) if e == "cancelled" => Err("cancelled"),
        Err(e) => {
            // A failed draw should not brick the council: surface the error
            // and let the user retry via 🔀 or Start again.
            crate::log(&format!("topic draw failed: {e}"));
            let mut st = ctx.st();
            st.error = Some(format!("could not draw a topic: {e}"));
            st.running = false;
            st.turning = false;
            crate::api::broadcast_locked(ctx, &st);
            Err("no topic")
        }
    }
}

/// `POST /api/next-turn` driver: request one full pass. The single
/// `worker_loop` thread is the only thing that actually drives turns; this
/// just sets `turning` (and clears `pass_heard` so the pass counts fresh). The
/// worker notices `turning` and drives every agent once, then clears it.
///
/// **Promotion:** if Start is pressed while the pass is in flight, `running`
/// becomes true and the worker keeps going continuously after its current
/// agent (no hand-off, no second thread). If Stop is pressed, the worker
/// aborts before the next agent.
///
/// Returns `Err` if the council can't take a pass right now (no agents, or
/// already driving). Caller (the API layer) already holds no lock.
pub fn request_pass(ctx: &Ctx) -> Result<(), &'static str> {
    let mut st = ctx.st();
    if st.running || st.turning {
        return Err("already running or in a turn");
    }
    if st.agents.is_empty() {
        return Err("no agents — set the agent count first");
    }
    // Topic gate: the council needs a topic before it speaks. A fresh council
    // (no topic) draws one via the serial LLM call *before* the pass begins —
    // the first thing that happens is a topic choice, never an identity draw
    // into a void. The guard is dropped for the draw (it re-locks internally).
    if st.topic.trim().is_empty() {
        drop(st);
        ensure_topic(ctx)?;
        st = ctx.st();
    }
    st.turning = true;
    st.stop_requested = false;
    st.pass_heard.clear();
    st.error = None;
    crate::api::broadcast_locked(ctx, &st);
    Ok(())
}
