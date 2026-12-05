//! Server state — the shared in-memory model.
//!
//! The confidentiality boundary is deliberate: `stance` (an agent's hidden lean)
//! and the avatar `formula` are never serialized into the public state. Only a
//! rendered avatar URL, a colour, a context fraction, and a compacted flag are
//! exposed per agent.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// One message in the transcript. `who` is `"user"` (the human), `"slot-N"`
/// (a live agent), or `"gone-N"` (an agent that left the council; its past
/// messages keep this tag and are never re-attributed to a slot re-user).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub id: u64,
    pub who: String,
    pub name: String,
    pub text: String,
    pub ts: String,
    pub mine: bool,
    pub seq: u64,
}

/// One councillor. `stance`, `formula` are private (see module docs).
#[derive(Clone, Debug)]
pub struct Agent {
    pub slot: u32,
    pub name: Option<String>,
    pub stance: Option<String>,
    pub named: bool,
    pub voice: Option<String>,
    pub formula: Option<String>,
    pub color: Option<String>,
}

/// A hidden per-agent compaction summary. `cutoff_seq`: messages with
/// `seq <= cutoff_seq` are dropped from that agent's transcript and replaced
/// by `summary`. Identity (name/stance) lives in the system prompt, so this
/// never touches who the agent is. `ts` is kept for parity with the Python
/// state (diagnostics), though it's not serialized to the frontend.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Compaction {
    pub summary: String,
    pub cutoff_seq: u64,
    pub ts: String,
}

/// The whole council.
#[derive(Clone, Debug)]
pub struct ServerState {
    pub title: String,
    pub topic: String,
    pub common_prompt: String,
    pub agents: Vec<Agent>,
    pub messages: Vec<Message>,
    /// Per-agent hidden compactions, keyed by `"slot-N"`.
    pub compactions: HashMap<String, Compaction>,
    /// Voices already handed out (unique-assignment mask).
    pub voice_mask: Vec<String>,
    /// The user's allowed-voice set. `None` = every voice is allowed (default);
    /// `Some(v)` = only those voices may be drawn. Runtime-mutable via
    /// `POST /api/voices`; reset to `None` on a clean reset (like `voice_mask`).
    pub allowed_voices: Option<Vec<String>>,
    /// The human's display name ("" -> "You").
    pub user_name: String,
    /// Server-side voice toggle: when true, the council paces to speech.
    pub voices_on: bool,
    /// The session's name-draw start letter (0=A). Agents draw names in slot
    /// order from this letter, round-robin through the alphabet (see
    /// `crate::names`). Redrawn on every reset.
    pub name_start: u32,
    pub seq: u64,
    pub running: bool,
    /// A single next-turn pass is in flight (the worker drives it).
    pub turning: bool,
    /// Slots that have spoken in the *current* one-shot pass. Used to know when
    /// a pass is "one full round" (every agent once) so the driver stops. Cleared
    /// when a pass starts and when the pass ends. Irrelevant in continuous mode
    /// (`running`), where the driver loops forever until Stop.
    pub pass_heard: Vec<u32>,
    /// Stop has been requested for the in-flight pass; the driver checks this
    /// before each agent and aborts early (a turn already in flight finishes).
    pub stop_requested: bool,
    pub error: Option<String>,
}

impl ServerState {
    pub fn fresh(default_agents: u32, default_prompt: &str) -> Self {
        let mut agents = Vec::with_capacity(default_agents as usize);
        for slot in 0..default_agents {
            agents.push(Agent {
                slot,
                name: None,
                stance: None,
                named: false,
                voice: None,
                formula: None,
                color: None,
            });
        }
        ServerState {
            title: crate::api::UNNAMED_TITLE.to_string(),
            topic: String::new(),
            common_prompt: default_prompt.to_string(),
            agents,
            messages: Vec::new(),
            compactions: HashMap::new(),
            voice_mask: Vec::new(),
            allowed_voices: None,
            user_name: String::new(),
            voices_on: false,
            name_start: crate::names::random_start(),
            seq: 0,
            running: false,
            turning: false,
            pass_heard: Vec::new(),
            stop_requested: false,
            error: None,
        }
    }

    pub fn agent_by_slot(&self, slot: u32) -> Option<&Agent> {
        self.agents.iter().find(|a| a.slot == slot)
    }
}

/// UTC RFC3339 timestamp, same shape the frontend already consumes
/// (`YYYY-MM-DDTHH:MM:SS.ffffffZ`). Sub-second precision is truncated to match
/// the Python original's `.isoformat()` shape closely enough (the frontend only
/// parses it for ordering, not exact value).
#[allow(deprecated)]
pub fn now_iso() -> String {
    let s = time::OffsetDateTime::now_utc()
        .format(
            &time::format_description::parse(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]",
            )
            .expect("format"),
        )
        .unwrap_or_else(|_| "1970-01-01T00:00:00.000000Z".to_string());
    // ensure a trailing 'Z' (UTC marker)
    if s.ends_with('Z') {
        s
    } else {
        format!("{s}Z")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_iso_is_rfc3339() {
        let s = now_iso();
        // Shape: YYYY-MM-DDTHH:MM:SS.ffffffZ  (27 chars)
        assert!(s.ends_with('Z'), "now_iso should end in Z: {s}");
        assert_eq!(s.len(), 27, "expected .ffffffZ: {s}");
        let b = s.as_bytes();
        assert_eq!(b[4], b'-');
        assert_eq!(b[7], b'-');
        assert_eq!(b[10], b'T');
        assert_eq!(b[19], b'.');
    }

    #[test]
    fn fresh_state_has_default_agents() {
        let s = ServerState::fresh(3, "prompt");
        assert_eq!(s.agents.len(), 3);
        assert!(s.agents.iter().all(|a| !a.named));
        assert_eq!(s.seq, 0);
        assert!(!s.running);
    }
}
