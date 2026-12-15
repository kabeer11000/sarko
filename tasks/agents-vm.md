# Stream agents: how to work (VM era)

Read first: `CLAUDE.md`, `tasks/master-plan.md` (your stream's row in section 4 M1), your
`tasks/<stream>.md`.

## Worktree and git
- Work only in `E:/Software/sarko-wt/<stream>` on branch `<stream>`. Commit there
  (conventional messages, no attribution lines of any kind). Never push, switch branches,
  rebase or reset. The lead merges.
- Edit only files your stream owns (master-plan section 4). For a shared file
  (engine.rs, jsdom.rs dispatcher, net.rs, Cargo.toml, prelude.js), keep the edit to a few
  hook lines and list it in your report.
- To pick up master: `git merge master` in your worktree.

## Builds: on the Linux VM only
Local builds thrash the owner's HDD. Do not run `cargo build`/`cargo check` locally.
- From your worktree:
  `bash /e/Software/sarko/scripts/linux-vm/run.sh <stream> '<command>'`
  uploads your diff from master (committed + uncommitted) and runs the command in
  `~/sarko/wt/<stream>` with `CARGO_TARGET_DIR=/mnt/nvme/sarko/target/<stream>`.
- Type check: `cargo xwin check --target x86_64-pc-windows-msvc -p blitz-arena`
- Windows exe (build, then fetch only the outputs that changed; ~3 s when nothing changed):
  ```
  bash /e/Software/sarko/scripts/linux-vm/run.sh <stream> 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser 2>&1 | grep -E "^(error|warning: unused)|lld-link: error|Finished"'
  bash /e/Software/sarko/scripts/linux-vm/run.sh --fetch <stream> E:/Software/sarko/target-agents/<stream>-vm browser.exe browser.map
  ```
  Add sarko_content.exe/.map, bench.exe/.map etc. to the fetch list as needed.
  A new stream's target dir starts as a copy of the lead's, so the first build is incremental.
  The exe and its `.map` must stay together (SpiderMonkey reads the map).
- Linux-native commands (linux-port stream) run the same way without `xwin`/`--target`.
- Local builds are allowed when the VM is gone or saturated (the owner's OK, 2026-12-14),
  one at a time per agent: `CARGO_TARGET_DIR=E:/Software/sarko/target-agents/<stream>`,
  `CARGO_BUILD_JOBS=4`, `--profile fast` for functional tests. Prefer the VM.
- The VM runs at most two commands at once (others wait for a slot, 4 jobs each), with
  sccache (shared cache across streams) and mold for Linux links. Keep commands short-lived:
  do not run long tests inside run.sh, they hold a build slot.
- Batch edits, build once, test. A full first build takes ~8 min; incremental ~1 min.
- The VM is billed and temporary (the lead terminates it within a few hours). Keep
  nothing on it; everything that matters is in your worktree. If ssh fails, the VM is gone:
  continue with JS-only work (`SARKO_BOOT_JS_DIR`, see `boot_js!` in lib.rs) against the last
  exe you fetched, and report what still needs a build.

## Running tests locally (Windows)
- Run the fetched exe from your worktree root (fixtures resolve via `spikes/blitz-arena/tests`
  under the cwd): `E:/Software/sarko/target-agents/<stream>-vm/browser.exe --selftest --jstest`.
- Never use the C: drive (owner rule). SSD measurements run on the VM NVMe. Use a private data folder on E:: `SARKO_DATA='E:\Software\sarko\target-agents\<stream>-vm\data'`.
- Gates run on SpiderMonkey (the only JS engine; QuickJS was removed).
- WPT: `browser.exe --selftest --wpt <dir/> --wpt-jobs 6` with `SARKO_WPT_OUT=<json>`, then `python -I scripts/wpt/report.py compare <json>`; `report.py update` + commit baselines for dirs you improve. New tests go in `tests/wpt/sarko-manifest-extra.txt`, never in the generated MANIFEST.txt. testdriver works (input through App methods).
- JS-only iteration needs no build: `SARKO_BOOT_JS_DIR=<worktree>/spikes/blitz-arena/src`.
- Never send input to the desktop; never kill processes by name.

## Report
When done (or blocked): branch head hash, what changed, numbers before/after, gates run with
results (say which you could not run), and shared-file edits the lead must review.
