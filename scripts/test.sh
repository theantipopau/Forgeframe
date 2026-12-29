#!/usr/bin/env bash
# Acceptance test for Forgeframe milestones M0 through M4F plus Gate 2 boot screen:
#   1. build the test image (kernel + bootloader + filesystem),
#   2. boot it in QEMU/OVMF at 256 and 512 MiB and require the kernel markers
#      plus a clean exit,
#   3. run the same boot again with one marker that can never appear and
#      require the harness to FAIL. The second run must still show a real boot,
#      so the failure proves the marker check works, not that the VM was dead,
#   4. build one image per fault test and require a real #PF, #GP, #DF, #UD, or
#      M1C permission fault with the reported vector, error code, CR2 (where
#      meaningful), faulting RIP, and handler stack,
#   5. run the frame allocator gate at 256 and 512 MiB on the new page tables,
#   6. run the M1D timer gate at 256 and 512 MiB, then its negative control:
#      an image with IRQ0 masked must fail by timeout, not pass,
#   7. run the M1E APIC timer gate at 256 and 512 MiB and its masked control,
#   8. run the M1F stack gates: the overflow image must report a kernel stack
#      overflow on IST1, and the deep legal load must advance ticks at 256 and
#      512 MiB,
#   9. run the M1G heap gate at 256 and 512 MiB (Box, Vec, String, size classes,
#      pages, alignments, exhaustion and recovery), then its negative controls:
#      timer-handler allocation refused, poison use-after-free detected, and a
#      clear out-of-memory panic at the cap,
#  10. run the M2A isolated user-process gate at 256 and 512 MiB (hello, four
#      isolation cases, bad pointers, non-canonical SYSRET refusal, ring-3
#      timer loop, zero frame/heap leaks), then its two negative controls at
#      both sizes: a user page without the user bit and a kernel page with the
#      user bit must both fail clearly with a FATAL line, not time out,
#  11. run the M2B static ELF64 loader gate at 256 and 512 MiB (embedded ELF
#      programs, malformed-file refusal suite with expected reason codes,
#      M2A cases from ELF, data/bss/stack and W^X isolation, zeroing fill/scan,
#      host-side independent ELF parse of logged segments, zero frame/heap
#      leaks), then negative controls on the host ELF checker so a mutated
#      segment permission or page range must fail it,
#  12. run the M2C preemptive scheduler gate at 256 and 512 MiB (fairness of
#      two non-yielding busy processes, fault containment, wait normal/crash/
#      immediate/non-child/bad-pointer, explicit yield accounting, spawn while
#      a zombie exists with a distinct pid, FPU/SSE isolation across many
#      preemptions, syscall stack safety, table-full refusal, orphan reaping,
#      idle hlt with ticks advancing, no frame/heap leaks, and host target-check
#      that the kernel build has fxsr but no sse/sse2),
#  13. run the M3A read-only RAM filesystem gate at 256 and 512 MiB (host
#      FFRAMFS1 image validation plus 21 malformed fixtures refused without a
#      fault, whole and 7-byte chunk reads checked against host FNV-1a 64
#      hashes, independent offsets in two processes, bad paths/pointers/fds/
#      double close and write-to-file refusal, full descriptor table refused,
#      descriptors auto-closed on fault and exit, no frame/heap leaks),
#  14. run the M3B interrupt routing, console input and shell gate at 256 and
#      512 MiB (10 ACPI fixtures and IOAPIC walker pcd/pwt/nx, IOAPIC masked/
#      routed entries, COM1 and PS/2 keyboard via sendkey with Shift/Backspace/
#      Caps/Ctrl, IRQ-path ring overflow probe and serial burst refusal, syscall
#      error-contract check, idle hlt ticks, every built-in command with both
#      names, exit/crash restart with restart-limit stop, frame/heap baseline
#      after every termination),
#  15. run the Gate 2 real-logo boot screen checks: build the normal image,
#      capture real QEMU screendumps at 1280x800 (divisor 1) and 800x600
#      (divisor 2), require the rendered-logo log lines, and rely on the M3B
#      gate's malformed logo fixtures (truncated, run-past-end, bad dimensions),
#  16. run the M3C PCI enumeration and modern virtio-blk gate at 256 and 512 MiB
#      with a fresh zeroed scratch disk per invocation (cold write/read/compare,
#      warm reboot persistence on the same scratch disk, absent-device boot,
#      13 MCFG fixtures, PCI records, BAR page-walk, DMA error contracts,
#      teardown and NO-LEAK equality, unchanged boot image), plus a 256 MiB q35
#      boot to exercise the MCFG/ECAM path,
#  17. run the M3D VFS and FAT32 gate at 256 and 512 MiB with a fresh 64 MiB
#      scratch disk (512-byte clusters, fixed 1980-01-01 00:00:00 timestamps):
#      cold boot writes files, the host checks them with 7-Zip and an
#      independent FAT copy/chain/FSInfo audit, warm boot verifies persistence
#      on the same image, a dirty copy proves read-only mount without writes,
#      and the normal-build shell exercises /ram and /disk commands,
#  18. record a resource baseline to <run-dir>/resources.txt on every run,
#      including early failures. It includes the bytes of the files on the ESP,
#      the size of a separate stripped release kernel ELF, and the heap stats
#      at BOOT COMPLETE. These numbers are recorded, not gated.
#  19. run the M3E exec-from-disk gate at 256 and 512 MiB with a fresh 64 MiB
#      scratch disk carrying /disk/bin programs, malformed ELFs and an oversize
#      ELF (arguments and exit statuses, M2B reason refusals, path/limit errors,
#      table full, readfile, two concurrent programs, crash containment, no
#      focused frame/heap leaks), then run the normal-build shell over /disk/bin
#      and update the kernel-entry-to-shell time in resources.txt.
# 20. run the M4A compositor gate at 256 and 512 MiB (two demo windows, real
#      QEMU screenshot pixel checks, damage tracking, idle halts, isolation and
#      limit probe, window model operations, no leaks), the compositor-crash
#      gate at 256 and 512 MiB (kernel console restored and redrawn), and the
#      normal desktop profile at 256 MiB (supervisor starts compositor before
#      shell; shell and serial console still work),
#  21. run the M4B input/focus gate at 256 and 512 MiB: PS/2 mouse and keyboard
#      events through QMP input-send-event, cursor movement, click focus/raise,
#      title-bar drag with screenshot pixel checks, Alt+Tab and Win+D, focused
#      client key routing and unfocused isolation, non-compositor -3 denial,
#      mouse sync-loss recovery, idle halting with zero pixels copied, and a
#      1920x1080 shared buffer with dynamic system-wide SHM limits and no leaks,
# 22. run the M4E Files app and compositor window-cap gate at 256 and 512 MiB
#      at 1280x800 and 800x600: 64-window cap (72 compositor handles/mappings
#      and 72 shared objects), pipelined refusals with -11, one recovery, full
#      teardown and clean IPC usage; QMP-driven real Files acceptance (launch
#      from Start, Win+E and taskbar; navigation/history; copy, duplicate-name
#      error, rename, new folder, FAT32 name validation, delete cancel/confirm,
#      copy cancel with partial cleanup, read-only /ram, non-ELF /disk/bin
#      refusal and running /disk/bin/files with Alt+Tab window switching);
#      disk-full copy with no partial file surviving; host FAT32 checker and
#      7-Zip checks; clean unmount and no leaks,
# 23. run the M4F tickless idle and display scale gate: build the dedicated
#      image and boot five scale configurations at 256 MiB (1280x800 auto 100,
#      1600x1200 auto 125, override 100/150/200) plus scale-200 at 512 MiB,
#      check one-shot tickless logs, 10-second periodic baseline vs idle timer
#      IRQs, clock minute wake, 1-second sleep probe, uptime against elapsed
#      time, shell/Files/toolkit layout logs, scale-aware QMP flyout
#      interaction, screenshots and pixel checks at every scale, no leaks and
#      exit 85,
#  24. run the M4F stabilisation stress gate at 512 MiB: 10,000 sleep/wake
#      cycles with tickless idle on (tick count advancing, max lateness <= 2
#      ticks), 10,000 acknowledged mouse input/wake cycles, and 2,000 exact
#      QMP-typed characters while moving the mouse. Every gate writes serial
#      logs, QMP logs, screenshots, scratch/FAT images and reports under the
#      unique per-run evidence directory,
#  25. run the M5B-2 network gates at 256 MiB and 512 MiB in online (slirp
#      DHCP/DNS), peer (socket-hub DHCP/DNS/fixture server, malformed fixtures,
#      renewal/rebind/expiry, UDP queue/checksum/unreachable, DNS cache/TTL,
#      flood, no leaks) and fallback (silent server, static fallback) modes with
#      a pcap per run, then boot the normal image with a fresh `/disk/bin`
#      scratch disk and check ping, ipconfig, ipconfig /all, nslookup and
#      hostname output from the serial shell,
#  26. build every kernel feature configuration and every user build profile
#      the suite uses and fail on any compiler warning (scripts/warnings_check.py).
set -uo pipefail

if [[ -n "${FORGEFRAME_TEST_ROOT:-}" ]]; then
    ROOT="$FORGEFRAME_TEST_ROOT"
else
    ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
fi
cd "$ROOT"

GATE_ORDER=(SERIAL M1A M1B M1D M1E M1F M1G M2A M2B M2C M3A M3B ASSETS M3C M3D M3E M4A M4B M4D M4C M4E M4F M4F-STRESS ENABLERS M4V1 M4V1C M4V2 M4I M4J M4K M4L M4L2 M4L3 M4H M5A M5B M5B2 M5C M5P NVME AHCI E1000 M6 BOOTLOG DESKTOP)
FROM_GATE=""
ONLY_GATE=""

show_help() {
    cat <<'EOF'
Usage: scripts/test.sh [--from <gate> | --only <gate>] [--help]

Without options, run the full suite. With --from, start at the named gate and
run it and every later gate in run order. With --only, run just that gate.
The preamble (pre-check, warnings check, build and smoke controls) always runs.

Gate names in run order:
  SERIAL      serial drop counter
  M1A         exception delivery and negative controls
  M1B         physical frame allocator
  M1D         timer interrupts and x2APIC transition
  M1E         local APIC timer
  M1F         guarded kernel stack
  M1G         kernel heap
  M2A         isolated user process
  M2B         static ELF64 loader
  M2C         preemptive scheduler
  M3A         read-only RAM filesystem
  M3B         interrupt routing, console input and shell
  ASSETS      Gate 2 boot screen, fonts, icons, brand and wallpaper assets
  M3C         PCI enumeration and virtio-blk
  M3D         VFS and FAT32
  M3E         exec from disk
  M4A         compositor and window model
  M4B         input, focus and cursor
  M4D         UI toolkit
  M4C         desktop shell
  M4E         Files app and window cap
  M4F         tickless idle and display scaling
  M4F-STRESS  tickless idle and input/wake stress
  ENABLERS    M4V visual enablers: PAT WC, clock/pacing, anon memory, resolution profiles
  M4V1        Shared read-only UI font, write probe and console fallback
  M4V1C       Visual renderer, 9-slice shadows, mica/acrylic and idle
  M4V2       Motion, FFICON2 icons, AA cursor and native wallpapers
  M4I         Editor app
  M4J         desktop usability
  M4K         Settings app
  M4L         Files Windows 11 parity
  M4L2        input coalescing and Files parity fixes
  M4L3        Terminal programs and network UI
  M4H         close protocol, Terminal and Files close confirmation
  M5A         FAT32 unlink, pipes and stdio redirection
  M5B         virtio-net ARP, IPv4 and ICMP
  M5B2        DHCP, UDP, DNS and network tools
  M5C         FAT32 timestamps, shutdown/restart and process list
  M5P         wait_event readiness and blocking
  NVME        NVMe block layer, read-only GPT, mount rules and write protection
  AHCI        AHCI (SATA) block driver, MBR/GPT mounts and write protection
  E1000       Intel e1000/e1000e NIC: DHCP, ping, DNS, flood and fixtures
  M6          xHCI USB input
  BOOTLOG     on-screen boot log (forgeframe.bootlog=screen)
  DESKTOP     desktop integration
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --from)
            if [[ $# -lt 2 ]]; then echo "test.sh: --from needs a gate name" >&2; exit 2; fi
            FROM_GATE="$2"; shift 2 ;;
        --from=*)
            FROM_GATE="${1#--from=}"; shift ;;
        --only)
            if [[ $# -lt 2 ]]; then echo "test.sh: --only needs a gate name" >&2; exit 2; fi
            ONLY_GATE="$2"; shift 2 ;;
        --only=*)
            ONLY_GATE="${1#--only=}"; shift ;;
        -h|--help)
            show_help; exit 0 ;;
        *)
            echo "test.sh: unknown argument: $1 (use --help)" >&2; exit 2 ;;
    esac
done
if [[ -n "$FROM_GATE" && -n "$ONLY_GATE" ]]; then
    echo "test.sh: use --from or --only, not both" >&2; exit 2
fi
gate_known() {
    local wanted="$1" gate
    for gate in "${GATE_ORDER[@]}"; do
        if [[ "$gate" == "$wanted" ]]; then return 0; fi
    done
    return 1
}
if [[ -n "$FROM_GATE" ]]; then
    FROM_GATE="${FROM_GATE^^}"
    if ! gate_known "$FROM_GATE"; then
        echo "test.sh: unknown gate '$FROM_GATE' (use --help for gate names)" >&2; exit 2
    fi
fi
if [[ -n "$ONLY_GATE" ]]; then
    ONLY_GATE="${ONLY_GATE^^}"
    if ! gate_known "$ONLY_GATE"; then
        echo "test.sh: unknown gate '$ONLY_GATE' (use --help for gate names)" >&2; exit 2
    fi
fi

# Slice the script for --from or --only: keep the preamble and the selected
# gate sections. Markers are plain comments (# @@GATE: NAME), so default runs
# execute the file unchanged.
if [[ -n "$FROM_GATE" || -n "$ONLY_GATE" ]]; then
    SLICE_FILE="$(mktemp "${TMPDIR:-/tmp}/forgeframe-test-slice.XXXXXX.sh")" || exit 1
    if ! awk -v from_gate="$FROM_GATE" -v only_gate="$ONLY_GATE" '
        /^# @@GATE: / {
            in_gates = 1
            gate = $3
            if (only_gate != "") {
                take = (gate == only_gate)
            } else {
                if (!started && gate == from_gate) started = 1
                take = started
            }
            if (take) selected++
        }
        { if (!in_gates || take) print }
        END { if (selected == 0) exit 3 }
    ' "$ROOT/scripts/test.sh" > "$SLICE_FILE"; then
        echo "test.sh: could not build the selected gate slice" >&2
        rm -f "$SLICE_FILE"
        exit 1
    fi
    export FORGEFRAME_TEST_ROOT="$ROOT"
    export FORGEFRAME_TEST_SLICE=1
    bash "$SLICE_FILE"
    SLICE_RC=$?
    rm -f "$SLICE_FILE"
    exit "$SLICE_RC"
fi

# Cheap pre-check: syntax-check every shell script and reject echo lines that
# expand an unset variable (which would fail because the suite uses set -u).
echo "== pre-check: bash -n on shell scripts and echo unset-variable scan =="
PRECHECK_FAIL=0
SH_FILES=()
while IFS= read -r sh_file; do
    SH_FILES+=("$sh_file")
