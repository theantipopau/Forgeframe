#!/usr/bin/env python3
"""Per-run gate evidence paths.

`scripts/test.sh` creates one unique run directory per invocation and exports
FORGEFRAME_RUN_DIR. Gate scripts put serial logs, QMP logs, scratch/FAT images
and FAT JSON reports inside that directory (or derive a sibling path from the
unique log path), so a rerun never overwrites a failing run's evidence.
"""

from __future__ import annotations

import os
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def run_dir() -> str:
    configured = os.environ.get("FORGEFRAME_RUN_DIR")
    if configured:
        path = os.path.abspath(configured)
    else:
        stamp = time.strftime("%Y%m%d-%H%M%S")
        path = os.path.join(ROOT, "build", "logs", f"run-{stamp}-{os.getpid()}")
    os.makedirs(path, exist_ok=True)
    return path


def staging_dir(name: str) -> str:
    """Return this run's private staging directory for a test fixture set.

    `scripts/test.sh` exports a unique FORGEFRAME_RUN_DIR. Builds and gates use
    the same directory, so two runs never remove or rewrite each other's staged
    files. Standalone builds keep the historical build/user/<name> path.
    """
    configured = os.environ.get("FORGEFRAME_RUN_DIR")
    if configured:
        return os.path.join(os.path.abspath(configured), name)
    return os.path.join(ROOT, "build", "user", name)


def qmp_log_for(log_path: str) -> str:
    if log_path.endswith(".log"):
        return log_path[:-4] + "-qmp.log"
    return log_path + "-qmp.log"
