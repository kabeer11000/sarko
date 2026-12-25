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
- **Never switch branches in a tree other processes use (2026-12-13).** `git switch master` in the
  main tree while agents were running `scripts/vm-build.sh` from it left that file delete-pending
  (inaccessible) and removed other scripts mid-use. How to apply: move refs with `git branch -f`
  or `update-ref`; restore files with `git checkout <branch> -- <paths>`; keep the main tree on
  one branch while agents run.

- 2026-12-24 site: GitHub Pages caches assets 10 min. When markup and CSS change together, version the stylesheet URL (style.css?v=<hash>) or users see new HTML with old CSS.

- 2026-12-24 plans from notes: twice I wrote stale items into the ranked perf plan (getComputedStyle and base URL already landed; Guardian/Bing idle already near Edge) by copying older tables. How to apply: before putting an item in a plan or backlog, check git log / the code for it and take numbers from the newest measurement section, not the first table that matches.
- 2026-12-25: a feature the owner asked for that turns out to crash gets fixed, not switched off by default (parallel style). If it must be off while fixing, say so first. Test new allocator paths on a heavy real page (Maps) before making them default: all selftests passed with the crash in.
