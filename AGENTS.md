# Council

A multi-agent chat app. N "councillors" (agents) plus the user discuss a
topic in round-robin order, in a browser. All agents hit the **same**
llama.cpp OpenAI-compatible endpoint — this box runs one model at a time,
so the agents differ only in *identity*, not model.

Each agent, before its first response, picks its own name and a private
**principle** (a topic-agnostic value/disposition that shapes how it argues)
that is folded into its per-agent system prompt. This is what makes the
"ego / id / superego" framing work: the user sees named voices arguing, each
with a hidden lens. A *principle* is not a *stance* — a stance is a position
on a specific topic, but no topic is chosen yet at naming time; the principle
is the durable thing, and the actual stance emerges (principle × topic) when
the agent argues. The principle is **never in the agent's own prompt** (it can't
reason about or leak its bias), but the human can *peek* at it: clicking a
councillor's row in the left rail expands its private principle (`stance` is
included in each agent's public state — the field name is historical).
Identities can also be
**re-rolled in place** (`POST /api/reroll-identities`, the ↻ button in the
Councillors rail): if every councillor is named, all of them are re-rolled
and any identity that changed is marked "left" (`gone-N`), so the old
councillor's words stay in the record under the right name; if some are
unnamed, only those get identities drawn.

Names are **unique by construction**: the server draws a random start letter
per session and names agents in round-robin through the alphabet (start `Z` →
`A` → `B` → … → `Z` → `A` …). The identity LLM call is told the letter and the
existing same-letter names, and its result is validated server-side (with a
numbered fallback), so names can never repeat.

## Toolchain

- Rust (stable, this box: cargo 1.100) — the whole server is now Rust
- axum 0.8 + tokio (async HTTP), `reqwest` (blocking, rustls) for LLM/TTS
- `image` for avatar PNGs, `time` for RFC3339 timestamps, `rand` for voice draws
- The avatar math-formula evaluator is a **safe recursive-descent parser**
  (the old Python `eval()` is gone — unknown symbols are rejected at parse time)
- Podman container (image `council`), a **static musl binary on `FROM distroless/static`** (moved off `scratch` in 0.7.3: HTTPS support via `reqwest/rustls` links `ring`, a C crypto lib). The UI's typefaces are **baked into the binary at build time** from the alpine `font-dejavu`/`font-liberation` packages (0.7.27) — zero external requests, no fonts on the runtime filesystem.
- Single-page frontend: one `templates/index.html`, vanilla JS, no build step
- TTS is a **separate Rust service** (`council-tts/`, its own image): a Rust
  axum front-end driving the MIT pocket-tts engine on CPU. The model + 26
  voices are bundled into the image; it never reaches into any other checkout.

## Essential commands

| What | Command |
|---|---|
| Start everything (council-tts + council, Ctrl-C stops both) | `./run.sh` |
| Restart (stop both first, then start) | `./run.sh --restart` |
| Rebuild both images, then start | `./run.sh --rebuild` (→ `./build.sh` + council-tts build) |
| Start/restart from a script (non-interactive) | `./run.sh [--restart] --oneshot` — `--oneshot` exits after health-checking; without it run.sh **blocks in the foreground** (Ctrl-C to stop), which leaves a stuck process when launched from an agent session |
| Stop both and exit | `./run.sh --stop` |
| Build the app image (manages the persistent cargo cache) | `./build.sh` |
| Build the TTS image | `(cd council-tts && podman build -t council-tts -f Containerfile .)` |
| Bundle TTS weights (one-time, before first TTS build) | `python3 council-tts/bundle_models.py` |
| Run the app (LLM on host:8020, voices via council-tts) | `docker run --rm -d --name council --network=host --add-host=host.docker.internal:host-gateway -p 8131:8131 council` |
| Run the TTS service | `docker run -d --name council-tts --network=host -p 8094:8094 council-tts` |
| Run the unit tests | `cargo test --release` |
| Open the app | <http://localhost:8131/> |
| Tail the logs | `docker logs -f council` / `docker logs -f council-tts` |
| Stop | `docker rm -f council council-tts` |

