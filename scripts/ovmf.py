#!/usr/bin/env python3
"""OVMF firmware helpers shared by the QEMU launchers.

Forgeframe uses a *matched* OVMF code image and variable-store template from the
pinned `ovmf-prebuilt` release (see docs/dependencies.md). Both files are
required: the variable store is not blank flash, it is a formatted flash volume,
and OVMF asserts (and stops) if it is given an erased store of a size its
build does not expect.

Every run gets a fresh copy of the template, so a run never inherits NVRAM state
from an earlier one.
"""

from __future__ import annotations

import os
import shutil

DEFAULT_CODE = os.path.join("tools", "ovmf", "code.fd")
DEFAULT_VARS = os.path.join("tools", "ovmf", "vars.fd")


def find_code(explicit: str | None) -> str:
    for candidate in (explicit, os.environ.get("OVMF_CODE"), DEFAULT_CODE):
        if candidate and os.path.isfile(candidate):
            return candidate
    raise SystemExit(
        "error: OVMF code image not found. Run scripts/fetch-deps.sh, or pass --ovmf-code."
    )


def find_vars(explicit: str | None) -> str:
    for candidate in (explicit, os.environ.get("OVMF_VARS"), DEFAULT_VARS):
        if candidate and os.path.isfile(candidate):
            return candidate
    raise SystemExit(
        "error: OVMF variable-store template not found. Run scripts/fetch-deps.sh, "
        "or pass --ovmf-vars."
    )


def prepare_vars(template: str, destination: str) -> int:
    """Copy the variable-store template so this run starts from a clean NVRAM."""
    directory = os.path.dirname(os.path.abspath(destination))
    os.makedirs(directory, exist_ok=True)
    shutil.copyfile(template, destination)
    return os.path.getsize(destination)
