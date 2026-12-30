#!/usr/bin/env python3
"""Milestone 4V visual-enablers gate (kernel slices 1-4).

Modes:
  gate           boot the `m4-enablers-test` image, require exit status 129
                 (0x40), and check PAT write-combining, the full-frame copy
                 benchmark, the clock source, the 120-frame pacing probe,
                 anonymous memory (per-process cap, system cap, unmap, exit and
                 fault release), the 10-second idle timer IRQ count and the
                 no-leak baseline.
  desktop-1080p  boot the 1920x1080 desktop profile, verify the Limine mode
                 selection, the 125 percent scale rule and the resolution
                 option, and check the desktop screenshot pixels.
  desktop-1440p  boot the 2560x1440 desktop profile, verify mode selection,
                 the 150 percent scale rule and the screenshot pixels.
  all            run all three.

Exit status: 0 pass, 1 fail.
"""

from __future__ import annotations

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test  # noqa: E402
import screenshot  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 129  # (0x40 << 1) | 1
WINDOW_BASE = 0x5000_0000
WINDOW_END = 0x5200_0000


def in_anon_window(address: int) -> bool:
    return address % 4096 == 0 and WINDOW_BASE <= address < WINDOW_END


def check_pat(checks: m4a_test.Checks, log: str) -> dict:
    pat = re.search(
        r"FORGEFRAME: m4v pat supported=(yes|no) enabled=(yes|no) msr=0x277 "
        r"before=0x[0-9a-f]+ after=0x[0-9a-f]+ pa4=wc-type1 index=4 "
        r"others-kept=(yes|no) tlb=reloaded pa0=wb",
        log,
    )
    checks.ok(pat is not None, "PAT entry 4 programmed as write-combining and read back")
    if pat:
        checks.ok(
            pat.group(1) == "yes" and pat.group(2) == "yes" and pat.group(3) == "yes",
            f"PAT supported={pat.group(1)} enabled={pat.group(2)} others-kept={pat.group(3)}",
        )
    fb = re.search(
        r"FORGEFRAME: m4a fb mapped pid=\d+ base=0x70000000 pages=\d+ cache=wc pat=4 "
        r"pcd=no pwt=no walked=yes nx=yes owner=compositor",
        log,
    )
    checks.ok(fb is not None, "compositor framebuffer mapped with PAT index 4 and walker-verified")
    copy = re.search(
        r"FORGEFRAME: m4v fb copy mode=full-frame bytes=(\d+) width=(\d+) height=(\d+) "
        r"pitch=(\d+) uncached-cycles=(\d+) wc-cycles=(\d+) wc-vs-uncached-milli=(-?\d+) "
        r"wc-walked=(yes|no) unit=rdtsc-cycles source=qemu-tcg "
        r"note=tcg-numbers-not-hardware-results",
        log,
    )
    checks.ok(copy is not None, "full-frame copy benchmark logs uncached and WC cycles (labelled TCG)")
    figures: dict = {"pat": pat is not None}
    if copy:
        byte_count, width, height, pitch = (int(copy.group(i)) for i in range(1, 5))
        uncached, wc = int(copy.group(5)), int(copy.group(6))
        checks.ok(
            byte_count == pitch * height and width > 0 and height > 0,
            f"copy benchmark covers one full frame ({byte_count} = {pitch} * {height} bytes)",
        )
        checks.ok(copy.group(8) == "yes", "WC copy walked through the page walker")
        checks.ok(uncached > 0 and wc > 0, f"copy cycle counts positive (uncached={uncached}, wc={wc})")
        figures.update(
            copy_bytes=byte_count,
            width=width,
            height=height,
            pitch=pitch,
            uncached_cycles=uncached,
            wc_cycles=wc,
            wc_vs_uncached_milli=int(copy.group(7)),
        )
    return figures


