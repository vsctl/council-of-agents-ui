# council-tts

The Council's self-contained text-to-speech service. A **Rust** service (axum
front-end) that drives the MIT **pocket-tts** engine on **CPU**, with the
model + 26 voice embeddings bundled into the image so this service never
reaches into any other checkout.

## What's Rust, what's not

- **Rust:** the whole service surface — the axum HTTP layer (`/health`,
  `/voices`, `POST /tts`), the voice list, the readiness state, the model-load
  lifecycle, WAV handling, and the container.
- **Not Rust (isolated backend):** the inference graph itself — Mimi decoder +
  flow-matching LM + SEA-Net vocoder (~2,500 lines of pure PyTorch, no Rust
  port). We run the MIT-licensed pocket-tts engine as a warm, CPU-only backend
  process and talk to it over a localhost port.

## API (the contract `council` calls)

| Method + path | Purpose |
|---|---|
| `GET /health` | `{"up":true,"voices":26,"ready":<bool>}` |
| `GET /voices` | `{"voices":["alba",...]}` |
| `POST /tts` | `{"text":"...","voice":"alba"}` → 24 kHz mono WAV |

`ready` flips when the model is loaded (preload runs at startup). `council`
points `TTS_WORKER_URL` at this service.

## Building

The image needs the model + voices under `council-tts/models/`:

```
# bundle the weights (one-time, from the local HF cache)
python3 council-tts/bundle_models.py    # copies model + 26 embeddings into models/
# build
cd council-tts && podman build -t council-tts -f Containerfile .
# run (CPU-only)
podman run -d --name council-tts --network=host -p 8094:8094 council-tts
curl -s localhost:8094/health
```

The weights are ~370 MB (209 MB model + 159 MB of 26 voice embeddings + tokenizer)
and are **not** committed to git (see `.gitignore`).

## Env

- `PORT` — service port (default 8094)
- `TTS_MODELS_DIR` — where the model + voices live (default `models/`, `/app/models` in the image)
- `TTS_NUM_THREADS` — backend CPU thread cap (default 4)
- `TTS_PY` — python interpreter for the backend (default `python3`)

## Future work (not implemented)

The **service** is Rust, but the **synthesis** (the pocket-tts inference graph —
text conditioner + flow-matching LM + Mimi decoder/SEA-Net vocoder, ~2,000 lines
of tensor math) still runs in a Python/torch backend process the Rust service
drives. That's the one non-Rust piece.

A **pure-Rust port of the inference graph** is a documented future
improvement. It would make this a fully-Rust binary (no torch/Python in the
image) and may buy CPU speedups. Scope + caveats:

- **What to port:** the text conditioner (sentencepiece tokenization +
  embedding prep), the flow-matching LM (autoregressive ODE/flow sampling,
  RoPE), and the Mimi decoder (SEA-Net vocoder + projected transformer). The
  Mimi *encoder* only runs to encode the voice prompt once per voice.
- **Weights:** load the existing `model.safetensors` + `embeddings/*.safetensors`
  (a small safetensors reader is all that's needed — no retraining).
- **The hard part is fidelity, not line count.** Flow-matching ODE sampling and
  the SEA-Net vocoder are exactly where subtle numeric drift becomes *audible*
  artifacts. So the port needs an **A/B harness**: at each stage, compare the
  Rust output WAV against the torch reference (same text, same voice) and track
  the divergence before moving on.
- **Effort:** multi-day, not hours. Build it incrementally (conditioner → flow
  LM → Mimi decoder), committing stage-by-stage so fidelity is tracked.

A related future path is a **Kokoro/`any-tts` engine** exposed through the
`TtsEngine` trait in the main app — a neat fit once the in-repo StyleTTS2 model
is trained.