**Building the image** goes through `./build.sh`, never a bare `docker build`.
The `Containerfile` caches the expensive parts with `RUN --mount=type=cache`
mounts (keyed `council-registry`, `council-registry-git`, `council-target`), so
the crate registry is fetched once and the ~134 deps are compiled once; a
source-only edit rebuilds in ~20s with no re-download. `build.sh` is a thin
wrapper over `podman build` (the Containerfile owns the caching); `build.sh
--no-cache` forces a full layer rebuild. The crate graph is mostly Rust, but
`reqwest` with TLS links `ring` (C), so the **build stage installs
`musl-dev gcc make font-dejavu font-liberation`** (the last two are the UI
typefaces, read by `build.rs` and embedded into the binary) and the final image
is a stripped static binary on `FROM distroless/static:nonroot` (~7.4 MB + the
embedded fonts). On a network-less box, add `--offline` to the two cargo
commands once the cache is seeded.

`--network=host` lets the container reach the TTS worker on the host's
`127.0.0.1:8094`. Without it (or without a reachable `TTS_WORKER_URL`), the
🔊 voices toggle just disables — everything else works.

Env vars (all optional, sane defaults):

- `LLM_URL` — chat-completions endpoint (default `http://host.docker.internal:8020/v1/chat/completions`)
- `LLM_MODEL` — model id to send (default `local-model`; llama.cpp ignores it)
- `LLM_API_KEY` — bearer token for the LLM endpoint (default none; local llama.cpp needs no key). Also settable at runtime via `POST /api/llm-config` / the right-rail "LLM provider" panel. Provider persistence is the **frontend's** job: a page-local cookie re-applies the saved endpoint/key/model on each page load — the server itself never writes to disk (stays sandboxed).
- `MAX_AGENTS` — agent count ceiling (default 12)
- `TURN_TIMEOUT` — per-LLM-call timeout seconds (default 180)
- `PORT` — web port (default 8131)
- `COMPACTION_TRIGGER` — compact an agent when its prompt reaches this fraction of the context window (default `0.75`). Also settable at runtime via `POST /api/config {compaction_trigger}` / the right-rail "Context" slider.
- `COMPACTION_CONTEXT` — override the detected context window in tokens (testing; unset → read from `GET /slots`). Also settable at runtime via `POST /api/config {ctx_override}` / the right-rail "Context" override input.
- `TTS_WORKER_URL` — where the TTS service listens (default `http://127.0.0.1:8094`)

## Context files

| File | Role | Volume |
|---|---|---|
| `MEMORY.md` | Durable notes, gotchas, decisions | keep < 200 lines |
| `CHANGELOG.md` | Proposals + what-changed-and-why | keep < 50 entries |
| `TASK.md` | The work queue, one short item each | prune at 20 done |

## Development loop

1. **Pull** — `git pull --rebase` (skip if solo).
2. **Read** — `MEMORY.md` → `TASK.md` → this file.
3. **Plan** — for non-trivial work, add a `CHANGELOG.md` entry first.
4. **Implement** — feature-complete, not stubs.
5. **Verify** — build the image, `docker run`, hit the `/api/*` endpoints
   with `curl` (no browser needed for logic; use the screenshot skill for
   layout). Confirm LLM health via `GET /api/llm`.
6. **Update docs** — `CHANGELOG.md` → `TASK.md` → `MEMORY.md` → here.
7. **Compress** — see the volume limits above.
8. **Commit** — stage everything, concise message (what + why).

## Git discipline

- Commit after every meaningful change; new files immediately.
- Messages say what changed *and why*. No force pushes, no history rewrites.
- Branches (`agent/<short-desc>`) for wide or risky work.
- This repo is local-only — no pushes, tags, or registry submissions unless asked.

## Safety & coexistence

- Never touch anything outside this repo.
- No unsolicited network calls; the only outbound traffic is to the configured LLM endpoint (`$LLM_URL`, or whatever the user sets in the right-rail "LLM provider" panel).
- No package installs outside the project manager (uv).

## Architecture

Single axum process (tokio runtime), in-memory state behind a `Mutex`, and
**one turn driver**: a single background `worker_loop` thread is the only
thing that drives turns. It reads three flags each cycle — `running`
(continuous), `turning` (one-shot pass), `stop_requested` (kill-switch) — so
Start/Stop/Next-turn are just flag-sets and there is never a second concurrent
driver (no councillor can double-speak). Start mid-pass promotes the pass to
continuous: the same loop keeps going after its current agent.

- **`src/main.rs`** — tokio main, builds the axum router + `State<Ctx>`,
  spawns the worker. `src/api.rs` — every `/api/*` handler; the public-state
  serializer (confidentiality boundary) + the SSE `broadcast_locked()` fan-out
  live here.