def check_clock_and_pace(checks: m4a_test.Checks, log: str) -> dict:
    clock = re.search(r"FORGEFRAME: m4v clock source=(tsc-invariant|ticks)([^\r\n]*)", log)
    checks.ok(clock is not None, "boot clock source logged")
    figures: dict = {}
    source_id = 0
    clock_hz = 0
    if clock:
        source = clock.group(1)
        extra = clock.group(2)
        if source == "tsc-invariant":
            source_id = 1
            hz_match = re.search(r"tsc-hz=(\d+)", extra)
            clock_hz = int(hz_match.group(1)) if hz_match else 0
            checks.ok(
                "invariant-tsc=yes" in extra and clock_hz > 0,
                f"invariant TSC source reported with calibrated rate {clock_hz} Hz",
            )
        else:
            source_id = 2
            hz_match = re.search(r"tick-hz=(\d+)", extra)
            clock_hz = int(hz_match.group(1)) if hz_match else 0
            checks.ok(
                "invariant-tsc=no" in extra and "derived-from-ticks" in extra and clock_hz == 100,
                f"no invariant TSC in CPUID: clock derived from {clock_hz} Hz ticks",
            )
        figures.update(clock_source=source_id, clock_source_name=source, clock_hz=clock_hz)
    gate_clock = re.search(
        r"FORGEFRAME: m4v gate clock source=(\d+) hz=(\d+) pat-wc=yes", log
    )
    checks.ok(
        gate_clock is not None
        and int(gate_clock.group(1)) == source_id
        and int(gate_clock.group(2)) == clock_hz,
        "gate kernel and SYSINFO agree on the clock source and rate",
    )
    advance = re.search(
        r"FORGEFRAME: m4v gate clock-advance before-ns=(\d+) after-ns=(\d+) "
        r"delta-ns=(\d+) source=(\d+) pass=yes",
        log,
    )
    checks.ok(
        advance is not None and int(advance.group(2)) > int(advance.group(1)),
        "clock_ns advances monotonically across ticks",
    )
    pace = re.search(
        r"FORGEFRAME: m4v pace frames=(\d+) interval-ns=(\d+) mean-err-ns=(-?\d+) "
        r"max-err-ns=(\d+) final-drift-ns=(-?\d+) clock-source=(\d+) clock-hz=(\d+) "
        r"sysinfo-bytes=(\d+) wait-poll=(-?\d+) wait-r9=(-?\d+) wait-ns-ret=(-?\d+) "
        r"wait-ns-elapsed=(\d+) pass=(yes|no)",
        log,
    )
    checks.ok(pace is not None, "120-frame pacing probe reports mean and max frame-interval error")
    if pace:
        frames = int(pace.group(1))
        interval = int(pace.group(2))
        mean_err = int(pace.group(3))
        max_err = int(pace.group(4))
        drift = int(pace.group(5))
        pace_source = int(pace.group(6))
        pace_hz = int(pace.group(7))
        sysinfo_bytes = int(pace.group(8))
        wait_poll = int(pace.group(9))
        wait_r9 = int(pace.group(10))
        wait_ns_ret = int(pace.group(11))
        wait_ns_elapsed = int(pace.group(12))
        checks.ok(
            frames == 120 and interval == 16_666_667 and pace.group(13) == "yes",
            f"pacing probe ran {frames} frames at {interval} ns and passed",
        )
        checks.ok(
            wait_poll == 0 and wait_r9 == 0 and wait_ns_ret == 0
            and 10_000_000 <= wait_ns_elapsed <= 80_000_000,
            f"wait_event ignores r9 and wait_event_ns (syscall 46) timed out after {wait_ns_elapsed} ns",
        )
        checks.ok(
            pace_source == source_id and pace_hz == clock_hz and sysinfo_bytes == 336,
            f"sysinfo reports clock source={pace_source} hz={pace_hz} bytes={sysinfo_bytes}",
        )
        checks.ok(
            max_err <= 10_000_000 and abs(mean_err) <= 2_000_000,
            f"frame-interval error bounded: mean={mean_err} ns max={max_err} ns",
        )
        figures.update(
            pace_frames=frames,
            pace_interval_ns=interval,
            pace_mean_err_ns=mean_err,
            pace_max_err_ns=max_err,
            pace_final_drift_ns=drift,
            sysinfo_bytes=sysinfo_bytes,
            wait_ns_elapsed=wait_ns_elapsed,
        )
    pace_gate = re.search(
        r"FORGEFRAME: m4v gate pace exit-status=(\d+) killed=(yes|no) clock-source=(\d+) pass=yes",
        log,
    )
    checks.ok(
        pace_gate is not None and pace_gate.group(1) == "0" and pace_gate.group(2) == "no",
        "pacing probe exited cleanly under the gate",
    )
    return figures


