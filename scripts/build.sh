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
#   scripts/build.sh --timer            -> build/forgeframe-test-timer.img
#   scripts/build.sh --timer-masked     -> build/forgeframe-test-timer-masked.img
#   scripts/build.sh --x2apic           -> build/forgeframe-test-x2apic.img
#   scripts/build.sh --apic-timer       -> build/forgeframe-test-apic-timer.img
#   scripts/build.sh --apic-masked      -> build/forgeframe-test-apic-masked.img
#   scripts/build.sh --x2apic-timer     -> build/forgeframe-test-apic-x2apic.img
#   scripts/build.sh --stack-overflow   -> build/forgeframe-test-stack-overflow.img
#   scripts/build.sh --stack-load       -> build/forgeframe-test-stack-load.img
#   scripts/build.sh --heap             -> build/forgeframe-test-heap.img
#   scripts/build.sh --heap-irq-alloc   -> build/forgeframe-test-heap-irq-alloc.img
#   scripts/build.sh --heap-uaf         -> build/forgeframe-test-heap-uaf.img
#   scripts/build.sh --heap-oom-panic   -> build/forgeframe-test-heap-oom-panic.img
#   scripts/build.sh --m2a-gate         -> build/forgeframe-test-m2a-gate.img
#   scripts/build.sh --m2a-neg-user-bit -> build/forgeframe-test-m2a-neg-user-bit.img
#   scripts/build.sh --m2a-neg-kernel-user-bit -> build/forgeframe-test-m2a-neg-kernel-user-bit.img
#   scripts/build.sh --m2b-gate         -> build/forgeframe-test-m2b-gate.img
#   scripts/build.sh --m2c-gate         -> build/forgeframe-test-m2c-gate.img
#   scripts/build.sh --m3a-gate         -> build/forgeframe-test-m3a-gate.img
#   scripts/build.sh --m3b-gate         -> build/forgeframe-test-m3b-gate.img
#   scripts/build.sh --m3c-gate         -> build/forgeframe-test-m3c-gate.img
#   scripts/build.sh --m3d-gate         -> build/forgeframe-test-m3d-gate.img
#   scripts/build.sh --m3e-gate         -> build/forgeframe-test-m3e-gate.img
#   scripts/build.sh --desktop          -> build/forgeframe-desktop.img
#   scripts/build.sh --m4a-gate         -> build/forgeframe-test-m4a-gate.img
#   scripts/build.sh --m4a-crash        -> build/forgeframe-test-m4a-crash.img
#   scripts/build.sh --m4b-gate         -> build/forgeframe-test-m4b-gate.img
#   scripts/build.sh --m4d-gate         -> build/forgeframe-test-m4d-gate.img
#   scripts/build.sh --m4c-gate         -> build/forgeframe-test-m4c-gate.img
#   scripts/build.sh --m4e-gate         -> build/forgeframe-test-m4e-gate.img
#   scripts/build.sh --m4f-gate         -> build/forgeframe-test-m4f-gate.img
#   scripts/build.sh --m4f-stress       -> build/forgeframe-test-m4f-stress.img
#   scripts/build.sh --m5a-gate         -> build/forgeframe-test-m5a-gate.img
#   scripts/build.sh --m5b-gate         -> build/forgeframe-test-m5b-gate.img
#   scripts/build.sh --m5c-gate         -> build/forgeframe-test-m5c-gate.img
#   scripts/build.sh --m5p-gate         -> build/forgeframe-test-m5p-gate.img
#   scripts/build.sh --nvme-gate        -> build/forgeframe-test-nvme-gate.img
#   scripts/build.sh --ahci-gate        -> build/forgeframe-test-ahci-gate.img
#   scripts/build.sh --e1000-gate       -> build/forgeframe-test-e1000-gate.img
#   scripts/build.sh --m6-usb-gate      -> build/forgeframe-test-m6-usb-gate.img
#   scripts/build.sh --bootlog-gate     -> build/forgeframe-test-bootlog-gate.img
#   scripts/build.sh --serial-drop-test -> build/forgeframe-serial-drop.img
#
# Test images add the QEMU test exit device and are never for hardware. An
# exception image compiles one fault-injection test: M1A (pf, gp, df, rsp) or
# M1C (rodata, exec, guard, hhdm). A frame image compiles the Milestone 1B allocator
# fixture and real-map gate. A timer image compiles the M1D tick gate, or its
# IRQ0-masked negative control. A heap image compiles the M1G heap gate or one of
# its negative controls (interrupt-context allocation, poison use-after-free,
# out-of-memory panic). An M2A image compiles the isolated user-process gate or
# one of its address-space invariant negative controls. An M2B image compiles
# the static ELF64 loader gate: malformed-file refusal suite, all M2A cases from
# ELF, data/bss/stack and W^X isolation, zeroing fill/scan and no-leak checks.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

