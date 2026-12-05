#!/usr/bin/env python3
"""Bundle the pocket-tts model + 26 voice embeddings into council-tts/models/.

Copies the *real* files (following the HF cache's symlinks) so the image is
self-contained and never reads from the host cache at run time. One-time, before
`podman build`. Idempotent: skips files already present.

Usage: python3 council-tts/bundle_models.py
"""
import os
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
DEST = HERE / "models"
REPO_NAME = "models--kyutai--pocket-tts-without-voice-cloning"


def find_snapshot_repo() -> Path | None:
    for base in (
        Path(os.environ.get("HF_HOME", "")) / "hub" if os.environ.get("HF_HOME") else None,
        Path.home() / ".cache/huggingface/hub",
    ):
        if base is None:
            continue
        cand = base / REPO_NAME
        if cand.exists():
            return cand
    return None


def main() -> int:
    repo = find_snapshot_repo()
    if repo is None:
        print(f"error: {REPO_NAME} not found in the HF cache.", file=sys.stderr)
        print("       (fetch kyutai/pocket-tts-without-voice-cloning into the cache first)", file=sys.stderr)
        return 1

    DEST.mkdir(parents=True, exist_ok=True)

    # The repo has snapshots/<rev>/languages/english/... — the model lives in one
    # snapshot, the 26 voice embeddings in another (different revisions). Gather
    # from ALL snapshots: model + tokenizer from the first that has them,
    # embeddings from any snapshot that has them.
    copied = 0
    skipped = 0
    snaps = sorted(repo.glob("snapshots/*/languages/english"))

    # model + tokenizer (first snapshot that has them)
    for snap in snaps:
        for name in ("model.safetensors", "tokenizer.model"):
            src = snap / name
            if src.exists():
                dest = DEST / name
                if dest.exists():
                    skipped += 1
                    continue
                shutil.copy2(src.resolve(), dest)
                copied += 1
                print(f"  + {dest.name}")

    # voice embeddings (any snapshot that has an embeddings/ dir)
    (DEST / "embeddings").mkdir(exist_ok=True)
    for snap in snaps:
        emb_dir = snap / "embeddings"
        if not emb_dir.exists():
            continue
        for e in sorted(emb_dir.iterdir()):
            if e.suffix != ".safetensors":
                continue
            dest = DEST / "embeddings" / e.name
            if dest.exists():
                skipped += 1
                continue
            shutil.copy2(e.resolve(), dest)
            copied += 1
            print(f"  + embeddings/{e.name}")

    if copied == 0 and skipped == 0:
        print("error: nothing copied — check the repo layout.", file=sys.stderr)
        return 1

    total = sum(p.stat().st_size for p in DEST.rglob("*") if p.is_file())
    print(f"\nbundled {copied} new, skipped {skipped} existing → {DEST} ({total/1e6:.0f} MB)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
