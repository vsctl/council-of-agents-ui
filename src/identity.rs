//! Identity: one short LLM call where a freshly-added agent picks its own
//! **name**, private **stance**, and an avatar (**formula** + **colour**).
//! The name's first letter is dictated by the round-robin alphabet draw
//! (see `crate::names`) and it must not collide with existing names; the LLM
//! is told both, and the result is validated here (retried once, then a
//! numbered fallback guarantees uniqueness).
//!
//! The formula/colour are for the human's benefit only — they are NOT
//! mentioned in the agent's own prompt, so the agent never sees or reasons
//! about its picture.
//! A voice is also assigned here (random, unique via a mask).

use crate::llm::{LlmMsg, Ctx, TTS_VOICES};
use crate::state::{ServerState, Agent};
use std::collections::HashSet;

/// Default avatar colours indexed by slot (mirrors the frontend palette).
fn default_color(slot: u32) -> String {
    let n = crate::llm::AGENT_DEFAULT_COLORS.len() as u32;
    crate::llm::AGENT_DEFAULT_COLORS[(slot % n) as usize].to_string()
}

/// Return (formula, color) stored on the agent, or a deterministic default
/// derived from the slot (for unnamed agents, e.g. added after a reset).
pub fn avatar_formulas_for(agent: &Agent) -> (String, String) {
    if let (Some(f), Some(c)) = (&agent.formula, &agent.color) {
        return (f.clone(), c.clone());
    }
    let slot = agent.slot;
    let k = std::cmp::max(3, (slot % 7) + 3);
    let formula = format!("abs(1 - R) * (1 + 0.3 * sin({k} * T))");
    (formula, default_color(slot))
}

