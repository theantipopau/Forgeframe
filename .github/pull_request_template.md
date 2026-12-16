## What changed

Describe the focused change.

## Why

Explain the need or the problem it fixes.

## Verification

- Command run:
- Result (paste real output or log excerpt):
- Negative control:
- Compiler warnings: 0

## Checklist

- [ ] The change is one focused milestone slice or fix.
- [ ] `scripts/test.sh` passes with 0 compiler warnings, or the description
      states the smaller check run for a docs-only change.
- [ ] New or changed behavior has a gate that can fail and a negative control.
- [ ] Test output is real; no log or measurement is invented.
- [ ] Documentation, limits and error codes are updated.
- [ ] No Microsoft files or GPL/LGPL code were added.
- [ ] Kernel `unsafe` invariants, untrusted input and interrupt-context rules
      are respected.
- [ ] UI changes follow `docs/design-language.md`.
- [ ] AI assistance is stated in the description or commit footer.
- [ ] The contribution is offered under MIT OR Apache-2.0.
