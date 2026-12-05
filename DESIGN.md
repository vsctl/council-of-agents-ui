# Council — Design

A multi-agent chat app. N "councillors" (agents) plus the user discuss a topic
in **round-robin order** in a browser. Every agent hits the **same** LLM
endpoint (this box runs one model at a time), so agents differ only in
*identity*, not model. Each agent, before its first reply, picks its own **name**
and a private **stance** (a hidden bias folded into its system prompt). This is
what makes the "ego / id / superego" framing work: named voices arguing, each
with a hidden lean.

This document describes the **design and feature set** — not the code. It doubles
as the **parity checklist** for the Rust port: every feature here must exist and
behave the same in the Rust build (see `PARITY.md` for the concrete test cases).

---

## 1. Core concepts

- **Council** — the whole session: a title, a topic, a shared system prompt, a
  set of councillors, and the running transcript.
- **Councillor (agent)** — an LLM-driven participant. Has a `slot` (a stable
  numeric index), a `name`, a hidden `stance`, an optional avatar (formula +
  colour), and an optional voice.
- **Turn** — one agent producing one reply. A **pass** is every agent taking one
  turn (in slot order).
- **The user** — the human, who can name themselves and join the chat anytime.
  Their messages are not LLM-generated and are never spoken by TTS (their "voice"
  is their own mic).

## 2. Modes of running

| Mode | Trigger | Behaviour |
|---|---|---|
| **Start** | `▶ Start` | Continuous round-robin: one agent at a time, least-recently-heard first, until `■ Stop`. |
| **Stop** | `■ Stop` | Halts the continuous loop (promptly; in-flight turn finishes first). |
| **Next turn** | `Next turn` | Exactly one pass — each agent replies once, in slot order — then stops. |
| **Reset** | `Reset` | Clean slate: fresh unnamed agents, empty transcript, cleared compactions. |

Round-robin order: **least recently heard** first (an agent that has never spoken
goes first), tie-broken by slot so the first pass is strictly 0, 1, 2, …. Unnamed
agents are eligible immediately — naming happens *inside* their first turn.

## 3. Identity (one-time, per agent)

On an agent's **first turn** it makes one short LLM call that picks, together:

- **Name** — short, distinctive. De-duplicated against the other councillors (a
  collision becomes "Name 2", "Name 3", …).
- **Stance** — a single-sentence private leaning/bias. Folded into the agent's
  system prompt; **never revealed** to the user and never mentioned by the agent.
- **Avatar** — a math **formula** (an expression in `X`, `Y` on `[-1.5, 1.5]²`
  that is ≥ 0 and draws a clear shape) plus a vivid **colour**. Purely for the
  *human's* benefit — a visual identity icon. **Never mentioned to the agent** in
  its own prompt, so the agent never sees or reasons about its "picture".
- **Voice** — one of the 26 built-in TTS voices, chosen **randomly and uniquely**
  via a mask; when more agents than voices, the mask clears and recycles.