done < <(git ls-files '*.sh' 2>/dev/null || true)
if [[ ${#SH_FILES[@]} -eq 0 ]]; then
    while IFS= read -r sh_file; do
        SH_FILES+=("$sh_file")
    done < <(find scripts -type f -name '*.sh' | sort)
fi
for sh_file in "${SH_FILES[@]}"; do
    if ! bash -n "$sh_file"; then
        echo "PRECHECK: FAIL (bash -n $sh_file)"
        PRECHECK_FAIL=1
    fi
done
if command -v shellcheck >/dev/null 2>&1; then
    echo "PRECHECK: shellcheck is installed; running shellcheck -S error on ${#SH_FILES[@]} scripts"
    for sh_file in "${SH_FILES[@]}"; do
        if ! shellcheck -S error "$sh_file"; then
            echo "PRECHECK: FAIL (shellcheck $sh_file)"
            PRECHECK_FAIL=1
        fi
    done
    PRECHECK_METHOD="bash -n + shellcheck -S error"
else
    echo "PRECHECK: shellcheck is not installed; running echo unset-variable scan on ${#SH_FILES[@]} scripts"
    if ! python -u scripts/echo_unbound_check.py "${SH_FILES[@]}"; then
        echo "PRECHECK: FAIL (echo line expands a variable that is unset under set -u)"
        PRECHECK_FAIL=1
    fi
    PRECHECK_METHOD="bash -n + echo unset-variable scan (shellcheck not installed)"
fi
if [[ $PRECHECK_FAIL -ne 0 ]]; then
    echo "PRECHECK: FAIL"
    exit 1
fi
echo "PRECHECK: PASS (${#SH_FILES[@]} shell scripts; $PRECHECK_METHOD)"
echo ""

TIMEOUT="${TIMEOUT:-120}"
IMAGE="build/forgeframe-test.img"
STRIPPED_ELF="build/forgeframe-kernel-stripped.elf"
mkdir -p build/logs
RUN_STAMP="$(date -u +%Y%m%d-%H%M%S)"
RUN_DIR="build/logs/run-${RUN_STAMP}-$$"
mkdir -p "$RUN_DIR" "$RUN_DIR/screenshots"
export FORGEFRAME_RUN_DIR="$ROOT/$RUN_DIR"
echo "EVIDENCE: per-run evidence directory: $RUN_DIR (serial logs, QMP logs, scratch/FAT images and reports)"

# Start every run with no stale report, smoke logs, or stripped ELF: the
# resource report must describe this run only (the run directory is unique).
rm -f "$RUN_DIR/resources.txt" "$RUN_DIR/smoke.log" "$RUN_DIR/smoke-timestamps.txt" \
    "$STRIPPED_ELF" "$RUN_DIR/stripped-release.log"

# Compiler warnings: build every kernel feature configuration and every user
# profile the suite uses. Any warning line or build failure fails the suite.
echo ""
echo "== compiler warnings check: every kernel feature configuration and user profile =="
if ! python -u scripts/warnings_check.py --log "$RUN_DIR/warnings-check.log"; then
    echo "WARNINGS CHECK: FAIL (see $RUN_DIR/warnings-check.log)"
    exit 1
fi
echo "WARNINGS CHECK: PASS (every kernel feature configuration and user profile builds with 0 warnings)"
echo ""

# Resource report: recorded on every run, never a pass/fail gate yet. Call it
# right after the smoke boot, or before any early exit, while the kernel ELF
# and the test image are still the ones built at the top of the run.
record_resources() {
    echo ""
    echo "== resource report: record baseline values, do not gate on them =="
    if python scripts/resources.py \
        --smoke-log $RUN_DIR/smoke.log \
        --timestamps $RUN_DIR/smoke-timestamps.txt \
        --elf kernel/target/x86_64-unknown-none/release/forgeframe-kernel \
        --stripped-elf "$STRIPPED_ELF" \
        --image "$IMAGE" \
        --memory 256M \
        --out $RUN_DIR/resources.txt; then
        echo "RESOURCE REPORT: RECORDED ($RUN_DIR/resources.txt; values are not gated)"
    else
        echo "RESOURCE REPORT: WARN (could not record $RUN_DIR/resources.txt; the suite continues)"
    fi
}

./scripts/build.sh --test
if [[ $? -ne 0 ]]; then
    echo "BUILD: FAIL"
    record_resources
    exit 1
fi

# Stripped release kernel ELF: a separate release build with no test features,
# for the resource report only. It never gates the suite, uses its own target
# directory so it cannot disturb the test build, and reports failures as WARN.
build_stripped_release() {
    echo ""
    echo "== stripped release kernel: separate build, no test features, not gated =="
    rm -f "$STRIPPED_ELF"
    if (
        cd kernel
        CARGO_TARGET_DIR=../build/stripped-target \
            cargo build --release --target x86_64-unknown-none \
            --config 'profile.release.strip="symbols"'
    ) > $RUN_DIR/stripped-release.log 2>&1; then
        if cp build/stripped-target/x86_64-unknown-none/release/forgeframe-kernel "$STRIPPED_ELF"; then
            echo "STRIPPED RELEASE KERNEL: RECORDED ($STRIPPED_ELF)"
        else
            rm -f "$STRIPPED_ELF"
            echo "STRIPPED RELEASE KERNEL: WARN (copy failed; report will say unknown)"
        fi
    else
        rm -f "$STRIPPED_ELF"
        echo "STRIPPED RELEASE KERNEL: WARN (build failed; report will say unknown; see $RUN_DIR/stripped-release.log)"
    fi
}
build_stripped_release

EXPECT=(
    --expect "FORGEFRAME: BOOT BEGIN"
    --expect "FORGEFRAME: kernel entry"
    --expect "FORGEFRAME: limine base revision 6 requested, honoured"
    --expect "FORGEFRAME: memmap entries="
    --expect "FORGEFRAME: memmap usable="
    --expect "FORGEFRAME: frames summary"
    --expect "FORGEFRAME: m1c page tables active"
    --expect "FORGEFRAME: m1f kernel stack prepare"
    --expect "FORGEFRAME: m1f stack switch"
    --expect "FORGEFRAME: m1e interrupts enabled if=yes"
    --expect "FORGEFRAME: INTERRUPT READY"
    --expect "FORGEFRAME: BOOT COMPLETE"
)

echo ""
echo "== positive control: real boot must pass =="
python scripts/smoke_test.py \
    "${EXPECT[@]}" \
    --image "$IMAGE" \
    --log $RUN_DIR/smoke.log \
    --timestamps $RUN_DIR/smoke-timestamps.txt \
    --timeout "$TIMEOUT"
POSITIVE=$?

if [[ $POSITIVE -ne 0 ]]; then
    echo ""
    echo "BUILD: PASS"
    echo "POSITIVE CONTROL: FAIL (see $RUN_DIR/smoke.log)"
    echo "SMOKE TEST: FAIL"
    record_resources
    exit 1
fi

echo ""
echo "== positive control at 512 MiB: real boot must pass =="
python scripts/smoke_test.py \
    "${EXPECT[@]}" \
    --image "$IMAGE" \
    --log $RUN_DIR/smoke-512M.log \
    --memory 512M \
    --timeout "$TIMEOUT"
POSITIVE_512=$?

if [[ $POSITIVE_512 -ne 0 ]]; then
    echo ""
    echo "SMOKE TEST: FAIL (512 MiB boot, see $RUN_DIR/smoke-512M.log)"
    record_resources
    exit 1
fi

echo ""
echo "== negative control: absent marker must fail =="
python scripts/smoke_test.py \
    "${EXPECT[@]}" \
    --expect "FORGEFRAME: NEGATIVE CONTROL MARKER THAT CANNOT APPEAR" \
    --image "$IMAGE" \
    --log $RUN_DIR/negative-control.log \
    --timeout "$TIMEOUT"
NEGATIVE=$?

echo ""
if [[ $NEGATIVE -eq 0 ]]; then
    echo "NEGATIVE CONTROL: FAIL (harness accepted a boot with a missing marker)"
    record_resources
    exit 1
fi

if ! grep -q "FORGEFRAME: BOOT COMPLETE" $RUN_DIR/negative-control.log; then
    echo "NEGATIVE CONTROL: INVALID (the boot never reached the kernel, so the"
    echo "                          failure did not test the marker check)"
    record_resources
    exit 1
fi

echo "NEGATIVE CONTROL: PASS (harness rejected the missing marker, and the"
echo "                        same log shows a real boot to BOOT COMPLETE)"
echo ""
echo "SMOKE TEST: PASS"

record_resources

# ---------------------------------------------------------------------------
# @@GATE: SERIAL
# Serial drop counter: the dedicated gate forces three transmit timeouts and
# checks the probe, the BOOT COMPLETE resource line and sysinfo agree. Every
# other gate fails if serial-dropped is non-zero.
# ---------------------------------------------------------------------------
echo ""
echo "== serial drop counter gate: build the dedicated image =="
if ! ./scripts/build.sh --serial-drop-test; then
    echo "SERIAL DROP GATE: FAIL (image build)"
    exit 1
fi
echo ""
echo "== serial drop counter gate: forced drops must reach probe, resource line and sysinfo =="
python scripts/serial_drop_test.py \
    --image build/forgeframe-serial-drop.img \
    --log $RUN_DIR/serial-drop.log \
    --timeout "$TIMEOUT"
if [[ $? -ne 0 ]]; then
    echo ""
    echo "SERIAL DROP GATE: FAIL (see $RUN_DIR/serial-drop.log)"
    exit 1
fi
echo ""
echo "SERIAL DROP GATE: PASS (forced 3 drops checked in probe, resource line and sysinfo)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: M1A
# Milestone 1A: real exception delivery. Each kind has its own image so a
# fault cannot end the normal boot path used above.
# ---------------------------------------------------------------------------
EXCEPTION_FAIL=0
for kind in pf gp df rsp rodata exec guard hhdm; do
    # Every kind runs at the default size and at 512 MiB. The default-size log
    # keeps its unsuffixed name because the negative controls below read it.
    sizes=("" "512M")
    case "$kind" in
        rodata|exec|guard|hhdm) sizes=("256M" "512M") ;;
    esac
    for size in "${sizes[@]}"; do
        label="$kind"
        log="$RUN_DIR/exception-$kind.log"
        extra=()
        if [[ -n "$size" ]]; then
            label="$kind-$size"
            log="$RUN_DIR/exception-$kind-$size.log"
            extra=(--memory "$size")
        fi

        echo ""
        echo "== exception $label: build the dedicated image =="
        if ! ./scripts/build.sh --exception "$kind"; then
            echo "EXCEPTION ${label^^}: FAIL (image build)"
            EXCEPTION_FAIL=1
            continue
        fi

        echo ""
        echo "== exception $label: run and assert =="
        python scripts/exception_test.py \
            --kind "$kind" \
            --image "build/forgeframe-test-$kind.img" \
            --log "$log" \
            --timeout "$TIMEOUT" \
            "${extra[@]}"
        if [[ $? -ne 0 ]]; then
            EXCEPTION_FAIL=1
        fi
    done
done

if [[ $EXCEPTION_FAIL -ne 0 ]]; then
    echo ""
    echo "EXCEPTION TESTS: FAIL (see $RUN_DIR/exception-*.log)"
    exit 1
fi

# Negative controls for the per-vector assertions: a #PF log must not satisfy
# the #GP gate. Without this, a checker that always passed would go unnoticed.
echo ""
echo "== exception negative control: the GP gate must reject the #PF log =="
if python scripts/exception_test.py --kind gp --log-only \
    --log $RUN_DIR/exception-pf.log \
    > $RUN_DIR/exception-negative-control.log 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the #GP gate accepted a #PF log)"
    exit 1
fi
if ! grep -q "EXCEPTION GP: FAIL" $RUN_DIR/exception-negative-control.log; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a #PF log does not satisfy the #GP gate)"

# Negative controls for the value assertions themselves: add 0x1000 to one
# parsed value in a copy of a real log and require the gate to reject it. A
# comparison that regressed to comparing a value with itself would pass the
# gates above but fail here.
mutate_hex() {  # <log> <key> <delta> <out>
    python -c 'import re,sys; t=open(sys.argv[1]).read(); n=re.sub(r"(%s=0x)([0-9a-f]{16})" % sys.argv[2], lambda m: m.group(1)+format(int(m.group(2),16)+int(sys.argv[3]),"016x"), t, count=1); open(sys.argv[4],"w").write(n); sys.exit(0 if n!=t else 1)' "$1" "$2" "$3" "$4"
}

echo ""
echo "== exception negative controls: a mutated value must fail the gate =="
if ! mutate_hex $RUN_DIR/exception-pf.log "EXCEPTION cr2" 4096 $RUN_DIR/exception-negative-cr2.log; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (could not mutate the CR2 value)"
    exit 1
fi
if python scripts/exception_test.py --kind pf --log-only \
    --log $RUN_DIR/exception-negative-cr2.log \
    > $RUN_DIR/exception-negative-cr2.txt 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the #PF gate accepted a wrong CR2)"
    exit 1
fi
if ! grep -q "EXCEPTION PF: FAIL" $RUN_DIR/exception-negative-cr2.txt; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a wrong CR2 fails the #PF gate)"

if ! mutate_hex $RUN_DIR/exception-df.log "EXCEPTION handler_stack" 4096 $RUN_DIR/exception-negative-ist.log; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (could not mutate the #DF handler stack)"
    exit 1
fi
if python scripts/exception_test.py --kind df --log-only \
    --log $RUN_DIR/exception-negative-ist.log \
    > $RUN_DIR/exception-negative-ist.txt 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the #DF gate accepted a stack outside the IST)"
    exit 1
fi
if ! grep -q "EXCEPTION DF: FAIL" $RUN_DIR/exception-negative-ist.txt; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a #DF handler stack outside the IST fails the gate)"

if ! mutate_hex $RUN_DIR/exception-rsp.log "EXCEPTION interrupted_rsp" 16 $RUN_DIR/exception-negative-rsp.log; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (could not mutate the saved-RSP value)"
    exit 1
fi
if python scripts/exception_test.py --kind rsp --log-only \
    --log $RUN_DIR/exception-negative-rsp.log \
    > $RUN_DIR/exception-negative-rsp.txt 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the saved-RSP gate accepted a wrong RSP)"
    exit 1
fi
if ! grep -q "EXCEPTION RSP: FAIL" $RUN_DIR/exception-negative-rsp.txt; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a wrong saved RSP fails the regression gate)"

# M1C negative controls: the exec gate must not accept a #PF write log, and a
# mutated guard CR2 must fail the guard gate.
echo ""
echo "== exception negative control: the exec gate must reject the rodata log =="
if python scripts/exception_test.py --kind exec --log-only \
    --log $RUN_DIR/exception-rodata-256M.log \
    > $RUN_DIR/exception-negative-exec.txt 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the exec gate accepted a rodata log)"
    exit 1
fi
if ! grep -q "EXCEPTION EXEC: FAIL" $RUN_DIR/exception-negative-exec.txt; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a rodata log does not satisfy the exec gate)"

echo ""
echo "== exception negative control: a wrong guard CR2 must fail the gate =="
if ! mutate_hex $RUN_DIR/exception-guard-256M.log "EXCEPTION cr2" 4096 $RUN_DIR/exception-negative-guard.log; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (could not mutate the guard CR2)"
    exit 1
fi
if python scripts/exception_test.py --kind guard --log-only \
    --log $RUN_DIR/exception-negative-guard.log \
    > $RUN_DIR/exception-negative-guard.txt 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the guard gate accepted a CR2 outside the guard)"
    exit 1
fi
if ! grep -q "EXCEPTION GUARD: FAIL" $RUN_DIR/exception-negative-guard.txt; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a CR2 outside the guard fails the gate)"

echo ""
echo "== exception negative control: a wrong HHDM alias CR2 must fail the gate =="
if ! mutate_hex $RUN_DIR/exception-hhdm-256M.log "EXCEPTION cr2" 4096 $RUN_DIR/exception-negative-hhdm.log; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (could not mutate the HHDM alias CR2)"
    exit 1
fi
if python scripts/exception_test.py --kind hhdm --log-only \
    --log $RUN_DIR/exception-negative-hhdm.log \
    > $RUN_DIR/exception-negative-hhdm.txt 2>&1; then
    echo "EXCEPTION NEGATIVE CONTROL: FAIL (the HHDM gate accepted a wrong CR2)"
    exit 1
fi
if ! grep -q "EXCEPTION HHDM: FAIL" $RUN_DIR/exception-negative-hhdm.txt; then
    echo "EXCEPTION NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "EXCEPTION NEGATIVE CONTROL: PASS (a CR2 outside the direct-map alias fails the gate)"

echo ""
echo "EXCEPTION TESTS: PASS (pf, gp, df, rsp, rodata, exec, guard, hhdm)"

# ---------------------------------------------------------------------------
# @@GATE: M1B
# Milestone 1B: physical frame allocator. One image, two RAM sizes. The gate
# recomputes the expected counts from the raw memory map in the serial log.
# ---------------------------------------------------------------------------
echo ""
echo "== M1B frame allocator: build the dedicated image =="
if ! ./scripts/build.sh --frame; then
    echo "FRAME ALLOCATOR: FAIL (image build)"
    exit 1
fi

FRAME_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M1B frame allocator: $size =="
    python scripts/frame_test.py \
        --image build/forgeframe-test-frame.img \
        --log "$RUN_DIR/frames-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        FRAME_FAIL=1
    fi
done

