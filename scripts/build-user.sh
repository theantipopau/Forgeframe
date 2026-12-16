#!/usr/bin/env bash
# Build the static, non-PIE ELF64 user programs and the malformed-ELF fixture
# pack. The kernel embeds build/user/hello.elf, build/user/user.elf and, for the
# M2B gate image, build/user/malformed.pack.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mkdir -p build/user
rm -f build/user/hello.elf build/user/user.elf build/user/m2c.elf build/user/malformed.pack
(
    cd user
    CARGO_TARGET_DIR=../build/user-target \
        cargo build --release --target x86_64-unknown-none --bins
)
cp build/user-target/x86_64-unknown-none/release/forgeframe-hello build/user/hello.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-user build/user/user.elf
cp build/user-target/x86_64-unknown-none/release/forgeframe-m2c build/user/m2c.elf
python scripts/m2b_fixtures.py \
    --base build/user/user.elf \
    --out-dir build/user/malformed \
    --pack build/user/malformed.pack
