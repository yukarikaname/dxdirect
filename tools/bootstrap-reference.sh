#!/bin/sh
# Fetch pinned reference repositories into reference/ (gitignored).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
REF="$ROOT/reference"
mkdir -p "$REF"

fetch() {
  name=$1
  url=$2
  commit=$3
  dir="$REF/$name"
  if [ -d "$dir/.git" ]; then
    echo "exists: $dir ($(git -C "$dir" rev-parse --short HEAD 2>/dev/null || echo unknown))"
    return 0
  fi
  echo "fetch: $name @ $commit"
  mkdir -p "$dir"
  git -C "$dir" init -q
  git -C "$dir" remote add origin "$url"
  git -C "$dir" fetch --depth 1 origin "$commit"
  git -C "$dir" checkout -q FETCH_HEAD
  echo "ok: $dir ($(git -C "$dir" rev-parse --short HEAD))"
}

fetch native-dx12-linux https://github.com/GoblinFlash/Native-DX12-Linux.git b7b8f564b9ce8405e4c0883927984fbc4df0a914
