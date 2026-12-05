# Council

A multi-agent chat webapp. N **councillors** (AI agents) plus **you**
discuss a topic in round-robin order, in the browser.

Every councillor hits the *same* llama.cpp endpoint — this machine runs one
model at a time — so they differ only in **identity**. Before its first
turn, each agent picks its own *name* and a private *stance* (a hidden
lean, folded into its system prompt and never shown to you). The result is
named voices arguing, each with a bias you can't see — ego / id /
superego material.

## What you can do

- **Edit** the council's title, the topic, and the common system prompt —
  all three are visible to every agent's context.
- **Set the number of agents** (1–12) at any time.
- **Join the chat** — send your own messages, edit or delete them. Agent
  replies are read-only.
- **▶ Start** — agents respond in round-robin until you hit **■ Stop**.
- **Next turn** — one full pass, each agent speaks once.
- **Reset** — wipe all agents and the transcript (a clean slate).

## Run it

```bash
./build.sh                 # build the image (cached cargo build)
docker run --rm -d --name council \
  --add-host=host.docker.internal:host-gateway \
  -p 8131:8131 council
# open http://localhost:8131/
```

Or just `./run.sh` (starts the TTS worker + container; Ctrl-C stops both).
`./run.sh --rebuild` rebuilds first, `./run.sh --stop` stops everything.

The container expects llama.cpp on the host at `localhost:8020`
(OpenAI-compatible `/v1/chat/completions`). Override with `LLM_URL`,
`LLM_MODEL`, `MAX_AGENTS`, `TURN_TIMEOUT`, `PORT`, `COMPACTION_TRIGGER`.
The 🔊 voices toggle also needs the `council-tts` service up (see `./run.sh`).

Without Docker:

```bash
cargo build --release
LLM_URL=http://localhost:8020/v1/chat/completions ./target/release/council
```

## Layout

- `src/` — the Rust server (axum + tokio): state, LLM calls, the
  round-robin worker, the safe math-avatar parser, the JSON API.
- `templates/index.html` — the entire UI (vanilla JS, polls the API);
  embedded into the binary at build time (`build.rs`).
- `council-tts/` — the TTS service (Rust front-end + pocket-tts backend, own image).
- `Containerfile` — multi-stage: `rust:alpine` → static musl → `FROM scratch`.

See `AGENTS.md` for the architecture and gotchas, `MEMORY.md` for notes,
`PARITY.md` for the Python↔Rust parity test cases.

## License

Licensed under the **Apache License 2.0** (see [`LICENSE`](LICENSE)).

Third-party components (kept out of the Apache-licensed source, used at
build/run time):

- **Rust crates** (axum, tokio, reqwest, `image`, …) — all permissively
  licensed (MIT/Apache-2.0), pulled from crates.io at build time; see
  `Cargo.lock` for exact versions.
- **`council-tts` TTS engine** — the [pocket-tts](https://github.com/kyutai-labs/pocket-tts)
  library (MIT) plus its model weights + 26 voice embeddings
  ([`kyutai/pocket-tts-without-voice-cloning`](https://huggingface.co/kyutai/pocket-tts-without-voice-cloning),
  MIT). Bundled into the `council-tts` image at build time (not committed).
- **UI fonts** — [Fraunces](https://fonts.google.com/specimen/Fraunces) and
  [IBM Plex](https://fonts.google.com/specimen/IBM+Plex+Sans), loaded from
  Google Fonts at runtime (SIL Open Font License); the app falls back to system
  fonts if offline.
- **Base images** — `rust:alpine`, `gcr.io/distroless/static`, `python:slim`
  (their respective upstream licenses).

This repo ships **no** LLM weights: the `council` app talks to any LLM
endpoint you configure (local `llama.cpp` by default).