if [[ $FRAME_FAIL -ne 0 ]]; then
    echo ""
    echo "FRAME ALLOCATOR: FAIL (see $RUN_DIR/frames-*.log)"
    exit 1
fi

echo ""
echo "FRAME ALLOCATOR: PASS (256 MiB and 512 MiB)"

# Negative controls for the host-side check: an off-by-one count and an object
# marked available must both fail. Without these, a gate that compared the
# kernel's numbers with themselves would go unnoticed.
mutate_decimal() {  # <log> <key> <delta> <out>
    python -c 'import re,sys; t=open(sys.argv[1]).read(); n=re.sub(r"(%s=)(\d+)" % sys.argv[2], lambda m: m.group(1)+str(int(m.group(2))+int(sys.argv[3])), t, count=1); open(sys.argv[4],"w").write(n); sys.exit(0 if n!=t else 1)' "$1" "$2" "$3" "$4"
}

echo ""
echo "== M1B negative control: a wrong total must fail the host check =="
if ! mutate_decimal $RUN_DIR/frames-256M.log "total" 1 $RUN_DIR/frames-negative-total.log; then
    echo "M1B NEGATIVE CONTROL: FAIL (could not mutate the total)"
    exit 1
fi
if python scripts/frame_test.py --log-only \
    --log $RUN_DIR/frames-negative-total.log \
    > $RUN_DIR/frames-negative-total.txt 2>&1; then
    echo "M1B NEGATIVE CONTROL: FAIL (the gate accepted a wrong total frame count)"
    exit 1
fi
if ! grep -q "FRAME ALLOCATOR: FAIL" $RUN_DIR/frames-negative-total.txt; then
    echo "M1B NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "M1B NEGATIVE CONTROL: PASS (a wrong total fails the host-side count check)"

echo ""
echo "== M1B negative control: an object marked available must fail =="
if ! sed '0,/all-unavailable=yes/s//all-unavailable=no/' \
    $RUN_DIR/frames-256M.log > $RUN_DIR/frames-negative-object.log; then
    echo "M1B NEGATIVE CONTROL: FAIL (could not mutate the object line)"
    exit 1
fi
if cmp -s $RUN_DIR/frames-256M.log $RUN_DIR/frames-negative-object.log; then
    echo "M1B NEGATIVE CONTROL: FAIL (the object line was not mutated)"
    exit 1
fi
if python scripts/frame_test.py --log-only \
    --log $RUN_DIR/frames-negative-object.log \
    > $RUN_DIR/frames-negative-object.txt 2>&1; then
    echo "M1B NEGATIVE CONTROL: FAIL (the gate accepted an available protected frame)"
    exit 1
fi
if ! grep -q "FRAME ALLOCATOR: FAIL" $RUN_DIR/frames-negative-object.txt; then
    echo "M1B NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "M1B NEGATIVE CONTROL: PASS (an available protected frame fails the gate)"

# ---------------------------------------------------------------------------
# @@GATE: M1D
# Milestone 1D: the first hardware interrupts. The positive image waits for a
# fixed number of ticks across hlt at both RAM sizes; the masked image must make
# no progress and fail by timeout.
# ---------------------------------------------------------------------------
echo ""
echo "== M1D timer: build the dedicated image =="
if ! ./scripts/build.sh --timer; then
    echo "TIMER: FAIL (image build)"
    exit 1
fi

TIMER_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M1D timer: $size =="
    python scripts/timer_test.py \
        --image build/forgeframe-test-timer.img \
        --log "$RUN_DIR/timer-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        TIMER_FAIL=1
    fi
done

if [[ $TIMER_FAIL -ne 0 ]]; then
    echo ""
    echo "TIMER: FAIL (see $RUN_DIR/timer-*.log)"
    exit 1
fi

echo ""
echo "TIMER: PASS (256 MiB and 512 MiB)"

echo ""
echo "== M1D x2APIC transition: build the image =="
if ! ./scripts/build.sh --x2apic; then
    echo "X2APIC: FAIL (image build)"
    exit 1
fi
python scripts/x2apic_test.py \
    --image build/forgeframe-test-x2apic.img \
    --log $RUN_DIR/x2apic-max.log \
    --cpu max \
    --timeout "$TIMEOUT"
X2APIC_STATUS=$?
if [[ $X2APIC_STATUS -eq 1 ]]; then
    echo "X2APIC: FAIL (see $RUN_DIR/x2apic-max.log)"
    exit 1
elif [[ $X2APIC_STATUS -eq 3 ]]; then
    echo "X2APIC: NOT VERIFIED (this QEMU CPU model has no x2APIC; not counted as a pass)"
else
    echo "X2APIC: PASS (x2APIC to disabled in one write, -cpu max)"
fi

echo ""
echo "== M1D negative control: IRQ0 masked must fail by timeout =="
if ! ./scripts/build.sh --timer-masked; then
    echo "TIMER NEGATIVE CONTROL: FAIL (image build)"
    exit 1
fi
python scripts/timer_test.py \
    --image build/forgeframe-test-timer-masked.img \
    --log $RUN_DIR/timer-masked.log \
    --timeout 30 \
    --expect-timeout
if [[ $? -ne 0 ]]; then
    echo ""
    echo "TIMER NEGATIVE CONTROL: FAIL (the masked build did not fail by timeout)"
    exit 1
fi
echo "TIMER NEGATIVE CONTROL: PASS (IRQ0 masked made no progress; the gate failed by timeout)"

# ---------------------------------------------------------------------------
# @@GATE: M1E
# Milestone 1E: the local APIC timer. The positive image waits for a fixed
# number of ticks across hlt at both RAM sizes and proves every 8259 line is
# masked with no stray PIC vector; the masked image must make no progress and
# fail by timeout.
# ---------------------------------------------------------------------------
echo ""
echo "== M1E APIC timer: build the dedicated image =="
if ! ./scripts/build.sh --apic-timer; then
    echo "APIC TIMER: FAIL (image build)"
    exit 1
fi

APIC_TIMER_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M1E APIC timer: $size =="
    python scripts/apic_timer_test.py \
        --image build/forgeframe-test-apic-timer.img \
        --log "$RUN_DIR/apic-timer-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        APIC_TIMER_FAIL=1
    fi
done

if [[ $APIC_TIMER_FAIL -ne 0 ]]; then
    echo ""
    echo "APIC TIMER: FAIL (see $RUN_DIR/apic-timer-*.log)"
    exit 1
fi

echo ""
echo "APIC TIMER: PASS (256 MiB and 512 MiB)"

echo ""
echo "== M1E negative control: APIC LVT masked must fail by timeout =="
if ! ./scripts/build.sh --apic-masked; then
    echo "APIC TIMER NEGATIVE CONTROL: FAIL (image build)"
    exit 1
fi
python scripts/apic_timer_test.py \
    --image build/forgeframe-test-apic-masked.img \
    --log $RUN_DIR/apic-timer-masked.log \
    --timeout 30 \
    --expect-timeout
if [[ $? -ne 0 ]]; then
    echo ""
    echo "APIC TIMER NEGATIVE CONTROL: FAIL (the masked build did not fail by timeout)"
    exit 1
fi
echo "APIC TIMER NEGATIVE CONTROL: PASS (LVT masked made no progress; the gate failed by timeout)"

echo ""
echo "== M1E x2APIC timer: build the dedicated image =="
if ! ./scripts/build.sh --x2apic-timer; then
    echo "APIC TIMER X2APIC: FAIL (image build)"
    exit 1
fi
APIC_X2APIC_FAIL=0
for size in 256M 512M; do
    echo "== M1E x2APIC timer: $size (-cpu max,x2apic=on) =="
    python -u scripts/apic_timer_test.py \
        --image build/forgeframe-test-apic-x2apic.img \
        --log "$RUN_DIR/apic-timer-x2apic-$size.log" \
        --memory "$size" \
        --cpu "max,x2apic=on" \
        --x2apic \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        APIC_X2APIC_FAIL=1
    fi
done
if [[ $APIC_X2APIC_FAIL -ne 0 ]]; then
    echo ""
    echo "APIC TIMER X2APIC: FAIL (see $RUN_DIR/apic-timer-x2apic-*.log)"
    exit 1
fi
echo "APIC TIMER X2APIC: PASS (x2APIC MSRs with -cpu max,x2apic=on: periodic ticks and one-shot tickless wake at 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: M1F
# Milestone 1F: the guarded kernel stack and the higher-half APIC mapping. The
# normal boot above already moved to the new stack. The overflow image must be
# delivered as #DF on IST1 and labelled "kernel stack overflow" with an address
# inside the guard page; the deep legal load must finish with ticks advancing.
# ---------------------------------------------------------------------------
echo ""
echo "== M1F stack overflow: build the dedicated image =="
if ! ./scripts/build.sh --stack-overflow; then
    echo "M1F STACK OVERFLOW: FAIL (image build)"
    exit 1
fi
python scripts/stack_test.py \
    --kind overflow \
    --image build/forgeframe-test-stack-overflow.img \
    --log $RUN_DIR/m1f-overflow.log \
    --timeout "$TIMEOUT"
if [[ $? -ne 0 ]]; then
    echo "M1F STACK OVERFLOW: FAIL (see $RUN_DIR/m1f-overflow.log)"
    exit 1
fi

# Negative control: a wrong overflow label must make the gate fail.
echo ""
echo "== M1F negative control: a wrong overflow label must fail the gate =="
if ! sed 's/label="kernel stack overflow"/label="unrelated overflow"/' \
    $RUN_DIR/m1f-overflow.log > $RUN_DIR/m1f-negative-overflow.log; then
    echo "M1F NEGATIVE CONTROL: FAIL (could not mutate the overflow label)"
    exit 1
fi
if cmp -s $RUN_DIR/m1f-overflow.log $RUN_DIR/m1f-negative-overflow.log; then
    echo "M1F NEGATIVE CONTROL: FAIL (the overflow label was not mutated)"
    exit 1
fi
if python scripts/stack_test.py --kind overflow --log-only \
    --log $RUN_DIR/m1f-negative-overflow.log \
    > $RUN_DIR/m1f-negative-overflow.txt 2>&1; then
    echo "M1F NEGATIVE CONTROL: FAIL (the gate accepted a wrong overflow label)"
    exit 1
fi
if ! grep -q "M1F STACK OVERFLOW: FAIL" $RUN_DIR/m1f-negative-overflow.txt; then
    echo "M1F NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "M1F NEGATIVE CONTROL: PASS (a wrong overflow label fails the gate)"

echo ""
echo "== M1F negative control: a failed saved-RSP condition must fail the gate =="
if ! sed 's/saved-rsp-in-overflow-range=yes/saved-rsp-in-overflow-range=no/; s/kernel-stack-overflow=yes/kernel-stack-overflow=no/' \
    $RUN_DIR/m1f-overflow.log > $RUN_DIR/m1f-negative-rsp.log; then
    echo "M1F NEGATIVE CONTROL: FAIL (could not mutate the saved-RSP condition)"
    exit 1
fi
if cmp -s $RUN_DIR/m1f-overflow.log $RUN_DIR/m1f-negative-rsp.log; then
    echo "M1F NEGATIVE CONTROL: FAIL (the saved-RSP condition was not mutated)"
    exit 1
fi
if python scripts/stack_test.py --kind overflow --log-only \
    --log $RUN_DIR/m1f-negative-rsp.log \
    > $RUN_DIR/m1f-negative-rsp.txt 2>&1; then
    echo "M1F NEGATIVE CONTROL: FAIL (the gate accepted an overflow label with a failed condition)"
    exit 1
fi
if ! grep -q "M1F STACK OVERFLOW: FAIL" $RUN_DIR/m1f-negative-rsp.txt; then
    echo "M1F NEGATIVE CONTROL: INVALID (the gate did not run and reject the log)"
    exit 1
fi
echo "M1F NEGATIVE CONTROL: PASS (an overflow label with a failed condition fails the gate)"

echo ""
echo "== M1F deep stack load: build the dedicated image =="
if ! ./scripts/build.sh --stack-load; then
    echo "M1F STACK LOAD: FAIL (image build)"
    exit 1
fi
STACK_LOAD_FAIL=0
for size in 256M 512M; do
    python scripts/stack_test.py \
        --kind load \
        --image build/forgeframe-test-stack-load.img \
        --log "$RUN_DIR/m1f-load-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        STACK_LOAD_FAIL=1
    fi
done
if [[ $STACK_LOAD_FAIL -ne 0 ]]; then
    echo "M1F STACK LOAD: FAIL (see $RUN_DIR/m1f-load-*.log)"
    exit 1
fi
echo ""
echo "M1F STACK: PASS (overflow labelled on IST1, deep load with ticks at 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: M1G
# Milestone 1G: the kernel heap and the Rust alloc crate. The functional image
# exercises Box, Vec growth, String, every size class, whole pages, alignments
# 1..4096, the guard page, the 16 MiB cap exhaustion and recovery, at 256 and
# 512 MiB. The negative controls must fail clearly, not time out.
# ---------------------------------------------------------------------------
echo ""
echo "== M1G heap: build the dedicated image =="
if ! ./scripts/build.sh --heap; then
    echo "M1G HEAP: FAIL (image build)"
    exit 1
fi

HEAP_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M1G heap: $size =="
    python scripts/heap_test.py \
        --kind functional \
        --image build/forgeframe-test-heap.img \
        --log "$RUN_DIR/heap-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        HEAP_FAIL=1
    fi
done
if [[ $HEAP_FAIL -ne 0 ]]; then
    echo ""
    echo "M1G HEAP: FAIL (see $RUN_DIR/heap-*.log)"
    exit 1
fi
echo ""
echo "M1G HEAP: PASS (256 MiB and 512 MiB)"

echo ""
echo "== M1G negative control: allocation from the timer handler must be refused =="
if ! ./scripts/build.sh --heap-irq-alloc; then
    echo "M1G HEAP IRQ-ALLOC NEGATIVE: FAIL (image build)"
    exit 1
fi
python scripts/heap_test.py \
    --kind irq-alloc \
    --image build/forgeframe-test-heap-irq-alloc.img \
    --log $RUN_DIR/heap-irq-alloc.log \
    --timeout 45
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M1G HEAP IRQ-ALLOC NEGATIVE: FAIL (see $RUN_DIR/heap-irq-alloc.log)"
    exit 1
fi

echo ""
echo "== M1G negative control: a deliberate use-after-free must be caught by poison =="
if ! ./scripts/build.sh --heap-uaf; then
    echo "M1G HEAP UAF NEGATIVE: FAIL (image build)"
    exit 1
fi
python scripts/heap_test.py \
    --kind uaf \
    --image build/forgeframe-test-heap-uaf.img \
    --log $RUN_DIR/heap-uaf.log \
    --timeout 45
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M1G HEAP UAF NEGATIVE: FAIL (see $RUN_DIR/heap-uaf.log)"
    exit 1
fi

echo ""
echo "== M1G out-of-memory panic: Box::new at the cap must report a clear OOM panic =="
if ! ./scripts/build.sh --heap-oom-panic; then
    echo "M1G HEAP OOM PANIC: FAIL (image build)"
    exit 1
fi
python scripts/heap_test.py \
    --kind oom-panic \
    --image build/forgeframe-test-heap-oom-panic.img \
    --log $RUN_DIR/heap-oom-panic.log \
    --timeout 45
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M1G HEAP OOM PANIC: FAIL (see $RUN_DIR/heap-oom-panic.log)"
    exit 1
fi

# ---------------------------------------------------------------------------
# @@GATE: M2A
# Milestone 2A: the first isolated ring-3 user process. A static ELF64 user
# program embedded in the kernel, one process at a time, per-process page
# tables with a guarded user stack and guarded kernel stack. The gate runs
# hello, the four isolation cases, bad pointers, the forced non-canonical
# SYSRET return and a ring-3 timer loop in one boot, then proves no frames or
# heap bytes leaked. Both negative controls break one address-space invariant
# and must fail clearly.
# ---------------------------------------------------------------------------
echo ""
echo "== M2A user process: build the dedicated image =="
if ! ./scripts/build.sh --m2a-gate; then
    echo "M2A GATE: FAIL (image build)"
    exit 1
fi

M2A_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M2A user process gate: $size =="
    python scripts/m2a_test.py \
        --kind gate \
        --image build/forgeframe-test-m2a-gate.img \
        --log "$RUN_DIR/m2a-gate-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M2A_FAIL=1
    fi
done
if [[ $M2A_FAIL -ne 0 ]]; then
    echo ""
    echo "M2A GATE: FAIL (see $RUN_DIR/m2a-gate-*.log)"
    exit 1
