//! Turns: per-agent prompt building, transcript shaping, reply cleaning, and
//! the per-agent compaction pass.
//!
//! The concurrency rule mirrored from Python: **build the prompt under the
//! state lock, release it, run the (serial) LLM call, then re-lock to append
//! the result.** A turn can take many seconds; holding the state lock across
//! it would stall `/api/state` and every other request.

use crate::llm::{self, Ctx, LlmMsg};
use crate::state::{Agent, ServerState};

/// Per-agent system prompt: common prompt + identity + hidden stance.
pub fn build_system_prompt(state: &ServerState, agent: &Agent) -> String {
    let mut parts: Vec<String> = Vec::new();
    let cp = state.common_prompt.trim();
    parts.push(if cp.is_empty() {
        llm::DEFAULT_COMMON_PROMPT.to_string()
    } else {
        cp.to_string()
    });
    if agent.named {
        if let Some(name) = &agent.name {
            parts.push(format!("You are {name}, one of the councillors."));
        }
    }
    if let Some(stance) = &agent.stance {
        let s = stance.trim();
        if !s.is_empty() {
            parts.push(format!(
                "Your private stance (never reveal, hint, or name it): {s}"
            ));
        }
    }
    parts.push(
        "Reply only with your own message to the council. No labels, no preamble, no quotation of other speakers."
            .to_string(),
    );
    parts.join("\n\n")
}

/// Chat history as LLM messages. The agent's own past turns come back as
/// `assistant`; everyone else's as `user` with a `[Name]` prefix so the model
/// can tell them apart. If the agent has a hidden compaction, messages at or
/// before its cutoff are dropped and the summary is injected instead — the
/// pre-cutoff transcript is never re-sent. Identity lives in the system prompt,
/// so compaction never changes who the agent is.
pub fn transcript_for_agent(state: &ServerState, agent: &Agent) -> Vec<LlmMsg> {
    let mut msgs: Vec<LlmMsg> = Vec::new();
    let topic = state.topic.trim();
    if !topic.is_empty() {
        msgs.push(LlmMsg::new("user", format!("Council topic: {topic}\n")));
    }
    let who = format!("slot-{}", agent.slot);
    let comp = state.compactions.get(&who);
    if let Some(c) = comp {
        msgs.push(LlmMsg::new("assistant", c.summary.clone()));
    }
    let uname = state.user_name.trim();
    for m in &state.messages {
        if let Some(c) = comp {
            if m.seq <= c.cutoff_seq {
                continue; // covered by the compaction summary
            }
        }
        if m.who == "user" {
            let content = if !uname.is_empty() {
                format!("[{uname}] {}", m.text)
            } else {
                m.text.clone()
            };
            msgs.push(LlmMsg::new("user", content));
        } else if m.who == who {
            msgs.push(LlmMsg::new("assistant", m.text.clone()));
        } else {
            msgs.push(LlmMsg::new("user", format!("[{}] {}", m.name, m.text)));
        }
    }
    msgs
}

/// Strip stray labels/preambles the model might bolt on.
pub fn clean_reply(text: &str, name: Option<&str>) -> String {
    let mut t = text.trim().to_string();
    if let Some(n) = name {
        if !n.is_empty() {
            // Strip a leading "Name:" / "Name-" / "Name–" (case-insensitive —
            // the LLM may echo the label in any casing).
            for sep in [":", "-", "\u{2013}"] {
                let cand = format!("{n}{sep}");
                let cand_len = cand.chars().count();
                let head: String = t.chars().take(cand_len).collect();
                if head.eq_ignore_ascii_case(&cand) {
                    t = t.chars().skip(cand_len).collect::<String>().trim_start().to_string();
                    break;
                }
            }
        }
    }
    // Strip a generic "You:" / "Councillor N:" / "Councillor:" — on a fresh
    // owned copy so the borrow doesn't conflict with the reassignment below.
    let cur = t.trim_start().to_string();
    for lead in ["You:", "You-", "Councillor:", "Councillor-"] {
        if let Some(rest) = cur.strip_prefix(lead) {
            t = rest.trim_start().to_string();
            break;
        }
    }
    // "Councillor N:" where N is a number.
    let cur2 = t.trim_start().to_string();
    if let Some(after) = cur2.strip_prefix("Councillor ") {
        let bytes = after.as_bytes();
        let mut i = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i > 0 && i < bytes.len() && (bytes[i] == b':' || bytes[i] == b'-') {
            t = String::from_utf8_lossy(&bytes[i + 1..]).trim_start().to_string();
        }
    }
    t.trim().to_string()
}