def check_anon(checks: m4a_test.Checks, log: str) -> dict:
    probe = re.search(r"FORGEFRAME: m4v anon probe ([^\r\n]*)", log)
    checks.ok(probe is not None, "anonymous-memory probe logged its contract results")
    figures: dict = {}
    if probe:
        body = probe.group(1)
        expected = [
            "sysinfo-bytes=336",
            "zero-pages=-1",
            "over-cap=-12",
            "zeroed=yes",
            "unmap=yes",
            "double-unmap=-1",
            "unaligned-unmap=-1",
            "big-pages=1024 big-zeroed=yes",
            "cap-refusal=-12",
            "reuse=yes",
            "live-pages=48 live-bases=2",
            "pass=yes",
        ]
        for token in expected:
            checks.ok(token in body, f"anon probe: {token}")
        bases = re.search(r"one-base=(0x[0-9a-f]+) .* big-base=(0x[0-9a-f]+)", body)
        checks.ok(
            bases is not None
            and in_anon_window(int(bases.group(1), 16))
            and in_anon_window(int(bases.group(2), 16)),
            "anon mappings land aligned inside the documented 0x50000000 window",
        )
    walked = re.search(
        r"FORGEFRAME: m4v anon map pid=\d+ base=0x[0-9a-f]+ pages=\d+ bytes=\d+ "
        r"zeroed=yes rw=yes nx=yes user=yes walked=yes cache=wb "
        r"window=0x50000000-0x52000000 used=\d+ max=1024 mappings=\d+/32 "
        r"system-used=\d+ system-cap=\d+",
        log,
    )
    checks.ok(walked is not None, "anon pages are zeroed, RW, NX, user and walker-verified")
    big = re.search(
        r"FORGEFRAME: m4v anon map pid=\d+ base=0x50000000 pages=1024 bytes=4194304 "
        r"zeroed=yes rw=yes nx=yes user=yes walked=yes",
        log,
    )
    checks.ok(big is not None, "1024-page allocation to the per-process cap at the window base")
    per_proc = re.search(
        r"FORGEFRAME: m4v anon refused pid=\d+ reason=per-process-cap [^\r\n]*ret=-12", log
    )
    checks.ok(per_proc is not None, "per-process cap refusal returns -12")
    unmap = re.search(
        r"FORGEFRAME: m4v anon unmap pid=\d+ base=0x50000000 pages=1024 "
        r"freed-frames=1024",
        log,
    )
    checks.ok(unmap is not None, "unmap frees all 1024 frames")
    exit_release = re.search(
        r"FORGEFRAME: m4v anon release pid=\d+ reason=exit mappings=2 pages=48 "
        r"freed-frames=48 system-used=0",
        log,
    )
    checks.ok(exit_release is not None, "exit with 48 pages live frees both mappings and frames")
    fault_release = re.search(
        r"FORGEFRAME: m4v anon release pid=\d+ reason=(?!exit\b)\S+ mappings=1 pages=8 "
        r"freed-frames=8 system-used=0",
        log,
    )
    checks.ok(fault_release is not None, "fault with 8 pages live frees the mapping and frames")
    gate_exit = re.search(
        r"FORGEFRAME: m4v gate anon exit-status=0 killed=no system-used=0 "
        r"released=yes pass=yes",
        log,
    )
    checks.ok(gate_exit is not None, "gate confirms anon exit release with no leak")
    gate_fault = re.search(
        r"FORGEFRAME: m4v gate anon-fault killed=yes reason=\S+ system-used=0 "
        r"released=yes pass=yes",
        log,
    )
    checks.ok(gate_fault is not None, "gate confirms the fault killed the probe and released frames")
    holders = re.search(
        r"FORGEFRAME: m4v gate anon-holders live=6 system-used=4096 system-cap=4096 pass=yes",
        log,
    )
    checks.ok(holders is not None, "four holders reach the 4096-page system cap")
    syscap_refusal = re.search(
        r"FORGEFRAME: m4v anon refused pid=\d+ reason=system-cap used=4096 want=1 cap=4096 "
        r"ret=-11",
        log,
    )
    checks.ok(syscap_refusal is not None, "fifth process refused at the system cap with -11")
    syscap_probe = re.search(
        r"FORGEFRAME: m4v anon syscap result=-11 pass=yes", log
    )
    checks.ok(syscap_probe is not None, "system-cap probe observed -11")
    gate_syscap = re.search(
        r"FORGEFRAME: m4v gate anon-syscap exit-status=0 killed=no system-used=4096 "
        r"refused=yes pass=yes",
        log,
    )
    checks.ok(gate_syscap is not None, "gate confirms the system-cap refusal kept holders alive")
    holder_count = len(re.findall(r"FORGEFRAME: m4v anon holder base=0x[0-9a-f]+ result=\d+ pages=1024", log))
    checks.ok(holder_count == 4, f"four holder processes mapped 1024 pages each (got {holder_count})")
    holders_release = re.search(
        r"FORGEFRAME: m4v gate anon-holders-release live=2 system-used=0 pass=yes", log
    )
    checks.ok(holders_release is not None, "terminating the holders frees all 4096 pages")
    figures["holders"] = holder_count
    return figures


