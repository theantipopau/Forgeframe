---
name: Bug report
about: Report a reproducible bug or gate failure
title: ''
labels: bug
assignees: ''
---

## Summary

What went wrong?

## Environment

- Forgeframe commit (`git rev-parse HEAD`):
- QEMU version (`tools/qemu/qemu-system-x86_64.exe --version` or `qemu-system-x86_64 --version`):
- Host OS and Git Bash version:
- Acceleration and machine (`tcg` or `whpx`, `pc` or `q35`):
- Memory size:
- Scratch image, if any:

## Command

```bash
# Paste the exact command that reproduces the problem.
```

## Expected behavior

What did you expect to happen?

## Actual behavior

What happened instead? Include the exit status or timeout result.

## Serial log excerpt

Paste real lines from `build/logs/` that show the problem. Include the relevant
`FORGEFRAME:` lines. Do not invent logs.

```text
```
