#!/usr/bin/env bash
# Launch the Forgeframe image in QEMU.
#
#   scripts/run.sh                 open a QEMU window
#   scripts/run.sh --headless      no window; serial output goes to this terminal
#   scripts/run.sh --headless path/to/image.img
#
# Delete build/ovmf-vars.fd to reset the VM's NVRAM to the pinned template.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

QEMU="${QEMU:-tools/qemu/qemu-system-x86_64.exe}"
OVMF_CODE="${OVMF_CODE:-tools/ovmf/code.fd}"
OVMF_VARS_TEMPLATE="${OVMF_VARS:-tools/ovmf/vars.fd}"
IMAGE="build/forgeframe.img"
HEADLESS=0

for arg in "$@"; do
    case "$arg" in
        --headless) HEADLESS=1 ;;
        -h|--help)
            sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        -*)
            echo "usage: $0 [--headless] [image]" >&2
            exit 2
            ;;
        *) IMAGE="$arg" ;;
    esac
done

if [[ ! -f "$QEMU" ]]; then
    echo "error: QEMU not found at $QEMU (run scripts/fetch-deps.sh)" >&2
    exit 2
fi
if [[ ! -f "$OVMF_CODE" || ! -f "$OVMF_VARS_TEMPLATE" ]]; then
    echo "error: OVMF not found ($OVMF_CODE, $OVMF_VARS_TEMPLATE)" >&2
    echo "       run scripts/fetch-deps.sh" >&2
    exit 2
fi
if [[ ! -f "$IMAGE" ]]; then
    echo "error: image not found at $IMAGE (run scripts/build.sh)" >&2
    exit 2
fi

mkdir -p build
if [[ ! -f build/ovmf-vars.fd ]]; then
    python -c "import sys; sys.path.insert(0, 'scripts'); import ovmf; print('nvram created:', ovmf.prepare_vars('$OVMF_VARS_TEMPLATE', 'build/ovmf-vars.fd'), 'bytes')"
fi

ACCEL="${ACCEL:-tcg}"
DISPLAY_ARGS=()
if [[ $HEADLESS -eq 1 ]]; then
    DISPLAY_ARGS=(-display none)
    echo "booting $IMAGE (accel=$ACCEL, headless); press Ctrl+C to stop"
else
    echo "booting $IMAGE (accel=$ACCEL); close the window or press Ctrl+C to stop"
fi

exec "$QEMU" \
    "${DISPLAY_ARGS[@]}" \
    -machine "pc,accel=$ACCEL" \
    -m 256M \
    -smp 1 \
    -cpu "qemu64,+smep,+smap" \
    -drive "if=pflash,format=raw,readonly=on,file=$OVMF_CODE" \
    -drive "if=pflash,format=raw,file=build/ovmf-vars.fd" \
    -drive "file=$IMAGE,format=raw,media=disk,if=ide,index=0" \
    -serial mon:stdio \
    -monitor none \
    -no-reboot