/// One short LLM call: pick the agent's name (first letter dictated, no
/// collisions), its private **stance**, and its avatar (**formula** +
/// **colour**). The name is validated on-letter and de-duplicated (one retry,
/// then a numbered fallback, so it is ALWAYS unique). Falls back to safe
/// defaults for stance/formula/colour on any failure so the turn proceeds.
pub fn choose_identity(
    ctx: &Ctx,
    letter: u32,
    taken: &HashSet<String>,
    existing_principles: &[String],
) -> (String, String, String, String) {
    let lc = crate::names::letter_char(letter);
    // Only names on this letter can collide — pass just those.
    let taken_list: Vec<&str> = taken
        .iter()
        .filter(|s| crate::names::starts_with_letter(s, letter))
        .map(|s| s.as_str())
        .collect();
    let names = if taken_list.is_empty() {
        "(none yet)".to_string()
    } else {
        taken_list.join(", ")
    };
    // The other councillors' principles (for *this* draw) — the diversity
    // context that stops the model collapsing onto one template.
    let others = if existing_principles.is_empty() {
        "(none yet)".to_string()
    } else {
        existing_principles.join(" / ")
    };
    // DIVERSITY MECHANISM. The model collapses onto "I prioritize X over Y"
    // unless it is given (a) the *other* councillors' principles in context,
    // (b) a concrete taxonomy of *structurally distinct* shapes to pick from,
    // and (c) an explicit ban on the dominant frame. Each shape is a
    // different *kind* of sentence, so two councillors can't share a shape
    // even if their content is close. We list the shapes the others already
    // claimed and require a new one.
    let (free_list, examples) = shape_diversity(existing_principles);
    let sys = format!(
        "You are one councillor on a round-table council of many.\n\
         Choose a short, common human first name for yourself. \
         It MUST start with the letter {lc}. \
         Do NOT use any of these names: {names}.\n\
         Also choose a single-sentence private PRINCIPLE — a durable, \
         topic-agnostic value or disposition that shapes how you argue about \
         ANY topic (it is NOT a position on any particular subject; no \
         reference to a specific issue). It must never be revealed to you in \
         your own prompt.\n\
         IMPORTANT — the other councillors' principles so far are: {others}. \
         Yours must be a DIFFERENT KIND of sentence, not just different words. \
         Pick ONE of these shapes that none of the others used: {free_list}. \
         The shapes and one example of each (write your OWN sentence in that \
         shape — do NOT copy the example text): {examples}.\n\
         Do NOT use the \\\"I prioritize / weigh X over Y\\\" template if anyone \
         above already did — it is the shape most likely to be taken.\n\
         Also, for the human watching, design a small emblem: one math formula \
         that draws a distinctive shape, and a vivid color for it.\n\n\
         Reply in exactly this format, no extra lines:\n\
         NAME: <one word, starts with {lc}>\n\
         STANCE: <one sentence: your private principle, in a shape none of the others used>\n\
         FORMULA: <python expression in X and Y, e.g. abs(R - cos(3*T)) or (1-R)^2 + (T-1)^2, that is >= 0 and draws a clear shape on [-1.5,1.5]^2>\n\
         COLOR: #rrggbb",
        names = names,
        others = others,
        free_list = free_list,
        examples = examples
    );
    let msgs = vec![
        LlmMsg::new("system", sys),
        LlmMsg::new("user", "Choose now.".to_string()),
    ];

    let fallback = (
        "to reason carefully".to_string(),
        "abs(R) * (0.6 + 0.4 * cos(5 * T))".to_string(),
        "#58a6ff".to_string(),
    );

    let raw = match ctx.llm.chat(&msgs, 180, 0.8) {
        Ok(r) => r,
        Err(e) => {
            crate::log(&format!("identity call failed: {e}"));
            return (
                numbered_name(letter, taken),
                fallback.0.clone(),
                fallback.1.clone(),
                fallback.2.clone(),
            );
        }
    };

    let stance = line_value(&raw, "STANCE")
        .map(|s| s.trim_matches(|c| c == '"' || c == '\'').chars().take(300).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.0.clone());
    let formula = line_value(&raw, "FORMULA")
        .map(|s| s.trim_matches(|c| c == '"' || c == '\'' || c == '`').chars().take(160).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.1.clone());
    let color = find_color(&raw).unwrap_or_else(|| fallback.2.clone());

    // Validate the name: on-letter, one word, not already taken. One retry if
    // the model missed the letter.
    let mut name = parse_name(&raw, letter, taken);
    if name.is_none() && !taken.iter().any(|t| !crate::names::starts_with_letter(t, letter)) {
        let retry_msgs = vec![
            LlmMsg::new(
                "system",
                format!(
                    "Invent a short, common human first name (one word) that starts with the letter {lc}. \
                     Do NOT use any of: {}. Reply with only the name.",
                    taken
                        .iter()
                        .filter(|s| crate::names::starts_with_letter(s, letter))
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            LlmMsg::new("user", "Name:".to_string()),
        ];
        if let Ok(r2) = ctx.llm.chat(&retry_msgs, 40, 0.9) {
            name = parse_name(&r2, letter, taken);
        }
    }
    let name = name.unwrap_or_else(|| numbered_name(letter, taken));
    (name, stance, formula, color)
}

/// The principle *shape* taxonomy + which shapes are still free.
///
/// Each shape is a structurally distinct kind of sentence (a different
/// frame, not just different content). The detector tags existing principles
/// by tell-tale words (imperfect, but it breaks the collapse). Returns
/// (free_list, examples) — the shapes the model may pick from, and one
/// example of each shape.
fn shape_diversity(existing: &[String]) -> (String, String) {
    // (label, example, tell-tale words that mark a principle as this shape)
    let shapes: [(&str, &str, &[&str]); 9] = [
        ("priority trade-off", "I weigh X above Y.", &["above", "over", "rather than", "priorit", "weigh"]),
        ("default disposition", "I default to X until shown otherwise.", &["default", "assume", "presume", "unless shown"]),
        ("epistemic gate", "I won't claim X unless Y.", &["won't claim", "won't accept", "not unless", "i won't", "until i"]),
        ("temporal frame", "I judge X by how it looks Z years out.", &["years out", "long-term", "long run", "future", "horizon"]),
        ("burden of proof", "I require X before I accept Y.", &["require", "before i accept", "evidence before", "proof"]),
        ("scope instinct", "I ask WHO is affected before WHAT happens.", &["who is affected", "who is hurt", "who wins", "who loses"]),
        ("second-order lens", "I watch for what X does to Y, not just X itself.", &["does to", "second-order", "knock-on", "what it does"]),
        ("conviction / revision", "I hold X tightly, but I drop it fast on Z.", &["hold", "change my mind", "drop it", "abandon", "firm but"]),
        ("consequence horizon", "I ask who pays the cost, and when, before I praise the benefit.", &["who pays", "the cost", "cost, and when"]),
    ];
    let used: std::collections::HashSet<&str> = existing
        .iter()
        .flat_map(|p| {
            let pl = p.to_lowercase();
            shapes
                .iter()
                .filter(|(_, _, tells)| tells.iter().any(|t| pl.contains(t)))
                .map(|(label, _, _)| *label)
                .collect::<Vec<_>>()
        })
        .collect();
    let free: Vec<&str> = shapes
        .iter()
        .map(|(label, _, _)| *label)
        .filter(|l| !used.contains(l))
        .collect();
    let free_list = if free.is_empty() {
        "(all shapes claimed — pick the one that fits you best)".to_string()
    } else {
        free.join("; ")
    };
    let examples = shapes
        .iter()
        .map(|(label, ex, _)| format!("{label}: {ex}"))
        .collect::<Vec<_>>()
        .join(" / ");
    (free_list, examples)
}

/// Parse the NAME line of an identity reply: must be one word, on-letter, and
/// not already taken. Returns None otherwise.
fn parse_name(raw: &str, letter: u32, taken: &HashSet<String>) -> Option<String> {
    let raw_name = line_value(raw, "NAME")
        .map(|s| s.trim_matches(|c| c == '"' || c == '\'').chars().take(24).collect::<String>())
        .filter(|s| !s.is_empty())?;
    // one word, alphanumeric
    let word = raw_name
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    if word.is_empty() {
        return None;
    }
    let lower = word.to_lowercase();
    if !crate::names::starts_with_letter(&lower, letter) {
        return None;
    }
    if taken.contains(&lower) {
        return None;
    }
    // Display name: capitalise the first letter. Uniqueness and the on-letter
    // check were done in lowercase (kept in the `taken` set), so casing here
    // is purely cosmetic.
    let mut chars = lower.chars();
    let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
    Some(first + chars.as_str())
}

/// Numbered fallback: `<letter><n>` (a2, b3, …) — always on-letter and
/// always unique against `taken`.
fn numbered_name(letter: u32, taken: &HashSet<String>) -> String {
    let lc = crate::names::letter_char(letter).to_string();
    let mut n = 2u32;
    loop {
        let cand = format!("{lc}{n}");
        if !taken.contains(&cand) {
            return cand;
        }
        n += 1;
    }
}

/// Extract the first value after a `KEY:` / `KEY-` marker on a line.
fn line_value(raw: &str, key: &str) -> Option<String> {
    for line in raw.lines() {
        let upper = line.to_uppercase();
        for sep in [":", "-"] {
            let marker = format!("{key}{sep}");
            if let Some(idx) = upper.find(&marker.to_uppercase()) {
                let rest = &line[idx + marker.len()..];
                if !rest.trim().is_empty() {
                    return Some(rest.trim().to_string());
                }
            }
        }
    }
    None
}

/// Find a `#rrggbb` hex colour in the text.
fn find_color(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if bytes[i] == b'#' && bytes[i + 1..i + 7].iter().all(|b| b.is_ascii_hexdigit()) {
            return Some(String::from_utf8_lossy(&bytes[i..i + 7]).to_string());
        }
        i += 1;
    }
    None
}

/// Give an agent a voice (random, unique via a mask). The candidate pool is
/// the user's allowed set (`state.allowed_voices`, or every voice when `None`);
/// when the mask covers the whole pool, clear it and recycle. The voice is
/// fixed for the whole conversation — set once here, never changed.
/// **Caller holds the state lock.** Returns the chosen voice.
pub fn assign_voice(state: &mut ServerState) -> String {
    use rand::Rng;
    // Candidate pool = the allowed set, else every voice.
    let allowed: Vec<&str> = match &state.allowed_voices {
        Some(list) => list.iter().map(|s| s.as_str()).collect(),
        None => TTS_VOICES.iter().copied().collect(),
    };
    let total = allowed.len();
    if total == 0 {
        // No voices allowed — fall back to the full set so naming can't stall.
        let idx = rand::rng().random_range(0..TTS_VOICES.len());
        return TTS_VOICES[idx].to_string();
    }
    if state.voice_mask.len() >= total {
        state.voice_mask.clear(); // ran out of unique voices — recycle
    }
    let pool: Vec<&str> =
        allowed.into_iter().filter(|v| !state.voice_mask.iter().any(|s| s.as_str() == *v)).collect();
    let idx = rand::rng().random_range(0..pool.len());
    let voice = pool[idx].to_string();
    state.voice_mask.push(voice.clone());
    voice
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_diversity_free_list_and_examples() {
        // No existing principles: all 9 shapes free.
        let (free, examples) = shape_diversity(&[]);
        assert!(free.contains("priority trade-off"));
        assert!(free.contains("epistemic gate"));
        assert!(free.contains("consequence horizon"));
        assert!(!free.contains("(all shapes claimed"));
        assert!(examples.contains("I weigh X above Y."));

        // One "I prioritize X over Y" principle → priority trade-off is taken.
        let taken = vec![
            "I prioritize the preservation of institutional memory over rapid innovation.".to_string(),
        ];
        let (free, _) = shape_diversity(&taken);
        assert!(!free.contains("priority trade-off"), "should be taken, got: {free}");
        assert!(free.contains("epistemic gate"), "should still be free");

        // Two principles on different shapes → both taken.
        let two = vec![
            "I prioritize the individual over the collective.".to_string(),
            "I won't claim a claim until I've seen the evidence.".to_string(),
        ];
        let (free, _) = shape_diversity(&two);
        assert!(!free.contains("priority trade-off"));
        assert!(!free.contains("epistemic gate"));
        let count = free.split("; ").count();
        assert_eq!(count, 7, "expected 7 free shapes, got {count}: {free}");

        // All 9 shapes claimed → fallback message.
        let all = vec![
            "I weigh fairness above efficiency.".to_string(),
            "I default to skepticism until shown otherwise.".to_string(),
            "I won't claim X unless Y.".to_string(),
            "I judge X by how it looks 10 years out.".to_string(),
            "I require proof before I accept Y.".to_string(),
            "I ask who is affected before what happens.".to_string(),
            "I watch for what X does to Y, second-order.".to_string(),
            "I hold X firmly but change my mind fast.".to_string(),
            "I ask who pays the cost, and when.".to_string(),
        ];
        let (free, _) = shape_diversity(&all);
        assert!(free.contains("(all shapes claimed"), "expected fallback, got: {free}");
    }

    #[test]
    fn line_value_basic() {
        assert_eq!(
            line_value("STANCE: careful\nFORMULA: abs(R)", "STANCE").as_deref(),
            Some("careful")
        );
        assert_eq!(
            line_value("FORMULA: abs(R)", "FORMULA").as_deref(),
            Some("abs(R)")
        );
    }

    #[test]
    fn find_color_basic() {
        assert_eq!(find_color("COLOR: #58a6ff"), Some("#58a6ff".to_string()));
        assert_eq!(find_color("no color here"), None);
    }

    #[test]
    fn parse_name_validates() {
        let taken: HashSet<String> = ["alice", "bob"].iter().map(|s| s.to_string()).collect();
        // on-letter + fresh, first letter capitalised
        assert_eq!(
            parse_name("NAME: zelda\nSTANCE: x", 25, &taken).as_deref(),
            Some("Zelda")
        );
        // wrong letter
        assert_eq!(parse_name("NAME: alice\nSTANCE: x", 25, &taken), None);
        // collision (checked case-insensitively)
        assert_eq!(parse_name("NAME: alice\nSTANCE: x", 0, &taken), None);
        assert_eq!(parse_name("NAME: Alice\nSTANCE: x", 0, &taken), None);
        // multi-word → first word only
        assert_eq!(
            parse_name("NAME: zelda the great\nSTANCE: x", 25, &taken).as_deref(),
            Some("Zelda")
        );
        // quotes stripped
        assert_eq!(
            parse_name("NAME: \"zelda\"\nSTANCE: x", 25, &taken).as_deref(),
            Some("Zelda")
        );
    }

    #[test]
    fn numbered_name_is_unique_and_on_letter() {
        let taken: HashSet<String> = ["z2", "zb"].iter().map(|s| s.to_string()).collect();
        assert_eq!(numbered_name(25, &taken), "z3");
        let empty: HashSet<String> = HashSet::new();
        assert_eq!(numbered_name(0, &empty), "a2");
    }

    #[test]
    fn default_avatar_formula() {
        let a = Agent {
            slot: 1,
            name: None,
            stance: None,
            named: false,
            voice: None,
            formula: None,
            color: None,
        };
        let (f, c) = avatar_formulas_for(&a);
        assert!(f.contains("sin"));
        assert_eq!(c, "#bc8cff"); // slot 1
    }
}
