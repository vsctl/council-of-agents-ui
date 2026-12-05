# CHANGELOG

## [0.7.30] — The collapsed composer's up-arrow was painting as nothing

The hide-the-input bar (collapsed composer) showed an empty pill — no arrow.
Reproduced deterministically in headless chromium and reported blank in both
Chromium and Firefox. Root cause: the rule that hides the composer's contents
used the **descendant** combinator —

    #chatWrap.composer-hidden #composer :not(.composer-toggle) { display: none; }

`:not(.composer-toggle)` matched *every* non-toggle element **inside**
`#composer`, including the `<svg>` that sits *within* the toggle button (the
svg is a child of the button, not the button itself). So the arrow was
`display:none`'d. It only *looked* fine in the shown state because that rule
is scoped to `.composer-hidden` — the collapsed/up state is where it fired.

- **Fix:** scope to direct children with `>`:
  `#composer > :not(.composer-toggle)` hides the textarea + Send button (the
  toggle's *siblings*) but leaves the button's own svg child alone. Verified
  by pixel-count: 0 lit px before → 56 (the ↑ glyph) after.
- (Also moved the svg's stroke attrs from the root `<svg>` onto the
  `<line>`/`<polyline>` shapes — harmless hardening, not the cause.)

## [0.7.31] — Refreshing a council no longer re-rolls its topic

0.7.29 made a fresh page load draw a topic on a blank floor (good), but the
truly-blank guard read `state.title` / `state.topic` — fields that **never
existed on the frontend `state` object**. `applyState()` mirrored the server's
title/topic only into the *input boxes* (`$('titleInput').value`), so
`state.topic` stayed `undefined` and `!(state.topic)` was always true. The
guard collapsed to `messages.length === 0`, so **every refresh of a
message-less council re-rolled the topic** (the log showed a fresh `roll-topic`
on each reload).

- **Fix:** `applyState()` now sets `state.title = d.title || ''` and
  `state.topic = d.topic || ''`, and the `state` init documents both. The
  guard now reads the real server values: a blank floor rolls once; a
  topic-bearing council keeps its topic across refreshes.

## [0.7.29] — Topic first: a council without a topic draws one before it speaks

Fresh council, hit **Start** → the agents immediately chose names and started
talking into the void: no topic had been chosen yet (the empty floor invites
you to "set the topic on the bench" but nothing *required* it), so the first
turns were identity draws + replies to an empty `topic` field. The user's
call: the first thing that should happen is a topic choice.

- **Topic gate.** Both `api_start` and `request_pass` (next-turn + the
  message-draws-a-turn path) now check the topic before the council speaks:
  empty topic → one serial LLM call (`worker::ensure_topic` →
  `request_topic_in_place`) draws a topic + title (the same "invent a topic"
  prompt as 🔀's `Both` mode) *before* `running`/`turning` is set. The call
  runs outside the state lock (serial lock held on the blocking thread), and a
  Stop mid-draw returns 409 "cancelled" like roll-topic. A failed draw sets
  `state.error` and refuses the start (502) rather than brick-then-speak.
- **Fresh-load auto-roll.** On page load, a truly-blank floor (no messages,
  no title, no topic) rolls a topic on its own, so the topic is visible before
  any Start click. A title-only council still gets its first topic drawn at
  Start (the gate); a mid-conversation refresh keeps its topic and never
  re-rolls.
- **Shared parse.** The `TITLE:`/`TOPIC:` reply parsing moved out of
  `api_roll_topic` into `llm::pick_topic_fields()`, shared by roll-topic and
  the gate's auto-draw so both validate the model's output identically.
- Status line gains "Choosing the topic…" for the running/turning-with-no-topic
  window (the gate's draw shows through the same status).

## [0.7.28] — One turn driver; a user message draws a turn; Start promotes a pass to continuous

Two behavior changes to the turn engine, plus a fix to the test loop.

**A user message now draws a turn.** Sending a *new* message (not an edit)
automatically kicks off a next-turn pass, so the council answers without a
second click. It's best-effort: if the council is already continuous
(`running`) the worker picks the message up on its next cycle; if a pass is
already in flight the new message just lands in the transcript the next agent
reads. Edits are revisions, not new input, so they don't trigger.

**Start while a pass is in flight now promotes it to continuous.** Previously
Start and Next-turn were two separate drivers (a persistent worker + a spawned
pass thread), and Start mid-pass set a flag the pass didn't actually honor
cleanly — a latent double-driver. The engine is now a **single driver**: the
one `worker_loop` thread is the only thing that drives turns, and it reads
three flags each cycle (`running` = continuous, `turning` = one-shot pass,
`stop_requested` = kill-switch). Start just flips `running`; the pass — driven
by that same loop — notices and keeps going continuously after its current
agent instead of ending. One driver, no hand-off, no second thread, so no
councillor can ever double-speak. `run_pass` (the separate thread) is gone,
replaced by `request_pass` (a flag-set the worker picks up).

**Test loop was hanging + slow.** `cargo test` ran all 28 tests in 0.00s but
*never exited* — a new test held the state `MutexGuard` across a `request_pass`
call that re-locks the same non-reentrant mutex → deadlock → the test thread
blocked forever. Fixed (drop the guard before the call). Separately, rebuilds
were ~20s because `lto="fat"` + `codegen-units=1` re-ran a full cross-crate
opt every build; switched to `lto="thin"` + `codegen-units=4` (same static
musl binary, ~3s rebuilds). 33 tests pass + exit clean.

## [0.7.27] — Self-hosted typefaces: no more Google Fonts (offline-safe, deps in the image)

Council's UI identity (Fraunces + IBM Plex) was loaded from
`fonts.googleapis.com` / `fonts.gstatic.com` via a `<link>` in
`templates/index.html`. Every page load pinged Google — and with the internet
off, the hanging preconnect + stylesheet requests stalled the page until the
browser timed out, so "cut the net" made Council look dead. The server itself
never phoned home (LLM `host.docker.internal:8020`, TTS `127.0.0.1:8094`, both
local); the only outbound traffic was the browser fetching the fonts.

The fonts are now **baked into the image at build time** from Alpine *packages*,
not fetched at runtime and not hand-copied files:

- **Build stage** (`Containerfile`) adds `font-dejavu` + `font-liberation`
  via `apk` (signed, versioned, reproducible — re-pullable on any host from the
  alpine CDN, no host-specific state). `build.rs` reads the six TTFs we use
  (DejaVu Sans/Serif/Mono, Liberation Sans Bold, plus the regulars) and writes
  them to `$OUT_DIR`, embedded into the binary the same way `index.html` is.
- **Runtime** stays `distroless/static:nonroot` — a single static file, no font
  files on disk, no filesystem, no network. A new `GET /fonts/{file}` route
  serves the embedded bytes with the right `Content-Type` + `Cache-Control`.
- **`templates/index.html`**: the three Google `<link>` tags are gone, replaced
  by local `@font-face` rules pointing at `/fonts/*.ttf`. The CSS custom
  properties (`--font-display` / `--font-body` / `--font-mono`) now name the
  self-hosted families, keeping the "chamber" identity (serif display, humanist
  sans body, mono for labels) with zero external requests.

Verified: image builds, `docker run`, `curl /fonts/DejaVuSans.ttf` → 200 +
`font/ttf`; page renders offline. 28/28 unit tests pass.

## [0.7.26] — Audit of 0.7.25: runaway-thinker cap, stop is not a failure, chat no longer blinks on a new councillor

Three fixes from auditing the previous commit, all found by tracing the exact failure modes the reasoning model actually produced:

**Runaway thinkers were uncapped.** 0.7.25 stopped sending `max_tokens` to a
reasoning model (right — the budget would be spent on thinking), and added an
app-side content check. But that check only read `delta.content`, so a
*thinking-heavy* stream — the exact symptom (498 reasoning chunks, 0 content)
— never fired the budget: content stayed 0, the check stayed `0 ≥ 1024` =
false, and with no server-side `max_tokens` the stream ran to EOS unbounded.
The check now caps the **total** stream: content is still budgeted at
`max_tokens` tokens (counted from `delta.content` only, so thinking never
eats the reply budget), **plus** a ceiling on the thinking channel itself
(`THINKING_CHAR_CEILING` ≈ 32k reasoning tokens). A pure-thinker now stops at
the ceiling with whatever partial content it produced (possibly empty → the
"(no reply)" placeholder). Two new pure-fn stream counters (`streamed_content_chars`,
`streamed_reasoning_chars`) + 6 unit tests.

**A Stop mid-turn was counted as a failure.** The worker's "did the turn
produce a message?" check (via `seq`) classifies a *cancelled* turn (Stop
fired mid-generation → no reply appended) as a failed turn → bogus backoff +
"failure #N" log lines. The worker now snapshots `stop_requested` before
driving the turn; a turn that ends in a user Stop is skipped (not counted,
no backoff) — the loop exits on the next `running` check (stop already set
`running = false`).

**The chat blinked blank when a councillor named itself.** With messages on
screen, the whole transcript disappeared for ~half a second just before a new
councillor appeared. The self-heal rebuild in `renderNewMessages` re-renders
the chat from state when a row's identity drifts (a councillor named/
re-rolled); the fix keeps that rebuild in the same task as the state sync
(freshly appended message included) so no intermediate paint shows an emptied
container. Rebuild re-anchors scroll to the centre-most visible message (or
bottom if the user was following), so the view is stable through the rebuild.

28/28 unit tests pass.

## [0.7.25] — Worker backoff/stop on failure; reasoning models no longer get empty replies

Two problems with the same root cause (the council running against a
reasoning model) plus a freeze that made everything look broken.

**Freeze / Firefox crash (most critical).** A turn that fails leaves no new
message in the transcript, so the worker's least-recently-heard picker re-picked
the *same* agent and re-ran the same failing call — immediately, forever. Every
iteration also re-broadcast a full SSE snapshot, so the browser was flooded and
the server looked frozen (log filled with 100+ identical "turn failed" lines).
`worker_loop` now detects a turn that produced no message (via `seq`) and:
backs off with a growing delay (2s / 4s / 8s, capped at 15s), and after 3
consecutive failed turns stops itself (`running = false`) so the user sees the
error banner and can press Start again once the LLM is back. Panics are still
caught and logged with their message.

**Reasoning models get empty replies.** Inkling-2-Mini (and other reasoning
models) stream their thinking in `delta.reasoning_content` and only emit
`delta.content` after the thinking finishes — so a small server-side
`max_tokens` (500 for turns, 180 for the identity draw) was spent entirely on
thinking: `finish_reason: "length"`, zero content, and the identity call fell
back to the degenerate defaults (numbered names like "h2", stance "to reason
carefully", colour `#58a6ff`). The model is now detected **before** any token
budget is applied: `LlmClient::is_reasoning_model()` probes `/slots` (reading
`params.reasoning_format`, falling back to the top level) and caches the result
for 60s, invalidated on provider swap. For a reasoning model the app does **not**
send `max_tokens` — instead it counts only the non-thinking tokens itself
(content chars / 4) and cancels the stream the instant the budget is spent,
returning the partial content. Non-reasoning models keep the server-enforced
`max_tokens` (turn budget raised 500 → 1024, which is also the reasonable
default for non-thinking models). Non-thinking callers (identity, compaction,
roll-topic) are unchanged and still get their budgets server-side.

Verified live: a full 3-councillor pass against the Inkling reasoning model
draws real names (Emma/Ulla/Vera), distinct principles, and full replies; a
dead-endpoint run backs off 2s→4s→8s then stops the worker with the error
banner instead of spinning. 22/22 unit tests pass.

## [0.7.24] — Councillor principles are structurally distinct, not four "I prioritize X over Y" copies

The identity prompt gave the model the other councillors' principles in context but no *mechanism* for being different — "aim for a different axis of trade-off" is too vague, and every example in the prompt was the same shape ("I weigh/prioritize X over Y" / "I default to X"). So the model collapsed onto one template: four councillors, four "I prioritize X over Y" sentences with different X/Y.

Fix: a **shape taxonomy**. The prompt now enumerates nine *structurally distinct* sentence shapes (priority trade-off, default disposition, epistemic gate, temporal frame, burden of proof, scope instinct, second-order lens, conviction/revision, consequence horizon), each with one example. A `shape_diversity()` helper detects which shapes the other councillors already claimed (tell-tale words, cheap and good enough) and the prompt tells the model to pick one of the *free* shapes — "a DIFFERENT KIND of sentence, not just different words." The dominant "I prioritize/weigh X over Y" template is explicitly banned if anyone already used it. Verified live: two consecutive 3-councillor re-rolls produced three genuinely distinct shapes each time (e.g. temporal frame / conviction-revision / priority trade-off, then burden-of-proof / second-order / epistemic-gate), no shape repeats within a council.

## [0.7.23] — Title input no longer double-prints the "Untitled council" sentinel

The server stores `"Untitled council"` as the default title (sentinel for a blank input); the left-rail Title input already shows that same text as its grey placeholder, so the snapshot sync was painting it *on top of* the placeholder — a doubled "Untitled council" in the field. The sync now maps the sentinel (or a blank) to an empty string, leaving just the placeholder visible. The server sentinel is unchanged (the agent still sees it as the council's name in its prompt, and `RollMode::from` still treats it as "no title" so a bare placeholder triggers the both-empty roll-topic path). One-line fix in the `refresh()` title-sync branch.

## [0.7.22] — Roll-topic completes the missing half, instead of clobbering both

The 🔀 roll-topic button used to always invent **both** a topic and a title, so a user who had carefully typed a title (or a topic) lost it. `POST /api/roll-topic` now decides its mode from what's already in the rail:

- **No title, no topic** → invent both (the original behaviour, same prompt verbatim).
- **Title set, no topic** → invent a topic *grounded in the title*; the title is kept.
- **Topic set, no title** → invent a title for the topic; the topic is kept.
- **Both set** → regenerate both (original behaviour).

Implementation: a small `RollMode` enum (`src/api.rs`) picks the mode from the current (title, topic) pair and owns the prompt + the required reply field (`TOPIC` for the first two modes, `TITLE` for the last). The one-line replies are parsed with the same `KEY:` line-scan as before; a missing required field still 422s ("LLM did not return a topic" / "…a title"), and the both-mode title fallback (first few words of the topic) is unchanged. The placeholder title `"Untitled council"` (what the config handler stores for a blank title input) now counts as *no title* — it was going to silently trigger the "invent a topic for this title" path otherwise; the constant is `UNNAMED_TITLE` (shared with `state.rs` and the import path). The log line gains the mode: `roll-topic (TOPIC|TITLE): …`. Frontend: the busy status line now says "Inventing a topic to fit the title…" / "Inventing a title to fit the topic…" / "Inventing a fresh topic and title…" as appropriate, and the button tooltip mentions the complete-missing-half behaviour. Two unit tests cover the mode decision (incl. the placeholder) and the prompt shapes.

Verified live against the Qwen 27B: title-only roll kept "Ocean Worlds" and generated an ocean-worlds topic; topic-only roll kept the topic and invented "Life or Terraform"; both-empty regenerated both (fresh "Digital Legacy" pair). 21/21 unit tests.

## [0.7.21] — Voice preview on select; right-rail scrollbar no longer overlaps content

Two right-rail fixes.

- **Clicking a voice *on* speaks "Hello" in that voice.** A new `GET /api/tts/preview?voice=<name>` synthesizes a short fixed line in the named voice (validated against the full voice set — unknown names 404, missing param 400, engine down 503). In the right-rail picker, turning a voice **on** now plays the preview so you can hear each voice without running a conversation first. Turning it **off** plays nothing, and the "all" button (which goes through a different code path) never previews. The preview is a fire-and-forget `Audio` (paused if you pick another voice before the first finishes); an unavailable engine or a blocked autoplay just stays silent.
- **Right-rail scrollbar no longer overlaps the buttons/labels.** The 0.7.17 restructure moved scrolling onto an inner `#rrScroll`, but it had `padding: 0`, so the scroll thumb sat flush against the rightmost controls (the "all" button, the API-key field, etc.) and overlapped them. `#rrScroll` now has `padding-right: 10px` (offset by `margin-right: -10px` so the sections keep their width) and a themed 10px scrollbar (matching the chat/rail style). Verified: the rightmost content sits 10px clear of the scrollbar.

Verified (computed-style probe + live TTS): `/api/tts/preview?voice=marius` → 200 `audio/wav` (~0.5s "Hello"), unknown voice → 404, missing param → 400; `#rrScroll` rightmost content 10px from the scrollbar. 19/19 unit tests.

## [0.7.20] — Councillors get a private *principle*, not a pre-emptive stance

0.7.19 went the wrong way: it anchored the identity's "stance" to the topic, but **no topic exists yet at naming time**, so it produced generic pre-emptive positions (and "infrastructure" junk when the topic was empty). Re-thought:

- **Stance → principle.** What a councillor is drawn with is now a **private principle**: a topic-agnostic value, ideal, or disposition that *shapes how they argue about any topic* (their ego/id/superego). A *stance* is a position on a specific topic; a *principle* is the durable thing — the actual stance emerges as **principle × topic** when they argue. The prompt now asks for "a durable value/ideal/disposition … NOT itself a position on a particular subject; no reference to any specific issue," with examples ("I weigh fairness above efficiency." / "I default to skepticism and demand evidence."). The user-facing labels changed to match: the left-rail peek now reads "Private principle — …", and the rail hint + empty-floor text say "principle." (The internal field is still named `stance` — only the docs/labels changed.)
- **Principles are diversified.** `choose_identity` now takes the *other councillors' already-drawn principles* and the prompt nudes the model to "aim for a different axis of trade-off than theirs" (so if one already weighs fairness above efficiency, the next doesn't re-frame the same scale). In a full re-roll the principles drawn earlier in the pass feed back into later draws. Verified: a 3-councillor re-roll (no topic) produced three genuinely different lenses — resilience-over-performance / clarity-over-complexity / agency-over-external-safety — instead of three "stability over change" copies.
- **`choose_identity` signature:** gains `existing_principles: &[String]` (and the topic param from 0.7.19 was removed). Both call sites (per-turn naming, re-roll) gather the other agents' principles under the state lock and pass them in — the LLM call itself still never holds the state lock.

## [0.7.19] — Stances are grounded in the topic (no more "infrastructure" boilerplate)

- **Stances are now arguable positions on the *topic*, not vague "leanings".** The identity prompt used to say "choose a single-sentence private stance (a leaning, bias, or priority) that will shape how you argue" — with no reference to *what* the council is discussing. With nothing to anchor on, the LLM defaulted to generic "infrastructure / long-term planning / ecological stability" boilerplate (the "infrastructure junk" you saw on a re-roll, especially when no topic was set). Now `choose_identity` is passed the session **topic** and the prompt asks for "a clear, arguable position on THIS topic — a concrete priority or claim you would defend and push back against others over," with an explicit example and a "not a vague leaning, not a generic engineering value" guard. `choose_identity` gains a `topic` parameter; both call sites (per-turn naming in `turn.rs`, re-roll in `api.rs`) read the topic under the state lock and pass it in (the LLM call itself still never holds the state lock). Verified against the live model: with the topic "Should cities ban private cars from their centres?" the re-rolled councillors drew genuinely divergent, defensible positions (ban-for-equity / ban-for-pedestrians / ban-only-if-free-transit-first), not three variants of "prioritize infrastructure."

## [0.7.18] — Text-size slider reads 100% at default; councillor ctx/− right-aligned

Two follow-ups to 0.7.17.

- **Text-size slider now reads 100% at the default (and can't show a bogus value).** The slider was in *px* (7–28) while the readout was in *%*, and a stale `council-fs` value left in localStorage from the px era (or an out-of-range one) would render as a wrong zoom (e.g. "7%"). The slider is now natively in **percent** (min 50 / max 200 / step 5 / default 100), so the thumb position *is* the readout and any stale legacy value is ignored (out of 50–200 → falls back to 100). `--fs` stays the same multiplier (1 = 100 %). Verified: fresh load reads 100 %; dragging to 150 % sets `--fs = 1.5` and the whole UI scales.
- **Councillor context bar, % and − are right-aligned.** In 0.7.17 the chip row was a flex row but the name didn't absorb the free space, so the context bar / % / − clustered mid-chip with the − not at the edge. Now the name (`.aname` / `.placeholder`) is `flex: 1 1 auto` (and the row is `align-self: stretch; width: 100%`), which pushes the context bar, %, and − to the right edge while the name fills the gap. Verified: the − sits 11 px from the chip's right edge (its padding), and the stance-peek still aligns under the row when expanded.

Verified (computed-style probe on the rebuilt page): slider 100 % default, scales to 150 %/`--fs 1.5`; chip − right-aligned (11 px gap), ctx before −, open-state peek aligned. 19/19 unit tests.

## [0.7.17] — Text size actually works, councillors back on one line, KeePassXC-friendly API key

Three fixes; the first two are regressions from 0.7.14/0.7.15.

- **Text-size slider works now (and spans 50%–200%).** The slider was a no-op. Root cause: 0.7.15 converted every `font-size` to `rem`, but `rem` is anchored to the **`html` element's** font-size (the browser's 16 px default), which `--fs` never touched — so `body` scaled but every `rem` element (rail labels, buttons, chat) stayed pinned to 16 px. Fix: `--fs` now anchors `html { font-size: calc(14px * var(--fs)) }` (1 rem = 14 px at default), so **every** `rem` in the app scales together. The slider range is now 50%–200% (7–28 px) with a 100% default, per request. Verified: a rail label goes 12 px → 24 px → 6 px across 100/200/50 %.
- **Councillors are one line each again.** 0.7.14 wrapped each chip's contents in a `.chip-row` div (for the stance peek) and made the chip a flex *column* when expanded — but `.chip-row` was never given `display:flex`, so in the default (collapsed) state its children (swatch, name, ctx %, −) fell into block flow and stacked on three lines. Now `.chip-row` is a flex row by default. Verified: swatch/name/ctx/− are on one line.
- **API key field is friendlier to password managers.** The right rail used to scroll as a whole (`#rightRail { overflow-y:auto }`), which is what made KeePassXC's *floating* entry button (a position-absolute sibling anchored to the rail) desync on scroll and linger after collapse. The rail is now a **non-scrolling** outer with the sections scrolling in an inner `#rrScroll` — so the floating button anchors to a stable element. A small `hideKeePassxcButton()` also clears any lingering KeePassXC button when the rail collapses. (The field stays `type="password"` — I tried `type="text"` + CSS masking but `text-security: disc` isn't reliably supported, and the key would show in plain text.)

Verified (computed-style probe on the rebuilt page): chip-row `display:flex` + all children same line; rail-label font 12 px→24 px at 2×; `#rightRail` `overflow:hidden` (non-scrolling) with `#rrScroll` `overflow:auto` holding the API-key field. 19/19 unit tests.

## [0.7.16] — Human-as-councillor prompt, up-arrow that actually paints, snappy Compact-at

Three fixes; the middle one is a real browser-compat bug.

- **The human is a councillor, not a footnote.** The default common system prompt said the council discussed "with one or more other councillors **and possibly a human**" — which framed the human as an outsider. It now says "with the other councillors, each speaking in turn," so the agents treat the human as just another councillor in the round.
- **The up-arrow in the collapsed bottom rail actually paints now.** The chevron → arrow swap in 0.7.15 *looked* right in Chromium but the arrow still didn't show for the user. Root cause: the collapsed-rail rule that hides everything but the toggle was `:not(.composer-toggle):not(.composer-toggle svg)`. A `:not()` with a **compound** argument (a class + descendant combinator) is Selectors-L4-only; a browser that only implements the L3 `:not()` (simple selectors) rejects the **entire rule**, so the whole "hide the siblings" logic went away and the toggle's arrow failed to render — just an empty oval. The rule is now a single simple selector `:not(.composer-toggle)`, and the collapsed toggle additionally gets explicit inline-flex sizing so the arrow paints even if a sibling-hiding rule is ever dropped again. (All other `:not()` in the page are already simple.)
- **Compact-at slider is instant.** Dragging the "Compact at" slider updated the `61%` and the `= … tokens before compaction` line only after a ~0.5–1 s pause, because the token line was computed by `syncCtxUI()` reading `window.__ctx` — a value only set by the *network* snapshot that arrives after the debounced `POST /api/config`. Now the token line is computed **synchronously** in the `input` handler from the live slider value + the cached window size (no round-trip), and the push debounce dropped 250 ms → 120 ms. The readout tracks the thumb under the cursor; the server still gets the value, just a touch later.

Verified (computed-style probe on the rebuilt page): collapsed-rail rule is a single simple `:not()`, no compound `:not()` remain anywhere; collapsed toggle SVG is `visible`, 20×20, stroked. Common prompt no longer contains "possibly a human" (checked in the running container binary). 19/19 unit tests.

## [0.7.15] — Voices label, Available-voices click, arrow not chevron, text size scales all

Four small fixes, one of which is a real layout change.

- **Voices → Voices.** The toggle button read `🔊 voices` (lowercase); now `🔊 Voices` (and the "unavailable" state reads `🔇 Voices (unavailable)`). The "unavailable" state itself was not a bug — it means the TTS container isn't running (`run.sh` starts both).
- **Available voices: label click.** Clicking the "Available voices" label now expands/collapses the voice list (same as the ▾ arrow button). The arrow stays for keyboard users (Tab + Space). The label has `cursor: pointer` so it reads as clickable.
- **Bottom-rail chevron → arrow.** The collapsed-rail "Up" indicator was a chevron (`<polyline points="6 9 12 15 18 9"/>`) that rendered as a flat V and was hard to read as "up". It's now a proper **down arrow** (a vertical line + a V head) that rotates 180° when collapsed to become an up arrow — the same arrow style as the rail-section chevrons, so the direction cue is unambiguous.
- **Text size scales all text, not just chat.** The slider set `--fs` in px, which only `body` consumed; every other element had a fixed `font-size: Npx` so the slider only moved the chat. Now `--fs` is a **multiplier** (default 1, range 0.857–1.286 for 12–18 px) and `html { font-size: calc(14px * var(--fs)) }`. All 53 `font-size: Npx` declarations were converted to `rem` (where 1 rem = 14 px at the default), so the whole UI — rails, buttons, labels, hints, timestamps — scales together. The percentage readout is now relative to 14 px (100 % = 14 px).

Verified (computed-style probe): voice button `🔊 Voices`, disabled=false when TTS is up; `vpLabel` cursor=pointer, click toggles `vpWrap.open`; composer SVG has `line`+`polyline` (arrow, not bare chevron); root font-size 14 px at default → 17.14 px at max, rail-label scales 12 px→14.57 px alongside. 19/19 unit tests.

## [0.7.14] — Stance peek, Stop as a true kill-switch, floor text

Two framing fixes plus a real interruption.

- **Stance peek.** The private stance was never shown to the human, and the copy promised it would stay that way ("a private stance you'll never see"). Now clicking a councillor's row in the left rail expands a one-line **private-stance** peek under it (collapsed by default; the expansion survives snapshot re-renders and clears on Reset). The server now includes `stance` in each agent's public state. The stance is still **never in the agent's own prompt** — the councillor can't reason about or leak its bias; only the human can read it, on purpose, by clicking. The rail hint and the empty-floor invitation now say "click a councillor to peek" instead of "you'll never see".
- **Stop is a true kill-switch.** Stop used to be disabled unless the council was already running/passing, and even then it only stopped *starting the next agent* — the LLM call in flight ran to completion. Now Stop is pressable **whenever text is being generated** (continuous mode, a one-shot pass, roll-topic, or a re-roll in flight), and it **cancels the in-flight LLM call**: `chat()` now streams and checks a global cancel flag between chunks, so a Stop tears the request down at the next chunk boundary and the call returns `Err("cancelled")`. A cancelled turn appends no reply and raises no error banner; the pass aborts on `stop_requested`; roll-topic returns a clean "cancelled by stop". The other triggers (Start / Next / re-roll / roll-topic) are disabled while anything is busy.
- **Empty-floor text, reworded.** Less step-by-step, more inviting: "Set the topic on the bench, then let them argue: **Start** runs the council continuously, **Next turn** takes a single pass. Each councillor hides a private stance — click one on the left to peek at what they're really holding."

Verified (live, against the real LLM): Stop mid-identity-draw cancelled the call (agent fell back to its safe-default name), the pass then logged `next-turn pass aborted by stop`, and a *fresh* call proceeded cleanly (`llm: cleared stale cancel flag for new call`); a normal next-turn completed (streaming round-trips the full reply). Frontend via computed-style probe: stance peek collapsed by default, click → `stance-open` + `flex-direction:column` + stance `display:block`, floor text reworded, rail hint updated, Stop disabled at rest. 19/19 unit tests.

## [0.7.13] — Re-roll identities button, left-rail reorder, Context text fix

The councillors' identities were effectively frozen once drawn: a session had to be Reset to get new names, and Reset also wipes the transcript. Now the identities can be re-rolled in place — the discussion is kept, and any identity that changes is marked "left" so the old councillor's words stay in the record under the right name (never re-attributed to whoever takes the slot).

- **Re-roll identities (server).** New `POST /api/reroll-identities`. The rule: do **all** councillors have identities? Yes → re-roll **all** of them (each gets a fresh name/stance/formula/colour/voice; every identity changed, so every live agent's past messages are tagged `gone-N` = "left"). No → roll only **new** identities (the unnamed agents get theirs drawn now; the named ones keep theirs; nothing is "left"). Refused with a 409 while the council is running or a pass is in flight (re-rolling mid-conversation would race the worker). Draws are serial LLM calls, never held across the state lock (same discipline as per-turn naming). A full re-roll also redraws the round-robin start letter and frees the voice mask, so the new names/voices feel fresh.
- **Re-roll identities (UI).** A circular-arrow button in the Councillors rail head, next to `+`. Click POSTs to `/api/reroll-identities` then refreshes; disabled while running/turning (the server also guards it).
- **Left rail: Common System Prompt moved below Councillors.** It was above, pushing the council list down; now You / Councillors / Common system prompt (top-to-bottom).
- **Context panel: clearer compaction line.** The status was repeating the window size (already shown under "Model window") and saying "per councillor." It now just states the trigger calculation: `75% = 177,792 tokens before compaction`.

Verified (live, against the real LLM): all-named re-roll → all 3 "left" + 3 fresh names, old `slot-N` → `gone-N`; re-roll again with the same tags → no collision; mixed (1 named + 2 unnamed) → only the unnamed named, named keeps identity, nothing "left", `rerolled:2`; busy guard → 409; a re-rolled agent's transcript still renders departed names as `[Name]` (the new agent answered a `gone-N` message correctly). Frontend: computed-style probe (reroll button 20×20 next to `+`, enabled at rest, rail order You/Councillors/Common, ctx status "75% = 177,792 tokens before compaction"). 19/19 unit tests; image rebuilt.

## [0.7.12] — Bottom rail: tap-to-expand, visible chevron, working resize

The collapsed bottom rail was hard to use: the "Up" chevron was a small muted
pill on the left (easy to miss, and on a touch screen there was no obvious
tap target), the rail height couldn't actually be dragged, and a huge paste
wouldn't scroll. All three fixed.

- **Tap anywhere to expand.** When collapsed, the whole thin bar is a clickable
  affordance (touch-friendly); tapping it brings the input back. The chevron is
  now **enlarged (20px) and centred** in the bar so it's an obvious "tap to
  bring back" indicator (still rotates v↔^ via CSS). The resize grip is hidden
  while collapsed.
- **Composer resize actually works.** The drag handler was measuring
  `#chatWrap` (the whole chat+composer) instead of the composer, so dragging
  did nothing sensible. It now measures the composer's height, so `--composer-h`
  (the composer's min-height) tracks the drag.
- **Textarea grows then scrolls.** `#userInput` no longer has a fixed 120px
  cap; it grows to fit its content up to the composer's available height
  (`autoresize` now caps at the composer's client height minus padding) and
  scrolls (`overflow-y: auto`) beyond that. Re-fits on resize-drag end and
  window resize.

Verified (headless computed-style probes + node DOM shims): collapsed chevron
is 20×20, rotated 180° (up), and centred in the bar; resize grip `display:none`
when collapsed / visible when shown; shown chevron is `transform:none` (down).
Tap-to-expand: bar tap expands, chevron tap expands (propagation stopped, no
double-fire), bar tap when shown is a no-op, state persists to
`localStorage`. autoresize: short→content, huge (2000px)→capped at composer
height (188px in the test) then scrolls, mid→content. 19/19 unit tests.

## [0.7.11] — Chat scroll: stop yanking the view on every refresh

The chat snapped to the bottom on **every** SSE snapshot and poll refresh
(the 5s/15s fallback), so a transcript longer than a page was unreadable —
the view jumped to the top/bottom randomly. Scroll now respects the reader.

- **`renderNewMessages`** (runs on every state change) captures whether the
  user is **near the bottom** *before* appending, and only snaps to the new
  content if they were following it. If they've scrolled up to read history,
  their position is preserved — the new rows grow below the fold.
- **`reRenderChat`** (the full-rebuild path: voice toggle, a councillor
  leaving, reset) now preserves the view by **anchoring to the centre-most
  visible message** — it records which message is at the vertical centre
  before clearing the DOM and re-centres that same message after the rebuild.

Verified (node DOM shims): scrolled-up position is unchanged after a refresh;
a reader following the bottom is snapped to the new content; a reader within
40px of the bottom still follows; a mid-scroll position is preserved; a full
rebuild re-centres the anchored message instead of jumping to the top/bottom.
19/19 unit tests pass.

## [0.7.10] — Right rail: rename + reorder; Audio voice picker

The right-rail headings were reorganised so related things sit together, and
the "Voices" panel became **Audio** with a picker for choosing which voices the
council may use (some of the 26 voices are, frankly, not great).

- **Headings renamed:** "Save / Load" → **Chat History** (the Save/Load buttons
  already say that). "Voices" → **Audio**.
- **Headings reordered** (right rail): **Name → Chat History → Display → Audio
  → LLM provider → Context** (was Name / LLM provider / Context / Voices /
  Display / Save-Load).
- **Audio → available-voices picker.** A wrapping set of toggle chips (one per
  voice, **alphabetical**) under the 🔊 toggle, **collapsed by default** into a
  dropdown (a ▾ button expands it; a `(n/26)` count shows how many are on).
  Toggling a chip adds/removes that voice from the server's **allowed-voice
  set**. A single **"all"** toggle button is *pressed/selected* exactly when
  every voice is on: click it while all are on → they **all deselect** (button
  unpresses); click it while any are off → they **all select**. New councillors
  draw their voice from the current set; already-named agents keep their voice
  (change the set, then Reset to re-draw).
- **Server:** `ServerState.allowed_voices: Option<Vec<String>>` (`None` = all
  voices, the default; runtime-mutable, reset to `None` on a clean reset like
  `voice_mask`). `assign_voice()` draws from the allowed set (recycling the
  mask when the pool is smaller than the agent count). `GET /api/voices`
  returns the current `allowed` set; `POST /api/voices` gains an optional
  `allowed` field (`null` = all, a list = only those, with unknown names
  filtered out).

Verified: `GET /api/voices` defaults to all 26; the picker renders
**alphabetical** and **collapsed**; the "all" toggle is pressed only when all
are on and clicking it selects-all / deselects-all as appropriate (node DOM
shim: all-on→click→0/5, none→click→5/5, partial→button unpresses, partial→
click→5/5); `POST` restricts to a subset and it persists in the next `GET`;
`allowed: []` (none) still lets new agents draw a voice (server falls back to
the full set when the pool is empty); after a reset + restricted set + a pass,
every named agent drew a voice **only from the allowed set** (with one voice
repeating when agents > allowed voices, as the mask recycle intends); `allowed:
null` clears back to all; unknown voice names are dropped; the POST response
echoes the same expanded set GET returns. Frontend picker logic verified via a
node DOM shim (all/restricted render, chip click adds/removes, POST payload
correct). Headless DOM + `node --check` clean. 19/19 unit tests pass.

## [0.7.9] — LLM provider saved as a cookie, not a file

The Save button was writing the endpoint/key/model to
`~/.config/council/llm.json` (server-side), touching files outside the sandbox —
whereas the Save/Load feature was deliberately built to *not* write to disk.
Provider persistence is now the **frontend's** job, matching that intent.

- **Server:** `POST /api/llm-config` is now **in-memory only**. Removed
  `persist_llm_config`, `load_persisted_llm_config`, the `transient` field, the
  `LLM_CONFIG_FILE` env var, and the startup file-load in `main.rs`. The server
  never touches disk for the provider (stays sandboxed).
- **Frontend:** Save writes `{url, api_key, model}` to a `council_llm` cookie
  (base64 JSON, 30-day, `path=/`, `samesite=lax`); a boot-time
  `restoreLlmProvider()` reads it and re-applies it via `POST /api/llm-config`
  **before** the panel prefill, so a reload restores the saved endpoint. Test
  stays in-memory only (no cookie). Private to the page, local, lost on cache
  drop — as intended.

Verified: Save applies in-memory and creates **no** file at
`~/.config/council/`; a container restart reverts to the env default (proving
no server persistence); the cookie-restore re-applies the saved provider; the
API key never appears in `GET /api/llm` or `GET /api/state`; the cookie
round-trips a key with `+`, `=`, `&`, and quotes; the boot chain runs
restore → prefill in order (node shim). 19/19 unit tests pass.

## [0.7.8] — Shuffle topics: neutral, non-leading questions

The shuffle prompt's "debatable" was read by the model as "argue a specific
angle," so it produced one-sided "X **even if** Y" topics that pre-decided the
outcome before the council could debate (e.g. "…mandate encryption **even if** it
creates a dark zone that hinders cybersecurity"). The prompt now asks for a
**genuinely open** question: a fair question with **no built-in answer**, where
a reasonable person could argue either side. It explicitly bans the leading
framing ("even if", "despite", "although", "whether it is wise to") and asks for
the tension to be presented **neutrally**, so the debate has to earn its
conclusion.

Verified: 8 live rolls — all present both sides fairly ("maximize social
efficiency **or** preserve community identity", "grant legal personhood **or** is
it incoherent", "prioritized over the public's interest in accuracy") — none
use the leading constructions; 19/19 unit tests.

## [0.7.7] — Right rail: group related sections

The right-rail sections were scattered — the model-related ones (LLM provider,
Context) were split from **Voices** (also a model/audio behavior), and **Display**
(purely visual) sat up near the top, away from **Save / Load** (also an "app"
concern). Reordered so logically related sections are co-located:

- **Name** — the human's identity (top, unchanged).
- **The model** — `LLM provider` (who) → `Context` (how much) → `Voices`
  (how it speaks).
- **The app** — `Display` (how it looks) → `Save / Load` (transcript in/out).

Pure HTML reorder (same sections, same ids); the rail still scrolls. Verified:
served DOM order `Name | LLM provider | Context | Voices | Display | Save /
Load`, all element ids intact, `node --check` clean.

## [0.7.6] — Shuffle topics: pick from five categories, no "council" creep

The 🔀 shuffle button's LLM prompt said "the chair of a small, candid council of
councillors," which primed the model toward *council* topics (city councils,
governing bodies, etc.) — on-brand for the word, but not the variety wanted.

The prompt now simply asks for a compelling, debatable topic **for a group of
intellectuals**, from one of five categories: **Geography & nature; Sports,
entertainment & leisure; History, news & culture; Literature & philosophy;
Science & technology**. No "council" in the prompt at all — if the word never
appears, the model has no reason to reach for it (no negative instruction needed).

Verified: live rolls across the categories (autonomous-vehicle ethics, urban
sprawl, lunar water rights, neurotechnology, digital sovereignty, …) — none
council-themed; 19/19 unit tests.

## [0.7.5] — Stop aborts a next-turn pass; fix Reset + composer-chevron renders

Three frontend/control bugs fixed together.

- **Stop now aborts a next-turn pass.** Before, Stop was `disabled` during a
  one-shot pass (`disabled = !running`, and a pass sets `turning`, not
  `running`), so after hitting **Next turn** you literally couldn't click Stop
  — and even if you could, `run_pass` ran to completion ignoring it. Stop is now
  enabled whenever busy (`running || turning`) and sets a new `stop_requested`
  flag; `run_pass` checks it between agents and **aborts early** (the turn
  already in flight finishes — you can't cancel a running LLM call mid-stream).
  `start`/`next-turn` clear the flag on launch.
- **Reset re-render.** After `POST /api/reset` the frontend now clears the chat
  DOM and re-renders (the empty-floor invitation returns) — it relied on a
  snapshot round-trip that, combined with the incremental renderer, could leave
  stale rows.
- **Composer chevron renders when hidden.** The "hide the rest" rule
  `#composer :not(.composer-toggle)` was also hiding the chevron `<svg>`
  (a child of the pill), leaving a hollow oval and no rotation. Added
  `:not(.composer-toggle svg)` so the icon stays visible and the 0°→180° rotate
  animates.

Verified: 19/19 unit tests; `cargo build` clean; `node --check` clean. Live —
start a 4-agent pass, click Stop → server logs `next-turn pass aborted by stop`
and `turning` clears; the Stop button is enabled while `turning`. Headless
unit tests: hidden chevron is `display:block`, 16×16, at the bottom (not a
hollow oval); a populated chat re-renders to 0 rows + empty floor after a reset
state; the self-heal rebuild does **not** loop (rebuilds 1→1, not cascading).

## [0.7.4] — Context panel: model window size + compaction trigger

**Goal:** surface the active model's context-window size and make the
compaction trigger (the "% of the window at which a councillor privately
compacts") visible and adjustable from the right rail — both read from and
written to the running server, no restart.

- **Right-rail "Context" section.** Shows the **model window** (token count,
  auto-detected from the model's `/slots` or a manual override) and a
  **Compact at** slider (50–95%, default 75%). A status line spells out the
  concrete threshold ("Auto-detected 237,056 tokens. 75% = 177,792 tokens per
  councillor"). A **Override (tokens)** input sets a manual window size; blank =
  auto-detect.
- **Runtime-mutable knobs.** `Config.compaction_trigger` and `ctx_override`
  were frozen fields; they're now `AtomicU64` (fraction × 1000 / token count)
  with `trigger()`/`set_trigger()` and `ctx_override()`/`set_ctx_override()`
  accessors, so the UI can hot-tune them on the shared `Arc<Config>` without a
  lock. `LlmClient::set_override()` clears the cached `/slots` probe when the
  override is removed so auto-detection resumes immediately.
- **`POST /api/config`** gains `compaction_trigger?` (fraction 0.05–0.99) and
  `ctx_override?` (tokens, `0` = clear). Applied outside the state lock, then
  broadcast so every client's panel updates. `GET /api/state`'s `context` block
  already carried `size` + `trigger`; it now reflects the live values.

Verified: 19/19 unit tests; `cargo build` clean; live — set trigger 0.6 +
override 100 000 → `/api/state` reports `size 100000, trigger 0.6`; clear
override → back to the auto-detected 237 056; trigger persists across calls.
Headless render of the panel: auto path "237,056 tokens / 75% = 177,792 tokens
per councillor", override path "100,000 tokens / 60% = 60,000 tokens per
councillor".

## [0.7.3] — Configurable LLM provider (endpoint / key / model) + HTTPS

**Goal:** let a user point the council at their *own* LLM provider (OpenAI,
Hugging Face, a remote proxy, …) instead of only the local `localhost:8020`
llama.cpp — with an API key — from the UI, no restart.

- **Runtime-configurable provider.** The LLM endpoint, API key, and model id
  are now a hot-swappable `LlmProvider` behind an `arc_swap::ArcSwap` in
  `Config`. `LlmClient::chat` / `health` / `context_size` read the *current*
  provider per call, and `chat` sends `Authorization: Bearer <key>` when a key
  is set. The old frozen `Config.llm_url` / `llm_base` / `model` fields are
  gone; `LLM_API_KEY` is a new optional env var.
- **`POST /api/llm-config`** `{url?, api_key?, model?}` — updates the
  in-memory provider (immediate effect) and returns the post-change health
  probe (`up`/`url`/`model`/`models`). In-memory only — persistence moved to a
  frontend cookie in 0.7.9 (the server never writes to disk). The key is
  **never** returned to the client: `GET /api/state` and `GET /api/llm` expose
  `url`/`model`/`has_key`, never the key itself. `GET /api/llm` also reports
  the active `model`.
- **HTTPS support (option B).** `reqwest` now builds with
  `rustls-tls-webpki-roots` (pure-Rust cert store), so `https://` providers
  work. This pulls `ring` (C) into the crate graph, so the **Containerfile**
  build stage installs `musl-dev gcc make`, and the runtime image moves from
  `FROM scratch` to **`gcr.io/distroless/static:nonroot`** (the binary is no
  longer a single self-contained file — it links the C crypto lib). Image
  grows ~2.4 MB → ~7.4 MB. The local `http://` default is unchanged and needs
  no key.
- **Right-rail "LLM provider" panel.** Endpoint (text), API key (**password**
  field, autocomplete off), and model fields, plus **Test** (probe without
  persisting) and **Save** (persist) buttons. Pre-filled from the active
  provider on load; the status line shows connected/unreachable + the model.
  Enter in any field saves. The top-bar LLM badge now shows the active model id
  (not just the first advertised one).
- **On a real HTTPS provider**, the container inherits the system CA store, so
  standard certificates verify out of the box. (Self-signed / custom-CA
  endpoints would need the cert in the image's trust store — not wired, since
  distroless ships the system roots.)
- **Model field no longer pre-filled.** The Model input stays blank on load so
  its `local-model` placeholder shows (consistent with the API-key field
  showing "leave blank for no key"). It is only filled if the active provider
  runs a non-default model.
- **Composer-hide bugs fixed.** Two real bugs surfaced in 0.7.2: (1) the hidden
  composer had `order: -1`, which in the flex *column* moved it to the **top**
  of the chat — that was the "tiny oval at the top"; removed so the pill stays
  on the bottom strip where the down-chevron was. (2) the "hide the rest" rule
  `#composer :not(.composer-toggle)` also matched the chevron `<svg>` (a
  child of the pill), hiding the icon so the pill rendered as a hollow oval
  *and* the rotate transition had nothing to animate — a `display:none`
  element can't transition. Added `:not(.composer-toggle svg)` so the icon
  stays visible and the 0° → 180° rotation animates between the two states.
- **Councillor swatch follows identity, not slot.** The left-rail colour swatch
  was drawn from a frontend `agentColor(slot)` palette, while each named agent
  carries a server-assigned `a.color` (used for its chat name). On removal,
  `reindex_agents` renumbers surviving agents' slots, so a survivor's `slot`
  changes and `agentColor(slot)` gave it a *different* swatch even though its
  true `a.color` (and name) were unchanged — e.g. delete the 3rd of 4 and the
  4th councillor visibly changed colour. The swatch now uses `a.color`, falling
  back to `agentColor(slot)` only for not-yet-named agents (whose identity
  hasn't been drawn), so a councillor keeps its colour through reindexing and
  the rail matches the chat name colour. Verified E2E: a live 4-agent pass,
  delete the middle agent, the survivor kept both name and colour.
- **"Left" tag now appears without a refresh.** When a councillor left, the
  server correctly rewrote their `slot-N` messages to `gone-N`, but the
  frontend's `renderNewMessages` is *incremental* — it only appends rows with
  `seq > lastSeq` and never re-evaluates rows already in the DOM. So the
  departed councillor's older messages kept rendering as "live" until something
  forced a full re-render (a page refresh, or the voices toggle) — hence "I
  refreshed and now both show left." `renderNewMessages` now self-heals: after
  appending, it checks whether any existing row's speaker status (live vs gone)
  has drifted from current state and, if so, rebuilds the whole chat so the
  " · left" tag, name, and colour update in place. Normal streaming keeps every
  row's status unchanged → no rebuild (no thrash). Verified with a headless
  harness: remove two of four councillors → both "left" tags appear in place
  (1 rebuild each), and a new live message adds 0 rebuilds.

Verified: 19/19 unit tests; image rebuilt (distroless, 7.4 MB); local LLM still
`up` with no key; `POST /api/llm-config` rejects non-http(s) URLs, saves, and
clears a key; the key is confirmed absent from `/api/state` and `/api/llm`;
provider hot-swaps (incl. a no-key→keyed→no-key cycle) don't break a live turn.
TLS stack confirmed linked in the release build via `cargo tree` (rustls
0.23.46 / ring 0.17.14 / webpki-roots 1.0.12).

## [0.7.2] — UI round: voice-toggle fixes, both rails collapsible, name casing

**Goal:** six reported UI rough edges — the voices toggle talked over
itself, the right rail was uncollapsible, and councillor names were
lowercase. All frontend except the name casing (Rust).

- **Voices toggle re-flush fixed.** The same message was being spoken
  multiple times: snapshots arrive from *both* SSE and the poll fallback,
  and each one re-triggered the auto-play of the "newest" reply. A `_spoke`
  set now tracks which message ids have already been flushed, and
  `autoPlayLast()` is a no-op for a repeat. The toggle-ON path (voice the
  most recent reply) goes through the same guard, so re-enabling mid-pass
  can no longer double-speak either.
- **Voices OFF silences immediately.** New `stopAudio()` pauses the shared
  `<audio>` and clears every `.playing` button. Called from the toggle-
  OFF branch and from the "TTS worker went away" recovery path.
- **"Collapse / expand the bench" button.** The topbar had *two* buttons
  with `id="railToggle"` — `getElementById` returned the first one (the
  mobile ☰), so the second listener was attached to the wrong element and
  the visible button did nothing. Removed the duplicate: the single ☰
  hamburger now does both jobs (collapse on desktop, open the overlay on
  mobile).
- **Right rail collapsible like the left.** New ▥ button at the far right
  of the topbar toggles `rr-collapsed` (persisted, like the left rail).
  On ≤820px the right rail becomes a right-side slide-in overlay with the
  same scrim/Esc behaviour as the left (previously it was `display:none`
  and unreachable on mobile).
- **Councillor names capitalised.** `parse_name()` (Rust) uppercases the
  first letter of the stored name; uniqueness still checks lowercase, so
  collision detection is unaffected. `clean_reply()`'s label-strip is now
  case-insensitive so an LLM echoing "oscar:" is still stripped from a
  reply stored under "Oscar".
- **Chat name colour = councillor colour.** The fallback `agentColor(slot)`
  palette was removed; chat names, avatars and thinking-row avatars now use
  `agent.color` (the colour drawn at naming), so the same councillor is the
  same colour in the left rail and in the chat. (Pre-existing for live
  agents, but now consistent for placeholder rows too, which derive from
  the server's slot palette.)
- **Trimmed the rail prose.** Dropped the redundant hints: `(visible to
  agents)` on Title/Topic, the common-prompt explainer, the voices pacing
  line, the "Leave blank to stay anonymous" line (the "You" section head
  and `Your name` label were redundant together — now just `Name` under
  `You`), and the long Save/Load hint (now "Export or import a transcript
  (JSON).", matching the button titles).
- **Shuffle button beside Topic.** A 🔀-style SVG icon (muted, accent on
  hover) sits to the right of the Topic label. It posts to a new
  `POST /api/roll-topic`, which makes one serial LLM call (blocking thread,
  `max_tokens=80`, `temperature=0.9`) to invent a fresh, specific topic and
  a short council title, parses the `TITLE:` / `TOPIC:` lines, saves both,
  and broadcasts. The button disables while in flight and shows
  "Inventing a topic…" in the status line; on success `refresh()` fills
  both inputs. Title falls back to the first four words of the topic if the
  LLM omits it.
- **Right rail: tidier + resizable.** The first right-rail section head was
  the redundant `You` (above a `Name` label) — it's now just `Name` with the
  input beneath it. The right rail is now resizable like the left: a `#rrResize`
  handle on its left edge drags the width (200–480px, persisted as
  `council-rrw`, `--rr-w` CSS var), mirroring the left rail's `#railResize`.
- **Bottom rail (composer): resizable + hideable.** A `#composerResize`
  handle on the composer's top edge drags its height (60–300px, persisted as
  `council-compw`, `--composer-h`). A "Hide input" pill (chevron-down, left of
  the textarea) collapses the composer to a 40px strip holding only a
  "Show input" pill (chevron-up) so the human can drop out of the conversation
  and focus on the chat; clicking it restores the full composer and refocuses
  the input. Hidden state persists (`council-comp-hidden`). The handle stays
  visible in the hidden state too, so the height is still adjustable.
- **Councillors list scrolls instead of pushing the section out.** The
  Councillors section is now `flex: 1` (grows to fill the rail) and its
  `#agentList` body scrolls (`overflow-y: auto`, `min-height: 0`), so a
  12-deep council scrolls inside the section rather than stretching the rail
  and making the section disappear off the bottom.
- **Remove is two-step in-place, no blocking `confirm()`.** The `−` button no
  longer pops a browser `confirm()` (which, once the user chose "don't ask
  again", made the button a silent no-op). First click *arms* the chip — the
  button turns into a pulsing red `✓` and the row highlights, with a title
  explaining "click again to remove; their past messages stay, but they stop
  speaking." A second click on the same chip within 2.5s performs the
  removal; clicking anywhere else (or waiting) disarms. The armed state is
  kept per-slot in a module var and restored across snapshot re-renders, so a
  busy SSE stream can't lose a pending confirm.
- **Composer toggle: identical icons + bottom pill + animated chevron.** The
  right-rail toggle now uses the same ☰ hamburger as the left (was ▥). The
  "Hide input" pill lost its text label (icon-only, smaller). When hidden, the
  pill sits on the thin **bottom** bar in the same spot as the down-chevron
  (it is the first child of `#composer`, which already sits at the bottom of
  the DOM — no `order` trick needed; an earlier `order: -1` had pushed the
  pill to the *top* of the chat, see 0.7.3). The chevron is a single
  `<svg class="chev">` that **rotates** 0° → 180° (down → up) via a CSS
  `transform` transition, so the JS no longer swaps innerHTML — it just
  toggles the wrapper class + updates the title/aria-label. The title is
  re-synced on load if the hidden state was persisted.

Verified: `cargo test --release` (19/19, incl. new casing tests), image
rebuilt, live `/api/next-turn` produced capitalised names (Oscar/Piper/
Quentin) with per-agent colours; audio toggle logic verified by a 7-case
node harness (re-flush guard, toggle off/On, new-message play); full-page
HTML + JS extracted from the served app and sanity-checked (single
`railToggle`, `railToggleR` present, `stopAudio`/`_spoke` wiring).

## [0.7.1] — TTS becomes a self-contained Rust service (`council-tts`)

**Goal:** TTS was a Python sidecar (`tts_worker.py`) that reached into a
sibling checkout at runtime — the app was *not* self-contained, and it leaked
machine-specific paths into the repo. Re-implement the TTS path as a Rust-owned
service, same voices, same quality, CPU, no sibling-checkout reach.

- **`council-tts/`** (new) — a Rust **axum** service exposing the same contract
  the app already spoke (`GET /health`, `GET /voices`, `POST /tts → 24 kHz
  mono WAV`). The Rust front-end owns the API, the voice list, the readiness
  state, the model-load lifecycle, and the container. The one part that isn't
  Rust is the inference graph itself (Mimi + flow-matching LM + SEA-Net, ~2,500
  lines of pure PyTorch, no Rust port) — that runs the **MIT pocket-tts engine**
  as a warm CPU-only backend process, isolated behind the service.
- **Self-contained:** the model (368 MB, without-voice-cloning) + the 26 voice
  embeddings are **bundled into the image** (`council-tts/bundle_models.py`
  copies them from the local HF cache at build time). The service never reads
  from any other checkout at run time.
- **Wiring:** `run.sh` now starts the `council-tts` **container** (not a Python
  process); `council` points `TTS_WORKER_URL` at it over the known localhost
  API. `tts_worker.py` is removed.
- **Cleaned up:** all path/venv/sidecar (`tts_worker.py`) references stripped
  from the code + docs. The `council` image
  stays a static musl binary on `FROM scratch`; TTS is a separate image.

Verified: `council-tts` built, model + 26 voices bundled, `POST /tts` returns a
valid 24 kHz mono WAV (~4 s of speech for a test sentence), `/health` reports
`ready:true`, CPU-only (~5× realtime on 24 cores).

**Known limitation / future work (not implemented):** the *synthesis* itself
(the pocket-tts inference graph — text conditioner + flow-matching LM + Mimi
decoder/SEA-Net vocoder, ~2,000 lines of tensor math) still runs in the
Python/torch backend the Rust service drives. Rust owns the whole service
surface, but not the model math. A **pure-Rust port of the inference graph**
(load the existing safetensors, re-implement the forward pass in Rust) is a
documented future improvement: it would make `council-tts` a fully-Rust binary
(no torch/Python in the image) and may buy CPU speedups, but it is a multi-day
effort whose hard part is bit-close fidelity (flow-matching ODE sampling + the
SEA-Net vocoder are where subtle drift becomes audible), so it needs an A/B
validation harness against the torch reference WAVs at each stage. See
`council-tts/README.md` ("Future work") and the TASK.md follow-up. A
Kokoro/`any-tts` engine via the `TtsEngine` trait is a related future path
(once the in-repo StyleTTS2 model is trained).

## [0.7.0] — Chamber redesign: a room with an identity, not a chat client

**Goal:** the UI read as "the default agent chat" — one any model could have
produced. Keep the function, give it a point of view. (Inspired in part by
`Leonxlnx/taste-skill`'s anti-slop rules: no purple, one filled accent, real
type pairing, quiet micro-interactions.)

**The identity** (dark is the default grade; light is warm paper):
- **Ground:** warm charcoal (`#14110d`) with a candlelit radial gradient
  from the top — the room is lit from above, never a flat fill.
- **Type:** Fraunces (serif display) for the wordmark, the rail's Title
  field, and the empty-floor invitation; IBM Plex Sans for body; IBM Plex
  Mono for meta (timestamps, badge, percentages). Web fonts via Google with
  system fallbacks (Georgia / system-sans / ui-monospace) — offline it
  degrades to a still-coherent stack.
- **Colour:** one filled accent — brass (`#d9a441`) — reserved for the
  primary action (Start, Send) and the user's own name; cool blue only for
  focus rings and the link-ish. Agent palette untouched (it's identity, not
  theme). No violet anywhere.
- **Bubbles:** asymmetric corners (3px on the avatar side, 12px elsewhere)
  so each speaker reads as "pointed at" its avatar; user's bubble is a
  darker warm tint with the corner reversed.
- **Rail:** tracked-caps section heads (the bench's labels), the title
  field set large in the serif, chips with rounded-square swatches.
- **Detail:** per-message timestamps (HH:MM), an empty-floor invitation
  ("The floor is open" + how to start), a hairline divider before the
  secondary controls, focus-visible rings on every control, branded
  selection, custom thin scrollbars, button press = `scale(0.96)` on a
  spring-ish curve.

**Layout:**
- **Heading above the buttons is gone** in the sense of a dead label — the
  wordmark *is* the heading: "✦ Council" large in the serif, with a
  small-caps subtitle "a chamber for many minds" beside it; the controls
  sit on the same line, grouped (session | divider | toggles | LLM badge).
- **Collapsible left rail:** on desktop the bench stays (each section
  collapses as before); on mobile (≤820px) it becomes a slide-in overlay
  with a scrim — ☰ in the topbar opens it, scrim/Esc closes it. The chat
  keeps full width underneath.
- Chat and composer edges are now `clamp(16px, 6vw, 72px)` so the floor
  breathes on wide screens and stays tight on phones.

**Why not just more animation:** motion was already in (0.6.0's polish
items). The sameness was structural — system-sans everywhere, flat dark
grey, one generic accent, symmetric everything. This changes structure:
ground, type, colour role, and corner geometry.

**Verified** (no vision model this session — verified by computed-style
probe, not eyeball): Fraunces/Plex load and apply (h1 25px/700 Fraunces,
body Plex Sans, badge Plex Mono), brass primary `rgb(217,164,65)` with
ink `rgb(26,21,13)`, bubble `3px 12px 12px`, gradient ground + topbar both
computed, light theme coherent (paper `#f2ede3`, deeper brass `#9c6d14`),
no horizontal scroll at 780px (rail overlays). **Needs a human eyeball**
before this is called done — screenshots at `/tmp/council_new_dark.png`.

## [0.6.0] — SSE live updates (replaces fast polling), run.sh signal fix

**Goal:** the browser used to learn about changes by hammering `GET
/api/state` (1.2s while a turn was in flight). Replace that with a proper
Server-Sent Events stream so updates are push, instant, and cheap.

**What changed and why:**
- **`GET /api/stream` (SSE).** The server now holds a
  `tokio::sync::broadcast` channel (capacity 1024) on `Ctx`. Every state-change
  point — config save, user-message add/edit/delete, start, stop, next-turn
  (begin + end), reset, voices toggle, each agent turn, every compaction, and
  every error — calls `broadcast_locked()` **while still holding the state
  lock**, so each pushed snapshot is coherent. The stream endpoint sends the
  initial snapshot on connect (baseline probe, subscribe in the same
  critical section so no broadcast is lost), then one full snapshot per
  broadcast, with a 15s `: ping` keep-alive. A lagging receiver is dropped;
  the browser's `EventSource` auto-reconnects and resyncs from a fresh
  baseline.
- **Broadcast is I/O-free by contract.** `broadcast_locked` builds its
  snapshot against `LlmClient::last_context_size()` (the cached last probe
  result), never a fresh llama.cpp `/slots` round-trip — a probe under the
  state lock would wedge the worker. `PublicState` gained a `Deserialize`
  derive so the stream can round-trip the pushed JSON safely.
- **Frontend: stream primary, poll fallback.** `EventSource('/api/stream')`
  drives `applyState()`; the `/api/state` poll drops to 5s busy / 15s idle and
  keeps two jobs: self-heal a dropped stream, and drive the "who's speaking"
  pending-slot inference (least-recently-heard, a heuristic the server can't
  know). Also: the councillor rail chips animate only when *newly added*
  (the rail is rebuilt every snapshot; before, every chip replayed its
  entrance animation each cycle and flashed).
- **run.sh: the Ctrl-C teardown bug.** The INT/TERM trap ran `docker rm -f`
  and `pkill -9 -f tts_worker.py` *synchronously inside the trap* — so a
  sibling `run.sh` starting (or stopping) at that moment had its child killed
  too (the pkill pattern matched any cmdline containing the string). Now: the
  trap only sets a flag, teardown runs once after the foreground wait, the TTS
  worker is killed by the tracked PID (never a pattern), and the container is
  removed only if this run started it — except under explicit `--restart` /
  `--stop`, which force-kill our own ports (a `STOP_FORCE` flag, not an env
  leak). `WORKER_PID` / `CONTAINER_STARTED` / `STOP_FORCE` are initialized up
  front (the `set -u` unbound-variable crash on `--restart` is gone).

**Verification:** 19/19 unit tests. Live: two concurrent stream listeners both
received the initial snapshot + all three fired broadcasts (config, two user
messages) within ~100ms, ping keep-alive observed; a full next-turn pass
(3 agents named + replied) pushed every turn individually and `turning`
cleared. Screenshots at 1400×900 and 390×844: layout clean, stream wired.

## [0.5.0] — round-robin alphabet names, light/dark mode, UI polish

**Goal:** make councillor names unique *by construction*, add a light/dark
toggle to the top bar, and lift the UI off its default look.

**What changed and why:**
- **Round-robin alphabet names.** The LLM used to invent a name freely and we
  de-duplicated collisions with "Name 2". Now the server draws a random start
  letter per session (`name_start`, redrawn on reset) and each agent's name
  must start on the NEXT letter of the alphabet in round-robin: start `Z` →
  `A` → `B` → … → `Z` → `A` …, so a 28-agent council reads
  `zelda, althea, boris, …, zayne, alice, bob`. The identity LLM call is told
  the letter and the existing same-letter names ("don't use any of these") and
  is asked for a common human first name on that letter. The result is
  validated server-side (one word, on-letter, not taken); one retry on letter
  violation, then a numbered fallback (`a2`, `b3`, …) that is unique by
  construction — so **names can never repeat**, no matter how many agents.
  New `src/names.rs` holds the letter math (random start, `letter_for`,
  `starts_with_letter`); `identity.rs` owns the prompt + validation.
- **Light / dark mode.** A 🌙/☀️ toggle in the top bar. The whole stylesheet is
  token-driven (CSS custom properties on `:root[data-theme=…]`), so both
  themes share one layout; the choice persists in `localStorage` and is applied
  pre-paint (no flash). Warm neutral palettes — no pure `#000`/`#fff`.
- **UI polish (parity drift accepted).** Custom cubic-bezier easing everywhere
  (no default `ease`), a subtle slide-up entrance for new messages and agent
  chips, hover/active/press feedback on every button, focus rings on the
  composer, branded selection colour, and soft shadows. The councillor rail
  hint now explains the letter-draw. All motion respects `prefers-reduced-motion`
  semantics (short, transform/opacity only).

**Verification:** 19/19 unit tests (incl. new letter-math + name-validation
tests). Live: pass 1 named `clara, dana, elara` (C, D, E); after reset the new
start letter produced `theo, uri, vera` (T, U, V) — the round-robin and redraw
both confirmed. Screenshots at 1400 and 390 in both themes: no overflow,
toggle present, both themes legible.

## [0.3.3] — voice pacing, keep departed agents' messages, your name, Canadian English

**Goal:** let voices pace the conversation, keep a departed councillor's words in
the record (without misattributing them), let the human pick a name, and default
the council to Canadian English.

**What changed and why:**
- **Voice pacing (the headline feature).** "Voices on" is now a real
  **server-side setting** (`state["voices_on"]`, set via `POST /api/voices
  {on:bool}`), not just a browser toggle. When it's on and the council is
  running, after each agent's reply the worker **synthesizes that reply's audio
  (so it's ready to play) and pauses for its length** before the next agent
  speaks — the conversation no longer runs ahead of what you're hearing. The
  browser **auto-plays** each agent message as it arrives when voices are on.
  With voices off, speed is unchanged. Pacing sleeps in 0.2s slices so Stop
  interrupts promptly. New helpers: `_synthesize_wav()`, `_wav_duration()`,
  `_pace_to_voice()`.
- **Departed agents keep their messages (and stay correctly attributed).**
  Before, removing a middle agent renumbered the agents below it into the freed
  slot, which **relabelled the removed agent's old messages as the new
  occupant's** (confirmed: removing "Silas 2" made his line appear as *Kael's*).
  Now `_remove_slot()` re-tags the removed agent's messages to a stable
  `gone-<origslot>` marker *before* reindexing. They stay in the chat under their
  own name with a neutral "· left" avatar, render as `[Name]` in the LLM
  transcript, and are ignored by `/api/tts` and round-robin (they don't start
  with `slot-`). Adding agents mid-conversation still works.
- **Your name.** A "You → Your name" field in the rail (`state["user_name"]`).
  When set, agents see your lines as `[YourName] …` in their context (so they
  can address you by name) and the chat labels them with that name. The
  **profile icon stays "You"** — that's a deliberate nicety.
- **Canadian English** added to the default common prompt ("…Write in Canadian
  English.") so every agent uses it.

**Verification (this session):** `_wav_duration` parsed a WAV to exactly 1.000s
and `_pace_to_voice` slept exactly the audio length (unit-tested against a
stubbed synth). Removal re-tagging confirmed live: removing the middle agent
re-tagged its message to `gone-1` and left the slot for the survivor, with no
misattribution. Transcript confirmed the user's name for the human and
`[Name]` for a departed agent. Frontend DOM confirmed: your message shows the
user's name + "You" avatar; a departed agent shows "Name · left" + neutral
initials avatar.

## [0.3.2] — web port 8131, fix missing councillor names, per-agent remove

**Goal:** put the councillor count controls where they belong (in the
Councillors box, with per-agent removal), fix the bug where names never
appeared in the left rail, and move the web app to port 8131.

**What changed and why:**
- **Fixed the "names don't show in the left rail" bug.** `renderAgents()`
  created each chip's `swatch` and `name` `<span>` but **never appended them
  to the chip** — only the context bar was added, so the rail showed empty
  chips. Added `chip.append(swatch, nameEl)`. (The chat messages always showed
  names because that path was correct; only the rail was affected.)
- **Per-agent removal.** The `Agent −/+` control in the top bar is gone. Now
  there's a `+` in the **Councillors** rail head (adds one), and a `−` button
  on **each** councillor row (removes *that* specific agent). Backend:
  `/api/config` accepts `{remove_slot: N}`; new `_remove_slot()` drops that
  agent and reindexes the rest to dense slots (messages + hidden compactions
  follow the remap). Refactored the count logic into `_add_agents` /
  `_reindex_agents` helpers shared by both paths. A guard refuses to drop
  below one agent (the frontend also disables the button).
- **Port 8093 → 8131** (web app). The TTS worker stays on 8094 — those are two
  separate processes (see note below), so only the app's port changed.

**Bugs found in-build:** the refactor accidentally left a
`@app.route("/api/config")` decorator above the `_add_agents` helper, so Flask
registered *two* rules for `/api/config` and the first (the helper) shadowed the
real handler — every config POST 500'd with a confusing
`_add_agents() missing 1 required positional argument`. Removed the stray
decorator.

**Note — why two ports (8131 + 8094):** the council app (in the container)
and the TTS worker (pocket-tts on the host) are **two separate processes**.
You only ever talk to **8131** (the UI); **8094** is internal plumbing the
app uses to synthesize voices. Keeping them apart means the heavy TTS stack
never loads into the lightweight app image.

## [0.3.1] — `run.sh` startup helper, worker model preload, 24 kHz confirmed

**Goal:** one convenient command to start/stop the whole stack (worker +
container) with a clean Ctrl-C teardown, and make the first voice click
instant instead of paying the 20-50s model load on demand.

**What changed and why:**
- **`run.sh`** (new) — starts the TTS worker + council container and blocks in
  the foreground until Ctrl-C, which tears both down (`trap INT TERM`). Flags:
  `--restart` (stop everything first), `--rebuild` (rebuild the image first),
  `--stop` (just stop and exit), `--help`. Reuses what's already running.
- **`tts_worker.py`** — preload the pocket-tts model in a background thread at
  startup (`_preload()`). Without it the model loaded lazily on the *first*
  synth request, so the first voice click in the UI blocked 20-50s; now the
  first click is instant and `/health`'s `ready` field reflects a real state.
- **`run.sh`** — fixed a respawn race: it now distinguishes *socket listening*
  from *model ready*, so it never spawns a duplicate worker on an already-bound
  port (the dup would crash with `Address already in use`).

**Empirically confirmed (this session):** pocket-tts synthesizes at **24 kHz
native**. The worker calls the raw `PocketTTSBackend.synthesize()`, which
returns 24 kHz audio; the resample-to-16 kHz only happens in the higher-level
`tts.TTS` facade, which we deliberately bypass. So `_to_wav(sample_rate=24000)`
is correct and load-bearing — a comment now documents that. Verified by reading
a synthesized WAV header (24000 Hz) and a spectral roll-off check (100% of
energy below the true 12 kHz Nyquist — a 16 kHz signal mislabeled 24 kHz would
roll off ~8 kHz).

**Verification:** full round-trip through the app — `/api/tts/<id>.wav` for two
agents (giovanni, juergen) → HTTP 200, valid 24 kHz mono WAVs, distinct spectral
centroids (2085 vs 2203 Hz). Avatars + unique voices + name de-dup all confirmed.

## [0.3.0] — speaking voices + math-formula avatars

**Goal:** give each councillor a distinct voice (TTS, toggleable) and a
distinct visual identity (a small math-rendered icon), both chosen once at
identity time and fixed for the whole conversation — "you get to choose who
you are inside, not what you look or sound like."

**What changed and why:**
- **`tts_worker.py`** (new) — a tiny stdlib-HTTP sidecar wrapping pocket-tts
  (26 built-in voices, 368M model, CPU-only). `POST /tts {text, voice} → WAV`.
  Runs on the host in a dedicated venv (not in the council image). The app
  spawns it as a subprocess or talks to one already running; it never touches
  the GPU (pocket-tts loads on CPU).
- **`app.py`**:
  - Identity call now also returns an avatar: a math `FORMULA` (expression in
    `X`/`Y`) + a `COLOR`. One-time, fixed; the agent is never told about it.
  - `_assign_voice()` — random voice, unique via a mask; when agents > voices
    the mask clears and the list recycles. Fixed for the conversation.
  - `render_avatar()` — matplotlib (Agg) renders the formula to a 128px PNG:
    a luminance field tinted by the color, on a dark background. Served at
    `/api/avatar/<slot>.png` (falls back to a 1×1 transparent PNG → the
    frontend's colored-initial circle if matplotlib is absent or the formula
    fails).
  - `/api/tts/<msg_id>.wav` — synthesizes an agent message via the worker
    (the user's own messages are not TTS'd). `/api/voices` reports availability.
- **`templates/index.html`** — avatars replace the colored-initial circle in
  the chat; a **🔊 voices** toggle in the top bar (default off) shows a
  per-message speaker button that plays the agent's voice. The toggle disables
  gracefully (and re-checks on focus) if the TTS worker isn't up.
- **`pyproject.toml` / `Containerfile`** — + numpy, matplotlib.

**Constraints honored:**
- Voices are **toggleable**; avatars are **not** (always shown).
- Each agent gets a **different** voice (masked, recycled once exhausted),
  assigned **once** and never changed.
- Avatars are **user-only** — the identity prompt and the agent's context never
  mention the formula, so agents don't see or reason about their "picture."
- Both are a **one-time** identity-time choice, held for the whole conversation.

**Decisions (noted for the record):**
- Avatars are rendered **server-side** (deterministic, no browser math; the LLM
  picks the formula for fun/identity, the app rasterizes it).
- TTS lives in a **sidecar process** so torch/pocket-tts never load into the
  lightweight Flask image; the worker is CPU-only so it can't steal the GPU
  from llama.cpp.
- The app **probes** the worker port rather than trusting a self-spawned PID,
  so a worker started on the host (the documented setup) works identically to
  one the app spawns.

**Bugs fixed in-build:** `abs` was shadowed by numpy's 1-arg `abs` in the avatar
eval namespace (broke `abs(X) - abs(Y)`), and the `#rrggbb` parse used
`np.int32("58", 16)` (2 args) instead of Python's `int(c, 16)` — both surfaced
as every avatar falling back to the 1×1 PNG.

## [0.2.0] — per-agent conversation compaction

**Goal:** let a council run indefinitely by summarizing each agent's own
memory when its prompt approaches 75% of the model's context window.

**What changed and why:**
- `app.py` — new "Context-window & compaction" section:
  - `context_size()` queries llama.cpp `GET /slots` for the live window
    (cached 60s); `$COMPACTION_CONTEXT` overrides it (testing), 32768 fallback.
  - `prompt_tokens()` / `needs_compaction()` — cheap char-count trigger at
    75% (+ a reply budget), checked **after** a turn finishes (never mid-response).
  - `_run_compaction()` — one LLM call per agent, from **that agent's own
    perspective** (its replies weighted over others'). Stores one hidden
    summary per agent; replaces any prior one.
  - `transcript_for_agent()` now injects the agent's summary and **drops all
    messages at/before its cutoff** — the pre-cutoff transcript is never sent.
  - `llm_chat()` now serial under `_llm_lock` (one request at a time) so all
    calls reuse a warm shared KV cache — the user's key perf constraint.
  - Hooked `maybe_compact()` into both the worker loop and the next-turn pass.
  - `_public()` exposes only a per-agent `ctx_frac` + `compacted` flag and a
    `context` block — **summaries are never sent to the frontend**.
  - Config agent-count changes remap/clean compactions; Reset clears them.
- `templates/index.html` — per-agent context meter (turns yellow ≥75%, red
  ≥90%) + a "compact" badge; status line announces when compaction fires.

**Constraints honored (from the user):**
- Compaction is hidden from the user; it does **not** replace identity
  (name/stance live in the system prompt, untouched); only **one** summary per
  agent; 75% is a **trigger**, not a hard cutoff (mid-response turns finish
  first); all agents compact "at the same time" but **serially**.

**Bug fixed in-build:** the model sometimes emitted the recap as a raw
```` ```json ```` block (no `<analysis>`), so the first regex kept the wrapper.
Now strips fences + `<analysis>` up front and parses the inner object.

## [0.1.0] — initial Council

**Goal:** a web app where N agents + the user discuss a topic in
round-robin, each agent self-naming with a hidden stance. Same llama.cpp
endpoint for all (one model on this box).

**Files:** `app.py`, `templates/index.html`, `pyproject.toml`,
`Containerfile`, `AGENTS.md`, `MEMORY.md`, `TASK.md`, `README.md`.

**Approach:** single Flask process, in-memory state under one lock, one
worker thread for Start-mode round-robin. Frontend polls `/api/state`.
Identity is one short LLM call (name + stance) before an agent's first
turn; stance is stripped from `/api/state` so the user never sees it.

**Risks taken:**
- Relied on the Flask dev server (fine for a local single-user tool).
- Non-streaming LLM calls — a turn is a single 500-token response, no
  token-by-token render. Acceptable for a discussion tool.

**What changed and why:**
- `app.py` — all server logic: state, LLM wrapper, round-robin worker,
  and 10 `/api/*` routes. LLM calls deliberately happen outside the state
  lock so a slow turn never blocks the polling frontend.
- `templates/index.html` — the entire UI in one file: editable title /
  topic / common prompt, agent-count stepper (1–12), Start / Stop / Next
  turn / Reset, chat pane with editable user bubbles (agent bubbles are
  read-only), and a per-councillor chip list showing chosen names.
- `pyproject.toml` + `Containerfile` — uv-managed deps (flask, requests),
  python:3.12-slim image, port 8131.

**Bugs found and fixed during build:**
1. Worker thread spawned at import starved on the GIL → Start mode did
   nothing. Fix: spawn it from a `before_request` hook so it's born in the
   request-serving thread.
2. Round-robin filtered to *named* agents before picking, but naming only
   happens inside `agent_turn` → unnamed agents could never be named, so
   Start mode stalled. Fix: pick from all agents, tie-break by slot.
3. First-pass round-robin was non-deterministic (equal `last_turn` keys) →
   added explicit slot tie-break so the first pass is strictly 0,1,2,…

## [0.4.0] — Rust port: runtime parity verified (A–J)

**Goal:** confirm the Rust port (axum/tokio) behaves identically to the
stabilised Python build on every observable invariant in `PARITY.md`.

**What changed and why:**
- **Full parity pass A–J exercised over the live HTTP API** against llama.cpp
  (Qwen3.8-27B) + the local TTS sidecar. Confirmed: state shape & reset (A),
  config caps & defaults (B), agent add/remove/clamp (C), turn order/naming
  dedupe/409/400/start-stop (D), stance+formula confidentiality (E), departed-
  agent `gone-N` tagging (F), compaction trigger/hide/serial (G), TTS WAV
  24 kHz mono + 404 for user/gone (H), avatar PNGs named/unnamed/invalid with
  the safe parser (I), serial LLM + lock not held across calls (J).
- **Fixed a real parity bug (C3).** `num_agents` with a **negative** value
  wrapped: the port cast to `u32` *before* clamping, so `-3` → `4294967293` →
  clamped to the max (12) instead of Python's `max(1, …)` → 1. Now clamps in
  the `i64` domain first, then casts. Negative → 1, non-integers ignored,
  matches Python exactly. Regression test added (14 total).
- **Packaging complete.** The Python core (`app.py`, `pyproject.toml`) is
  gone; the app is now the Rust binary. `Containerfile` is a multi-stage
  build (rust:alpine → static musl → `FROM scratch`, ~2.4 MB image). The
  expensive registry fetch + dependency compile are cached with
  `RUN --mount=type=cache` mounts (keyed `council-registry` /
  `council-registry-git` / `council-target`), so the registry is fetched once
  and the ~134 deps compiled once; a source-only edit rebuilds in ~20s with no
  re-download. New `./build.sh` is a thin wrapper over `podman build`
  (`--no-cache` forces a full rebuild); `run.sh --rebuild` routes through it.
- **Dropped** `matplotlib`/`numpy`/`flask`/`requests` from the stack entirely
  (the avatar now renders with the `image` crate; only `tts_worker.py`
  remains Python, and it runs on the host, not in the image).

## [0.3.2] — Rust port: core complete (13/13 unit tests, clean build)

The Python core is now mirrored in Rust: axum 0.8 + tokio, `reqwest` blocking
for LLM/TTS calls, `image` for avatars, `time` for RFC3339. The avatar
math-formula evaluator was replaced with a **safe recursive-descent parser**
(the old Python `eval()` namespace-restriction is now structural: unknown
symbols are rejected at parse time, not by a restricted dict). All 13 unit
tests pass with zero warnings. See `src/` and `DESIGN.md`.