fi
echo ""
echo "M2A GATE: PASS (256 MiB and 512 MiB)"

for kind in neg-user-bit neg-kernel-user-bit; do
    echo ""
    echo "== M2A negative control $kind: build the dedicated image =="
    if ! ./scripts/build.sh "--m2a-$kind"; then
        echo "M2A NEGATIVE ${kind^^}: FAIL (image build)"
        exit 1
    fi
    for size in 256M 512M; do
        echo ""
        echo "== M2A negative control $kind: $size =="
        python scripts/m2a_test.py \
            --kind "$kind" \
            --image "build/forgeframe-test-m2a-$kind.img" \
            --log "$RUN_DIR/m2a-$kind-$size.log" \
            --memory "$size" \
            --timeout 45
        if [[ $? -ne 0 ]]; then
            echo ""
            echo "M2A NEGATIVE ${kind^^}: FAIL (see $RUN_DIR/m2a-$kind-$size.log)"
            exit 1
        fi
    done
done
echo ""
echo "M2A NEGATIVE CONTROLS: PASS (user bit and kernel user bit violations caught at 256 MiB and 512 MiB)"
echo ""
echo "M2A: PASS (all isolated user-process gates, 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: M2B
# Milestone 2B: the static ELF64 loader. The kernel embeds two static ET_EXEC
# x86_64 programs and a pack of malformed ELFs. The gate loads hello and the
# M2A cases from ELF, refuses every malformed file with its expected reason
# code and unchanged frames/heap, checks data/bss/stack and W^X isolation,
# runs a marker fill/scan zeroing test, matches the logged segment addresses,
# sizes and permissions against an independent host ELF parser, and proves no
# frames or heap bytes leaked. Host-checker negative controls mutate a real
# gate log and require the checker to reject it.
# ---------------------------------------------------------------------------
echo ""
echo "== M2B static ELF64 loader gate: build the dedicated image =="
if ! ./scripts/build.sh --m2b-gate; then
    echo "M2B GATE: FAIL (image build)"
    exit 1
fi

M2B_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M2B static ELF64 loader gate: $size =="
    python scripts/m2b_test.py \
        --kind gate \
        --image build/forgeframe-test-m2b-gate.img \
        --log "$RUN_DIR/m2b-gate-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M2B_FAIL=1
    fi
done
if [[ $M2B_FAIL -ne 0 ]]; then
    echo ""
    echo "M2B GATE: FAIL (see $RUN_DIR/m2b-gate-*.log)"
    exit 1
fi
echo ""
echo "M2B GATE: PASS (256 MiB and 512 MiB)"

echo ""
echo "== M2B negative control: host ELF checker must reject a mutated segment permission =="
if ! sed '0,/perms=r-x/s//perms=rw-/' \
    $RUN_DIR/m2b-gate-256M.log > $RUN_DIR/m2b-negative-perms.log; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: FAIL (could not mutate the permission)"
    exit 1
fi
if cmp -s $RUN_DIR/m2b-gate-256M.log $RUN_DIR/m2b-negative-perms.log; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: FAIL (the permission was not mutated)"
    exit 1
fi
if python scripts/elf_check.py \
    --log $RUN_DIR/m2b-negative-perms.log \
    --elf hello.elf=build/user/hello.elf \
    --elf user.elf=build/user/user.elf \
    > $RUN_DIR/m2b-negative-perms.txt 2>&1; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: FAIL (the checker accepted a wrong permission)"
    exit 1
fi
if ! grep -q "HOST ELF CHECK: FAIL" $RUN_DIR/m2b-negative-perms.txt; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: INVALID (the checker did not run and reject the log)"
    exit 1
fi
echo "M2B HOST CHECK NEGATIVE CONTROL: PASS (a wrong logged permission fails the host ELF check)"

echo ""
echo "== M2B negative control: host ELF checker must reject a mutated segment page range =="
if ! sed '0,/vaddr=0x0000000000400000/s//vaddr=0x0000000000401000/' \
    $RUN_DIR/m2b-gate-256M.log > $RUN_DIR/m2b-negative-vaddr.log; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: FAIL (could not mutate the segment address)"
    exit 1
fi
if cmp -s $RUN_DIR/m2b-gate-256M.log $RUN_DIR/m2b-negative-vaddr.log; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: FAIL (the segment address was not mutated)"
    exit 1
fi
if python scripts/elf_check.py \
    --log $RUN_DIR/m2b-negative-vaddr.log \
    --elf hello.elf=build/user/hello.elf \
    --elf user.elf=build/user/user.elf \
    > $RUN_DIR/m2b-negative-vaddr.txt 2>&1; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: FAIL (the checker accepted a wrong segment address)"
    exit 1
fi
if ! grep -q "HOST ELF CHECK: FAIL" $RUN_DIR/m2b-negative-vaddr.txt; then
    echo "M2B HOST CHECK NEGATIVE CONTROL: INVALID (the checker did not run and reject the log)"
    exit 1
fi
echo "M2B HOST CHECK NEGATIVE CONTROL: PASS (a wrong logged segment page range fails the host ELF check)"