def run_gate(checks: m4a_test.Checks, args: argparse.Namespace) -> dict:
    log_path = args.log_prefix + "-gate.log"
    guest = m4a_test.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=True,
    )
    exit_code = None
    try:
        exit_code = guest.wait_exit()
    finally:
        guest.close()
    log = open(log_path, "rb").read().decode("utf-8", "replace")
    checks.ok(exit_code == GATE_EXIT, f"enablers gate QEMU exit status {GATE_EXIT} (got {exit_code})")
    checks.ok("FORGEFRAME: m4v enablers gate begin" in log, "gate reached its begin marker")
    checks.ok("FORGEFRAME: M4V-ENABLERS PASS" in log, "kernel logged M4V-ENABLERS PASS")
    checks.ok("FORGEFRAME: FATAL" not in log, "no kernel FATAL")
    checks.ok("KERNEL PANIC" not in log, "no kernel panic")
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    idle = re.search(
        r"FORGEFRAME: m4v gate idle ticks-before=(\d+) ticks-after=(\d+) "
        r"tick-delta=(\d+) timer-irqs=(\d+) idle-programs=(\d+) pass=(yes|no)",
        log,
    )
    checks.ok(idle is not None, "10-second idle desktop measurement logged")
    figures: dict = {}
    if idle:
        delta = int(idle.group(3))
        irqs = int(idle.group(4))
        checks.ok(
            1000 <= delta <= 1002 and irqs == 1 and idle.group(6) == "yes",
            f"idle desktop used {irqs} timer IRQ over {delta} ticks (10 s)",
        )
        figures.update(idle_tick_delta=delta, idle_timer_irqs=irqs)
    no_leak = re.search(
        r"FORGEFRAME: m4v gate no-leak label=final [^\r\n]*free-equal=yes "
        r"[^\r\n]*heap-equal=yes anon-used=0 live=0 zombies=0 table-occupied=0 pass=yes",
        log,
    )
    checks.ok(no_leak is not None, "frames, heap, anon pages and process table returned to baseline")
    resolution = re.search(
        r"FORGEFRAME: m4v resolution requested=none actual=(\d+)x(\d+) match=yes "
        r"source=boot-profile",
        log,
    )
    checks.ok(resolution is not None, "gate boot reports actual framebuffer with no resolution option")
    figures.update(check_pat(checks, log))
    figures.update(check_clock_and_pace(checks, log))
    figures.update(check_anon(checks, log))
    return figures


