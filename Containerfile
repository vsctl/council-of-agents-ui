# Council — multi-stage build: compile a static musl binary, then ship it in
# an image as small as `FROM scratch` allows (the binary + no root fs).
#
# CACHING
# -------
# The expensive work is the crate registry and compiling ~134 dependency
# crates. We keep that out of the image layers entirely with BuildKit-style
# cache mounts: each `RUN --mount=type=cache` persists its target dir across
# builds (keyed by `id`), so the registry is fetched ONCE and the deps
# compiled ONCE. A later build recompiles only `council` (~20s, offline).
#   - id=council-registry  → the crate registry (+ git index)
#   - id=council-target    → the compiled target dir
# The crate graph is mostly pure Rust, but `reqwest` with TLS pulls in `ring`
# (a C crate) for the rustls provider, so the musl build needs a C toolchain:
# `musl-dev` (libc headers) + `gcc`/`make`. Everything else stays static.
FROM rust:1-alpine3.20 AS build
# musl-dev/gcc/make: the C toolchain `ring` (pulled by reqwest/rustls) needs.
# font-dejavu / font-liberation: the UI's typefaces. Pulled as *packages* (signed,
# versioned, reproducible) and baked into the binary at compile time by build.rs
# (include_bytes!), so the runtime image stays a single static file with no font
# files on disk and NO runtime network fetch (no Google Fonts). Rebuild on a fresh
# host re-pulls these packages from the alpine CDN — no host-specific state.
RUN apk add --no-cache musl-dev gcc make font-dejavu font-liberation
WORKDIR /src
# Sparse (HTTPS) registry: no git, faster, plain dir tree. Point the target
# dir at the cache mount so cargo's artifacts land where we expect them.
ENV CARGO_REGISTRIES_CRATES_IO_PROTOCOL=sparse
ENV CARGO_TARGET_DIR=/target

# Manifest first so the dependency-fetch layer is cache-stable: it only
# re-runs when Cargo.lock actually changes. The registry `type=cache` mount
# means a warm build never re-downloads. (Add `--offline` to these two
# commands to build on a network-less box once the cache is seeded.)
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=cache,id=council-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=council-registry-git,target=/usr/local/cargo/git \
    cargo fetch

# Source last, so an edit to one line recompiles only `council`.
COPY build.rs ./
COPY src/ src/
COPY templates/ templates/
RUN --mount=type=cache,id=council-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=council-registry-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=council-target,target=/target \
    cargo build --release --target x86_64-unknown-linux-musl \
    && strip /target/x86_64-unknown-linux-musl/release/council \
    && mkdir -p /out \
    && cp /target/x86_64-unknown-linux-musl/release/council /out/council

# Runtime: `distroless/static` — a minimal image with no shell or package
# manager, but with the glibc/musl runtime bits and CA plumbing a TLS-enabled
# static binary expects. (We moved off `FROM scratch` because reqwest/rustls
# links `ring`, a C crypto lib, so the binary is no longer a single self-
# contained file.) TTS lives in the separate `council-tts` image (Rust service
# + pocket-tts), reached over a local port (TTS_WORKER_URL), not here.
FROM gcr.io/distroless/static:nonroot
COPY --from=build /out/council /council
EXPOSE 8131
ENV PORT=8131
ENTRYPOINT ["/council"]