IMAGE="build/forgeframe.img"
FEATURES=()
TEST=0
EXCEPTION=""
FRAME=0
TIMER=0
TIMER_MASKED=0
X2APIC=0
APIC_TIMER=0
APIC_MASKED=0
X2APIC_TIMER=0
STACK_OVERFLOW=0
STACK_LOAD=0
HEAP=0
HEAP_IRQ_ALLOC=0
HEAP_UAF=0
HEAP_OOM_PANIC=0
M4F_STRESS=0
M5A_GATE=0
M5B_GATE=0
M5B2_GATE=0
M5C_GATE=0
M5P_GATE=0
NVME_GATE=0
AHCI_GATE=0
E1000_GATE=0
SERIAL_DROP=0
M2A_GATE=0
M2A_NEG_USER_BIT=0
M2A_NEG_KERNEL_USER_BIT=0
M2B_GATE=0
M2C_GATE=0
M3A_GATE=0
M3B_GATE=0
M3C_GATE=0
M3D_GATE=0
M3E_GATE=0
DESKTOP=0
DESKTOP_1080P=0
DESKTOP_1440P=0
M4_ENABLERS_GATE=0
M4A_GATE=0
M4A_CRASH=0
M4B_GATE=0
M4D_GATE=0
M4C_GATE=0
M4E_GATE=0
M4F_GATE=0
M6_USB_GATE=0
BOOTLOG_GATE=0
CONFIG="boot/limine.conf"
USAGE="usage: $0 [--test] [--frame] [--timer] [--timer-masked] [--x2apic] [--apic-timer] [--apic-masked] [--x2apic-timer] [--stack-overflow] [--stack-load] [--heap] [--heap-irq-alloc] [--heap-uaf] [--heap-oom-panic] [--m2a-gate] [--m2a-neg-user-bit] [--m2a-neg-kernel-user-bit] [--m2b-gate] [--m2c-gate] [--m3a-gate] [--m3b-gate] [--m3c-gate] [--m3d-gate] [--m3e-gate] [--desktop] [--desktop-1080p] [--desktop-1440p] [--m4a-gate] [--m4a-crash] [--m4b-gate] [--m4d-gate] [--m4c-gate] [--m4e-gate] [--m4f-gate] [--m4f-stress] [--m4v-enablers-gate] [--m5a-gate] [--m5b-gate] [--m5b2-gate] [--m5c-gate] [--m5p-gate] [--nvme-gate] [--ahci-gate] [--e1000-gate] [--m6-usb-gate] [--bootlog-gate] [--serial-drop-test] [--exception pf|gp|df|rsp|rodata|exec|guard|hhdm]"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --test) TEST=1 ;;
        --frame) FRAME=1 ;;
        --timer) TIMER=1 ;;
        --timer-masked) TIMER_MASKED=1 ;;
        --x2apic) X2APIC=1 ;;
        --apic-timer) APIC_TIMER=1 ;;
        --apic-masked) APIC_MASKED=1 ;;
        --x2apic-timer) X2APIC_TIMER=1 ;;
        --stack-overflow) STACK_OVERFLOW=1 ;;
        --stack-load) STACK_LOAD=1 ;;
        --heap) HEAP=1 ;;
        --heap-irq-alloc) HEAP_IRQ_ALLOC=1 ;;
        --heap-uaf) HEAP_UAF=1 ;;
        --heap-oom-panic) HEAP_OOM_PANIC=1 ;;
        --m2a-gate) M2A_GATE=1 ;;
        --m2a-neg-user-bit) M2A_NEG_USER_BIT=1 ;;
        --m2a-neg-kernel-user-bit) M2A_NEG_KERNEL_USER_BIT=1 ;;
        --m2b-gate) M2B_GATE=1 ;;
        --m2c-gate) M2C_GATE=1 ;;
        --m3a-gate) M3A_GATE=1 ;;
        --m3b-gate) M3B_GATE=1 ;;
        --m3c-gate) M3C_GATE=1 ;;
        --m3d-gate) M3D_GATE=1 ;;
        --m3e-gate) M3E_GATE=1 ;;
        --desktop) DESKTOP=1 ;;
        --desktop-1080p) DESKTOP_1080P=1 ;;
        --desktop-1440p) DESKTOP_1440P=1 ;;
        --m4v-enablers-gate) M4_ENABLERS_GATE=1 ;;
        --m4a-gate) M4A_GATE=1 ;;
        --m4a-crash) M4A_CRASH=1 ;;
        --m4b-gate) M4B_GATE=1 ;;
        --m4d-gate) M4D_GATE=1 ;;
        --m4c-gate) M4C_GATE=1 ;;
        --m4e-gate) M4E_GATE=1 ;;
        --m4f-gate) M4F_GATE=1 ;;
        --m4f-stress) M4F_STRESS=1 ;;
        --m5a-gate) M5A_GATE=1 ;;
        --m5b-gate) M5B_GATE=1 ;;
        --m5b2-gate) M5B2_GATE=1 ;;
        --m5c-gate) M5C_GATE=1 ;;
        --m5p-gate) M5P_GATE=1 ;;
        --nvme-gate) NVME_GATE=1 ;;
        --ahci-gate) AHCI_GATE=1 ;;
        --e1000-gate) E1000_GATE=1 ;;
        --m6-usb-gate) M6_USB_GATE=1 ;;
        --bootlog-gate) BOOTLOG_GATE=1 ;;
        --serial-drop-test) SERIAL_DROP=1 ;;
        --exception)
            EXCEPTION="${2:-}"
            if [[ -z "$EXCEPTION" ]]; then
                echo "$USAGE" >&2
                exit 2
            fi
            shift
            ;;
        *)
            echo "$USAGE" >&2
            exit 2
            ;;
    esac
    shift