/// Approximate size (chars) of the full prompt an agent's next turn would send.
fn prompt_chars(state: &ServerState, agent: &Agent) -> usize {
    let sys = build_system_prompt(state, agent);
    let tr = transcript_for_agent(state, agent);
    let tr_chars: usize = tr.iter().map(|m| m.content.len()).sum();
    sys.len() + tr_chars
}

/// Prompt token estimate for one agent (chars / CHARS_PER_TOKEN). Exposed for
/// the public state's per-agent `ctx_frac`.
pub fn prompt_tokens_for(agent: &Agent, state: &ServerState) -> u64 {
    (prompt_chars(state, agent) / crate::llm::CHARS_PER_TOKEN as usize) as u64
}

/// True when the agent's prompt + a reply budget would cross the trigger
/// fraction of the context window. Cheap char-count, no LLM call.
fn needs_compaction(ctx: &Ctx, state: &ServerState, agent: &Agent) -> bool {
    if !agent.named {
        return false;
    }
    let window = ctx.llm.context_size();
    let budget = (window as f64 * ctx.cfg.trigger()) as u64;
    let tokens = (prompt_chars(state, agent) / llm::CHARS_PER_TOKEN as usize) as u64;
    tokens + llm::REPLY_BUDGET as u64 >= budget
}

/// The compaction prompt for one agent: summarize the council so far from
/// THIS agent's perspective, weighting its own replies.
fn compaction_prompt(state: &ServerState, agent: &Agent) -> Vec<LlmMsg> {
    let who = format!("slot-{}", agent.slot);
    let name = agent.name.as_deref().unwrap_or("You");
    let uname = state.user_name.trim();
    let human_label = if !uname.is_empty() {
        format!("{uname} (the human)")
    } else {
        "You (the human)".to_string()
    };
    let mut lines: Vec<String> = Vec::new();
    for m in &state.messages {
        if m.who == "user" {
            lines.push(format!("[{human_label}] {}", m.text));
        } else if m.who == who {
            lines.push(format!("[{name} (you)] {}", m.text));
        } else {
            lines.push(format!("[{}] {}", m.name, m.text));
        }
    }
    let history = if lines.is_empty() {
        "(no messages yet)".to_string()
    } else {
        lines.join("\n\n")
    };
    let sys_user = format!(
        "You are {name}, a councillor. You have been discussing with other councillors and a human, and the shared context is about to be trimmed so the conversation can continue. Write a private, compact recap of the discussion SO FAR, from YOUR point of view. Weigh your own replies more heavily than the others': keep your positions, arguments, and any concessions you made; note what the other councillors and the human said that you need to remember reacting to. Do NOT restate your name, identity, or stance — those are kept separately and this recap must not replace them. Do not add new opinions; summarize only. Keep it under ~250 words.\n\n\
         Wrap reasoning in <analysis> tags (discarded):\n\
         - scan the exchange chronologically: what you argued, what was accepted/rejected, where the discussion is heading, what is open\n\n\
         After </analysis>, output exactly one ```json block and nothing else:\n\
         {{\n  \"my_positions\": [\"your key points, most recent / firmest last\"],\n  \"key_exchanges\": [\"decisive back-and-forths and what was settled\"],\n  \"others_stances\": [\"what each other councillor (and the human) currently holds\"],\n  \"open_threads\": [\"unresolved points you still want to pursue\"],\n  \"next_intent\": \"what you would do next if the council resumed \"\n}}\n\
         Rules: every list entry a plain string, most-important first; quote short verbatim phrases where exact wording matters; omit a field rather than invent content; nothing after the json block.\n\n\
         **Council discussion so far:**\n{history}"
    );
    vec![
        LlmMsg::new(
            "system",
            "You produce a private continuation summary for a councillor in a council chat. Output only the analysis tags and one json block.".to_string(),
        ),
        LlmMsg::new("user", sys_user),
    ]
}