- **`src/llm.rs`** — `LlmClient` (blocking `reqwest`), serial `llm_locked()`,
  **cancellable `chat()`** (streams the request and checks a global cancel
  flag between chunks; `cancel()` fires the Stop kill-switch, a cancelled call
  returns `Err("cancelled")`), `/slots` context-size probe + health.
  **`src/turn.rs`** — prompt building, transcript-per-agent, naming, reply
  cleaning, compaction. **`src/worker.rs`** — the single driver loop +
  round-robin picker (least-recently-heard, tie-break by slot) + `request_pass`
  (the flag-set that asks the driver for one pass).
- **`src/names.rs`** — round-robin alphabet letter math (random start,
  `letter_for`, `starts_with_letter`). **`src/identity.rs`** —
  name/stance/formula/color draw (letter + same-letter names in the prompt,
  validated result, numbered fallback) + unique voice mask.
  **`src/avatar.rs`** — the safe recursive-descent formula parser + `image`
  crate RGBA→PNG rendering. **`src/tts.rs`** — service client + WAV duration.
- **`council-tts/`** — the TTS service (Rust front-end + pocket-tts backend,
  own image, bundles the model + 26 voices). The app calls it for `/api/tts`.
- **`templates/index.html`** — the whole UI: top bar (✦ wordmark + subtitle,
  session buttons, divider, 🔊 voices + 🌙/☀️, LLM badge pill) + left rail
  (you / council / common prompt / councillor chips, each with a per-agent
  `−` and a `+` in the head) + chat pane (empty-floor invitation, per-message
  timestamps) + composer (the human's input rail: resizable by dragging its top
  edge, hideable — when collapsed it's a thin **tap-anywhere-to-expand** bar
  with an enlarged centred chevron that rotates v↔^). Vanilla JS fed by
  `EventSource('/api/stream')`
  (SSE: one full snapshot per state change + 15s keep-alive), with a slow
  `GET /api/state` poll (5s busy / 15s idle) as fallback and as the "who's
  speaking" pending-slot inference. Theming is token-driven (CSS custom
  properties per `data-theme`, persisted in `localStorage`, applied
  pre-paint). **The UI has a deliberate identity** — "the chamber": warm
  charcoal with a candlelit radial gradient, **self-hosted** typefaces —
  Counsel Serif (DejaVu Serif) display + Counsel Sans (DejaVu Sans + Liberation
  Sans) body + Counsel Mono (DejaVu Sans Mono) for meta — brass primary
  (Start/Send only), asymmetric bubble corners, tracked-caps rail heads, and on
  ≤820px the rail becomes a slide-in overlay (☰, scrim, Esc). Keep the identity
  when editing; see CHANGELOG 0.7.0 + 0.7.27. Both `index.html` and the fonts
  are embedded at build time by `build.rs` (fonts pulled from the alpine
  `font-dejavu`/`font-liberation` packages, served by an exact-name-allowlist
  `GET /fonts/{file}`), so the `distroless/static` image needs no filesystem
  and the page makes **zero external requests** (no Google Fonts / CDN).

### State model

```
state = {
  title, topic, common_prompt,     # all visible to every agent
  agents:   [ {slot, name, stance, named, voice, formula, color} ],  # stance hidden
  messages: [ {id, who, name, text, ts, mine, seq} ],   # who = "user" | "slot-N" | "gone-N"
  compactions: { "slot-N": {summary, cutoff_seq, ts} }, # hidden per-agent memory
  voice_mask: set(),   # voices already handed out (unique-assignment mask)
  allowed_voices,      # Option<set> — the draw pool for new voices (None = all 26); runtime-mutable, reset on clean reset
  name_start,          # round-robin alphabet start letter (0=A); redrawn on reset
  user_name,           # the human's display name ("" -> "You"); agents address them by it
  voices_on,           # server-side voice toggle; when on, turns pace to the audio length
  seq, running, turning, pass_heard, stop_requested, error
}
```

`who` is `"user"` (the human), `"slot-N"` (a live agent), or `"gone-N"` (an
agent that left the council). A gone agent's past messages keep the `gone-N`
tag so they stay in the record under their own name and are **never**
re-attributed to whoever takes that slot; the LLM transcript renders them as
`[Name]`, and `/api/tts` + round-robin ignore them.

`stance` and each agent's `compactions` summary are never sent to the frontend
— `public_state()` strips both, exposing only a `ctx_frac` + `compacted` flag +
`voice` + `color` + `avatar` URL per agent. That is the confidentiality
boundary, and it's deliberate: the user is *not* meant to see a councillor's
hidden lean or its private recap. (The avatar *formula* is likewise private —
only the rendered PNG and a color are exposed.)