echo ""
echo "== M2B host ELF checker: every malformed fixture must be rejected =="
HOST_MALFORMED_FAIL=0
HOST_MALFORMED_COUNT=0
for elf in build/user/malformed/*.elf; do
    HOST_MALFORMED_COUNT=$((HOST_MALFORMED_COUNT + 1))
    if python scripts/elf_check.py --static-elf "$elf" \
        > $RUN_DIR/host-malformed-check.txt 2>&1; then
        echo "HOST ELF MALFORMED CHECK: FAIL (accepted $(basename "$elf"))"
        HOST_MALFORMED_FAIL=1
    elif ! grep -q "HOST STATIC ELF CHECK: FAIL" $RUN_DIR/host-malformed-check.txt; then
        echo "HOST ELF MALFORMED CHECK: INVALID (checker did not report FAIL for $(basename "$elf"))"
        HOST_MALFORMED_FAIL=1
    fi
done
if [[ $HOST_MALFORMED_COUNT -lt 36 ]]; then
    echo "HOST ELF MALFORMED CHECK: FAIL (only $HOST_MALFORMED_COUNT fixtures found)"
    HOST_MALFORMED_FAIL=1
fi
FILESZ_FIXTURE=$(ls build/user/malformed/*-segment-filesz-gt-memsz.elf 2>/dev/null | head -1)
if [[ -z "$FILESZ_FIXTURE" ]]; then
    echo "HOST ELF MALFORMED CHECK: FAIL (p_filesz > p_memsz fixture missing)"
    HOST_MALFORMED_FAIL=1
elif python scripts/elf_check.py \
    --log $RUN_DIR/m2b-gate-256M.log \
    --elf "bad=$FILESZ_FIXTURE" \
    > $RUN_DIR/host-malformed-load.txt 2>&1; then
    echo "HOST ELF MALFORMED CHECK: FAIL (load_elf accepted p_filesz > p_memsz)"
    HOST_MALFORMED_FAIL=1
fi
if ! grep -q "HOST ELF CHECK: FAIL" $RUN_DIR/host-malformed-load.txt; then
    echo "HOST ELF MALFORMED CHECK: INVALID (load_elf path did not report FAIL)"
    HOST_MALFORMED_FAIL=1
fi
if [[ $HOST_MALFORMED_FAIL -ne 0 ]]; then
    echo ""
    echo "HOST ELF MALFORMED CHECK: FAIL (see $RUN_DIR/host-malformed-check.txt)"
    exit 1
fi
echo "HOST ELF MALFORMED CHECK: PASS (rejected $HOST_MALFORMED_COUNT malformed fixtures, including p_filesz > p_memsz)"
echo ""
echo "M2B: PASS (static ELF64 loader gates, 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: M2C
# Milestone 2C: single-core preemptive round-robin scheduler and multiple live
# processes. The gate image embeds m2c.elf through the same M2B ELF loader and
# runs fairness, fault containment, wait/exit/reap, FPU isolation, syscall
# stack safety, table-full refusal, orphan reaping, idle hlt and leak checks.
# ---------------------------------------------------------------------------
echo ""
echo "== M2C scheduler and multi-process gate: build the dedicated image =="
if ! ./scripts/build.sh --m2c-gate; then
    echo "M2C GATE: FAIL (image build)"
    exit 1
fi

M2C_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M2C scheduler gate: $size =="
    python scripts/m2c_test.py \
        --image build/forgeframe-test-m2c-gate.img \
        --log "$RUN_DIR/m2c-gate-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M2C_FAIL=1
    fi
done
if [[ $M2C_FAIL -ne 0 ]]; then
    echo ""
    echo "M2C GATE: FAIL (see $RUN_DIR/m2c-gate-*.log)"
    exit 1
fi
echo ""
echo "M2C GATE: PASS (256 MiB and 512 MiB)"
echo ""
echo "M2C: PASS (scheduler and multiple live processes, 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: M3A
# Milestone 3A: read-only RAM filesystem. The host script generates the
# embedded FFRAMFS1 image and 21 malformed fixtures. The gate validates the
# image at boot, reads four files whole and in 7-byte chunks with host-side
# FNV-1a 64 hash checks, proves two processes keep independent offsets, checks
# documented errors for bad paths/pointers/descriptors and write refusal,
# refuses a full descriptor table, auto-closes open files on fault and exit,
# and proves frames and heap return to baseline.
# ---------------------------------------------------------------------------
echo ""
echo "== M3A read-only RAM filesystem gate: build the dedicated image =="
if ! ./scripts/build.sh --m3a-gate; then
    echo "M3A GATE: FAIL (image build)"
    exit 1
fi

M3A_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M3A RAM filesystem gate: $size =="
    python scripts/m3a_test.py \
        --image build/forgeframe-test-m3a-gate.img \
        --log "$RUN_DIR/m3a-gate-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M3A_FAIL=1
    fi
done
if [[ $M3A_FAIL -ne 0 ]]; then
    echo ""
    echo "M3A GATE: FAIL (see $RUN_DIR/m3a-gate-*.log)"
    exit 1
fi
echo ""
echo "M3A GATE: PASS (256 MiB and 512 MiB)"
echo ""
echo "M3A: PASS (read-only RAM filesystem, 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: M3B
# Milestone 3B: ACPI MADT/IOAPIC interrupt routing, COM1 and PS/2 console
# input, and the built-in user-space shell with restart supervisor. The host
# script drives COM1 over TCP and sends keyboard keys through QMP sendkey.
# ---------------------------------------------------------------------------
echo ""
echo "== M3B interrupt routing, console input and shell gate: build the dedicated image =="
if ! ./scripts/build.sh --m3b-gate; then
    echo "M3B GATE: FAIL (image build)"
    exit 1
fi

M3B_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M3B gate: $size =="
    python scripts/m3b_test.py \
        --image build/forgeframe-test-m3b-gate.img \
        --log "$RUN_DIR/m3b-gate-$size.log" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M3B_FAIL=1
    fi
done
if [[ $M3B_FAIL -ne 0 ]]; then
    echo ""
    echo "M3B GATE: FAIL (see $RUN_DIR/m3b-gate-*.log)"
    exit 1
fi
echo ""
echo "M3B GATE: PASS (256 MiB and 512 MiB)"
echo ""
echo "M3B: PASS (interrupt routing, console input and shell, 256 MiB and 512 MiB)"

# ---------------------------------------------------------------------------
# @@GATE: ASSETS
# Gate 2: real-logo boot screen. The normal build must render the embedded
# logo at 1280x800 (divisor 1) and integer-downscale at 800x600 (divisor 2).
# Malformed-data fixtures are covered by the M3B gate above.
# ---------------------------------------------------------------------------
echo ""
echo "== Gate 2 real-logo boot screen: build the normal image =="
GATE2_FAIL=0
if ! ./scripts/build.sh > $RUN_DIR/gate2-build.log 2>&1; then
    echo "GATE 2: FAIL (normal image build; see $RUN_DIR/gate2-build.log)"
    exit 1
fi
python scripts/screenshot.py \
    --image build/forgeframe.img \
    --png $RUN_DIR/gate2-boot-1280.png \
    --log $RUN_DIR/gate2-boot-1280.log || GATE2_FAIL=1
if ! grep -q "FORGEFRAME: boot screen rendered logo=yes downscale=1 .*frame=1280x800" $RUN_DIR/gate2-boot-1280.log; then
    echo "GATE 2: FAIL (1280x800 logo render log missing)"
    GATE2_FAIL=1
fi
python scripts/screenshot.py \
    --image build/forgeframe.img \
    --png $RUN_DIR/gate2-boot-800.png \
    --log $RUN_DIR/gate2-boot-800.log \
    --resolution 800x600 || GATE2_FAIL=1
if ! grep -q "FORGEFRAME: boot screen rendered logo=yes downscale=2 .*frame=800x600" $RUN_DIR/gate2-boot-800.log; then
    echo "GATE 2: FAIL (800x600 downscale=2 logo render log missing)"
    GATE2_FAIL=1
fi
if [[ $GATE2_FAIL -ne 0 ]]; then
    echo ""
    echo "GATE 2: FAIL (see $RUN_DIR/gate2-boot-*.log)"
    exit 1
fi
echo ""
echo "GATE 2: PASS (real logo at 1280x800, integer downscale=2 at 800x600, malformed fixtures in M3B gate)"
echo ""
echo "BOOT SCREEN: PASS (real logo, scaling and fallback fixtures)"

# ---------------------------------------------------------------------------
# Font compiler negative checks: non-UTF-8 source must report the file and
# byte offset and exit 1 with no traceback; an unreadable/missing source must
# report the file and exit 1 with no traceback.
# ---------------------------------------------------------------------------
echo ""
echo "== font compiler negative checks: non-UTF-8 and unreadable source =="
FONT_NEG_FAIL=0
printf 'glyph U+0041\n\x80' > $RUN_DIR/font-bad-utf8.txt
python scripts/font_asset.py \
    --source $RUN_DIR/font-bad-utf8.txt \
    --out $RUN_DIR/font-bad.bin \
    --manifest $RUN_DIR/font-bad.txt \
    --specimen $RUN_DIR/font-bad.png \
    > $RUN_DIR/font-bad-utf8.out 2> $RUN_DIR/font-bad-utf8.err
FONT_BAD_STATUS=$?
if [[ $FONT_BAD_STATUS -ne 1 ]]; then
    echo "FONT NEGATIVE CHECK: FAIL (non-UTF-8 source exit=$FONT_BAD_STATUS, expected 1)"
    FONT_NEG_FAIL=1
fi
if ! grep -q "$RUN_DIR/font-bad-utf8.txt" $RUN_DIR/font-bad-utf8.err || \
    ! grep -q "byte offset 13" $RUN_DIR/font-bad-utf8.err; then
    echo "FONT NEGATIVE CHECK: FAIL (non-UTF-8 error lacks file or byte offset 13)"
    cat $RUN_DIR/font-bad-utf8.err
    FONT_NEG_FAIL=1
fi
if grep -q "Traceback" $RUN_DIR/font-bad-utf8.err; then
    echo "FONT NEGATIVE CHECK: FAIL (non-UTF-8 source printed a traceback)"
    FONT_NEG_FAIL=1
fi
rm -f $RUN_DIR/font-missing-source.txt
python scripts/font_asset.py \
    --source $RUN_DIR/font-missing-source.txt \
    --out $RUN_DIR/font-missing.bin \
    --manifest $RUN_DIR/font-missing.txt \
    --specimen $RUN_DIR/font-missing.png \
    > $RUN_DIR/font-missing.out 2> $RUN_DIR/font-missing.err
FONT_MISSING_STATUS=$?
if [[ $FONT_MISSING_STATUS -ne 1 ]]; then
    echo "FONT NEGATIVE CHECK: FAIL (missing source exit=$FONT_MISSING_STATUS, expected 1)"
    FONT_NEG_FAIL=1
fi
if ! grep -q "$RUN_DIR/font-missing-source.txt" $RUN_DIR/font-missing.err || \
    ! grep -q "cannot read source" $RUN_DIR/font-missing.err; then
    echo "FONT NEGATIVE CHECK: FAIL (unreadable source error lacks file or reason)"
    cat $RUN_DIR/font-missing.err
    FONT_NEG_FAIL=1
fi
if grep -q "Traceback" $RUN_DIR/font-missing.err; then
    echo "FONT NEGATIVE CHECK: FAIL (unreadable source printed a traceback)"
    FONT_NEG_FAIL=1
fi
if [[ $FONT_NEG_FAIL -ne 0 ]]; then
    echo ""
    echo "FONT NEGATIVE CHECK: FAIL"
    exit 1
fi
echo "FONT NEGATIVE CHECK: PASS (non-UTF-8 byte offset 13 and missing source exit 1 with no traceback)"

# ---------------------------------------------------------------------------
# Font gap check: renders all box-drawing glyphs edge to edge and fails on
# any gap. Verifies canonical edge contact, same-style joins, diagonal corner
# paths and block-element fills/shade edge contact.
# ---------------------------------------------------------------------------
echo ""
echo "== font gap check: box drawing and block elements edge to edge =="
if ! python scripts/font_gap_check.py \
    --source fonts/console/forgeframe-console.txt \
    --out build/generated/box_grid.png; then
    echo "FONT GAP CHECK: FAIL"
    exit 1
fi
echo "FONT GAP CHECK: PASS (box drawing grid rendered edge to edge with no gaps)"

# ---------------------------------------------------------------------------
# Font nearest-match check: downsamples every hand-drawn 16x32 ASCII glyph
# to 8x16 (2x2 block is ink when 2 or more of its 4 pixels are ink), compares
# it with every printable-ASCII 8x16 glyph by Hamming distance, and requires
# the nearest match to be the same character with the documented minimum
# margin over the second nearest (see scripts/font_nearest_match.py).
# ---------------------------------------------------------------------------
echo ""
echo "== font nearest-match check: 16x32 downsample vs all 8x16 ASCII glyphs =="
if ! python scripts/font_nearest_match.py \
    --source fonts/console/forgeframe-console.txt \
    --high-source fonts/console/forgeframe-console-16x32.txt; then
    echo "FONT NEAREST-MATCH CHECK: FAIL"
    exit 1
fi
echo "FONT NEAREST-MATCH CHECK: PASS (all hand-drawn 16x32 glyphs match themselves with margin >= 1)"

# ---------------------------------------------------------------------------
# Font word check: renders the words "forgeframe args readfile readme.txt"
# with the hand-drawn 16x32 ASCII face at 2x (native 16x32 cells) into
# build/generated/word_check.png for visual review of the mixed text.
# ---------------------------------------------------------------------------
echo ""
echo "== font word check: 16x32 text 'forgeframe args readfile readme.txt' =="
if ! python scripts/font_asset.py \
    --out $RUN_DIR/word-check-font.bin \
    --manifest $RUN_DIR/word-check-font.txt \
    --specimen $RUN_DIR/word-check-specimen.png \
    --word-out build/generated/word_check.png \
    > $RUN_DIR/font-word-check.out 2> $RUN_DIR/font-word-check.err; then
    echo "FONT WORD CHECK: FAIL"
    cat $RUN_DIR/font-word-check.err
    exit 1
fi
if [[ ! -s build/generated/word_check.png ]]; then
    echo "FONT WORD CHECK: FAIL (build/generated/word_check.png missing or empty)"
    exit 1
fi
echo "FONT WORD CHECK: PASS (rendered at 2x into build/generated/word_check.png)"

# ---------------------------------------------------------------------------
# Forgeframe icon set: SVG sources, FFICON1 blob, malformed fixtures and sheet.
# The compile is deterministic; the committed blob and manifest must match a
# fresh compile, and icon_check.py runs the strict decoder, fixtures, source
# negative controls, contrast checks, the 16 px nearest-match margin and pixel
# comparisons of the icon sheet and the Start options sheet.
# ---------------------------------------------------------------------------
echo ""
echo "== icon asset: compile SVG sources, check blob, fixtures and sheet =="
ICON_TMP="$RUN_DIR/icons-check"
rm -rf "$ICON_TMP"
mkdir -p "$ICON_TMP"
if ! python scripts/icon_asset.py \
    --out "$ICON_TMP/forgeframe-icons.bin" \
    --manifest "$ICON_TMP/icons.txt" \
    --sheet "$ICON_TMP/sheet.png" \
    --start-options "$ICON_TMP/start_options.png" \
    --fixtures "$ICON_TMP/fixtures" \
    > $RUN_DIR/icons-compile.out 2> $RUN_DIR/icons-compile.err; then
    echo "ICONS: FAIL (icon compile)"
    cat $RUN_DIR/icons-compile.err
    exit 1
fi
if ! cmp -s "$ICON_TMP/forgeframe-icons.bin" assets/icons/forgeframe-icons.bin; then
    echo "ICONS: FAIL (compiled blob differs from committed assets/icons/forgeframe-icons.bin)"
    exit 1
fi
if ! cmp -s "$ICON_TMP/icons.txt" assets/icons/icons.txt; then
    echo "ICONS: FAIL (manifest differs from committed assets/icons/icons.txt)"
    exit 1
fi
if ! python scripts/icon_check.py; then
    echo "ICONS: FAIL (blob, fixtures, sources, sheets, contrast or margin check)"
    exit 1
fi
if ! python scripts/icon_nearest_match.py > $RUN_DIR/icons-nearest-match.out 2> $RUN_DIR/icons-nearest-match.err; then
    echo "ICONS: FAIL (16 px nearest-match check)"
    cat $RUN_DIR/icons-nearest-match.err
    exit 1
fi
echo "ICONS: PASS (27 icons, 216 glyphs, 33 malformed fixtures rejected, sheets match, 16 px nearest-match margin ok)"

# ---------------------------------------------------------------------------
# Brand assets: the SVG sources in assets/brand/src/ render to the committed
# marks, lockup, banner, app icon, ICO, site WebPs, boot logo input and brand
# sheet. brand_asset.py --check renders every asset to a temp directory and
# compares it byte for byte with the committed file, so no brand bitmap is
# hand-edited or AI-generated.
# ---------------------------------------------------------------------------
echo ""
echo "== brand asset: render SVG sources and compare with committed files =="
if ! python scripts/brand_asset.py --check \
    > $RUN_DIR/brand-check.out 2> $RUN_DIR/brand-check.err; then
    echo "BRAND ASSETS: FAIL (brand asset render differs from committed files)"
    cat $RUN_DIR/brand-check.out
    cat $RUN_DIR/brand-check.err
    exit 1
fi
echo "BRAND ASSETS: PASS (marks, lockup, banner, app icon, ICO, site WebPs, boot logo, wordmark and brand sheet match a fresh SVG render)"

# ---------------------------------------------------------------------------
# Wallpaper asset: the compositor embeds a compact generated description of
# the original SVG wallpaper sources in assets/wallpaper/. --check regenerates
# it and compares byte for byte with the committed Rust data.
# ---------------------------------------------------------------------------
echo ""
echo "== wallpaper asset: regenerate from SVG sources and compare with committed data =="
if ! python scripts/wallpaper_asset.py --check \
    > $RUN_DIR/wallpaper-check.out 2> $RUN_DIR/wallpaper-check.err; then
    echo "WALLPAPER ASSETS: FAIL (generated data differs from assets/wallpaper SVG sources)"
    cat $RUN_DIR/wallpaper-check.out
    cat $RUN_DIR/wallpaper-check.err
    exit 1
fi
echo "WALLPAPER ASSETS: PASS (user/src/wallpaper_data.rs matches a fresh SVG source render)"

# ---------------------------------------------------------------------------
# M3C test-only syscall check on the normal build. The normal image has no
# m3c-gate-test feature: its kernel must not contain the gate-only block
# syscall handler, and calling the old number 9 or the reserved test-range
# number 0x7F00 from the shell must return -1 invalid argument without touching
# a disk.
# ---------------------------------------------------------------------------
echo ""
echo "== M3C normal-build syscall check: no test-only block syscall =="
NORMAL_SYSCALL_FAIL=0
if nm -C kernel/target/x86_64-unknown-none/release/forgeframe-kernel \
    > $RUN_DIR/m3c-normal-symbols.txt 2>/dev/null; then
    if grep -qE 'syscall_block|BlockBuffer' $RUN_DIR/m3c-normal-symbols.txt; then
        echo "M3C NORMAL SYSCALL CHECK: FAIL (test-only block symbol present in normal build)"
        NORMAL_SYSCALL_FAIL=1
    fi
else
    echo "M3C NORMAL SYSCALL CHECK: WARN (nm unavailable; symbol check skipped)"
fi
if ! python scripts/screenshot.py \
    --image build/forgeframe.img \
    --png $RUN_DIR/m3c-normal-syscall9.png \
    --log $RUN_DIR/m3c-normal-syscall9.log \
    --send syscheck; then
    echo "M3C NORMAL SYSCALL CHECK: FAIL (normal image shell probe failed)"
    NORMAL_SYSCALL_FAIL=1
fi
if ! grep -q "valid=336 block9=-1 block7f00=-1 pass=yes" $RUN_DIR/m3c-normal-syscall9.log 2>/dev/null; then
    echo "M3C NORMAL SYSCALL CHECK: FAIL (syscalls 9 and 0x7F00 were not both rejected with invalid argument)"
    NORMAL_SYSCALL_FAIL=1
fi
if [[ $NORMAL_SYSCALL_FAIL -ne 0 ]]; then
    echo ""
    echo "M3C NORMAL SYSCALL CHECK: FAIL"
    exit 1
fi
echo ""
echo "M3C NORMAL SYSCALL CHECK: PASS (no block syscall symbol; syscalls 9 and 0x7F00 return -1)"

# ---------------------------------------------------------------------------
# @@GATE: M3C
# Milestone 3C: PCI enumeration (MCFG ECAM when present, legacy CF8/CFC
# fallback) and modern virtio-blk. Each memory size gets a fresh zeroed scratch
# image, a cold write/read/compare boot, a warm reboot on the same scratch
# image, and an absent-device boot. The q35 boot exercises the real MCFG/ECAM
# path; the boot image hash must be unchanged after every set of boots.
# ---------------------------------------------------------------------------
echo ""
echo "== M3C PCI enumeration and virtio-blk gate: build the dedicated image =="
if ! ./scripts/build.sh --m3c-gate; then
    echo "M3C GATE: FAIL (image build)"
    exit 1
fi

M3C_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M3C gate: $size =="
    python scripts/m3c_test.py \
        --image build/forgeframe-test-m3c-gate.img \
        --log-prefix "$RUN_DIR/m3c-gate-$size" \
        --memory "$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M3C_FAIL=1
    fi
done
echo ""
echo "== M3C gate: 256M q35 ECAM (MCFG present) =="
python scripts/m3c_test.py \
    --image build/forgeframe-test-m3c-gate.img \
    --log-prefix $RUN_DIR/m3c-gate-q35-256M \
    --memory 256M \
    --machine q35 \
    --timeout "$TIMEOUT"
if [[ $? -ne 0 ]]; then
    M3C_FAIL=1
fi
if [[ $M3C_FAIL -ne 0 ]]; then
    echo ""
    echo "M3C GATE: FAIL (see $RUN_DIR/m3c-gate-*.log)"
    exit 1
fi
echo ""
echo "M3C GATE: PASS (256 MiB and 512 MiB legacy fallback, plus 256 MiB q35 ECAM)"
echo ""
echo "M3C: PASS (PCI enumeration, modern virtio-blk, scratch persistence and no leaks)"

# ---------------------------------------------------------------------------
# @@GATE: M3D
# Milestone 3D: VFS and FAT32 on modern virtio-blk. Each run uses a fresh
# documented 64 MiB scratch image (512-byte clusters, fixed timestamp
# 1980-01-01 00:00:00). The gate boots cold and warm through the same image,
# checks the log contracts, runs 7-Zip and an independent FAT copy/chain/FSInfo
# audit on the host, and boots a dirty copy to prove a no-write read-only mount.
# The normal-build shell is then driven over /ram and /disk with a scratch disk.
# ---------------------------------------------------------------------------
echo ""
echo "== M3D VFS and FAT32 gate: build the dedicated image =="
if ! ./scripts/build.sh --m3d-gate; then
    echo "M3D GATE: FAIL (image build)"
    exit 1
fi
if ! ./scripts/build.sh > $RUN_DIR/m3d-normal-build.log 2>&1; then
    echo "M3D GATE: FAIL (normal build for the shell check)"
    exit 1
fi

M3D_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M3D gate: $size (cold+warm+host checks+dirty read-only probe) =="
    python scripts/m3d_test.py \
        --image build/forgeframe-test-m3d-gate.img \
        --log-prefix "$RUN_DIR/m3d-gate-$size" \
        --memory "$size" \
        --scratch "$RUN_DIR/m3d-scratch-$size.img" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M3D_FAIL=1
    fi
done
echo ""
echo "== M3D gate: normal-build shell over /ram and /disk (256M q35) =="
python scripts/m3d_test.py \
    --image build/forgeframe-test-m3d-gate.img \
    --log-prefix $RUN_DIR/m3d-gate-shell-256M \
    --memory 256M \
    --machine q35 \
    --scratch $RUN_DIR/m3d-scratch-shell-256M.img \
    --shell-image build/forgeframe.img \
    --timeout "$TIMEOUT"
if [[ $? -ne 0 ]]; then
    M3D_FAIL=1
fi
if [[ $M3D_FAIL -ne 0 ]]; then
    echo ""
    echo "M3D GATE: FAIL (see $RUN_DIR/m3d-gate-*.log)"
    exit 1
fi
echo ""
echo "M3D GATE: PASS (256 MiB and 512 MiB cold+warm+host checks+dirty read-only, plus shell /ram /disk)"
echo ""
echo "M3D: PASS (VFS, FAT32 write safety, 64 MiB scratch workflow and shell commands)"

# ---------------------------------------------------------------------------
# @@GATE: M3E
# Milestone 3E: exec from disk. Each gate run gets a fresh 64 MiB FAT32
# scratch image with the host-staged /disk/bin directory (two valid user ELFs,
# readme.txt, nine M2B malformed ELF fixtures and a 262145-byte oversize ELF).
# The normal-build shell is then driven over /disk/bin, including a crashing
# child program whose death must not restart or kill the shell, and the
# kernel-entry-to-shell marker time is written to resources.txt.
# ---------------------------------------------------------------------------
echo ""
echo "== M3E exec from disk gate: build the dedicated image =="
if ! ./scripts/build.sh --m3e-gate; then
    echo "M3E GATE: FAIL (image build)"
    exit 1
fi
if ! ./scripts/build.sh > $RUN_DIR/m3e-normal-build.log 2>&1; then
    echo "M3E GATE: FAIL (normal build for the shell check)"
    exit 1
fi

echo ""
echo "== M3E host check: static user ELFs (no dynamic relocations, mapped GOT entries) =="
STATIC_ELF_ARGS=()
for elf in build/user/*.elf; do
    STATIC_ELF_ARGS+=(--static-elf "$elf")
done
if ! python scripts/elf_check.py "${STATIC_ELF_ARGS[@]}" > $RUN_DIR/m3e-static-elf-check.txt 2>&1; then
    cat $RUN_DIR/m3e-static-elf-check.txt
    echo ""
    echo "M3E GATE: FAIL (host static ELF check)"
    exit 1
fi
cat $RUN_DIR/m3e-static-elf-check.txt

M3E_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M3E gate: $size (fresh scratch, disk programs and refusals) =="
    python scripts/m3e_test.py \
        --image build/forgeframe-test-m3e-gate.img \
        --log-prefix "$RUN_DIR/m3e-gate-$size" \
        --memory "$size" \
        --scratch "$RUN_DIR/m3e-scratch-$size.img" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M3E_FAIL=1
    fi
done
echo ""
echo "== M3E gate: normal-build shell over /disk/bin (256M) =="
python scripts/m3e_test.py \
    --image build/forgeframe-test-m3e-gate.img \
    --log-prefix $RUN_DIR/m3e-shell-256M \
    --memory 256M \
    --scratch $RUN_DIR/m3e-scratch-shell.img \
    --shell-image build/forgeframe.img \
    --skip-gate \
    --timestamps $RUN_DIR/m3e-shell-timestamps.txt \
    --timeout "$TIMEOUT"
if [[ $? -ne 0 ]]; then
    M3E_FAIL=1
fi
if [[ -f $RUN_DIR/m3e-shell-timestamps.txt ]]; then
    python scripts/resources.py \
        --update-shell-timestamps $RUN_DIR/m3e-shell-timestamps.txt \
        --out $RUN_DIR/resources.txt || echo "RESOURCE REPORT: WARN (could not update kernel-entry-to-shell time)"
fi
if [[ $M3E_FAIL -ne 0 ]]; then
    echo ""
    echo "M3E GATE: FAIL (see $RUN_DIR/m3e-gate-*.log and $RUN_DIR/m3e-shell-*.log)"
    exit 1
fi
echo ""
echo "M3E GATE: PASS (256 MiB and 512 MiB fresh scratch, plus normal-build shell /disk/bin)"
echo ""
echo "M3E: PASS (exec from disk, argument page, refusals, concurrency, crash containment)"

# ---------------------------------------------------------------------------
# @@GATE: M4A
# M4A: user-space compositor and window model.
# ---------------------------------------------------------------------------
echo ""
echo "== M4A compositor gate: build the dedicated images =="
if ! ./scripts/build.sh --m4a-gate; then
    echo "M4A GATE: FAIL (gate image build)"
    exit 1
fi
if ! ./scripts/build.sh --m4a-crash; then
    echo "M4A GATE: FAIL (crash image build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4A GATE: FAIL (desktop image build)"
    exit 1
fi

M4A_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M4A gate: $size (two windows, screenshot pixels, damage, probe, no leaks) =="
    python scripts/m4a_test.py \
        --mode gate \
        --image build/forgeframe-test-m4a-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m4a-gate-$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M4A_FAIL=1
    fi
    echo ""
    echo "== M4A crash gate: $size (compositor fault, console restored) =="
    python scripts/m4a_test.py \
        --mode crash \
        --image build/forgeframe-test-m4a-crash.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m4a-crash-$size" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M4A_FAIL=1
    fi
done
echo ""
echo "== M4A desktop profile: 256M (supervisor starts compositor before shell) =="
python scripts/m4a_test.py \
    --mode desktop \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --log-prefix $RUN_DIR/m4a-desktop-256M \
    --timeout "$TIMEOUT"
if [[ $? -ne 0 ]]; then
    M4A_FAIL=1
fi
if [[ $M4A_FAIL -ne 0 ]]; then
    echo ""
    echo "M4A GATE: FAIL (see $RUN_DIR/m4a-gate-*.log, m4a-crash-*.log and m4a-desktop-*.log)"
    exit 1
fi
echo ""
echo "M4A GATE: PASS (256 MiB and 512 MiB gate and crash, plus desktop profile)"
echo ""
echo "M4A: PASS (compositor, window model, damage tracking, isolation, crash restore, no leaks)"

# ---------------------------------------------------------------------------
# @@GATE: M4B
# M4B: input, focus, cursor, drag and window buffer limits.
# ---------------------------------------------------------------------------
echo ""
echo "== M4B input/focus gate: build the dedicated image =="
if ! ./scripts/build.sh --m4b-gate; then
    echo "M4B GATE: FAIL (gate image build)"
    exit 1
fi

M4B_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M4B gate: $size (QMP mouse/keys, focus, drag screenshot, sync loss, SHM limits, no leaks) =="
    python scripts/m4b_test.py \
        --image build/forgeframe-test-m4b-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m4b-gate-$size" \
        --png "$RUN_DIR/screenshots/m4b-gate-$size.png" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M4B_FAIL=1
    fi
done
if [[ $M4B_FAIL -ne 0 ]]; then
    echo ""
    echo "M4B GATE: FAIL (see $RUN_DIR/m4b-gate-*.log and $RUN_DIR/screenshots/m4b-gate-*.png)"
    exit 1
fi
echo ""
echo "M4B GATE: PASS (256 MiB and 512 MiB)"
echo ""
echo "M4B: PASS (IRQ12 mouse, compositor input/focus/cursor/drag, client isolation, 1920x1080 SHM, no leaks)"

# ---------------------------------------------------------------------------
# @@GATE: M4D
# M4D-core: shared UI toolkit, bitmap text, widgets, damage and idle blocking.
# ---------------------------------------------------------------------------
echo ""
echo "== M4D-core toolkit gate: build the dedicated image =="
if ! ./scripts/build.sh --m4d-gate; then
    echo "M4D GATE: FAIL (gate image build)"
    exit 1
fi

M4D_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M4D-core gate: $size (toolkit pixels, QMP typing/Tab/Enter/list, idle, font fallback, no leaks) =="
    python scripts/m4d_test.py \
        --image build/forgeframe-test-m4d-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m4d-gate-$size" \
        --png "$RUN_DIR/screenshots/m4d-gate-$size.png" \
        --timeout "$TIMEOUT"
    if [[ $? -ne 0 ]]; then
        M4D_FAIL=1
    fi
done
if [[ $M4D_FAIL -ne 0 ]]; then
    echo ""
    echo "M4D GATE: FAIL (see $RUN_DIR/m4d-gate-*.log and $RUN_DIR/screenshots/m4d-gate-*.png)"
    exit 1
fi
echo ""
echo "M4D GATE: PASS (256 MiB and 512 MiB)"
echo ""
echo "M4D: PASS (shared toolkit, bitmap text, widgets, damage, idle blocking, font fallback, no leaks)"

# ---------------------------------------------------------------------------
# @@GATE: M4C
# M4C: desktop shell, taskbar, Start, Quick Settings and notifications.
# ---------------------------------------------------------------------------
echo ""
echo "== M4C desktop shell gate: build the dedicated image =="
if ! ./scripts/build.sh --m4c-gate; then
    echo "M4C GATE: FAIL (gate image build)"
    exit 1
fi

M4C_FAIL=0
for size in 256M 512M; do
    for res in 1280x800 800x600; do
        echo ""
        echo "== M4C gate: $size $res (taskbar, Start, Files launch, Quick Settings, notifications, idle, no leaks) =="
        python scripts/m4c_test.py             --image build/forgeframe-test-m4c-gate.img             --memory "$size"             --resolution "$res"             --log-prefix "$RUN_DIR/m4c-gate-$size-$res"             --png-prefix "$RUN_DIR/screenshots/m4c-gate-$size-$res"             --timeout 240
        if [[ $? -ne 0 ]]; then
            M4C_FAIL=1
        fi
    done
done
if [[ $M4C_FAIL -ne 0 ]]; then
    echo ""
    echo "M4C GATE: FAIL (see $RUN_DIR/m4c-gate-*.log and $RUN_DIR/screenshots/m4c-gate-*/)"
    exit 1
