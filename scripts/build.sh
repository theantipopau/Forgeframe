#!/usr/bin/env bash
# Build the Forgeframe kernel and the UEFI-bootable disk image.
#
#   scripts/build.sh                    -> build/forgeframe.img
#   scripts/build.sh --test             -> build/forgeframe-test.img
#   scripts/build.sh --exception pf     -> build/forgeframe-test-pf.img
#   scripts/build.sh --exception gp     -> build/forgeframe-test-gp.img
#   scripts/build.sh --exception df     -> build/forgeframe-test-df.img
#   scripts/build.sh --exception rsp    -> build/forgeframe-test-rsp.img
#   scripts/build.sh --exception rodata -> build/forgeframe-test-rodata.img
#   scripts/build.sh --exception exec   -> build/forgeframe-test-exec.img
#   scripts/build.sh --exception guard  -> build/forgeframe-test-guard.img
#   scripts/build.sh --exception hhdm   -> build/forgeframe-test-hhdm.img
#   scripts/build.sh --frame            -> build/forgeframe-test-frame.img
#
# Test images add the QEMU test exit device and are never for hardware. An
# exception image compiles one fault-injection test: M1A (pf, gp, df, rsp) or
# M1C (rodata, exec, guard, hhdm). A frame image compiles the Milestone 1B allocator
# fixture and real-map gate.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

IMAGE="build/forgeframe.img"
FEATURES=()
TEST=0
EXCEPTION=""
FRAME=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --test) TEST=1 ;;
        --frame) FRAME=1 ;;
        --exception)
            EXCEPTION="${2:-}"
            if [[ -z "$EXCEPTION" ]]; then
                echo "usage: $0 [--test] [--frame] [--exception pf|gp|df|rsp|rodata|exec|guard|hhdm]" >&2
                exit 2
            fi
            shift
            ;;
        *)
            echo "usage: $0 [--test] [--frame] [--exception pf|gp|df|rsp|rodata|exec|guard|hhdm]" >&2
            exit 2
            ;;
    esac
    shift
done

if [[ $FRAME -eq 1 && -n "$EXCEPTION" ]]; then
    echo "error: --frame and --exception cannot be combined" >&2
    exit 2
fi

if [[ -n "$EXCEPTION" ]]; then
    case "$EXCEPTION" in
        pf|gp|df|rsp)
            FEATURES=(--features "qemu-test-exit,m1a-$EXCEPTION-test")
            ;;
        rodata|exec|guard|hhdm)
            FEATURES=(--features "qemu-test-exit,m1c-$EXCEPTION-test")
            ;;
        *)
            echo "error: --exception takes pf, gp, df, rsp, rodata, exec, guard, or hhdm (got '$EXCEPTION')" >&2
            exit 2
            ;;
    esac
    TEST=1
    IMAGE="build/forgeframe-test-$EXCEPTION.img"
elif [[ $FRAME -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-frame.img"
    FEATURES=(--features qemu-test-exit,m1b-frame-test)
elif [[ $TEST -eq 1 ]]; then
    IMAGE="build/forgeframe-test.img"
    FEATURES=(--features qemu-test-exit)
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
echo "boot:  scripts/run.sh $([[ "$IMAGE" == *-test*.img ]] && echo '(test image)' || true)"
