//! TTS engine abstraction + voice pacing.
//!
//! The council speaks through a [`TtsEngine`] — the swappable boundary. The
//! default engine ([`HttpEngine`]) talks to the **`council-tts`** service over a
//! known local port (`TTS_WORKER_URL`): a Rust axum front-end driving the MIT
//! pocket-tts engine on CPU (24 kHz). The app is *not* responsible for the
//! engine — it just calls the trait. If the engine is down, voices are
//! unavailable and the toggle disables gracefully; everything else works.
//!
//! To swap engines later (e.g. a Kokoro/`any-tts` engine, once the in-repo
//! StyleTTS2 model is trained), implement [`TtsEngine`] and point `Ctx` at it.
//! The pacing logic (`pace_to_voice`) and the WAV duration helper are engine-
//! agnostic and live here too.

use crate::llm::Ctx;
use std::time::Duration;

/// A text-to-speech engine. The engine is **not** responsible for pacing; it
/// only answers "is it up?" and "give me WAV bytes for this text in this voice."
/// Implementations must be cheap to call and never block on the state lock.
pub trait TtsEngine: Send + Sync {
    /// Is the engine reachable and ready? (A fresh short probe each call.)
    fn available(&self) -> bool;
    /// Synthesize `text` in `voice` to WAV bytes. Empty on any failure
    /// (engine down, unknown voice, nothing speakable). Best-effort.
    fn synthesize(&self, voice: &str, text: &str) -> Vec<u8>;
}

/// The default engine: the `council-tts` service, reached over a local port.
/// `tts_worker_url` is the base URL (e.g. `http://127.0.0.1:8094`).
pub struct HttpEngine {
    base_url: String,
}

impl HttpEngine {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
        }
    }

    /// A fresh short-timeout probe client (so a cold socket doesn't inherit the
    /// 120s synth timeout).
    fn probe(&self) -> Option<reqwest::blocking::Client> {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .ok()
    }

    /// The shared 120s-timeout client for synthesis.
    fn synth_client(&self) -> Option<reqwest::blocking::Client> {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .ok()
    }
}

impl TtsEngine for HttpEngine {
    fn available(&self) -> bool {
        let Some(probe) = self.probe() else {
            return false;
        };
        match probe.get(format!("{}/health", self.base_url)).send() {
            Ok(r) if r.status().is_success() => r
                .json::<serde_json::Value>()
                .ok()
                .and_then(|v| v.get("up").and_then(serde_json::Value::as_bool))
                .unwrap_or(false),
            _ => false,
        }
    }

    fn synthesize(&self, voice: &str, text: &str) -> Vec<u8> {
        if text.trim().is_empty() {
            return Vec::new();
        }
        let Some(client) = self.synth_client() else {
            return Vec::new();
        };
        match client
            .post(format!("{}/tts", self.base_url))
            .json(&serde_json::json!({ "text": text, "voice": voice }))
            .send()
        {
            Ok(r) if r.status().is_success() => match r.bytes() {
                Ok(b) => b.to_vec(),
                Err(_) => Vec::new(),
            },
            Ok(r) => {
                crate::log(&format!("tts failed ({voice}): status {}", r.status()));
                Vec::new()
            }
            Err(e) => {
                crate::log(&format!("tts failed ({voice}): {e}"));
                Vec::new()
            }
        }
    }
}

/// The engine the running `Ctx` uses. Built once from `TTS_WORKER_URL` so the
/// engine is a stable, swappable value the app holds.
pub fn engine_for(ctx: &Ctx) -> HttpEngine {
    HttpEngine::new(ctx.cfg.tts_worker_url.clone())
}

// ── engine-agnostic helpers ──────────────────────────────────────────────────

