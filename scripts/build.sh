#!/usr/bin/env bash
# Build the Forgeframe kernel and the UEFI-bootable disk image.
#
#   scripts/build.sh          -> build/forgeframe.img       (normal image)
#   scripts/build.sh --test   -> build/forgeframe-test.img  (adds the QEMU test
#                                exit device support; never use on hardware)
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

IMAGE="build/forgeframe.img"
FEATURES=()
if [[ "${1:-}" == "--test" ]]; then
    IMAGE="build/forgeframe-test.img"
    FEATURES=(--features qemu-test-exit)
elif [[ -n "${1:-}" ]]; then
    echo "usage: $0 [--test]" >&2
    exit 2
fi

missing=0
for path in kernel/Cargo.toml boot/limine.conf; do
    if [[ ! -f "$path" ]]; then
        echo "error: missing $path" >&2
        missing=1
    fi
done
LIMINE="tools/limine-binary/limine-binary/BOOTX64.EFI"
if [[ ! -f "$LIMINE" ]]; then
    echo "error: missing $LIMINE" >&2
    echo "       run scripts/fetch-deps.sh" >&2
    missing=1
fi
if [[ $missing -ne 0 ]]; then
    exit 2
fi

echo "== cargo build (x86_64-unknown-none, release) =="
(
    cd kernel
    cargo build --release --target x86_64-unknown-none "${FEATURES[@]}"
)

KERNEL="kernel/target/x86_64-unknown-none/release/forgeframe-kernel"
if [[ ! -f "$KERNEL" ]]; then
    echo "error: kernel binary not produced at $KERNEL" >&2
    exit 1
fi

echo "== disk image =="
mkdir -p build
python scripts/mkimage.py \
    --output "$IMAGE" \
    --kernel "$KERNEL" \
    --limine "$LIMINE" \
    --config boot/limine.conf

echo ""
echo "image: $IMAGE"
echo "boot:  scripts/run.sh $([[ "$IMAGE" == *-test.img ]] && echo '(test image)' || true)"
