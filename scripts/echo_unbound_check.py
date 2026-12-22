#!/usr/bin/env python3
"""Static pre-check for echo lines that expand an unset shell variable.

The suite runs with `set -u`, so an echo line like
    echo "Delete to /disk/$RECYCLE.BIN"
aborts the run when RECYCLE is not assigned.  This cheap scan is used when
shellcheck is not installed: it collects variable names assigned in each
script, then rejects echo lines that expand any other plain variable.
Escaped text (\\$FOO), single-quoted text and forms with a default or
alternate value (${FOO:-x}, ${FOO+x}) are allowed.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

# Special parameters and common environment variables supplied by the shell or
# the caller.  Anything else must be assigned in the same script.
SAFE_VARS = {
    "BASH", "BASH_ARGC", "BASH_ARGV", "BASH_COMMAND", "BASH_LINENO",
    "BASH_REMATCH", "BASH_SOURCE", "BASH_SUBSHELL", "BASH_VERSION",
    "BASHPID", "COLUMNS", "DIRSTACK", "EUID", "FUNCNAME", "GROUPS",
    "HOSTNAME", "IFS", "LANG", "LC_ALL", "LINENO", "LINES", "LOGNAME",
    "OLDPWD", "OPTARG", "OPTIND", "PATH", "PIPESTATUS", "PPID", "PWD",
    "RANDOM", "SECONDS", "SHELL", "SHLVL", "SRANDOM", "TEMP", "TERM",
    "TMP", "TMPDIR", "UID", "USER", "FORGEFRAME_RUN_DIR",
}

ASSIGN_RE = re.compile(
    r"(?:^|[;\s])(?:export\s+|local\s+|readonly\s+|"
    r"declare(?:\s+-[A-Za-z]+)*\s+|typeset(?:\s+-[A-Za-z]+)*\s+)?"
    r"([A-Za-z_][A-Za-z0-9_]*)(?:\[[^\]]*\])?\+?="
)
FOR_RE = re.compile(
    r"(?:^|[;\s])(?:for|select)\s+([A-Za-z_][A-Za-z0-9_]*)\s+in\b"
)
READ_RE = re.compile(
    r"(?:^|[;\s])read\b(?:\s+-[A-Za-z]+)*\s+([A-Za-z_][A-Za-z0-9_]*)"
)
MAPFILE_RE = re.compile(
    r"(?:^|[;\s])(?:mapfile|readarray)\b(?:\s+-[A-Za-z]+)*\s+"
    r"([A-Za-z_][A-Za-z0-9_]*)"
)
PRINTF_V_RE = re.compile(
    r"\bprintf\s+-v\s+([A-Za-z_][A-Za-z0-9_]*)"
)
ECHO_RE = re.compile(r"^\s*echo(?:\s|$)")
NAME_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def collect_assigned(text: str) -> set[str]:
    names: set[str] = set()
    for line in text.splitlines():
        for regex in (ASSIGN_RE, FOR_RE, READ_RE, MAPFILE_RE, PRINTF_V_RE):
            for match in regex.finditer(line):
                names.add(match.group(1))
    return names


def unset_refs(line: str, assigned: set[str]) -> list[str]:
    refs: list[str] = []
    seen: set[str] = set()
    i = 0
    n = len(line)
    in_single = False
    in_double = False
    while i < n:
        c = line[i]
        if in_single:
            if c == "'":
                in_single = False
            i += 1
            continue
        if c == "\\":
            i += 2
            continue
        if c == "'" and not in_double:
            in_single = True
            i += 1
            continue
        if c == '"':
            in_double = not in_double
            i += 1
            continue
        if c == "#" and not in_double and (i == 0 or line[i - 1].isspace()):
            break
        if c != "$":
            i += 1
            continue
        nxt = line[i + 1] if i + 1 < n else ""
        if nxt in "$'\"?!#*@-0123456789":
            i += 2
            continue
        if nxt == "{":
            j = i + 2
            prefix = ""
            if j < n and line[j] in "#!":
                prefix = line[j]
                j += 1
            match = NAME_RE.match(line, j)
            if not match:
                i += 2
                continue
            name = match.group(0)
            after = match.end()
            if prefix != "!" and name not in assigned and name not in SAFE_VARS:
                rest = line[after:]
                safe_op = (
                    rest.startswith(":-") or rest.startswith("-")
                    or rest.startswith(":=") or rest.startswith("=")
                    or rest.startswith(":?") or rest.startswith("?")
                    or rest.startswith(":+") or rest.startswith("+")
                )
                if not safe_op and name not in seen:
                    seen.add(name)
                    refs.append(name)
            i = after
            continue
        if nxt == "(":
            # Command substitution or arithmetic: keep scanning its inside.
            i += 2
            continue
        match = NAME_RE.match(line, i + 1)
        if match:
            name = match.group(0)
            if name not in assigned and name not in SAFE_VARS and name not in seen:
                seen.add(name)
                refs.append(name)
            i = match.end()
            continue
        i += 1
    return refs


def main(argv: list[str]) -> int:
    files = [Path(arg) for arg in argv[1:]]
    if not files:
        print("usage: echo_unbound_check.py <shell-script> [...]", file=sys.stderr)
        return 2
    findings = 0
    for path in files:
        try:
            lines = path.read_text(encoding="utf-8").splitlines()
        except OSError as exc:
            print(f"{path}: cannot read: {exc}", file=sys.stderr)
            findings += 1
            continue
        assigned = collect_assigned("\n".join(lines))
        for number, line in enumerate(lines, start=1):
            if not ECHO_RE.match(line):
                continue
            for name in unset_refs(line, assigned):
                print(
                    f"{path}:{number}: echo expands unset variable ${name}: "
                    f"{line.strip()}"
                )
                findings += 1
    if findings:
        print(f"ECHO SCAN: FAIL findings={findings}")
        return 1
    print(f"ECHO SCAN: PASS scripts={len(files)} findings=0")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