All four are **fixed for the whole conversation** ("you get to choose who you are
inside, not what you look or sound like"). If the identity call fails, safe
defaults are used (a generic name/stance/formula/colour) so the turn still
proceeds.

## 4. The system prompt (per agent, per turn)

Built from, in order:

1. The **common prompt** (shared by all agents; editable; defaults to the standard
   council instructions + "Write in Canadian English.").
2. `You are {name}, one of the councillors.` (only once named).
3. `Your private stance (never reveal, hint, or name it): {stance}`.
4. A fixed instruction: reply only with your own message — no labels, no preamble,
   no quoting others.

**Transcript** (the conversation the agent sees): the topic anchored first, then
each message rendered by speaker:

- the agent's own past replies → `assistant` role;
- the **user's** messages → `user` role, tagged `[UserName] …` when the user has
  set a name (so agents can address them); bare otherwise;
- every other councillor (live or departed) → `user` role, prefixed `[Name] …`.

Departed agents' messages stay in the record, attributed to *them* (see §7).

## 5. Avatars (visual identity)

- **Not toggleable** — always shown.
- Rendered **server-side**: the formula is evaluated over a 128×128 grid of
  `(X, Y) ∈ [-1.5, 1.5]²`; the result's **luminance** (normalized to its max)
  paints the figure, **tinted by the agent's colour**, on a dark background.
- Served as a PNG at the avatar endpoint. The formula/colour are **private** —
  only the rendered PNG + colour reach the frontend.
- A **restricted function namespace** is allowed in the formula: `sin cos tan
  sqrt exp log pi mod pow arcsin arccos arctan abs max min round`, plus the
  variables `X Y` and the derived `T = atan2(Y,X)`, `R = sqrt(X²+Y²)`. Nothing
  else (no imports, no builtins).
- **Fallback:** if rendering fails (or the agent isn't named yet), the frontend
  shows the coloured-initial circle instead. A deterministic per-slot default
  formula/colour is used for unnamed agents.

## 6. Voices (TTS, toggleable) + voice pacing

- **Toggle** (`🔊 voices`) — a **server-side setting** (`voices_on`), not just a
  browser flag. Default **off**.
- When **on**, each agent message gets a **speaker button** that plays that reply
  in the agent's assigned voice. When **on** and the council is **running**, the
  browser **auto-plays** each agent reply as it arrives.
- **Voice pacing (the headline behaviour):** when voices are on and running, the
  server, after each agent's reply, **synthesizes that reply's audio** (so it's
  ready to play) and **pauses for the audio's length** before the next agent
  speaks. The conversation therefore **paces to the speech** — no one talks over
  the previous voice. With voices **off**, this is a no-op and the council runs at
  normal speed. The pause is interruptible (a Stop halts it promptly).
- **TTS is a separate Rust service** (`council-tts`, its own image). A Rust
  axum front-end drives the MIT pocket-tts engine on CPU (24 kHz); the model +
  26 voices are bundled into the image. The main app is *not* responsible for
  it; it just talks to the service over a local port. **If the service is down,
  voices are unavailable and the toggle disables gracefully** — everything else
  still works.

## 7. Adding & removing councillors (mid-conversation)

- **Add** — a `+` in the Councillors rail head appends a fresh **unnamed** agent
  (picks its identity on its first turn). Works mid-conversation.
- **Remove** — a `−` on **each** councillor row removes *that specific* agent.
  - The council never drops below **one** agent (the frontend disables the button;
    the server guards it too).
  - **A removed agent's past messages stay in the record** — they keep their own
    name, show a neutral "· left" avatar, render as `[Name]` in other agents'
    transcripts, and are **never re-attributed** to whichever agent shifts into
    the freed slot. (Slots renumber to stay dense `0..n-1`; a removed agent's
    messages are re-tagged to a stable `gone-<origslot>` marker so they survive
    the renumbering intact.)
  - Departed agents' messages get **no speaker button** (they've left) and are
    ignored by round-robin.

## 8. The user's name

- A "Your name" field in the rail. When set, the agents see the user's lines as
  `[Name] …` (so they can address the user by name) and the chat labels those
  messages by that name.
- **The profile icon always stays "You"** regardless of the chosen name (a
  deliberate nicety).
- Leaving it blank keeps the user anonymous as "You".

## 9. Compaction (indefinite conversations)

- Each agent's prompt is measured against the model's **context window**
  (queried from the LLM's `/slots`, cached; overridable via an env var for
  testing; a conservative fallback otherwise).
- When an agent's prompt reaches a **trigger** (default 75% of the window, plus a
  reply budget so it fires slightly early), that agent **privately compacts**:
  one LLM call summarizes the discussion **from that agent's own perspective**
  (its replies weighted more heavily than others'), stored as a single **hidden**
  summary with a cutoff. From then on, the pre-cutoff transcript is **dropped**
  and replaced by the summary (never re-sent). Identity (name/stance) is in the
  system prompt and is untouched.
- Compactions are **hidden from the user** — only a `compacted` flag + context %
  are exposed per agent.
- All compactions run **serially** (one LLM call at a time) and are checked
  **only after a turn finishes**, never mid-response.

## 10. Performance & concurrency invariants

- **LLM calls are strictly serial** (a global lock held for the whole request).
  The single model is fastest with a warm shared KV cache, and the prompts share
  long common prefixes (system + early transcript); queueing to reuse that prefix
  beats any parallelism we could get. Do not parallelize LLM calls.
- **State is single-threaded under one lock.** LLM/network calls never run while
  holding the state lock (the prompt is built under the lock, released, the call
  runs, the result is appended under the lock again). A turn can take many
  seconds; holding the lock across it would stall every other request.
- The continuous worker is a long-lived background task, started once, that
  polls the "running" flag and drives turns.

## 11. The frontend

- **Single page**, vanilla JS, no build step. Left rail + chat pane + composer.
- **Left rail** (collapsible sections):
  - **You** — the user's name field.
  - **Council** — title + topic (both visible to agents).
  - **Common system prompt** — the shared prompt.
  - **Councillors** — one chip per agent: swatch/initials, name (or "councillor N"
    until named, or "choosing a name…" mid-turn), a context-used bar (% of the
    window; yellow at 75%, red at 90%), a "compact" badge when compacted, and a
    `−` to remove that agent. A `+` in the section head adds one.
- **Chat** — one row per message: avatar (math PNG for agents, "You" for the
  human, neutral initials for departed agents), name, bubble. The user's own
  messages are **editable + deletable**; agent messages are read-only. Agent
  messages show a speaker button when voices are on.
- **Polling** — the page polls the state endpoint (faster while a turn is in
  flight, slower when idle) and re-renders. A "thinking" indicator shows which
  unnamed agent is choosing a name mid-turn.
- **Status line** — session state, compaction notices, errors.

## 12. Configuration (environment)

| Var | Default | Meaning |
|---|---|---|
| `LLM_URL` | `http://host.docker.internal:8020/v1/chat/completions` | chat-completions endpoint |
| `LLM_MODEL` | `local-model` | model id sent (llama.cpp ignores it) |
| `MAX_AGENTS` | `12` | agent count ceiling |
| `TURN_TIMEOUT` | `180` | per-LLM-call timeout (s) |
| `PORT` | `8131` | web port |
| `COMPACTION_TRIGGER` | `0.75` | compact when prompt reaches this fraction of the window |
| `COMPACTION_CONTEXT` | *(unset)* | override the detected window in tokens (testing) |
| `TTS_WORKER_URL` | `http://127.0.0.1:8094` | where the `council-tts` service listens |

## 13. HTTP surface (the contract the frontend relies on)

| Method + path | Purpose |
|---|---|
| `GET /` | the page |
| `GET /api/state` | full public state (poll this) |
| `POST /api/config` | `{title?, topic?, common_prompt?, user_name?, num_agents?, remove_slot?}` |
| `GET /api/voices` | voice availability + toggle state |
| `POST /api/voices` | `{on: bool}` — set the voice toggle |
| `POST /api/user-message` | `{text}` new, or `{id, text}` edit a user message |
| `DELETE /api/user-message?id=N` | delete a user message |
| `POST /api/start` | begin continuous round-robin |
| `POST /api/stop` | stop it |
| `POST /api/next-turn` | one full pass (each agent once) |
| `POST /api/reset` | clean slate |
| `GET /api/avatar/<slot>.png` | an agent's rendered avatar |
| `GET /api/tts/<msg_id>.wav` | an agent message's synthesized voice |
| `GET /api/llm` | LLM health + model id |

### The public state shape (what `GET /api/state` returns)

```
{
  title, topic, common_prompt,
  user_name,        // the human's display name ("" -> "You")
  voices_on,        // server-side voice toggle
  agents: [ {slot, name, named, ctx_frac, compacted, voice, color, avatar} ],
    // NOTE: `stance` and the avatar `formula` are NEVER exposed (confidentiality)
  messages: [ {id, who, name, text, ts, mine, seq} ],   // who = "user" | "slot-N" | "gone-N"
  running, turning, error,
  max_agents,
  context: { size, trigger, max_frac, compaction_count }
}
```

**Confidentiality boundary:** `stance` and the avatar `formula` are never sent to
the frontend. The user is *not* meant to see a councillor's hidden lean or its
private compaction recap. Only the rendered avatar PNG + colour are exposed.
