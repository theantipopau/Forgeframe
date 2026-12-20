#!/usr/bin/env python3
"""Regex secret scan for the Forgeframe working tree and git diffs.

This is a regex scan, not a full secret scanner. It searches tracked and newly
added text files plus selected git diffs (working tree by default, or commit
ranges passed with --diff) for common credential and private-key patterns. It
does not walk full git history, run entropy analysis, or replace a dedicated
scanner such as gitleaks, trufflehog or detect-secrets.
"""
import argparse
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXCLUDE_DIRS = {".git", "build", "tools", "target", "node_modules"}
MAX_BYTES = 2 * 1024 * 1024
PATTERNS = [
    ("private-key", re.compile(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY-----")),
    ("aws-access-key", re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("github-token", re.compile(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b")),
    ("slack-token", re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b")),
    ("google-api-key", re.compile(r"\bAIza[0-9A-Za-z_-]{30,}\b")),
    ("openai-key", re.compile(r"\bsk-[A-Za-z0-9_-]{20,}\b")),
    ("generic-secret", re.compile(
        r"(?i)\b(?:api[_-]?key|secret[_-]?key|access[_-]?token|auth[_-]?token|password|passwd)\b"
        r"\s*[:=]\s*[\"'][A-Za-z0-9_./+=-]{12,}[\"']")),
]


def is_text(data):
    if b"\x00" in data[:4096]:
        return False
    try:
        data.decode("utf-8")
        return True
    except UnicodeDecodeError:
        return False


def scan_text(label, text, findings):
    lines = 0
    for lineno, line in enumerate(text.splitlines(), 1):
        lines += 1
        for name, regex in PATTERNS:
            if regex.search(line):
                findings.append((label, lineno, name, line.strip()[:160]))
    return lines


def git_output(*args):
    result = subprocess.run(
        ["git", "-C", ROOT, *args], check=True, capture_output=True
    )
    return result.stdout.decode("utf-8", "replace")


def scan_tree(findings):
    scanned = 0
    files = set()
    for rel in git_output("ls-files", "-z").split("\x00"):
        if rel:
            files.add(rel)
    for rel in git_output("ls-files", "--others", "--exclude-standard", "-z").split("\x00"):
        if rel:
            files.add(rel)
    for rel in sorted(files):
        parts = rel.replace("\\", "/").split("/")
        if any(part in EXCLUDE_DIRS for part in parts):
            continue
        path = os.path.join(ROOT, rel)
        try:
            if not os.path.isfile(path) or os.path.getsize(path) > MAX_BYTES:
                continue
            with open(path, "rb") as handle:
                data = handle.read()
        except OSError:
            continue
        if not is_text(data):
            continue
        scanned += 1
        scan_text(rel, data.decode("utf-8"), findings)
    return scanned


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--diff",
        action="append",
        default=[],
        metavar="REV",
        help="also scan the git diff for REV or A..B (repeatable)",
    )
    parser.add_argument(
        "--no-tree",
        action="store_true",
        help="skip the working-tree file scan",
    )
    args = parser.parse_args()
    findings = []
    scanned = 0
    if not args.no_tree:
        scanned = scan_tree(findings)
    diff_lines = 0
    ranges = args.diff if args.diff else ["HEAD"]
    labels = args.diff if args.diff else ["working-tree"]
    for rev, label in zip(ranges, labels):
        diff = git_output("diff", "--no-color", rev)
        diff_lines += scan_text(f"git-diff:{label}", diff, findings)
    scanned_label = ",".join(args.diff) if args.diff else "working-tree"
    print(
        f"SECRETS SCAN: tool=regex-scan (not a full scanner) "
        f"files-scanned={scanned} diff-lines-scanned={diff_lines} "
        f"diffs={scanned_label} findings={len(findings)}"
    )
    for label, lineno, name, line in findings:
        print(f"  HIT {label}:{lineno} [{name}] {line}")
    return 1 if findings else 0


if __name__ == "__main__":
    sys.exit(main())