/// Summarize the council so far from this agent's perspective and store it
/// (replacing any prior compaction). The LLM call holds the serial lock;
/// identity is untouched.
fn run_compaction(ctx: &Ctx, agent: &Agent) {
    let who = format!("slot-{}", agent.slot);
    let name = agent.name.clone().unwrap_or_else(|| who.clone());
    // Build the prompt under the state lock.
    let (messages, cutoff) = {
        let st = ctx.st();
        let messages = compaction_prompt(&st, agent);
        let cutoff = st.seq;
        (messages, cutoff)
    };
    // Serial LLM call (no state lock held).
    let _llm = ctx.llm.llm_locked();
    let raw = match ctx.llm.chat(&messages, 700, 0.3) {
        Ok(r) => r,
        Err(e) => {
            let _llm = std::mem::drop(_llm);
            if e == "cancelled" {
                crate::log(&format!("compaction cancelled for {name}"));
                return;
            }
            crate::log(&format!("compaction failed for {name}: {e}"));
            let mut st = ctx.st();
            st.error = Some(format!("compaction for {name} failed: {e}"));
            crate::api::broadcast_locked(ctx, &st);
            return;
        }
    };
    drop(_llm);
    // Trim the <analysis> scratchpad and any markdown fences, then parse the json.
    let cleaned = strip_analysis(&raw);
    let summary = parse_compaction(&cleaned).unwrap_or_else(|| cleaned.trim().to_string());
    let summary = if summary.is_empty() {
        "(compaction produced no text)".to_string()
    } else {
        summary.chars().take(6000).collect()
    };
    let mut st = ctx.st();
    st.compactions.insert(
        who,
        crate::state::Compaction {
            summary,
            cutoff_seq: cutoff,
            ts: crate::state::now_iso(),
        },
    );
    crate::api::broadcast_locked(ctx, &st);
    crate::log(&format!("compacted {name}: {cutoff} cutoff seq"));
}

fn strip_analysis(raw: &str) -> String {
    // Remove <analysis>...</analysis> (DOTALL) and any ``` fences.
    let mut out = String::with_capacity(raw.len());
    let lower = raw.to_lowercase();
    let start = lower.find("<analysis>");
    if let Some(s) = start {
        let tail = &lower[s..];
        if let Some(e) = tail.find("</analysis>") {
            out.push_str(&raw[..s]);
            out.push_str(&raw[s + e + "</analysis>".len()..]);
        } else {
            out.push_str(&raw[..s]);
        }
    } else {
        out.push_str(raw);
    }
    out.replace("```", "").trim().to_string()
}