done

SPECIAL=$((FRAME + TIMER + TIMER_MASKED + X2APIC + APIC_TIMER + APIC_MASKED + X2APIC_TIMER + STACK_OVERFLOW + STACK_LOAD + HEAP + HEAP_IRQ_ALLOC + HEAP_UAF + HEAP_OOM_PANIC + M2A_GATE + M2A_NEG_USER_BIT + M2A_NEG_KERNEL_USER_BIT + M2B_GATE + M2C_GATE + M3A_GATE + M3B_GATE + M3C_GATE + M3D_GATE + M3E_GATE + DESKTOP + DESKTOP_1080P + DESKTOP_1440P + M4_ENABLERS_GATE + M4A_GATE + M4A_CRASH + M4B_GATE + M4D_GATE + M4C_GATE + M4E_GATE + M4F_GATE + M4F_STRESS + M5A_GATE + M5B_GATE + M5B2_GATE + M5C_GATE + M5P_GATE + NVME_GATE + AHCI_GATE + E1000_GATE + M6_USB_GATE + BOOTLOG_GATE + SERIAL_DROP))
if [[ $SPECIAL -gt 1 || ( $SPECIAL -ge 1 && -n "$EXCEPTION" ) ]]; then
    echo "error: choose at most one of --frame, --timer, --timer-masked, --x2apic, --apic-timer, --apic-masked, --x2apic-timer, --stack-overflow, --stack-load, --heap, --heap-irq-alloc, --heap-uaf, --heap-oom-panic, --m2a-gate, --m2a-neg-user-bit, --m2a-neg-kernel-user-bit, --m2b-gate, --m2c-gate, --m3a-gate, --m3b-gate, --m3c-gate, --m3d-gate, --m3e-gate, --desktop, --desktop-1080p, --desktop-1440p, --m4v-enablers-gate, --m4a-gate, --m4a-crash, --m4b-gate, --m4d-gate, --m4c-gate, --m4e-gate, --m4f-gate, --m4f-stress, --serial-drop-test, --exception" >&2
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
elif [[ $TIMER -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-timer.img"
    FEATURES=(--features qemu-test-exit,m1d-timer-test)
elif [[ $TIMER_MASKED -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-timer-masked.img"
    FEATURES=(--features qemu-test-exit,m1d-masked-test)
elif [[ $X2APIC -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-x2apic.img"
    FEATURES=(--features qemu-test-exit,m1d-x2apic-test)
elif [[ $APIC_TIMER -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-apic-timer.img"
    FEATURES=(--features qemu-test-exit,m1e-timer-test)
elif [[ $APIC_MASKED -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-apic-masked.img"
    FEATURES=(--features qemu-test-exit,m1e-masked-test)
elif [[ $X2APIC_TIMER -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-apic-x2apic.img"
    FEATURES=(--features qemu-test-exit,m1e-x2apic-test)
elif [[ $STACK_OVERFLOW -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-stack-overflow.img"
    FEATURES=(--features qemu-test-exit,m1f-stack-overflow-test)
elif [[ $STACK_LOAD -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-stack-load.img"
    FEATURES=(--features qemu-test-exit,m1f-stack-load-test)
elif [[ $HEAP -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-heap.img"
    FEATURES=(--features qemu-test-exit,m1g-heap-test)
elif [[ $HEAP_IRQ_ALLOC -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-heap-irq-alloc.img"
    FEATURES=(--features qemu-test-exit,m1g-irq-alloc-test)
elif [[ $HEAP_UAF -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-heap-uaf.img"
    FEATURES=(--features qemu-test-exit,m1g-uaf-test)
elif [[ $HEAP_OOM_PANIC -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-heap-oom-panic.img"
    FEATURES=(--features qemu-test-exit,m1g-oom-panic-test)
elif [[ $M2A_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m2a-gate.img"
    FEATURES=(--features qemu-test-exit,m2a-gate-test)
elif [[ $M2A_NEG_USER_BIT -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m2a-neg-user-bit.img"
    FEATURES=(--features qemu-test-exit,m2a-neg-user-bit)
elif [[ $M2A_NEG_KERNEL_USER_BIT -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m2a-neg-kernel-user-bit.img"
    FEATURES=(--features qemu-test-exit,m2a-neg-kernel-user-bit)
elif [[ $M2B_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m2b-gate.img"
    FEATURES=(--features qemu-test-exit,m2b-gate-test)
elif [[ $M2C_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m2c-gate.img"
    FEATURES=(--features qemu-test-exit,m2c-gate-test)
elif [[ $M3A_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m3a-gate.img"
    FEATURES=(--features qemu-test-exit,m3a-gate-test)
elif [[ $M3B_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m3b-gate.img"
    FEATURES=(--features qemu-test-exit,m3b-gate-test)
elif [[ $M3C_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m3c-gate.img"
    FEATURES=(--features qemu-test-exit,m3c-gate-test)
elif [[ $M3D_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m3d-gate.img"
    FEATURES=(--features qemu-test-exit,m3d-gate-test)
elif [[ $M3E_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m3e-gate.img"
    FEATURES=(--features qemu-test-exit,m3e-gate-test)
elif [[ $DESKTOP -eq 1 ]]; then
    IMAGE="build/forgeframe-desktop.img"
    FEATURES=(--features m4a-desktop)
    CONFIG="boot/limine-desktop.conf"
elif [[ $DESKTOP_1080P -eq 1 ]]; then
    IMAGE="build/forgeframe-desktop-1080p.img"
    FEATURES=(--features m4a-desktop)
    CONFIG="boot/limine-1080p.conf"
elif [[ $DESKTOP_1440P -eq 1 ]]; then
    IMAGE="build/forgeframe-desktop-1440p.img"
    FEATURES=(--features m4a-desktop)
    CONFIG="boot/limine-1440p.conf"
elif [[ $M4_ENABLERS_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4v-enablers.img"
    FEATURES=(--features qemu-test-exit,framebuffer-console,m4-enablers-test)
    CONFIG="boot/limine-m4f.conf"
elif [[ $M4A_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4a-gate.img"
    FEATURES=(--features qemu-test-exit,m4a-gate-test)
elif [[ $M4A_CRASH -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4a-crash.img"
    FEATURES=(--features qemu-test-exit,m4a-crash-test)
elif [[ $M4B_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4b-gate.img"
    FEATURES=(--features qemu-test-exit,m4b-gate-test)
elif [[ $M4D_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4d-gate.img"
    FEATURES=(--features qemu-test-exit,m4d-gate-test)
elif [[ $M4C_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4c-gate.img"
    FEATURES=(--features qemu-test-exit,m4c-gate-test)
elif [[ $M4E_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4e-gate.img"
    FEATURES=(--features qemu-test-exit,m4e-gate-test)
elif [[ $M4F_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4f-gate.img"
    FEATURES=(--features qemu-test-exit,framebuffer-console,m4f-gate-test)
    CONFIG="boot/limine-m4f.conf"
elif [[ $M4F_STRESS -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m4f-stress.img"
    FEATURES=(--features qemu-test-exit,framebuffer-console,m4f-stress-test)
elif [[ $M6_USB_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m6-usb-gate.img"
    FEATURES=(--features qemu-test-exit,framebuffer-console,m6-usb-gate-test)
elif [[ $BOOTLOG_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-bootlog-gate.img"
    FEATURES=(--features qemu-test-exit,bootlog-gate-test)
    CONFIG="boot/limine-bootlog-gate.conf"
elif [[ $M5A_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m5a-gate.img"
    FEATURES=(--features qemu-test-exit,m5a-gate-test)
elif [[ $M5B_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m5b-gate.img"
    FEATURES=(--features qemu-test-exit,m5b-gate-test)
elif [[ $M5B2_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m5b2-gate.img"
    FEATURES=(--features qemu-test-exit,m5b2-gate-test)
elif [[ $M5C_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m5c-gate.img"
    FEATURES=(--features qemu-test-exit,m5c-gate-test)
elif [[ $M5P_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-m5p-gate.img"
    FEATURES=(--features qemu-test-exit,m5p-gate-test)
elif [[ $NVME_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-nvme-gate.img"
    FEATURES=(--features qemu-test-exit,nvme-gate-test)
elif [[ $AHCI_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-ahci-gate.img"
    FEATURES=(--features qemu-test-exit,ahci-gate-test)
elif [[ $E1000_GATE -eq 1 ]]; then
    TEST=1
    IMAGE="build/forgeframe-test-e1000-gate.img"
    FEATURES=(--features qemu-test-exit,e1000-gate-test)
elif [[ $SERIAL_DROP -eq 1 ]]; then
    IMAGE="build/forgeframe-serial-drop.img"
    FEATURES=(--features serial-drop-test)
elif [[ $TEST -eq 1 ]]; then
    IMAGE="build/forgeframe-test.img"
    FEATURES=(--features qemu-test-exit)
fi

missing=0
for path in kernel/Cargo.toml "$CONFIG"; do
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

echo "== console font asset (host-only Python standard library) =="
mkdir -p build/generated
if ! python scripts/font_asset.py --out build/generated/console_font.bin --manifest build/generated/console_font.txt; then
    echo "error: console font conversion failed" >&2
    exit 1
fi

echo "== UI font asset (host-only Pillow + fontTools) =="
if ! python scripts/ui_font_asset.py --out build/generated/ui_font.fffont --manifest build/generated/ui_font.txt --fixtures-dir fonts/ui/fixtures --specimen fonts/ui/specimen.png; then
    echo "error: UI font conversion failed" >&2
    exit 1
fi

echo "== boot logo asset (host-only Python standard library) =="
if ! python scripts/logo_asset.py --out build/generated/boot_logo.bin --manifest build/generated/boot_logo.txt; then
    echo "error: boot logo conversion failed" >&2
    exit 1
fi

echo "== user programs (static ELF64 ET_EXEC at 0x400000) =="
if ! ./scripts/build-user.sh; then
    echo "error: user program build failed" >&2
    exit 1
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
    --config "$CONFIG"

echo ""
echo "image: $IMAGE"
echo "boot:  scripts/run.sh $([[ "$IMAGE" == *-test*.img ]] && echo '(test image)' || true)"
