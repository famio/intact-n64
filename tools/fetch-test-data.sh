#!/bin/sh
# Downloads third-party test data into .test-data/, which is never committed.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DATA="$ROOT/.test-data"
KROM_N64_COMMIT=7085543e4a19d8c539fc9e0a4d2869e788b4ed4b

mkdir -p "$DATA"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# krom's (Peter Lemon's) tests of the N64's processors, only three folders of a large repository.
if [ ! -d "$DATA/n64/RDP" ]; then
  rm -rf "$DATA/n64"
  git -C "$work" init -q n64
  git -C "$work/n64" remote add origin https://github.com/PeterLemon/N64.git
  git -C "$work/n64" sparse-checkout set CPUTest RSPTest RDP
  git -C "$work/n64" fetch -q --depth 1 --filter=blob:none origin "$KROM_N64_COMMIT"
  git -C "$work/n64" checkout -q FETCH_HEAD
  rm -rf "$work/n64/.git"
  mv "$work/n64" "$DATA/n64"
fi
