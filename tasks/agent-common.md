# Common brief for stream agents (lead-maintained)

Read E:/Software/sarko/CLAUDE.md and tasks/perf-rules.md first: hibernation invariants, gates, performance rules and git
rules are binding. Work only in your worktree C:/sarko-wt/<stream> (branch <stream>, off master).

Builds (several agents run at once; keep this machine responsive). The lead assigns each stream
one build machine so both stay busy: the VM (4 slots) or this PC (2 slots, 16 GB RAM). Use the
one named in your brief; if none is named, check `ssh sarko-linux 'for i in 1 2 3 4; do flock -n
/mnt/nvme/sarko/slot.$i true && echo free; done'` and build locally when the VM shows no free slot.
- Prefer the Linux build VM: from your worktree
  `bash E:/Software/sarko/scripts/linux-vm/run.sh <stream> 'cargo xwin build --target x86_64-pc-windows-msvc -p blitz-arena --release --bin browser --bin sarko_content'`
  then `bash E:/Software/sarko/scripts/linux-vm/run.sh --fetch <stream> C:/sarko-build/<stream>-vm browser.exe browser.map sarko_content.exe sarko_content.map`
  (exe and .map stay together; run exes from the repo or worktree root; tasks/build-vm.md).
  `cargo check` also runs there (`run.sh <stream> 'cargo check -p blitz-arena'`).
- Local fallback: `CARGO_TARGET_DIR=C:/sarko-build/<stream> E:/Software/sarko/scripts/build-slot.sh cargo build -p blitz-arena --release --bin browser`.
- Foreground builds only; never background a build and wait. Batch edits, then build once.
- If git reports dubious ownership: GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'.
- If the VM is unreachable (spot reclaim), use the local fallback and tell the lead.

WPT: `SARKO_DATA=<scratch> SARKO_NO_DISK_CACHE=1 SARKO_WPT_OUT=<out.json> browser.exe --selftest --wpt <dir>/ --wpt-jobs 4`
(reftests: tasks/reftest.md). Compare per subtest against a base build of your branch point
(the lead's master build is C:/sarko-build/lead/release/deps/browser.exe; copy it with its .map,
it is rebuilt). Zero regressions required; sarko-webgl/webgpu files flake under load, rerun alone.
Full-master results for picking targets: C:/sarko-build/wpt-master/th.json, reftest.json.

Disk: C: must stay above 25 GB free. Keep at most two exe copies (base + newest), one scratch dir
per purpose, and delete SARKO_DATA/WPT run dirs as soon as their results are read.

Commit cadence: commit every finished fix as its own gated chunk and tell the lead (SendMessage)
right away; don't hold work for the end of a round. Never wait for a background-task notification:
run builds, WPT and benches in the foreground (timeout up to 10 min, rerun to continue).

Before reporting ready: --selftest, --selftest --jstest, --selftest --interaction,
--selftest --jsrevive (plus stream selftests you touch), WPT of touched areas, bench --quick for
engine/render hot paths (base vs new, alternating, medians).
Commit on your branch: conventional messages, `// sarko patch:` in vendor code, NO attribution
trailers. Never push/merge/rebase/switch branches in E:/Software/sarko; the lead merges. Keep
tasks/<stream>.md current. Never kill processes by image name; never touch the owner's windows
or browser.exe (PID 5664). Native Rust implementations per spec, no JS shims (Ladybird is a good
reference). Delete your scratch when done. Final report: commits, numbers before/after, gates,
what remains.
