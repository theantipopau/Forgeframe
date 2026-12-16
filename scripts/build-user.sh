#!/usr/bin/env bash
# Build the tiny M2A no_std user program and extract its flat binary at the
# fixed lower-half address 0x400000. The kernel embeds build/user/user.bin.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mkdir -p build/user
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --release --target x86_64-unknown-none
)
python scripts/flat_binary.py \
    --elf build/user-target/x86_64-unknown-none/release/forgeframe-user \
    --base 0x400000 \
    --out build/user/user.bin