/// Seconds of audio in a WAV blob (mono 24 kHz here, but parsed generically).
/// Returns 0.0 if it can't be read.
pub fn wav_duration(wav: &[u8]) -> f64 {
    let b = wav;
    if b.len() < 44 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return 0.0;
    }
    let mut pos = 12usize;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut bits_per_sample: u16 = 0;
    let mut data_bytes: usize = 0;
    while pos + 8 <= b.len() {
        let chunk_id = &b[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([b[pos + 4], b[pos + 5], b[pos + 6], b[pos + 7]])
            as usize;
        let data_start = pos + 8;
        if data_start + chunk_size <= b.len() {
            if chunk_id == b"fmt " {
                channels = u16::from_le_bytes([b[data_start + 2], b[data_start + 3]]);
                sample_rate = u32::from_le_bytes([
                    b[data_start + 4],
                    b[data_start + 5],
                    b[data_start + 6],
                    b[data_start + 7],
                ]);
                bits_per_sample = u16::from_le_bytes([b[data_start + 14], b[data_start + 15]]);
            } else if chunk_id == b"data" {
                data_bytes = chunk_size;
            }
        }
        pos = data_start + chunk_size;
    }
    if sample_rate == 0 || bits_per_sample == 0 {
        return 0.0;
    }
    let block_align = (channels as usize).max(1) * (bits_per_sample as usize) / 8;
    if block_align == 0 {
        return 0.0;
    }
    let n_frames = data_bytes / block_align;
    n_frames as f64 / sample_rate as f64
}

/// When voices are on, synthesize this agent's just-added reply and pause for
/// its length so the next agent doesn't start until the audio flushes. A no-op
/// when voices are off, the agent has no voice, the engine is down, or the reply
/// has nothing to say. **Do not hold the state lock for long.**
pub fn pace_to_voice(ctx: &Ctx, slot: u32) {
    let (on, voice, text) = {
        let st = ctx.st();
        let on = st.voices_on;
        if !on {
            return;
        }
        let Some(agent) = st.agent_by_slot(slot) else {
            return;
        };
        let Some(voice) = agent.voice.clone() else {
            return;
        };
        let who = format!("slot-{slot}");
        let text = st
            .messages
            .iter()
            .rev()
            .find(|m| m.who == who)
            .map(|m| m.text.clone())
            .unwrap_or_default();
        (true, voice, text)
    };
    if !on || voice.is_empty() || text.is_empty() {
        return;
    }

    let engine = engine_for(ctx);
    if !engine.available() {
        return;
    }
    let wav = engine.synthesize(&voice, &text);
    if wav.is_empty() {
        return;
    }
    let dur = wav_duration(&wav);
    if dur <= 0.0 {
        return;
    }
    crate::log(&format!("voice: slot {slot} audio {dur:.1}s — pacing"));
    // Sleep in small slices so a Stop (running=false) interrupts promptly.
    let end = std::time::Instant::now() + Duration::from_secs_f64(dur);
    loop {
        let now = std::time::Instant::now();
        if now >= end {
            break;
        }
        {
            let st = ctx.st();
            if !st.running || st.stop_requested {
                return;
            }
        }
        let remaining = end.saturating_duration_since(now);
        std::thread::sleep(remaining.min(Duration::from_millis(200)));
    }
}

/// A 1x1 transparent PNG (base64-decoded) — the frontend's `<img onerror>`
/// falls back to the coloured-initial circle when we can't render.
pub fn transparent_png() -> Vec<u8> {
    use base64_decode::*;
    base64_decode(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk\
         YPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
    )
    .unwrap_or_default()
}

mod base64_decode {
    /// Tiny base64 decoder (just enough for the 1x1 fallback constant).
    pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut bits = 0;
        for c in s.bytes() {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => continue,
            } as u32;
            acc = (acc << 6) | v;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_duration_parses() {
        let n_frames = 100u32;
        let rate = 8000u32;
        let data = vec![0u8; (n_frames * 2) as usize];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let riff_size = (36 + data.len()) as u32;
        wav.extend_from_slice(&riff_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        let dur = wav_duration(&wav);
        assert!((dur - (n_frames as f64 / rate as f64)).abs() < 1e-9);
    }

    #[test]
    fn wav_duration_bad() {
        assert_eq!(wav_duration(b"not a wav"), 0.0);
        assert_eq!(wav_duration(b""), 0.0);
    }
}
