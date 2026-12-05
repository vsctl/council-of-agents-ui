#!/usr/bin/env bash
# Council — start / stop / restart helper.
#
# Starts two containers and keeps them alive until you press Ctrl-C:
#   1. council-tts (Rust service + pocket-tts, port 8094) — the 🔊 speaking voices
#   2. council     (the app, port 8131)                  — the actual web UI
#
# council-tts is self-contained (bundles the model + 26 voices in the image);
# it never reaches into any other checkout. council points TTS_WORKER_URL at it.
#
# Usage:
#   ./run.sh              # start both (reuses what's already running)
#   ./run.sh --rebuild    # rebuild both images first, then start
#   ./run.sh --restart    # stop both, then start fresh
#   ./run.sh --stop       # stop both and exit
#   ./run.sh --oneshot    # bring both up, health-check, then exit (containers
#                         #   keep running; for automation / non-interactive use)
#
# Ctrl-C stops everything and returns to your shell (plain ./run.sh only).

set -u
cd "$(dirname "$0")"

IMAGE="council"
TTS_IMAGE="council-tts"
APP_PORT=8131
TTS_PORT=8094
WORKER_LOG="${WORKER_LOG:-/tmp/council_tts.log}"

REBUILD=0
RESTART=0
STOP_ONLY=0
ONESHOT=0
for arg in "$@"; do
  case "$arg" in
    --rebuild) REBUILD=1 ;;
    --restart) RESTART=1 ;;
    --stop)    STOP_ONLY=1 ;;
    # --oneshot: bring the containers up, health-check, then EXIT (no foreground
    # wait). The containers keep running (they're detached `-d`). Use when you
    # want the end state without a shell blocked on Ctrl-C (e.g. automation, or
    # an agent that must not hold the call open). Plain `./run.sh` (no flag) is
    # the interactive path: it stays up in the shell and Ctrl-C stops both.
    --oneshot) ONESHOT=1 ;;
    -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,2\}//'; exit 0 ;;
    *) echo "unknown option: $arg (try --help)"; exit 2 ;;
  esac
done

log()  { printf '\033[1;36m[council]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[council]\033[0m %s\n' "$*"; }
err()  { printf '\033[1;31m[council]\033[0m %s\n' "$*"; }

container_up()   { docker ps --filter "name=council"     --format '{{.Names}}' 2>/dev/null | grep -qx council; }
tts_container_up() { docker ps --filter "name=council-tts" --format '{{.Names}}' 2>/dev/null | grep -qx council-tts; }

# The TTS socket binds the instant the service starts, but the model load
# (pocket-tts, ~1-5 s warm) finishes later and flips "ready":true.
tts_listening() { curl -s --max-time 2 "http://127.0.0.1:${TTS_PORT}/health" >/dev/null 2>&1; }
tts_up()        { curl -s --max-time 2 "http://127.0.0.1:${TTS_PORT}/health" 2>/dev/null | grep -q '"ready":true'; }

CONTAINER_STARTED=""
TTS_STARTED=""

stop_tts_container() {
  if [ -n "$TTS_STARTED" ]; then
    docker rm -f council-tts 2>/dev/null
    TTS_STARTED=""
  elif [ -n "$STOP_FORCE" ]; then
    docker rm -f council-tts 2>/dev/null
  fi
}

stop_container() {
  if [ -n "$CONTAINER_STARTED" ]; then
    docker rm -f council 2>/dev/null
    CONTAINER_STARTED=""
  elif [ -n "$STOP_FORCE" ]; then
    docker rm -f council 2>/dev/null
  fi
}

stop_all() {
  stop_container
  stop_tts_container
  log "stopped (council + council-tts)"
}

# ── --stop / --restart: force-kill our own containers even from prior runs ──
if [ "$STOP_ONLY" = 1 ] || [ "$RESTART" = 1 ]; then
  STOP_FORCE=1
fi

if [ "$STOP_ONLY" = 1 ]; then
  stop_all
  exit 0
fi

if [ "$RESTART" = 1 ]; then
  log "restarting — stopping council + council-tts"
  stop_all
fi

# ── --rebuild: build both images (council via build.sh; council-tts via its own) ──
if [ "$REBUILD" = 1 ]; then
  log "rebuilding '${IMAGE}' (cached cargo build)"
  if ! ./build.sh; then
    err "council build failed"
    exit 1
  fi
  log "rebuilding '${TTS_IMAGE}' (Rust service + pocket-tts)"
  if ! (cd council-tts && podman build -t "$TTS_IMAGE" -f Containerfile .); then
    err "council-tts build failed"
    exit 1
  fi
  # a rebuild invalidates the running containers
  STOP_FORCE=1 stop_container
  STOP_FORCE=1 stop_tts_container
fi

# ── Start council-tts (the TTS service container) ──
if tts_container_up; then
  log "council-tts already running on :${TTS_PORT}"
  TTS_STARTED=1
else
  log "starting council-tts → :${TTS_PORT}"
  docker run -d --name council-tts --network=host \
    -p "${TTS_PORT}:${TTS_PORT}" \
    "$TTS_IMAGE" > /dev/null 2>&1 || { err "failed to start council-tts"; exit 1; }
  TTS_STARTED=1
fi

# Wait for the model to load (the socket binds first, "ready":true flips later).
for _ in $(seq 1 180); do
  tts_up && break
  sleep 0.5
done
if tts_up; then
  log "council-tts is up (voices ready)"
else
  warn "voices not ready yet (model still loading) — check: docker logs council-tts"
fi

# ── Start the council app container ──
if container_up; then
  log "council container already running on :${APP_PORT}"
else
  log "starting council container → :${APP_PORT}"
  # --network=host makes the container share the host's network namespace, so
  # 127.0.0.1:8020 from inside *is* the host's llama.cpp — no gateway hop. The
  # old default (host.docker.internal:8020 → bridge gateway IP) broke whenever
  # the host's default route changed (e.g. wifi down), so dial loopback directly.
  # Override LLM_URL to point elsewhere if llama.cpp runs on a different host.
  docker run -d --name council --network=host \
    -e LLM_URL="http://127.0.0.1:8020/v1/chat/completions" \
    -p "${APP_PORT}:${APP_PORT}" \
    "$IMAGE" >/dev/null 2>&1 || { err "failed to start container"; exit 1; }
  CONTAINER_STARTED=1
fi

# ── Health check ──
sleep 2
echo
if curl -s --max-time 5 "http://127.0.0.1:${APP_PORT}/api/llm" 2>/dev/null | grep -q '"up":true'; then
  log "✓ LLM reachable"
else
  warn "LLM not reachable yet (is llama.cpp running on :8020?)"
fi
if tts_up; then
  log "✓ voices available"
else
  warn "voices unavailable (council-tts down) — the 🔊 toggle will be disabled"
fi

log ""
log "Council is running →  http://localhost:${APP_PORT}/"

# --oneshot: containers are up + health-checked; exit and leave them running.
# (They were started detached with `-d`, so nothing here keeps them alive.)
if [ "$ONESHOT" = 1 ]; then
  log "--oneshot: leaving containers running; exiting."
  exit 0
fi

log "Press Ctrl-C to stop council + council-tts."

# ── Wait in the foreground; Ctrl-C triggers a clean shutdown ──
shutting_down=0
trap 'shutting_down=1' INT TERM
while container_up && [ "$shutting_down" = 0 ]; do
  sleep 2
done
stop_container
stop_tts_container
[ "$shutting_down" = 0 ] && log "containers stopped."
