# Council — Parity Test Cases (Python ↔ Rust)

Concrete, checkable test cases that **both** the Python and Rust builds must pass.
These are the acceptance criteria for the Rust port — derived from `DESIGN.md`.
Each is written so it can be exercised against the HTTP API (no browser required)
unless noted `[UI]`. `[TTS]` cases need the Python TTS sidecar running.

**Method:** run the same scripted sequence against each build and diff the
observable behaviour (API responses, message attribution, ordering, flags). The
two need not be byte-identical (LLM output varies), but the *structure* and
*invariants* must match.

---

## A. State & reset

- **A1** `GET /api/state` on a fresh boot returns 3 unnamed agents (slots 0,1,2),
  0 messages, `running:false`, `turning:false`, `user_name:""`, `voices_on:false`.
- **A2** `POST /api/reset` returns to the A1 state (fresh agents, empty transcript,
  no compactions). `user_name` and `voices_on` reset to defaults.
- **A3** The response shape matches DESIGN §13 exactly: every documented key
  present; `stance` and the avatar `formula` **absent** from every agent.
- **A4** `GET /api/llm` reports `up:true` with a model id when llama.cpp is
  reachable; `up:false` + an error when it is not.

## B. Configuration

- **B1** `POST /api/config {title, topic, common_prompt}` sets each; visible in
  subsequent `/api/state` and used in the prompt.
