# Council

A multi-agent chat app. N **councillors** (AI agents) and **you** discuss a
topic in the browser, round-robin.

Every councillor talks to the *same* llama.cpp endpoint, so they differ only
in **identity**: before its first turn each agent picks a *name* and a hidden
*principle* that shapes how it argues. You get named voices debating, each
with a bias you can peek at but never see in their prompts.

![Council — a council of agents debating](docs/council.png)

## What you can do

- **Join the chat** — send, edit, or delete your own messages.
- **Shape the room** — set the title, topic, and a common prompt (all shared
  by every agent).
- **Crew size** — add or remove councillors (1–12), mid-conversation.
- **▶ Start** — agents keep responding in round-robin until **■ Stop**.
- **Next turn** — exactly one full pass, each agent once.
- **🔊 Voices** — each councillor speaks its reply (needs the `council-tts`
  service up).
- **Reset** — wipe to a clean slate.

## Run it

You need an LLM endpoint (llama.cpp by default, at `localhost:8020`,
OpenAI-compatible `/v1/chat/completions`).

```bash
./run.sh                  # build + start the app and the TTS service
# open http://localhost:8131/   (Ctrl-C stops both)
```

`./run.sh --rebuild` rebuilds first, `./run.sh --stop` stops everything.

The whole thing is a single container (a static Rust binary). To build and run
it by hand:

```bash
./build.sh
docker run --rm -d --name council \
  --add-host=host.docker.internal:host-gateway \
  -p 8131:8131 council
```

No Docker? `cargo build --release` and run `./target/release/council`.

### Configuration

Everything is optional and has a sane default — set via env var or at runtime
in the right-hand panel of the UI:

| Var | Default | What it does |
|---|---|---|
| `LLM_URL` | `http://host.docker.internal:8020/v1/chat/completions` | the chat endpoint |
| `LLM_MODEL` | `local-model` | model id sent (llama.cpp ignores it) |
| `LLM_API_KEY` | *(none)* | bearer token for the endpoint |
| `MAX_AGENTS` | `12` | councillor ceiling |
| `PORT` | `8131` | web port |
| `TTS_WORKER_URL` | `http://127.0.0.1:8094` | where the TTS service listens |

## License

Apache License 2.0 — see [`LICENSE`](LICENSE). Ships no LLM weights; it talks
to whatever endpoint you configure.
