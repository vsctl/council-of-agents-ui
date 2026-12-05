#!/usr/bin/env bash
# build.sh — build the council image.
#
# The Containerfile does the caching via `RUN --mount=type=cache` mounts
# (registry + compiled target persist across builds, keyed by `id`). So the
# registry is fetched once and the ~134 deps are compiled once; a source-only
# edit rebuilds in ~20s with no download. Nothing here to manage — a plain
# `podman build` is all that's needed.
#
#   ./build.sh                 # build (cold on first run, warm after)
#   ./build.sh --no-cache      # force a full rebuild (skip layer cache)
set -uo pipefail
cd "$(dirname "$0")"

IMAGE="${IMAGE:-council}"
NO_CACHE=0
for arg in "$@"; do
  case "$arg" in
    --no-cache) NO_CACHE=1 ;;
    -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,2\}//'; exit 0 ;;
    *) echo "unknown option: $arg (try --help)"; exit 2 ;;
  esac
done

log() { printf '\033[1;36m[build]\033[0m %s\n' "$*"; }
err() { printf '\033[1;31m[build]\033[0m %s\n' "$*" >&2; }

if [ "$NO_CACHE" = 1 ]; then
  log "building image '${IMAGE}' (--no-cache)"
  podman build --no-cache -t "$IMAGE" -f Containerfile . || { err "build failed"; exit 1; }
else
  log "building image '${IMAGE}' (cached: registry + target persist via --mount=type=cache)"
  podman build -t "$IMAGE" -f Containerfile . || { err "build failed"; exit 1; }
fi
log "done → image '${IMAGE}'"