fi
echo ""
echo "M4C GATE: PASS (256 MiB and 512 MiB at 1280x800 and 800x600)"
echo ""
echo "M4C: PASS (taskbar, Start, Files launch, Quick Settings, notifications, fixed clock, idle, no leaks)"

# ---------------------------------------------------------------------------
# @@GATE: M4E
# M4E: Files app and compositor window cap.
# ---------------------------------------------------------------------------
echo ""
echo "== M4E Files app and window-cap gate: build the dedicated image =="
if ! ./scripts/build.sh --m4e-gate; then
    echo "M4E GATE: FAIL (gate image build)"
    exit 1
fi

M4E_FAIL=0
for size in 256M 512M; do
    for res in 1280x800 800x600; do
        echo ""
        echo "== M4E gate: $size $res (window cap, Files QMP flow, disk full, non-ELF, host FAT32 + 7-Zip, no leaks) =="
        M4E_EXTRA=()
        if [[ "$size" == "256M" && "$res" == "1280x800" ]]; then
            M4E_EXTRA=(--compare-poll)
        fi
        python -u scripts/m4e_test.py \
            --image build/forgeframe-test-m4e-gate.img \
            --memory "$size" \
            --resolution "$res" \
            --log-prefix "$RUN_DIR/m4e-gate-$size-$res" \
            --png-prefix "$RUN_DIR/screenshots/m4e-gate-$size-$res" \
            --timeout 240 \
            "${M4E_EXTRA[@]}"
        if [[ $? -ne 0 ]]; then
            M4E_FAIL=1
        fi
    done
done
if [[ $M4E_FAIL -ne 0 ]]; then
    echo ""
    echo "M4E GATE: FAIL (see $RUN_DIR/m4e-gate-*.log, $RUN_DIR/screenshots/m4e-gate-*/ and $RUN_DIR/m4e-gate-*-fat32.json)"
    exit 1
fi
echo ""
echo "M4E GATE: PASS (256 MiB and 512 MiB at 1280x800 and 800x600)"
echo ""
echo "M4E: PASS (Files app, window-cap probe, disk full, non-ELF refusal, host FAT32 and 7-Zip checks, clean unmount, no leaks)"

# ---------------------------------------------------------------------------
# @@GATE: M4F
# M4F: tickless idle and display scaling (100, 125, 150, 200 percent).
# ---------------------------------------------------------------------------
echo ""
echo "== M4F tickless idle and display scaling gate: build the dedicated image =="
if ! ./scripts/build.sh --m4f-gate; then
    echo "M4F GATE: FAIL (gate image build)"
    exit 1
fi
echo ""
echo "== M4F gate: tickless idle, clock wake, sleep probe, scale rule + override matrix, screenshots =="
python -u scripts/m4f_test.py \
    --image build/forgeframe-test-m4f-gate.img \
    --memory 256M \
    --log-prefix $RUN_DIR/m4f-gate \
    --png-prefix $RUN_DIR/screenshots/m4f-gate \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4F GATE: FAIL (see $RUN_DIR/m4f-gate-*.log and $RUN_DIR/screenshots/m4f-gate/)"
    exit 1
fi
echo ""
echo "== M4F gate: 512 MiB scale-200 configuration =="
python -u scripts/m4f_test.py \
    --image build/forgeframe-test-m4f-gate.img \
    --memory 512M \
    --only scale-200 \
    --log-prefix $RUN_DIR/m4f-gate-512M \
    --png-prefix $RUN_DIR/screenshots/m4f-gate-512M \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4F GATE: FAIL (see $RUN_DIR/m4f-gate-512M-*.log and $RUN_DIR/screenshots/m4f-gate-512M/)"
    exit 1
fi
echo ""
echo "M4F GATE: PASS (tickless one-shot idle and scaling at 100, 125, 150 and 200 percent at 256 MiB, plus 200 percent at 512 MiB)"
echo ""
echo "M4F: PASS (fewer idle timer IRQs, on-time clock/sleep wake, scale rule + boot override, unclipped scaled layouts, screenshots)"

# ---------------------------------------------------------------------------
# @@GATE: M4F-STRESS
# M4F stabilisation stress gate: 10,000 sleep/wake and input/wake cycles,
# tickless idle on, plus 2,000 characters typed via QMP while moving the mouse.
# ---------------------------------------------------------------------------
echo ""
echo "== M4F stress gate: build the dedicated image =="
if ! ./scripts/build.sh --m4f-stress; then
    echo "M4F STRESS GATE: FAIL (gate image build)"
    exit 1
fi
echo ""
echo "== M4F stress gate: 10,000 sleep/wake + 10,000 input/wake cycles, 2,000-char exact text with mouse motion =="
python -u scripts/m4f_stress_test.py \
    --image build/forgeframe-test-m4f-stress.img \
    --memory 512M \
    --log $RUN_DIR/m4f-stress.log \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4F STRESS GATE: FAIL (see $RUN_DIR/m4f-stress.log and $RUN_DIR/m4f-stress-qmp.log)"
    exit 1
fi
echo ""
echo "M4F STRESS GATE: PASS (tickless sleep/wake and input/wake stress plus exact 2,000-character QMP text with mouse motion)"

# ---------------------------------------------------------------------------
# @@GATE: ENABLERS
# M4V visual enablers gate: PAT write-combining framebuffer and copy benchmark,
# clock_ns source and 120-frame pacing probe, anonymous memory caps/release,
# 10-second idle timer IRQ count, and the 1920x1080 and 2560x1440 boot profiles.
# ---------------------------------------------------------------------------
echo ""
echo "== M4V enablers gate: build the gate image and the 1920x1080 and 2560x1440 profiles =="
if ! ./scripts/build.sh --m4v-enablers-gate; then
    echo "M4V ENABLERS GATE: FAIL (gate image build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop-1080p; then
    echo "M4V ENABLERS GATE: FAIL (1920x1080 desktop image build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop-1440p; then
    echo "M4V ENABLERS GATE: FAIL (2560x1440 desktop image build)"
    exit 1
fi
echo ""
echo "== M4V enablers gate: PAT, clock/pacing, anon memory, idle IRQ, resolution profiles =="
python -u scripts/m4_enablers_test.py \
    --mode all \
    --image build/forgeframe-test-m4v-enablers.img \
    --desktop-1080p build/forgeframe-desktop-1080p.img \
    --desktop-1440p build/forgeframe-desktop-1440p.img \
    --memory 256M \
    --log-prefix "$RUN_DIR/m4v-enablers" \
    --png-prefix "$RUN_DIR/screenshots/m4v" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4V ENABLERS GATE: FAIL (see $RUN_DIR/m4v-enablers-*.log and $RUN_DIR/screenshots/m4v-*.png)"
    exit 1
fi
echo ""
echo "M4V ENABLERS GATE: PASS (PAT write-combining, clock source and 120-frame pacing, anon memory caps and release with no leaks, one idle timer IRQ in 10 s, 1920x1080 125% and 2560x1440 150% profiles)"

# ---------------------------------------------------------------------------
# @@GATE: M4I
# M4I: Editor app (Files launch, editing, picker, prompts, line endings,
# size limit, /ram read-only, host FAT32 check).
# ---------------------------------------------------------------------------
echo ""
echo "== M4I Editor gate: build the desktop image =="
if ! ./scripts/build.sh --desktop; then
    echo "M4I GATE: FAIL (desktop image build)"
    exit 1
fi
echo ""
echo "== M4I Editor gate: QMP flow, screenshots, host FAT32 check =="
python -u scripts/m4i_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --resolution 1280x800 \
    --log-prefix "$RUN_DIR/m4i-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4i-gate" \
    --scratch "$RUN_DIR/m4i-scratch.img" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4I GATE: FAIL (see $RUN_DIR/m4i-gate.log, $RUN_DIR/m4i-gate-fat32.json and $RUN_DIR/screenshots/m4i-gate/)"
    exit 1
fi
echo ""
echo "M4I GATE: PASS (Files opens Editor for .txt/.cfg; type/select/cut/paste/undo/redo/save/reopen; picker; Save/Don't save/Cancel prompt; LF/CRLF preserved; invalid UTF-8 kept; 64 KiB limit; /ram read-only; host FAT32 check)"
echo ""
echo "M4I: PASS (Editor app, Files launch for .txt/.cfg, screenshots, host FAT32 checks)"

# ---------------------------------------------------------------------------
# @@GATE: M4J
# M4J: Desktop usability (shared clipboard, context menus, shortcuts, file
# associations, drag-and-drop design doc, host FAT32 check).
# ---------------------------------------------------------------------------
echo ""
echo "== M4J Desktop usability gate: build user programs and desktop image =="
if ! ./scripts/build-user.sh; then
    echo "M4J GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4J GATE: FAIL (desktop image build)"
    exit 1
fi
echo ""
echo "== M4J Desktop usability gate: QMP flow, screenshots, host FAT32 check =="
python -u scripts/m4j_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --resolution 1280x800 \
    --log-prefix "$RUN_DIR/m4j-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4j-gate" \
    --scratch "$RUN_DIR/m4j-scratch.img" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4J GATE: FAIL (see $RUN_DIR/m4j-gate.log, $RUN_DIR/m4j-gate-fat32.json and $RUN_DIR/screenshots/m4j-gate/)"
    exit 1
fi
echo ""
echo "M4J GATE: PASS (shared clipboard Editor/Terminal and owner exit; Files/Editor/Terminal context menus with mouse and keyboard and screenshots; Editor shortcuts and Save As; Terminal Ctrl+V paste and Ctrl+C cancel-line; central file associations and unsupported message; focus isolation; no leak errors; host FAT32 check)"
echo ""
echo "M4J: PASS (desktop usability, screenshots, host FAT32 checks)"

# ---------------------------------------------------------------------------
# @@GATE: M4K
# M4K: Settings app (live theme/accent/wallpaper, auth, persistence,
# malformed fixtures, read-only warning, idle 0 pixels, host FAT32 check).
# ---------------------------------------------------------------------------
echo ""
echo "== M4K Settings gate: QMP flow, live pixel checks, persistence and malformed fixtures =="
python -u scripts/m4k_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --log-prefix "$RUN_DIR/m4k-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4k-gate" \
    --scratch "$RUN_DIR/m4k-scratch.img" \
    --timeout 120
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4K GATE: FAIL (see $RUN_DIR/m4k-gate*.log, $RUN_DIR/m4k-gate.log-fat32.json and $RUN_DIR/screenshots/m4k-gate/)"
    exit 1