### Compaction (indefinite chat)

When an agent's prompt reaches the compaction trigger (default 75% of the model
context window — both the trigger fraction and the window size are visible +
tunable in the right-rail "Context" panel) it privately compacts: one LLM call summarizes the discussion from
*that agent's own perspective* (its replies weighted over others'), stored as a
single hidden summary with a `cutoff_seq`. `transcript_for_agent()` then drops
all messages at/before the cutoff and injects the summary instead — so the
pre-cutoff transcript is never re-sent. Identity (name/stance) is in the system
prompt and is untouched. All compactions run **serially** (`llm_chat` holds
`llm_locked()` for the whole call) because llama.cpp is fastest with a warm shared
KV cache and the calls share long common prefixes. Trigger points are after a
turn finishes (worker + next-turn pass), never mid-response.

### API

| Method + path | Purpose |
|---|---|
| `GET /` | the page |
| `GET /api/state` | full public state (poll this; also the SSE fallback) |
| `GET /fonts/{file}` | a self-hosted, build-time-embedded typeface (DejaVu/Liberation TTFs baked in by `build.rs`). Exact-name allowlist (path-traversal-safe); unknown file → 404. |
| `GET /api/stream` | SSE: a full snapshot on connect, then on every state change; `: ping` every 15s |
| `POST /api/config` | `{title?, topic?, common_prompt?, user_name?, num_agents?, remove_slot?, compaction_trigger?, ctx_override?}` — `num_agents` sets the count; `remove_slot` drops one specific agent and reindexes the rest; `user_name` sets the human's display name; `compaction_trigger` (fraction 0.05–0.99) sets the compaction trigger; `ctx_override` (tokens, `0` = auto) sets/clears the context-window override |
| `GET /api/voices` | voice availability + toggle state + allowed set (`{available, on, count, assigned, allowed, voices}`) |
| `POST /api/voices` | `{on?, allowed?}` — set the voice toggle (pacing) and/or the allowed-voice set (`allowed` = `null` for all, or a list of voice names; unknown names dropped). New agents draw from the allowed set. |
| `GET /api/tts/preview?voice=<name>` | synthesize a short fixed line ("Hello") in the named voice — the right-rail picker plays this when a voice is turned on. Unknown voice → 404, missing param → 400, engine down → 503. |
| `POST /api/user-message` | `{text}` new, or `{id, text}` edit a user message. A **new** message also auto-triggers a next-turn pass (best-effort: no-op if already continuous or a pass is in flight); edits don't trigger. |
| `DELETE /api/user-message?id=N` | delete a user message |
| `POST /api/start` | begin continuous round-robin (the worker drives it). **If a pass is in flight, this promotes it to continuous** — the single driver keeps going after its current agent instead of ending the pass. |
| `POST /api/stop` | the kill-switch: stops round-robin, aborts an in-flight pass, **and cancels the in-flight LLM call** (fires the global cancel flag; `chat()` returns `Err("cancelled")` at the next chunk boundary). Pressable whenever text is generating. A cancelled turn appends no reply; roll-topic returns 409 "cancelled by stop". |
| `POST /api/next-turn` | one full pass, each agent once (slot order) |
| `POST /api/roll-topic` | mode-aware (the 🔀 button beside Topic): no title+topic → invent both; title only → invent a topic for it (title kept); topic only → invent a title for it (topic kept); both set → regenerate both. The `"Untitled council"` placeholder counts as no title. |
| `POST /api/reroll-identities` | re-roll the councillors' identities. All named → re-roll **all** (every identity changed → every live agent's messages tagged `gone-N` = "left", identities cleared, name start + voice mask redrawn, then fresh identity per slot). Some unnamed → name only the unnamed ones (named keep theirs; nothing "left"). Serial LLM calls, never across the state lock. 409 while running/turning. |
| `POST /api/llm-config` | `{url?, api_key?, model?}` — hot-swap the LLM provider in-memory (endpoint/key/model); returns the health probe. In-memory only (persistence is the frontend cookie). Key is never returned. |
| `POST /api/reset` | clean slate: fresh agents, empty transcript |
| `GET /api/llm` | LLM health + model id |

### How a turn works

1. The single driver (`worker_loop`) picks the next agent — least
   recently heard, tie-break by slot (so a fresh pass is strictly 0,1,2…). It
   drives while `running` (continuous) or while `turning` (one-shot pass,
   ending when every agent has been heard once); Start mid-pass flips `running`
   so it keeps going continuously instead of ending the pass.
