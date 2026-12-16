#!/usr/bin/env bash
# Milestone 0 acceptance test:
#   1. build the test image (kernel + bootloader + filesystem),
#   2. boot it in QEMU/OVMF and require the kernel markers plus a clean exit,
#   3. run the same boot again with one marker that can never appear and
#      require the harness to FAIL. The second run must still show a real boot,
#      so the failure proves the marker check works, not that the VM was dead.
set -uo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TIMEOUT="${TIMEOUT:-120}"
IMAGE="build/forgeframe-test.img"
mkdir -p build/logs

./scripts/build.sh --test
if [[ $? -ne 0 ]]; then
    echo "BUILD: FAIL"
    exit 1
fi

EXPECT=(
    --expect "FORGEFRAME: BOOT BEGIN"
    --expect "FORGEFRAME: kernel entry"
    --expect "FORGEFRAME: limine base revision 6 requested, honoured"
    --expect "FORGEFRAME: memmap entries="
    --expect "FORGEFRAME: memmap usable="
    --expect "FORGEFRAME: BOOT COMPLETE"
)

echo ""
echo "== positive control: real boot must pass =="
python scripts/smoke_test.py \
    "${EXPECT[@]}" \
    --image "$IMAGE" \
    --log build/logs/smoke.log \
    --timeout "$TIMEOUT"
POSITIVE=$?

if [[ $POSITIVE -ne 0 ]]; then
    echo ""
    echo "BUILD: PASS"
    echo "POSITIVE CONTROL: FAIL (see build/logs/smoke.log)"
    echo "SMOKE TEST: FAIL"
    exit 1
fi

echo ""
echo "== negative control: absent marker must fail =="
python scripts/smoke_test.py \
    "${EXPECT[@]}" \
    --expect "FORGEFRAME: NEGATIVE CONTROL MARKER THAT CANNOT APPEAR" \
    --image "$IMAGE" \
    --log build/logs/negative-control.log \
    --timeout "$TIMEOUT"
NEGATIVE=$?

echo ""
if [[ $NEGATIVE -eq 0 ]]; then
    echo "NEGATIVE CONTROL: FAIL (harness accepted a boot with a missing marker)"
    exit 1
fi

if ! grep -q "FORGEFRAME: BOOT COMPLETE" build/logs/negative-control.log; then
    echo "NEGATIVE CONTROL: INVALID (the boot never reached the kernel, so the"
    echo "                          failure did not test the marker check)"
    exit 1
fi

echo "NEGATIVE CONTROL: PASS (harness rejected the missing marker, and the"
echo "                        same log shows a real boot to BOOT COMPLETE)"
echo ""
echo "SMOKE TEST: PASS"