def run_desktop(
    checks: m4a_test.Checks,
    image: str,
    memory: str,
    timeout: float,
    log_path: str,
    png_path: str,
    width: int,
    height: int,
    scale: int,
    taskbar_height: int,
    resolution: str,
    full_shell: bool = True,
) -> None:
    if not os.path.isfile(image):
        checks.ok(False, f"desktop image exists: {image}")
        return
    guest = m4a_test.Guest(
        image,
        memory,
        timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
    )
    ready = False
    capture_ok = False
    pixels = b""
    shot_width = 0
    shot_height = 0
    try:
        ready = guest.wait_for(b"FORGEFRAME: m4a compositor ready", timeout=timeout)
        checks.ok(ready, f"{resolution}: compositor ready")
        since = len(guest.serial_bytes)
        idle = guest.wait_for(b"FORGEFRAME: m4a compositor idle", timeout=60.0)
        checks.ok(idle, f"{resolution}: compositor reached idle after the desktop drew")
        if idle:
            shot_width, shot_height, pixels = screenshot.capture_settled(
                guest, png_path, since=since
            )
            capture_ok = True
        else:
            shot_width, shot_height, pixels = guest.capture(png_path)
            capture_ok = True
    except Exception as exc:  # noqa: BLE001 - gate must report the failure
        checks.ok(False, f"{resolution}: boot/capture failed: {exc}")
    finally:
        guest.close()
    log = open(log_path, "rb").read().decode("utf-8", "replace")
    checks.ok(
        f"FORGEFRAME: framebuffer {width}x{height} " in log,
        f"{resolution}: framebuffer geometry is {width}x{height}",
    )
    checks.ok(
        f"FORGEFRAME: m4f display scale={scale} percent source=rule "
        f"resolution={width}x{height} " in log,
        f"{resolution}: existing scale rule selects {scale} percent",
    )
    checks.ok(
        f"FORGEFRAME: m4v resolution requested={resolution} actual={resolution} "
        f"match=yes source=cmdline" in log,
        f"{resolution}: forgeframe.resolution boot option matches the selected Limine mode",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m4a fb mapped pid=\d+ base=0x70000000 pages=\d+ cache=wc pat=4 "
            r"pcd=no pwt=no walked=yes nx=yes owner=compositor",
            log,
        )
        is not None,
        f"{resolution}: compositor framebuffer mapped write-combining",
    )
    if full_shell:
        checks.ok(
            f"FORGEFRAME: m4c shell taskbar shown w={width} h={taskbar_height}" in log,
            f"{resolution}: shell drew the scaled taskbar w={width} h={taskbar_height}",
        )
    # M4V-2 native wallpapers fill the fitted screen resolution (2560x1440
    # and 1920x1080 assets), so the cache is the full native size.
    cached_w = width
    cached_h = height
    checks.ok(
        f"FORGEFRAME: m4g compositor wallpaper source=svg theme=dark "
        f"size={cached_w}x{cached_h} cached=yes" in log,
        f"{resolution}: compositor cached the wallpaper for {width}x{height} "
        f"(cache {cached_w}x{cached_h})",
    )
    if full_shell:
        checks.ok(
            "FORGEFRAME: m4c shell idle action=input-read" in log
            and "FORGEFRAME: m4a compositor idle" in log,
            f"{resolution}: desktop shell and compositor idle",
        )
    else:
        checks.ok(
            "FORGEFRAME: m4a compositor idle" in log,
            f"{resolution}: compositor idle after rendering the wallpaper",
        )
    checks.ok(
        f"FORGEFRAME: boot profile=desktop" in log,
        f"{resolution}: desktop profile selected",
    )
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"{resolution}: no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    checks.ok("FORGEFRAME: FATAL" not in log, f"{resolution}: no kernel FATAL")
    checks.ok("KERNEL PANIC" not in log, f"{resolution}: no kernel panic")
    if capture_ok:
        checks.ok(
            shot_width == width and shot_height == height,
            f"{resolution}: screenshot is {width}x{height} (got {shot_width}x{shot_height})",
        )
        if pixels and shot_width == width and shot_height == height:
            # M4V-1D: the taskbar body uses surface_layer (0x1B2430, the same
            # value m4a_test calls DESKTOP) and starts with a translucent 1 px
            # hairline over that surface.
            surface = m4a_test.count_colour(pixels, shot_width, shot_height, m4a_test.DESKTOP)
            wallpaper = m4a_test.count_colour(
                pixels, shot_width, shot_height, m4a_test.WALLPAPER_TOP
            ) + m4a_test.count_colour(
                pixels, shot_width, shot_height, m4a_test.WALLPAPER_BOTTOM
            )
            if full_shell:
                ty = shot_height - taskbar_height
                top = m4a_test.pixel_at(pixels, shot_width, 8, ty)
                body = m4a_test.pixel_at(pixels, shot_width, 8, ty + 1)
                checks.ok(
                    surface > 5000
                    and top != m4a_test.DESKTOP
                    and body == m4a_test.DESKTOP
                    and wallpaper > 10000,
                    f"{resolution}: desktop pixels present (surface={surface} hairline={top} wallpaper={wallpaper})",
                )
            else:
                checks.ok(
                    wallpaper > 10000,
                    f"{resolution}: wallpaper pixels present (wallpaper={wallpaper})",
                )


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--mode", choices=("gate", "desktop-1080p", "desktop-1440p", "all"), default="all"
    )
    parser.add_argument("--image", default="build/forgeframe-test-m4v-enablers.img")
    parser.add_argument("--desktop-1080p", default="build/forgeframe-desktop-1080p.img")
    parser.add_argument("--desktop-1440p", default="build/forgeframe-desktop-1440p.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png-prefix", default="build/logs/m4v")
    args = parser.parse_args()

    os.makedirs(os.path.dirname(os.path.abspath(args.log_prefix)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(args.png_prefix)), exist_ok=True)
    checks = m4a_test.Checks()

    if args.mode in ("gate", "all"):
        print("== M4V enablers gate: PAT WC, clock_ns, pacing, anon memory, idle IRQ, leaks ==")
        figures = run_gate(checks, args)
        if "uncached_cycles" in figures:
            print(
                f"  copy figures (QEMU TCG, not hardware): bytes={figures['copy_bytes']} "
                f"uncached-cycles={figures['uncached_cycles']} wc-cycles={figures['wc_cycles']} "
                f"wc-vs-uncached-milli={figures['wc_vs_uncached_milli']}"
            )
        if "pace_mean_err_ns" in figures:
            print(
                f"  pacing figures: frames={figures['pace_frames']} "
                f"mean-err-ns={figures['pace_mean_err_ns']} max-err-ns={figures['pace_max_err_ns']} "
                f"final-drift-ns={figures['pace_final_drift_ns']} "
                f"clock-source={figures.get('clock_source_name')} hz={figures.get('clock_hz')}"
            )
        if "idle_timer_irqs" in figures:
            print(
                f"  idle figures: tick-delta={figures['idle_tick_delta']} "
                f"timer-irqs={figures['idle_timer_irqs']}"
            )

    if args.mode in ("desktop-1080p", "all"):
        print("== M4V desktop 1920x1080 gate: Limine mode selection, 125% scale ==")
        run_desktop(
            checks,
            args.desktop_1080p,
            args.memory,
            args.timeout,
            args.log_prefix + "-desktop-1080p.log",
            args.png_prefix + "-desktop-1080p.png",
            1920,
            1080,
            125,
            60,
            "1920x1080",
        )

    if args.mode in ("desktop-1440p", "all"):
        print("== M4V desktop 2560x1440 gate: Limine mode selection, 150% scale ==")
        run_desktop(
            checks,
            args.desktop_1440p,
            args.memory,
            args.timeout,
            args.log_prefix + "-desktop-1440p.log",
            args.png_prefix + "-desktop-1440p.png",
            2560,
            1440,
            150,
            72,
            "2560x1440",
            full_shell=False,
        )

    total = checks.passed + checks.failures
    print(f"M4V ENABLERS {args.mode.upper()} {'PASS' if checks.failures == 0 else 'FAIL'} checks={checks.passed}/{total}")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
