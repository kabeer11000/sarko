# Lessons

- **Offer to install a missing tool instead of designing around it (2026-12-13).** I listed
  "no clang, so hand-written bindings" as a constraint; the user just said "install clang".
  How to apply: when a missing tool (compiler, SDK, CLI) blocks the better option, propose
  installing it (with size/location) in the same question rather than presenting the
  workaround as a fixed constraint.
- **Don't drive the user's desktop while they may be using it.** GUI verification via
  synthetic mouse/keyboard input hit the user's real session (they were trying the app).
  How to apply: prefer headless/cross-process tests; if GUI automation is needed, say so
  first and keep it to screenshots.
- **Nested shell quoting eats escapes in inline Python edits.** `\0`, `\n`, `\x1f` inside
  `python - <<'EOF'` replacements silently failed to match several times. How to apply: use
  the Edit tool for any replacement containing backslashes.
