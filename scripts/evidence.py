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


def qmp_log_for(log_path: str) -> str:
    if log_path.endswith(".log"):
        return log_path[:-4] + "-qmp.log"
    return log_path + "-qmp.log"