fi
echo ""
echo "M4K GATE: PASS (Settings from Start, taskbar pin and Quick Settings link; live theme/accent/wallpaper pixel checks including high-contrast accent ignore; accent on focus border, selection, primary buttons and Start mark; compositor refuses unfocused/no-input/minimised requests; saved file persists on warm reboot; wiped file gives defaults; bad UTF-8, oversize, unknown keys and bad colours fall back; dirty read-only volume warns and still applies live; idle 0 pixels; host FAT32 check; no leaks)"
echo ""
echo "M4K: PASS (Settings app, persistence, authorisation, host FAT32 check)"

# ---------------------------------------------------------------------------
# @@GATE: M4L
# M4L: Files Windows 11 parity (command bar, search, editable address bar,
# shortcuts, context menus, date order, Properties, Recycle Bin, restart).
# ---------------------------------------------------------------------------
echo ""
echo "== M4L Files parity gate: build the M4E gate image with clean M4L fixtures =="
if ! ./scripts/build.sh --m4e-gate; then
    echo "M4L GATE: FAIL (gate image build)"
    exit 1
fi
echo ""
echo "== M4L Files parity gate: three-boot QMP flow, host FAT32 and 7-Zip =="
python -u scripts/m4l_test.py \
    --image build/forgeframe-test-m4e-gate.img \
    --memory 256M \
    --log-prefix "$RUN_DIR/m4l-gate" \
    --scratch "$RUN_DIR/m4l-scratch.img" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4L GATE: FAIL (see $RUN_DIR/m4l-gate-boot*.log, $RUN_DIR/m4l-gate*-fat32.json)"
    exit 1
fi
echo ""
echo "M4L GATE: PASS (command bar New/Cut/Copy/Paste/Rename/Delete/Sort/View, search filter, editable address bar and Ctrl+L, Files shortcuts, item/empty/recycle context menus, Sort by Date modified, day-first Australian date and 12-hour clock, Properties values, Delete to /disk/\$RECYCLE.BIN with index, folder move to bin, Restore, Empty, Shift+Delete permanent confirm, second boot bin survival, hidden+system Recycle Bin attributes in stat/readdir/host FAT32/7-Zip and repair of an existing bin after attributes are cleared, host FAT32 clean without --allow-dirty and 7-Zip check)"
echo ""
echo "M4L: PASS (Files Windows 11 parity, Recycle Bin, host FAT32 and 7-Zip)"

# ---------------------------------------------------------------------------
# @@GATE: M4L2
# M4L2: input coalescing (200 unpaced characters in Files, Editor and
# Terminal) and Files parity fixes (recursive folder copy, Delete without
# confirmation, Ctrl+Z undo).
# ---------------------------------------------------------------------------
echo ""
echo "== M4L2 gate: build user programs and desktop image =="
if ! ./scripts/build-user.sh; then
    echo "M4L2 GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4L2 GATE: FAIL (desktop image build)"
    exit 1
fi
echo ""
echo "== M4L2 gate: unpaced typing, recursive folder copy, Delete/Ctrl+Z, host FAT32 check =="
python -u scripts/m4l2_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --resolution 1280x800 \
    --log-prefix "$RUN_DIR/m4l2-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4l2-gate" \
    --scratch "$RUN_DIR/m4l2-scratch.img" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4L2 GATE: FAIL (see $RUN_DIR/m4l2-gate.log and $RUN_DIR/m4l2-gate-fat32.json)"
    exit 1
fi
echo ""
echo "M4L2 GATE: PASS (Files, Editor and Terminal accept 200 unpaced characters with exact text and no key drops; folder copy recurses with progress; normal Delete needs no confirm; Shift+Delete still confirms; Ctrl+Z restores the last Recycle Bin delete; host FAT32 check)"
echo ""
# ---------------------------------------------------------------------------
# @@GATE: M4L3
# M4L3: Terminal runs /disk/bin programs over pipes (bigout, stdin, crashout,
# ping -t Ctrl+C, close during run, failing spawn, no leaks) and the network
# tray icon, tooltip and Quick Settings tile show the connection state.
# ---------------------------------------------------------------------------
echo ""
echo "== M4L3 gate: build user programs and desktop image =="
if ! ./scripts/build-user.sh; then
    echo "M4L3 GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4L3 GATE: FAIL (desktop image build)"
    exit 1
fi
echo ""
echo "== M4L3 gate: Terminal programs over pipes, network tray icon, tooltip and Quick Settings tile =="
python -u scripts/m4l3_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --resolution 1280x800 \
    --log-prefix "$RUN_DIR/m4l3-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4l3-gate" \
    --scratch "$RUN_DIR/m4l3-scratch.img" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4L3 GATE: FAIL (see $RUN_DIR/m4l3-gate.log)"
    exit 1
fi
echo ""
echo "M4L3 GATE: PASS (Terminal runs /disk/bin programs over pipes, Ctrl+C kills ping -t, close kills and reaps the child with no leaks, failing spawn closes four pipe ends, and the network tray icon, tooltip and Quick Settings tile show connected/no-link/no-IP states)"
echo ""
echo "M4L2: PASS (input coalescing and Files parity fixes)"

# @@GATE: M4V1
# M4V-1 UI font: FFFONT2 host parser/fixtures/scales, shared read-only
# compositor font, write probe and missing/invalid font fallback.
echo ""
echo "== M4V-1 UI font gate: host parser, malformed fixtures and specimen =="
if ! python scripts/ui_font_check.py; then
    echo "M4V1 GATE: FAIL (ui_font_check.py)"
    exit 1
fi
echo ""
echo "== M4V-1 UI font gate: build user programs and desktop image =="
if ! ./scripts/build-user.sh; then
    echo "M4V1 GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4V1 GATE: FAIL (desktop image build)"
    exit 1
fi
for mode in valid missing invalid; do
    echo ""
    echo "== M4V-1 UI font gate: runtime mode=$mode =="
    python -u scripts/m4v1_test.py         --mode "$mode"         --image build/forgeframe-desktop.img         --memory 256M         --resolution 1280x800         --log-prefix "$RUN_DIR/m4v1-gate"         --png-prefix "$RUN_DIR/screenshots/m4v1-gate"         --scratch "$RUN_DIR/m4v1-gate-$mode.img"         --capture "$RUN_DIR/screenshots/m4v1-gate/files-$mode.png"         --timeout 300
    if [[ $? -ne 0 ]]; then
        echo ""
        echo "M4V1 GATE: FAIL in mode=$mode (see $RUN_DIR/m4v1-gate-$mode.log and $RUN_DIR/screenshots/m4v1-gate/)"
        exit 1
    fi
done
echo ""
echo "M4V1 GATE: PASS (FFFONT2 parser, 25 malformed fixtures and four per-scale blobs; compositor builds one shared read-only object for the active scale (100%=307,975 bytes/76 pages), unmaps its writable map and seals it with shm_seal_ro (seal=ok); shell, Files, Editor and Settings map it read-only and log source=shm-ro; Files and m4v1-probe render the same text (bin docs system) from the same object with anti-aliased pixels; a writable shm_map of the font handle is refused with -3; system-wide font memory 311,296 bytes shared vs 2,093,056 bytes per app before; /disk/bin/m4v1-probe write to the read-only mapping faults with user-write-denied and kills only the probe while Terminal keeps running commands; missing font logs ui-font-missing and invalid font logs font2-bad-magic/ui-font-invalid, both fall back to console-font; Files /disk has bin, docs, system)"
echo "M4V1: PASS (shared read-only UI font build, parser, scales, probe and fallback)"
echo ""

# @@GATE: M4V1C
# M4V-1 Part C Stage 1: premultiplied AA renderer, 1 px alpha strokes,
# gradients, 9-slice shadows, mica/acrylic backgrounds, surface tokens and
# idle zero-copy pixel checks in dark, light and high contrast.
echo ""
echo "== M4V-1 Part C gate: build user programs and desktop image =="
if ! ./scripts/build-user.sh; then
    echo "M4V1C GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4V1C GATE: FAIL (desktop image build)"
    exit 1
fi
echo ""
echo "== M4V-1 Part C gate: settled pixel checks at 1920x1080 125% =="
python -u scripts/m4v1c_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --log-prefix "$RUN_DIR/m4v1c-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4v1c-gate" \
    --capture "$RUN_DIR/screenshots/m4v1c-gate/files-dark.png" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4V1C GATE: FAIL (see $RUN_DIR/m4v1c-gate-*.log and $RUN_DIR/screenshots/m4v1c-gate/)"
    exit 1
fi
echo ""
echo "M4V1C GATE: PASS (premultiplied AA renderer, 1 px alpha strokes, gradients, four precomputed 9-slice shadow levels, mica window title bars and acrylic Start flyouts with fine noise in dark/light, high contrast with no blur/tint/shadow, focused accent stroke and stronger shadow, taskbar surface layers, idle copies 0 pixels, ELF headroom and cache bytes reported)"
echo "M4V1C: PASS (visual renderer, shadows, mica/acrylic and idle)"
echo ""

# @@GATE: M4V2
# M4V-2: motion on clock_ns/wait_event_ns with snap on input and reduced
# motion, FFICON2 full-colour AA icons (sealed read-only shared blob), AA
# cursor with soft shadow, bilinear+dither blur report, native wallpapers
# for 1920x1080 and 2560x1440, idle zero-copy and 1 timer IRQ per 10 s.
echo ""
echo "== M4V-2 gate: motion, FFICON2 icons, cursor and native wallpapers =="
if ! ./scripts/build-user.sh; then
    echo "M4V2 GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --desktop; then
    echo "M4V2 GATE: FAIL (desktop image build)"
    exit 1
fi
python -u scripts/m4v2_test.py
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4V2 GATE: FAIL (see build/logs/m4v2-gate/)"
    exit 1
fi
echo "M4V2: PASS (motion, FFICON2 icons, cursor, blur report, native wallpapers, idle)"
echo ""

# @@GATE: M4H
# M4H: window close protocol, Terminal app, Files close confirmation and the
# bounded non-responsive close timeout.
# ---------------------------------------------------------------------------
if [[ ! -f build/forgeframe-desktop.img ]]; then
    echo "== M4H gate: build user programs and desktop image =="
    if ! ./scripts/build-user.sh; then
        echo "M4H GATE: FAIL (user build)"
        exit 1
    fi
    if ! ./scripts/build.sh --desktop; then
        echo "M4H GATE: FAIL (desktop image build)"
        exit 1
    fi
fi
echo ""
echo "== M4H gate: Terminal built-ins/scrollback, Files copy close confirm/cancel, silent-client timeout =="
python -u scripts/m4h_test.py \
    --image build/forgeframe-desktop.img \
    --memory 256M \
    --resolution 1280x800 \
    --log-prefix "$RUN_DIR/m4h-gate" \
    --png-prefix "$RUN_DIR/screenshots/m4h-gate" \
    --scratch "$RUN_DIR/m4h-scratch.img" \
    --timeout 360
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M4H GATE: FAIL (see $RUN_DIR/m4h-gate.log, $RUN_DIR/m4h-gate-fat32.json and $RUN_DIR/screenshots/m4h-gate/)"
    exit 1
fi
echo ""
echo "M4H GATE: PASS (Terminal from Start with built-ins and scrollback; Files close Cancel resumes copy, Close removes partial; non-responsive client timed out and cleaned up; toolkit demo close covered by M4C chrome-close)"
echo ""
echo "M4H: PASS (close protocol, bounded timeout, Terminal, Files close confirmation)"

# ---------------------------------------------------------------------------
# @@GATE: M5A
# M5A: FAT32 unlink without a FAT scan, pipes, stdio redirection and kill.
# ---------------------------------------------------------------------------
echo ""
echo "== M5A gate: build the dedicated image =="
if ! ./scripts/build.sh --m5a-gate; then
    echo "M5A GATE: FAIL (gate image build)"
    exit 1
fi
M5A_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M5A gate: $size (FAT32 unlink 200 files without a scan, pipes/stdio/kill, host FAT32, no leaks) =="
    python -u scripts/m5a_test.py \
        --image build/forgeframe-test-m5a-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m5a-gate-$size" \
        --scratch "$RUN_DIR/m5a-scratch-$size.img" \
        --timeout 300
    if [[ $? -ne 0 ]]; then
        M5A_FAIL=1
    fi
done
if [[ $M5A_FAIL -ne 0 ]]; then
    echo ""
    echo "M5A GATE: FAIL (see $RUN_DIR/m5a-gate-*.log and $RUN_DIR/m5a-gate-*-fat32.json)"
    exit 1
fi
echo ""
echo "M5A GATE: PASS (256 MiB and 512 MiB: FAT32 unlink without a scan, FSInfo matches actual free space, pipes/stdio/kill, no frame/heap/fd/pipe leaks)"
echo ""
echo "M5A: PASS (FAT32 unlink without scan, pipes, stdio redirection, kill)"

# ---------------------------------------------------------------------------
# @@GATE: M5B
# M5B: virtio-net modern PCI, ARP, IPv4 and ICMP echo over QEMU user-mode
# networking, with a host socket peer, pcap evidence, malformed fixtures, a
# bounded-queue frame flood during a runnable user process, tickless idle and
# an absent-device boot.
# ---------------------------------------------------------------------------
echo ""
echo "== M5B gate: build the dedicated image =="
if ! ./scripts/build.sh --m5b-gate; then
    echo "M5B GATE: FAIL (gate image build)"
    exit 1
fi
M5B_FAIL=0
for size in 256M 512M; do
    echo ""
    echo "== M5B gate: $size (virtio-net, ARP/ICMP echo, malformed fixtures, flood, tickless idle, pcap) =="
    python -u scripts/m5b_test.py \
        --image build/forgeframe-test-m5b-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m5b-gate-$size" \
        --timeout 300
    if [[ $? -ne 0 ]]; then
        M5B_FAIL=1
    fi
done
echo ""
echo "== M5B gate: absent device (no network device attached) =="
python -u scripts/m5b_test.py \
    --image build/forgeframe-test-m5b-gate.img \
    --memory 256M \
    --log-prefix "$RUN_DIR/m5b-gate-absent" \
    --timeout 300 \
    --absent
if [[ $? -ne 0 ]]; then
    M5B_FAIL=1
fi
if [[ $M5B_FAIL -ne 0 ]]; then
    echo ""
    echo "M5B GATE: FAIL (see $RUN_DIR/m5b-gate-*.log and $RUN_DIR/m5b-gate-*.pcap)"
    exit 1
fi
echo ""
echo "M5B GATE: PASS (256 MiB and 512 MiB: ARP gateway, ICMP echo both ways, malformed fixtures dropped/counted, bounded RX queue flood with scheduler progress, tickless idle, no leaks, pcap evidence; absent device boots normally)"
echo ""
echo "M5B-1: PASS (virtio-net, ARP, IPv4, ICMP echo)"

# ---------------------------------------------------------------------------
# @@GATE: M5B2
# M5B-2: DHCP client, kernel UDP, DNS resolver and network syscalls, then the
# Windows-familiar /disk/bin network tools from the normal shell.
# ---------------------------------------------------------------------------
echo ""
echo "== M5B-2 gate: build the dedicated image =="
if ! ./scripts/build.sh --m5b2-gate; then
    echo "M5B-2 GATE: FAIL (gate image build)"
    exit 1
fi
M5B2_FAIL=0
for size in 256M 512M; do
    for mode in online peer fallback; do
        echo ""
        echo "== M5B-2 gate ($size, $mode): DHCP, UDP, DNS, syscalls, fixtures, pcap =="
        python -u scripts/m5b2_test.py \
            --image build/forgeframe-test-m5b2-gate.img \
            --mode "$mode" \
            --memory "$size" \
            --log-prefix "$RUN_DIR/m5b2-gate-$mode-$size" \
            --timeout 300
        if [[ $? -ne 0 ]]; then
            M5B2_FAIL=1
        fi
    done
done
if [[ $M5B2_FAIL -ne 0 ]]; then
    echo ""
    echo "M5B-2 GATE: FAIL (see $RUN_DIR/m5b2-gate-*.log and $RUN_DIR/m5b2-gate-*.pcap)"
    exit 1
fi
echo ""
echo "== M5B-2 gate: normal build + /disk/bin network tools from the shell =="
if ! ./scripts/build.sh > "$RUN_DIR/m5b2-normal-build.log" 2>&1; then
    echo "M5B-2 GATE: FAIL (normal image build; see $RUN_DIR/m5b2-normal-build.log)"
    exit 1