- **B2** `common_prompt` empty/blank → falls back to the default (incl. "Write in
  Canadian English.").
- **B3** `user_name` set → appears in `/api/state.user_name`; user messages are
  tagged with it in the agent transcript (`[You] …`); blank → bare.
- **B4** Title/topic/prompt are length-capped (no crash on huge input).

## C. Agent count

- **C1** `num_agents` raises the count by appending fresh **unnamed** agents with
  dense slots.
- **C2** `num_agents` lowers the count by trimming from the **tail**; remaining
  agents reindex to dense slots; their message `who`-tags + any compactions are
  remapped accordingly.
- **C3** `num_agents` is clamped to `[1, MAX_AGENTS]`; invalid/non-integer is
  ignored (no crash).
- **C4** `+` (frontend) == `num_agents: len+1`; a new agent stays unnamed until
  its first turn `[UI]`.

## D. Turns, order, naming

- **D1** `POST /api/next-turn` produces exactly one reply per current agent, in
  **slot order** (0,1,2,…) on the first pass.
- **D2** `POST /api/next-turn` while `running` or `turning` → **409**.
- **D3** `POST /api/next-turn` with 0 agents → **400**.
- **D4** On its first turn, an agent gets a **name** (de-duplicated: a collision
  becomes "Name 2") and becomes `named:true`. The name persists across turns.
- **D5** Unnamed agents ARE eligible for a turn (naming happens inside the turn —
  do not pre-filter to named agents).
- **D6** `POST /api/start` sets `running:true`; `POST /api/stop` sets it false.
  Start/next-turn are mutually exclusive (409 if the other is active).
- **D7** Round-robin picks **least recently heard** first, tie-break by slot:
  after pass 1 (0,1,2), the next agent is 0 again; a user message in between does
  not change agent order (user messages aren't agent turns).
- **D8** An LLM failure on one turn sets `state.error` but does **not** kill the
  loop/pass; the turn is skipped.

## E. Transcript & identity confidentiality

- **E1** An agent's transcript has its **own** past replies as `assistant`, every
  other speaker (user + other agents) as `user` with a `[Name]` prefix.
- **E2** The agent's **stance** is in its system prompt but **never** in the
  transcript and **never** in `/api/state`.
- **E3** The agent is told to reply with only its own message (no labels/preamble);
  stray `Name:` labels in a reply are stripped.
- **E4** A departed agent's message renders as `[Name] …` in a surviving agent's
  transcript (see G3).

## F. Add / remove agents

- **F1** `remove_slot: N` removes exactly that agent; the others reindex to dense
  slots `0..n-1`.
- **F2** The removed agent's **past messages are kept** in the transcript.
- **F3** The removed agent's messages are re-tagged to `gone-<origslot>` and are
  **NOT** re-attributed to the agent that shifts into the freed slot. (Reproduce:
  3 agents each speak; remove the middle one; the removed agent's line must keep
  its own name, and the survivor that moves into its slot must own only its own
  lines.)
- **F4** `remove_slot` on the last remaining agent is a **no-op** (count stays 1)
  — both the server guard and (frontend) disabled button.
- **F5** A `gone-` message gets **no speaker button** and is ignored by
  round-robin `[UI]`.
- **F6** Adding an agent mid-conversation (after turns have happened) works; the
  new agent joins the round-robin and gets an identity on its first turn.

## G. Compaction

- **G1** With `COMPACTION_CONTEXT` set small (e.g. 400 tokens) and a long
  discussion, an agent's `ctx_frac` approaches/exceeds the trigger; after a turn
  the agent is **compacted** (`compacted:true`), a hidden summary is created, and
  its `ctx_frac` drops.
- **G2** The compaction summary is **hidden**: not in `/api/state`, only the
  `compacted` flag + `ctx_frac` are exposed.
- **G3** After compaction, the agent's transcript uses the summary instead of the
  pre-cutoff messages (the old raw transcript is not re-sent); identity survives.
- **G4** Compaction is triggered **only after a turn ends** (never mid-response).
- **G5** Compactions are **serial** (one LLM call at a time) — no two concurrent.

## H. Voices + pacing `[TTS]`

- **H1** `GET /api/voices` reports `available` true when the sidecar is up, false
  (and the toggle disabled) when it is down `[UI]`.
- **H2** `POST /api/voices {on:true}` sets `voices_on:true` (visible in
  `/api/state`); `{on:false}` clears it.
- **H3** Each agent is assigned a **unique** voice at identity (no two share one
  until the pool of 26 is exhausted, then it recycles).
- **H4** `GET /api/tts/<msg_id>.wav` for an **agent** message returns a valid
  24 kHz mono WAV of that reply. For a **user** message → 404 (user is never TTS'd).
  For a `gone-` message → 404.
- **H5** With `voices_on` true and the council **running**, the server paces each
  turn: the gap between consecutive agent replies ≈ the previous reply's audio
  length (measured; within tolerance). With `voices_on` false, no pacing (replies
  are back-to-back).
- **H6** A `Stop` during a voice-pacing pause halts the loop promptly (does not
  wait out the whole clip).
- **H7** Each agent message shows a **speaker button** when voices are on
  `[UI]`; clicking plays that reply in the agent's voice.

## I. Avatars

- **I1** `GET /api/avatar/<slot>.png` for a **named** agent returns a non-empty
  PNG (~1 KB–few KB) that renders the agent's formula tinted by its colour.
- **I2** For an **unnamed** agent it returns a deterministic per-slot default
  (still a valid PNG), or the frontend falls back to the initial circle.
- **I3** A formula that evaluates to all-zero/NaN, or references a disallowed
  symbol, is handled gracefully (fallback PNG / initial circle — **no crash**).
- **I4** The allowed namespace is exactly {sin cos tan sqrt exp log pi mod pow
  arcsin arccos arctan abs max min round} + {X Y T R}; anything else (e.g.
  `__import__`, `open`, a second argument to a function) is rejected safely.
- **I5** The avatar formula + colour are **not** in `/api/state` (only the PNG URL
  + colour are).

## J. Concurrency & robustness

- **J1** LLM calls are **strictly serial** — never two in flight at once (verify
  via timing/logs).
- **J2** The state lock is **not** held during LLM/network calls: while a turn is
  in flight, `GET /api/state` and other requests still respond promptly.
- **J3** The worker (Start mode) continues operating after a user message, a
  config change, an add/remove, and a compaction.
- **J4** Concurrent rapid requests (e.g. several `POST /api/config`) do not
  corrupt state (no lost agents, no torn message lists).

---

## Notes for the port

- LLM *content* differs run-to-run; compare **structure/invariants**, not text.
  Where a test depends on specific agent output (naming, compaction text), assert
  the *shape* (a name exists and is unique; a summary exists and is hidden), not
  the words.
- The Python TTS sidecar is **unchanged** in the Rust port (it's a dependency, not
  core code). H4–H7 exercise the app→sidecar contract, which must be identical.
- Frontend `[UI]` cases are verified by DOM inspection / screenshots, not by the
  API alone.
