#!/usr/bin/env bash
# Checks out rust-anything, the first plugin to adapt, at a pinned commit.
set -euo pipefail

REPO=https://github.com/erkamyaman/rust-anything.git
COMMIT=47d5302d73c93391483101efcb39f47876e97264
DEST="$(cd "$(dirname "$0")/.." && pwd)/.reference/rust-anything"

if [ ! -d "$DEST/.git" ]; then
  git init -q "$DEST"
  git -C "$DEST" remote add origin "$REPO"
fi
if [ "$(git -C "$DEST" rev-parse -q --verify HEAD || true)" != "$COMMIT" ]; then
  git -C "$DEST" fetch -q --depth 1 origin "$COMMIT"
  git -C "$DEST" checkout -q --detach FETCH_HEAD
fi
echo "$DEST @ $(git -C "$DEST" rev-parse --short HEAD)"