fi
python -u scripts/m5b2_shell_test.py \
    --image build/forgeframe.img \
    --log-prefix "$RUN_DIR/m5b2-gate-shell" \
    --timeout 180
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M5B-2 GATE: FAIL (shell tool output; see $RUN_DIR/m5b2-gate-shell.log and .pcap)"
    exit 1
fi
echo ""
echo "M5B-2 GATE: PASS (256 MiB and 512 MiB online/peer/fallback: DHCP lease, renewal, rebind, expiry and fallback; malformed DHCP/DNS fixtures dropped/counted; UDP checksum, closed-port unreachable and queue overflow; DNS cache/TTL; ICMP echo; flood scheduler progress; tickless idle; no leaks; pcap per run; shell tools output checked)"
echo ""
echo "M5B-2: PASS (DHCP, UDP, DNS, net_info/icmp_echo/dns_resolve, ping/ipconfig/nslookup/hostname)"

# ---------------------------------------------------------------------------
# @@GATE: M5C
# M5C: real FAT32 timestamps + stat, ACPI shutdown/restart, process list and
# role-based kill rules. One scratch disk, two boots: restart then power off.
# ---------------------------------------------------------------------------
echo ""
echo "== M5C gate: build the dedicated image =="
if ! ./scripts/build.sh --m5c-gate; then
    echo "M5C GATE: FAIL (gate image build)"
    exit 1
fi
echo ""
echo "== M5C gate: FAT32 timestamps/stat, restart + power off, process list/kill =="
python -u scripts/m5c_test.py \
    --image build/forgeframe-test-m5c-gate.img \
    --memory 256M \
    --log-prefix "$RUN_DIR/m5c-gate" \
    --scratch "$RUN_DIR/m5c-scratch.img" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    echo ""
    echo "M5C GATE: FAIL (see $RUN_DIR/m5c-gate.log and $RUN_DIR/m5c-gate-fat32.json)"
    exit 1
fi
echo ""
echo "M5C GATE: PASS (host dates preserved, current wall-clock timestamps in 7-Zip, rename keeps created time, seconds-apart ordering, stat/readdir metadata, set_attr hidden/system/read-only on a file and folder with other bits, /ram and missing paths refused and attrs visible in stat/readdir/FAT32 checker/7-Zip, process list, CPU ticks rise, shell kill, compositor/non-shell refusals, malformed FADT fixtures rejected, restart + power-off exit QEMU, clean FAT32 after copy-during-shutdown)"
echo ""
echo "M5C: PASS (FAT32 timestamps + stat, shutdown/restart, process list and kill rules)"

# ---------------------------------------------------------------------------
# @@GATE: M5P
# M5P: wait_event (syscall 37) readiness, error contract, blocked wakes,
# EOF/broken pipe, kill while blocked, >10 KiB child output plus messages,
# 10,000 wait/wake cycles and a tickless timeout at 256M and 512M.
# ---------------------------------------------------------------------------
echo ""
echo "== M5P gate: build the dedicated image =="
if ! ./scripts/build.sh --m5p-gate; then
    echo "M5P GATE: FAIL (gate image build)"
    exit 1
fi
for size in 256M 512M; do
    echo ""
    echo "== M5P gate ($size): wait_event readiness, wakes, cycles and tickless timeout =="
    python -u scripts/m5p_test.py         --image build/forgeframe-test-m5p-gate.img         --memory "$size"         --log-prefix "$RUN_DIR/m5p-gate-$size"         --scratch "$RUN_DIR/m5p-scratch-$size.img"         --timeout 300
    if [[ $? -ne 0 ]]; then
        echo ""
        echo "M5P GATE: FAIL at $size (see $RUN_DIR/m5p-gate-$size.log)"
        exit 1
    fi
done
echo ""
echo "M5P GATE: PASS (256 MiB and 512 MiB: message/pipe queues, both ready, timeout, poll/peek, EOF, broken pipe, kill while blocked, 12288-byte child output with 30 messages, 10,000 cycles, tickless deadline, no frame/heap/fd/pipe leaks)"
echo ""
echo "M5P: PASS (wait_event syscall 37)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: NVME
# NVMe: block layer dispatch, NVMe driver (MSI-X/INTx/poll), read-only GPT,
# mount write rules (Forgeframe GUID plus forgeframe.nvme_write serial),
# physical-disk write protection, timeout recovery, user VFS persistence,
# read-only mounts (attribute, mismatched serial), Windows-style layout
# unmounted (ESP, MSR, NTFS, recovery), absent
# device at 256M and 512M.
# ---------------------------------------------------------------------------
echo ""
echo "== NVMe gate: build user programs and gate image =="
if ! ./scripts/build-user.sh; then
    echo "NVME GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --nvme-gate; then
    echo "NVME GATE: FAIL (gate image build)"
    exit 1
fi
for size in 256M 512M; do
    echo ""
    echo "== NVMe gate ($size): block layer, NVMe driver, GPT, mount rules, write protection, timeout, user persistence =="
    python -u scripts/nvme_test.py \
        --image build/forgeframe-test-nvme-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/nvme-gate-$size" \
        --timeout 300
    if [[ $? -ne 0 ]]; then
        echo ""
        echo "NVME GATE: FAIL at $size (see $RUN_DIR/nvme-gate-$size-*.log)"
        exit 1
    fi
done
echo ""
echo "NVME GATE: PASS (256 MiB and 512 MiB: cold/warm/polled read-write boots with Forgeframe GUID and serial match, 20 GPT + 5 CQE + 5 PRP fixtures, 4096-byte blocks, end-of-disk and past-end checks, write protection, timeout fail-closed and recovery, user file persistence across reboot, read-only attribute and serial mismatch read-only mounts with unchanged image hash, Windows-style GPT layout unmounted with unchanged image hash, absent device, no frame/heap/process leaks)"
echo ""
echo "NVME: PASS (NVMe block layer, read-only GPT, mount rules and physical-disk write protection)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: AHCI
# AHCI (SATA): block layer dispatch, AHCI driver (MSI/INTx/poll, BIOS/OS
# handoff, port reset, IDENTIFY, READ/WRITE DMA EXT), MBR and GPT FAT32 mounts
# (Forgeframe GUID plus the shared forgeframe.nvme_write serial rule),
# physical-disk write protection, timeout recovery, user VFS persistence,
# read-only MBR, read-only-attribute, mismatched-serial and Windows-style
# layout unmounted boots
# with unchanged image hashes, absent device at 256M and 512M.
# ---------------------------------------------------------------------------
echo ""
echo "== AHCI gate: build user programs and gate image =="
if ! ./scripts/build-user.sh; then
    echo "AHCI GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --ahci-gate; then
    echo "AHCI GATE: FAIL (gate image build)"
    exit 1
fi
for size in 256M 512M; do
    echo ""
    echo "== AHCI gate ($size): AHCI driver, MBR/GPT mounts, write protection, timeout, user persistence =="
    python -u scripts/ahci_test.py \
        --image build/forgeframe-test-ahci-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/ahci-gate-$size" \
        --timeout 300
    if [[ $? -ne 0 ]]; then
        echo ""
        echo "AHCI GATE: FAIL at $size (see $RUN_DIR/ahci-gate-$size-*.log)"
        exit 1
    fi
done
echo ""
echo "AHCI GATE: PASS (256 MiB and 512 MiB: cold/warm/polled GPT read-write boots, MBR read-only boot, read-only-attribute and serial-mismatch read-only mounts with unchanged image hashes, Windows-style GPT layout unmounted with unchanged image hash, 20 GPT + 36 AHCI fixtures, 4096-byte blocks, end-of-disk and past-end checks, write protection, timeout fail-closed and recovery, user file persistence across reboot, absent device, no frame/heap/process leaks)"
echo ""
echo "AHCI: PASS (AHCI SATA block driver, MBR/GPT mount rules and physical-disk write protection)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: E1000
# Intel e1000/e1000e: RX/TX rings with driver-owned DMA, link status, MAC
# from EEPROM or RAL/RAH, interrupts, untrusted descriptor lengths and status,
# and the full M5B-2 peer scenario (DHCP, ICMP ping, DNS, UDP, malformed
# fixtures, frame flood, leak checks) on QEMU e1000 and e1000e, plus an online
# DHCP/DNS run on e1000.
# ---------------------------------------------------------------------------
echo ""
echo "== E1000 gate: build user programs and gate image =="
if ! ./scripts/build-user.sh; then
    echo "E1000 GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --e1000-gate; then
    echo "E1000 GATE: FAIL (gate image build)"
    exit 1
fi
E1000_FAIL=0
for device in e1000 e1000e; do
    for size in 256M 512M; do
        echo ""
        echo "== E1000 gate ($size, $device, peer): rings, MAC, DHCP, ping, DNS, fixtures, flood, leaks =="
        python -u scripts/m5b2_test.py \
            --image build/forgeframe-test-e1000-gate.img \
            --mode peer \
            --memory "$size" \
            --net-device "$device" \
            --log-prefix "$RUN_DIR/e1000-gate-$device-peer-$size" \
            --timeout 300
        if [[ $? -ne 0 ]]; then
            E1000_FAIL=1
        fi
    done
done
echo ""
echo "== E1000 gate (256M, e1000, online): slirp DHCP and DNS =="
python -u scripts/m5b2_test.py \
    --image build/forgeframe-test-e1000-gate.img \
    --mode online \
    --memory 256M \
    --net-device e1000 \
    --log-prefix "$RUN_DIR/e1000-gate-e1000-online-256M" \
    --timeout 300
if [[ $? -ne 0 ]]; then
    E1000_FAIL=1
fi
if [[ $E1000_FAIL -ne 0 ]]; then
    echo ""
    echo "E1000 GATE: FAIL (see $RUN_DIR/e1000-gate-*.log and $RUN_DIR/e1000-gate-*.pcap)"
    exit 1
fi
echo ""
echo "E1000 GATE: PASS (QEMU e1000 and e1000e at 256 MiB and 512 MiB: driver-owned RX/TX rings, EEPROM/RAL-RAH MAC, link up, MSI/INTx completion, untrusted descriptor fixtures, DHCP lease/renew/rebind/expiry, ICMP ping, DNS fixtures/cache/TTL, UDP fixtures, 4000-frame flood with queue drops and scheduler progress, tickless idle, teardown with all DMA frames freed, no leaks; e1000 online DHCP/DNS)"
echo ""
echo "E1000: PASS (Intel e1000/e1000e network driver behind the net stack)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: M6
# M6: xHCI USB input. Keyboard and mouse boot-protocol HID on QEMU q35 with a
# USB 2.0 hub (keyboard and mouse behind it),
# qemu-xhci at 256M and 512M: 2,000 typed characters while the mouse moves,
# Caps Lock LED, typematic repeat, desktop focus/drag/right-click/shortcuts,
# runtime device_del/device_add hot-plug, tickless idle, malformed fixtures and
# leak checks. Then PS/2-only and USB-only (i8042 absent) desktops at both sizes.
# ---------------------------------------------------------------------------
echo ""
echo "== M6 USB gate: build user programs, gate image and desktop image =="
if ! ./scripts/build-user.sh; then
    echo "M6 GATE: FAIL (user build)"
    exit 1
fi
if ! ./scripts/build.sh --m6-usb-gate; then
    echo "M6 GATE: FAIL (gate image build)"
    exit 1
fi
for size in 256M 512M; do
    echo ""
    echo "== M6 USB gate ($size): hub, keyboard and mouse behind it, shortcuts, hot-plug, idle and leaks =="
    python -u scripts/m6_test.py \
        --mode gate \
        --image build/forgeframe-test-m6-usb-gate.img \
        --memory "$size" \
        --log-prefix "$RUN_DIR/m6-gate-$size" \
        --timeout 300
    if [[ $? -ne 0 ]]; then
        echo ""
        echo "M6 GATE: FAIL at $size (see $RUN_DIR/m6-gate-$size.log)"
        exit 1
    fi
done
echo ""
echo "== M6 desktop machines: build the desktop image =="
if ! ./scripts/build.sh --desktop; then
    echo "M6 GATE: FAIL (desktop image build)"
    exit 1
fi
for size in 256M 512M; do
    for mode in desktop-ps2 desktop-usb; do
        echo ""
        echo "== M6 $mode ($size): boot to a working desktop =="
        python -u scripts/m6_test.py \
            --mode "$mode" \
            --image build/forgeframe-desktop.img \
            --memory "$size" \
            --log-prefix "$RUN_DIR/m6-$mode-$size" \
            --timeout 180
        if [[ $? -ne 0 ]]; then
            echo ""
            echo "M6 $mode: FAIL at $size (see $RUN_DIR/m6-$mode-$size.log)"
            exit 1
        fi
    done
done
echo ""
echo "M6 GATE: PASS (256 MiB and 512 MiB: USB 2.0 hub enumeration with port power and reset, keyboard and mouse behind the hub, 2,000 characters with mouse motion, Caps Lock LED, typematic repeat, modifiers and shortcuts, desktop focus/drag/right-click, keyboard and mouse hot-plug behind the hub, tickless idle, malformed and hub fixtures rejected, no frame/heap/DMA leaks)"
echo ""
echo "M6: PASS (xHCI USB keyboard and mouse input through a USB 2.0 hub, PS/2-only and USB-only desktops)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: BOOTLOG
# On-screen boot log (`forgeframe.bootlog=screen`): a dedicated gate image
# carries the option on its cmdline and halts after the display stage; every
# boot stage must be printed on the framebuffer with the console font and
# logged on serial, the logo boot screen must be skipped, and a real QMP
# screendump at 1280x800 must show the log text pixels on the documented
# background. It also checks that boot/limine-desktop.conf has the second
# menu entry with forgeframe.bootlog=screen.
# ---------------------------------------------------------------------------
echo ""
echo "== BOOTLOG gate: build gate image and boot with forgeframe.bootlog=screen =="
if ! ./scripts/build.sh --bootlog-gate; then
    echo "BOOTLOG GATE: FAIL (gate image build)"
    exit 1
fi
if ! grep -q 'forgeframe.bootlog=screen' boot/limine-bootlog-gate.conf; then
    echo "BOOTLOG GATE: FAIL (gate config has no boot log option)"
    exit 1
fi
if ! grep -q 'forgeframe.bootlog=screen' boot/limine-desktop.conf; then
    echo "BOOTLOG GATE: FAIL (limine-desktop.conf has no boot log entry)"
    exit 1
fi
python -u scripts/bootlog_test.py \
    --image build/forgeframe-test-bootlog-gate.img \
    --log-prefix "$RUN_DIR/bootlog-gate" \
    --png "$RUN_DIR/screenshots/bootlog-gate.png" \
    --timeout 120
if [[ $? -ne 0 ]]; then
    echo ""
    echo "BOOTLOG GATE: FAIL (see $RUN_DIR/bootlog-gate.log and $RUN_DIR/screenshots/bootlog-gate.png)"
    exit 1
fi
echo ""
echo "BOOTLOG GATE: PASS (forgeframe.bootlog=screen draws boot stages on the framebuffer in order, skips the logo boot screen and leaves the log visible in the real QEMU screendump)"
echo ""

# ---------------------------------------------------------------------------
# @@GATE: DESKTOP
# Desktop integration: Files + Terminal + Editor together at 256/512 MiB and
# 1280x800/800x600.
# ---------------------------------------------------------------------------
INTEG_FAIL=0
for size in 256M 512M; do
    for res in 1280x800 800x600; do
        echo ""
        echo "== Desktop integration ($size, $res): launch Files, Terminal and Editor together =="
        python -u scripts/desktop_integration_test.py \
            --image build/forgeframe-desktop.img \
            --memory "$size" \
            --resolution "$res" \
            --log-prefix "$RUN_DIR/integration-$size-$res" \
            --png-prefix "$RUN_DIR/screenshots/integration-$size-$res" \
            --scratch "$RUN_DIR/integration-$size-$res-scratch.img" \
            --timeout 300
        if [[ $? -ne 0 ]]; then
            INTEG_FAIL=1
        fi
    done
done
if [[ $INTEG_FAIL -ne 0 ]]; then
    echo ""
    echo "DESKTOP INTEGRATION: FAIL (see $RUN_DIR/integration-*.log and $RUN_DIR/screenshots/integration-*/)"
    exit 1
fi
echo ""
echo "DESKTOP INTEGRATION: PASS (256 MiB and 512 MiB at 1280x800 and 800x600: focus, Alt+Tab, minimise, restore, close, clean teardown)"
echo ""
echo "ALL GATES: PASS (evidence directory: $RUN_DIR)"