/// Extract the single JSON object and format it as the compaction summary.
/// Returns None if no parseable object is found.
fn parse_compaction(cleaned: &str) -> Option<String> {
    // Find the outermost { ... }.
    let start = cleaned.find('{')?;
    let mut depth = 0usize;
    let mut end = None;
    for (i, ch) in cleaned[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let obj_str = &cleaned[start..end];
    let v: serde_json::Value = serde_json::from_str(obj_str).ok()?;
    let mut parts: Vec<String> = Vec::new();
    for key in [
        "my_positions",
        "key_exchanges",
        "others_stances",
        "open_threads",
        "next_intent",
    ] {
        let Some(val) = v.get(key) else { continue };
        if val.is_null() {
            continue;
        }
        match val {
            serde_json::Value::Array(items) => {
                if items.is_empty() {
                    continue;
                }
                let bullets: Vec<String> = items
                    .iter()
                    .filter_map(|x| x.as_str().map(|s| format!("- {s}")))
                    .collect();
                if !bullets.is_empty() {
                    parts.push(format!("{key}:\n{}", bullets.join("\n")));
                }
            }
            other => {
                if let Some(s) = other.as_str() {
                    if !s.trim().is_empty() {
                        parts.push(format!("{key}: {s}"));
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Check (after a turn) whether this agent should compact, and do so if so.
/// Cheap when not triggered.
pub fn maybe_compact(ctx: &Ctx, agent: &Agent) {
    {
        let st = ctx.st();
        if !needs_compaction(ctx, &st, agent) {
            return;
        }
    }
    run_compaction(ctx, agent);
}

/// Slot-based compaction check: re-fetch the agent by slot (no borrow crosses
/// the lock), then compact if needed. Used by the worker/next-turn pass.
pub fn maybe_compact_slot(ctx: &Ctx, slot: u32) {
    let agent = match {
        let st = ctx.st();
        st.agent_by_slot(slot).cloned()
    } {
        Some(a) => a,
        None => return, // agent was removed between turn and check
    };
    maybe_compact(ctx, &agent);
}

/// Run one turn for one agent: identity (if needed), then response.
/// LLM calls happen outside the lock; appends happen under it.
pub fn agent_turn(ctx: &Ctx, slot: u32) {
    let who = format!("slot-{slot}");

    // First turn: choose name + hidden stance + avatar, and assign a voice.
    // The LLM identity call runs WITHOUT the state lock held.
    let needs_identity = {
        let st = ctx.st();
        match st.agent_by_slot(slot) {
            Some(agent) => !agent.named,
            None => return, // agent was removed between pick and turn
        }
    };
    if needs_identity {
        // Name: round-robin through the alphabet from the session's random
        // start letter. This agent's draw number is how many named agents
        // come before it in slot order — so draws are stable and the sequence
        // always walks A..Z..A..Z regardless of removals.
        let (draw, taken, name_start) = {
            let st = ctx.st();
            let draw = st
                .agents
                .iter()
                .filter(|a| a.slot < slot && a.named)
                .count() as u32;
            let taken: std::collections::HashSet<String> =
                st.agents.iter().filter_map(|a| a.name.clone()).collect();
            (draw, taken, st.name_start)
        };
        let letter = crate::names::letter_for(name_start, draw);
        // The other councillors' principles (to nudge toward a different one).
        let principles = {
            let st = ctx.st();
            st.agents
                .iter()
                .filter(|a| a.slot != slot)
                .filter_map(|a| a.stance.clone())
                .collect::<Vec<_>>()
        };
        // Serial LLM identity call (holds the llm lock, NOT the state lock):
        // name (on-letter, unique), private principle (topic-agnostic, distinct
        // from the others'), formula, colour.
        let (name, stance, formula, color) =
            crate::identity::choose_identity(ctx, letter, &taken, &principles);
        // Assign a voice + store identity under the lock.
        {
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
        }
        crate::log(&format!("slot {slot} named itself {name:?}"));
    }

    // Build the prompt under the lock, then release.
    let (messages, agent_name) = {
        let st = ctx.st();
        let Some(agent) = st.agent_by_slot(slot) else {
            return;
        };
        let sys = build_system_prompt(&st, agent);
        let mut msgs = vec![LlmMsg::new("system", sys)];
        msgs.extend(transcript_for_agent(&st, agent));
        (
            msgs,
            agent.name.clone().unwrap_or_else(|| "Councillor".to_string()),
        )
    };

    // Serial LLM call (no state lock held).
    let _llm = ctx.llm.llm_locked();
    let reply = match ctx.llm.chat(&messages, 1024, 0.8) {
        Ok(r) => r,
        Err(e) => {
            let _ = std::mem::drop(_llm);
            if e == "cancelled" {
                // Stop fired mid-generation: no reply, no error banner. The
                // pass checks stop_requested after this and aborts; the worker
                // has already stopped (running=false).
                crate::log(&format!("turn cancelled for slot {slot}"));
                return;
            }
            crate::log(&format!("turn failed for slot {slot}: {e}"));
            let mut st = ctx.st();
            st.error = Some(format!("{agent_name} failed: {e}"));
            crate::api::broadcast_locked(ctx, &st);
            return;
        }
    };
    drop(_llm);

    let reply = if clean_reply(&reply, Some(&agent_name)).is_empty() {
        "(no reply)".to_string()
    } else {
        clean_reply(&reply, Some(&agent_name))
    };

    {
        let mut st = ctx.st();
        st.seq += 1;
        let seq = st.seq;
        st.messages.push(crate::state::Message {
            id: seq,
            who,
            name: agent_name.clone(),
            text: reply.clone(),
            ts: crate::state::now_iso(),
            mine: false,
            seq,
        });
        crate::api::broadcast_locked(ctx, &st);
        crate::log(&format!(
            "{}: {}",
            agent_name,
            reply.chars().take(80).collect::<String>()
        ));
    }
}
