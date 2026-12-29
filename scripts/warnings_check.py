#!/usr/bin/env python3
"""Build every kernel feature configuration and user profile the test suite
uses and fail on any compiler warning.

The kernel and user programs are built with many different `--features`
combinations by `scripts/test.sh` (through `scripts/build.sh`) and
`scripts/build-user.sh`. A warning that only appears in one configuration is
easy to miss, so this step builds each configuration and fails when any build
prints a `warning:` line. Build failures also fail the step.

Usage:
    python scripts/warnings_check.py [--log PATH] [--only SUBSTRING] [--list]
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KERNEL = os.path.join(ROOT, "kernel")
USER = os.path.join(ROOT, "user")

# Every kernel feature configuration used by scripts/build.sh for the suite.
# The normal build (no features) and the stripped release build are included.
KERNEL_CONFIGS: list[tuple[str, list[str], dict[str, str]]] = []


def _add_kernel(label: str, features: str | None) -> None:
    args = ["build", "--release", "--target", "x86_64-unknown-none"]
    if features:
        args += ["--features", features]
    KERNEL_CONFIGS.append((label, args, {}))


_add_kernel("normal", None)
_add_kernel("test", "qemu-test-exit")
for _kind in ("pf", "gp", "df", "rsp"):
    _add_kernel(f"exception-{_kind}", f"qemu-test-exit,m1a-{_kind}-test")
for _kind in ("rodata", "exec", "guard", "hhdm"):
    _add_kernel(f"exception-{_kind}", f"qemu-test-exit,m1c-{_kind}-test")
for _label, _feature in (
    ("frame", "m1b-frame-test"),
    ("timer", "m1d-timer-test"),
    ("timer-masked", "m1d-masked-test"),
    ("x2apic", "m1d-x2apic-test"),
    ("apic-timer", "m1e-timer-test"),
    ("apic-masked", "m1e-masked-test"),
    ("x2apic-timer", "m1e-x2apic-test"),
    ("stack-overflow", "m1f-stack-overflow-test"),
    ("stack-load", "m1f-stack-load-test"),
    ("heap", "m1g-heap-test"),
    ("heap-irq-alloc", "m1g-irq-alloc-test"),
    ("heap-uaf", "m1g-uaf-test"),
    ("heap-oom-panic", "m1g-oom-panic-test"),
    ("m2a-gate", "m2a-gate-test"),
    ("m2a-neg-user-bit", "m2a-neg-user-bit"),
    ("m2a-neg-kernel-user-bit", "m2a-neg-kernel-user-bit"),
    ("m2b-gate", "m2b-gate-test"),
    ("m2c-gate", "m2c-gate-test"),
    ("m3a-gate", "m3a-gate-test"),
    ("m3b-gate", "m3b-gate-test"),
    ("m3c-gate", "m3c-gate-test"),
    ("m3d-gate", "m3d-gate-test"),
    ("m3e-gate", "m3e-gate-test"),
    ("m4a-gate", "m4a-gate-test"),
    ("m4a-crash", "m4a-crash-test"),
    ("m4b-gate", "m4b-gate-test"),
    ("m4c-gate", "m4c-gate-test"),
    ("m4d-gate", "m4d-gate-test"),
    ("m4e-gate", "m4e-gate-test"),
    ("m5a-gate", "m5a-gate-test"),
    ("m5b-gate", "m5b-gate-test"),
    ("m5b2-gate", "m5b2-gate-test"),
    ("m5c-gate", "m5c-gate-test"),
    ("m5p-gate", "m5p-gate-test"),
    ("nvme-gate", "nvme-gate-test"),
    ("ahci-gate", "ahci-gate-test"),
    ("e1000-gate", "e1000-gate-test"),
):
    _add_kernel(_label, f"qemu-test-exit,{_feature}")
_add_kernel("m4f-gate", "qemu-test-exit,framebuffer-console,m4f-gate-test")
_add_kernel("m4f-stress", "qemu-test-exit,framebuffer-console,m4f-stress-test")
_add_kernel("m4-enablers-gate", "qemu-test-exit,framebuffer-console,m4-enablers-test")
_add_kernel("m6-usb-gate", "qemu-test-exit,framebuffer-console,m6-usb-gate-test")
_add_kernel("bootlog-gate", "qemu-test-exit,bootlog-gate-test")
_add_kernel("desktop", "m4a-desktop")
_add_kernel("serial-drop-test", "serial-drop-test")
KERNEL_CONFIGS.append(
    (
        "stripped-release",
        [
            "build",
            "--release",
            "--target",
            "x86_64-unknown-none",
            "--config",
            'profile.release.strip="symbols"',
        ],
        {"CARGO_TARGET_DIR": os.path.join(ROOT, "build", "stripped-target")},
    )
)

# Every user build performed by scripts/build-user.sh.
USER_CONFIGS: list[tuple[str, list[str]]] = [
    ("user-release-bins", ["build", "--release", "--target", "x86_64-unknown-none", "--bins"]),
    (
        "user-compositor",
        ["build", "--profile", "compositor", "--target", "x86_64-unknown-none", "--bin", "forgeframe-compositor"],
    ),
    (
        "user-editor",
        ["build", "--profile", "editor", "--target", "x86_64-unknown-none", "--bin", "forgeframe-editor"],
    ),
    (
        "user-settings",
        ["build", "--profile", "settings", "--target", "x86_64-unknown-none", "--bin", "forgeframe-settings"],
    ),
    (
        "user-m4k-settings-probe",
        [
            "build",
            "--profile",
            "settings",
            "--target",
            "x86_64-unknown-none",
            "--bin",
            "forgeframe-m4k-settings-probe",
        ],
    ),
    (
        "user-files",
        ["build", "--profile", "files", "--target", "x86_64-unknown-none", "--bin", "forgeframe-m4c-files"],
    ),
]


def is_warning(line: str) -> bool:
    stripped = line.lstrip()
    return stripped.startswith("warning:") or stripped.startswith("warning[")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--log", help="write full cargo output to this file")
    parser.add_argument("--only", help="run only configurations whose label contains this text")
    parser.add_argument("--list", action="store_true", help="list configurations and exit")
    args = parser.parse_args()

    jobs: list[tuple[str, str, list[str], dict[str, str]]] = []
    for label, cargo_args, extra_env in KERNEL_CONFIGS:
        jobs.append((label, KERNEL, cargo_args, extra_env))
    user_env = {"CARGO_TARGET_DIR": os.path.join(ROOT, "build", "user-target")}
    for label, cargo_args in USER_CONFIGS:
        jobs.append((label, USER, cargo_args, dict(user_env)))
    if args.only:
        jobs = [job for job in jobs if args.only in job[0]]
    if args.list:
        for label, _, _, _ in jobs:
            print(label)
        return 0

    log = open(args.log, "w", encoding="utf-8") if args.log else None
    failed: list[tuple[str, list[str], int]] = []
    warnings_total = 0
    try:
        for label, cwd, cargo_args, extra_env in jobs:
            env = dict(os.environ)
            env.update(extra_env)
            env["CARGO_TERM_COLOR"] = "never"
            cmd = ["cargo", *cargo_args]
            started = time.time()
            if log:
                log.write(f"\n===== {label}: {' '.join(cmd)} (cwd={os.path.relpath(cwd, ROOT)}) =====\n")
                log.flush()
            try:
                proc = subprocess.run(
                    cmd,
                    cwd=cwd,
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    errors="replace",
                )
                output = proc.stdout or ""
                code = proc.returncode
            except OSError as error:
                output = f"error: could not run cargo: {error}\n"
                code = 127
            elapsed = time.time() - started
            if log:
                log.write(output)
                log.flush()
            warnings = [line for line in output.splitlines() if is_warning(line)]
            if code == 0 and not warnings:
                print(f"  [ok  ] {label}: 0 warnings ({elapsed:.1f}s)", flush=True)
                continue
            warnings_total += len(warnings)
            if code == 0 and warnings:
                print(f"  [FAIL] {label}: {len(warnings)} warning line(s) ({elapsed:.1f}s)", flush=True)
            else:
                print(f"  [FAIL] {label}: cargo exit={code}, {len(warnings)} warning line(s) ({elapsed:.1f}s)", flush=True)
            failed.append((label, warnings[:12] or output.splitlines()[-12:], code))

        if not failed:
            print(
                f"WARNINGS CHECK: PASS configurations={len(jobs)} warnings=0 "
                f"(kernel={len([job for job in jobs if job[1] == KERNEL])} user={len([job for job in jobs if job[1] == USER])})",
                flush=True,
            )
            return 0
        print(
            f"WARNINGS CHECK: FAIL configurations={len(jobs)} failed={len(failed)} warnings={warnings_total}",
            flush=True,
        )
        for label, lines, code in failed:
            print(f"--- {label} (cargo exit={code}) ---")
            for line in lines[:12]:
                print(f"    {line}")
        return 1
    finally:
        if log:
            log.close()


if __name__ == "__main__":
    raise SystemExit(main())