2. If the agent is unnamed, one short LLM call picks its **name** and
   **stance** (format `NAME: …` / `STANCE: …`). The name must start on the
   agent's round-robin letter (random session start + position) and avoid the
   existing same-letter names; the result is validated (one word, on-letter,
   not taken) with a retry then a numbered fallback, so it is unique by
   construction.
3. The transcript is built: the agent's own past turns as `assistant`,
   everyone else's as `user` prefixed `[Name]`, the topic anchored first.
4. One LLM call, non-streaming, `max_tokens=500`, `temperature=0.8`.
5. Reply is cleaned (strip stray `Name:` labels) and appended.
6. **Post-turn:** if the agent's prompt now crosses the compaction trigger,
   `maybe_compact()` runs that agent's private compaction (serial).

### Concurrency

Everything mutates `state` under a single `Mutex`. **LLM calls never happen
while holding the lock** — the prompt is built under the lock, released, the
call runs (on a blocking thread), then the result is appended under the lock
again. This matters because a turn can take many seconds; holding the lock
across it would block `/api/state` and every other request.

**The state `Mutex` is not reentrant.** Every `ctx.st()` returns a fresh guard;
holding one guard and calling any function that takes `ctx.st()` again
deadlocks. The `_locked` helpers (e.g. `broadcast_locked`, `next_agent_locked`)
exist precisely so the caller holds the guard and passes it in — never call a
`_locked` function while you already hold the guard, and never call a
non-`_locked` API (which re-locks) across a guard you're still holding.

## Gotchas & non-obvious patterns

- **`--add-host=host.docker.internal:host-gateway` is required.** The default
  `LLM_URL` points at `host.docker.internal:8020` so the container reaches
  llama.cpp on the host. Without the flag, the name doesn't resolve.
- **Round-robin picks from ALL agents, not just named ones.** Unnamed agents
  are exactly the ones that need a turn (naming happens inside
  `agent_turn`). Filtering to `named` first was a real bug: unnamed agents
  could never be named because the worker never called them.
- **There is exactly one turn driver (0.7.28).** The `worker_loop` thread is
  the *only* thing that drives turns; Start/Stop/Next-turn just set flags it
  reads (`running` / `turning` / `stop_requested`). Do not spawn a second
  driver thread for passes — that was the old design and it allowed a
  councillor to double-speak when Start and a pass raced. Start mid-pass works
  *because* the pass is driven by the same loop: it flips `running` and the
  loop keeps going continuously after the current agent. A user's *new* message
  triggers a pass via `request_pass` (a flag-set), never by spawning a thread.
- **Only the user's own messages are editable.** The edit path in
  `/api/user-message` (id-based) is guarded by `who == "user"` — an
  agent message id is a silent no-op. The frontend only renders edit/delete
  controls on `mine` messages anyway.
- **Agent count is mutable mid-session.** The Councillors rail has a `+` in its
  head (append one unnamed agent) and a `−` on each row (drop *that* agent).
  Adding appends fresh unnamed agents; removing (tail-trim via `num_agents`, or
  a specific `remove_slot`) remaps `slot-N` message `who`-tags + hidden
  compactions so history stays consistent. Both reindex to dense slots, and the
  count never drops below 1. `num_agents` clamps in the integer domain before
  any cast (a negative value → 1; a `u32` cast first would wrap — see the
  CHANGELOG 0.4.0 bug).
- **The machine clock is set to 2026.** Timestamps in logs/state will look
  far-future. Don't "fix" them.
- **Voice pacing is server-side.** "Voices on" is `state["voices_on"]`, set via
  `POST /api/voices`. When on and running, the worker calls `pace_to_voice()`
  after each agent: it synthesizes that reply (caching it + learning the WAV
  length) and sleeps the audio duration so the next agent doesn't talk over the
  previous voice. The sleep is sliced (0.2s) so Stop interrupts promptly. With
  voices off it's a no-op and the council runs at normal speed.
- **LLM calls are serial, on purpose.** `llm_chat()` holds `llm_locked()` for the
  whole request so exactly one call hits llama.cpp at a time. The box runs one
  model, is fastest with a warm shared KV cache, and our prompts share long
  common prefixes (system + early transcript). Do not parallelize it — it
  would be *slower*.
- **Compaction summaries are hidden.** They live in `state["compactions"]` and
  are stripped in `public_state()`. If you ever need to inspect them during a
  build, add a temporary debug endpoint, verify, then remove it — don't ship it.
