#!/usr/bin/env bash
# All verification gates for sarko. Usage: scripts/check.sh [--quick-bench]
# Optional: SARKO_CHECK_CORPUS=1 (or =<url list>) runs the site corpus (tasks/corpus.md; default
# list tests/corpus-top30.txt, network needed) and fails above SARKO_CHECK_CORPUS_MAX_CRASH_PCT (2).
# Exits non-zero on the first failing gate. Uses a scratch data folder under .verify/.
set -u
cd "$(dirname "$0")/.."
fail() { echo "FAIL: $*"; exit 1; }
ok() { echo "ok:   $*"; }

# SARKO_CHECK_DIR: an NTFS folder when the tree is on exFAT (stale snapshots are not deleted there).
scratch="${SARKO_CHECK_DIR:-.verify/check}"
rm -rf "$scratch" && mkdir -p "$scratch"
export SARKO_DATA="$(cygpath -w "$(cd "$scratch" && pwd)" 2>/dev/null || (cd "$scratch" && pwd))"

# The engine knows nothing of the browser around it, and the browser reads tabs through
# App::tab_info and changes them through App's verbs (tasks/embed.md). Tests are exempt.
src=spikes/blitz-arena/src
bad=$(grep -rnE 'crate::chrome|crate::telemetry|\.shell\b' "$src" --include='*.rs' | grep -vE "^$src/(chrome|bin|webstd/wpt)/|^$src/blocked\.rs:|selftest[a-z_]*\.rs:|/revive_probe\.rs:")
[ -z "$bad" ] || fail "engine code reaches into the chrome:
$bad"
bad=$(grep -rnE '\b(app|self)\.tabs\b|\.root\(\)|\.arena\(\)|\bState::' "$src/chrome" --include='*.rs' | grep -vE "^$src/chrome/selftest|\b(chrome|c)\.root\(\)")
[ -z "$bad" ] || fail "chrome code reaches into tab state:
$bad"
# The browser (chrome/ and bin/browser.rs) sets App's values through its methods
# (src/api/host.rs), never by writing the fields.
host=$(ls "$src"/chrome/*.rs "$src"/bin/browser.rs | grep -v '/selftest')
fields='chrome_dirty|content_dirty|status|w|h|overrides|idle_after|active|insets|visible|anim_frames|renderer'
bad=$(grep -nE "\bapp\.(app\.)?($fields)(\.[a-z_]+)*[[:space:]]*(=[^=>]|\|=|\+=)|\bapp\.(app\.)?(content|chrome)_dirty,|\.status\.(clear|push|push_str)\(|\.overrides\.[a-z_]+\.(insert|remove|clear|clone_from)\(" $host)
[ -z "$bad" ] || fail "the browser writes App fields:
$bad"
# What it still reads raw. These numbers only go down (tasks/engine-isolation.md).
allow() { # <max> <what> <regex> <file>...
  local max=$1 what=$2 re=$3; shift 3
  local n; n=$(grep -ohE "$re" "$@" | wc -l)
  [ "$n" -le "$max" ] || fail "$what: $n raw accesses, $max allowed (use or add an App method)"
  [ "$n" -eq "$max" ] || echo "note: $what is down to $n: lower its number in scripts/check.sh"
}
allow 0 "browser.rs tab state" '\b(app|self)\.(app\.)?tabs\b|\.root\(\)|\.arena\(\)|\bState::' "$src/bin/browser.rs"
allow 18 "browser.rs app.renderer" '\bapp\.(app\.)?renderer\b' "$src/bin/browser.rs"
allow 5 "chrome app.renderer" '\bapp\.(app\.)?renderer\b' $(echo "$host" | grep '/chrome/')
# Content processes, clipboard and downloads are reached through src/api.
allow 0 "chrome engine internals" 'crate::ipc\b|\.remote_(live|audible|input|tab)\b|input::clip_|crate::downloads\b|crate::forms::(save_download|downloads_dir)' $(echo "$host" | grep '/chrome/')
# The embedding hosts reach tabs through api::Engine (its App is private): verbs and TabInfo.
bad=$(grep -rnE '\.tabs\b|\.root\(\)|\.arena\(\)|\bState::' "$src/embed" "$src/bin/sarko_host.rs" "$src/bin/host_parts" --include='*.rs')
[ -z "$bad" ] || fail "embedding host code reaches into tab state:
$bad"
ok "engine / chrome boundary"

node tools/webidl-gen/gen.mjs --check >/dev/null || fail "webidl-gen output stale (node tools/webidl-gen/gen.mjs)"
ok "webidl-gen output up to date"
cargo test -p sarko 2>&1 | tail -3 | grep -q "test result: ok" || fail "cargo test -p sarko"
ok "cargo test -p sarko"

cargo build -p blitz-arena --release --bin browser --bin sarko-host --bin bench ${SARKO_CHECK_CORPUS:+--bin corpus} >/dev/null 2>&1
# browser.exe may be locked by a running instance; the fresh binaries are in deps/.
# MSVC builds name them deps/<crate>.exe, GNU builds deps/<crate>-<hash>.exe.
# The unhashed name first: a newer $1-<hash>.exe under MSVC is a test binary (cargo test).
pick() { local d="${CARGO_TARGET_DIR:-target}"/release/deps; if [ -f "$d/$1.exe" ]; then echo "$d/$1.exe"; else ls -t "$d"/$1-*.exe 2>/dev/null | head -1; fi; }
browser=$(pick browser); host=$(pick sarko_host); bench=$(pick bench); corpus=$(pick corpus)
[ -n "$browser" ] || fail "browser build"

out=$("$browser" --selftest 2>&1)
echo "$out" | grep -q "tab 0 pixels identical to parent: true" || fail "browser --selftest (tab 0 cross-process)"
echo "$out" | grep -q "tab 2 pixels identical to parent: true" || fail "browser --selftest (tab 2 cross-process)"
echo "$out" | grep -q "PASS swapped snapshots" || fail "browser --selftest (swapped snapshots load from their URLs)"
echo "$out" | grep -q "PASS session checkpoint" || fail "browser --selftest (session checkpoint)"
ok "browser --selftest"

out=$("$browser" --selftest --jstest 2>&1)
n=$(echo "$out" | grep -c "PASS")
echo "$out" | grep -q "FAIL" && fail "browser --jstest: $(echo "$out" | grep "FAIL" | head -5)"
[ "$n" -ge 12 ] || fail "browser --jstest ($n/12)"
# An error in the page script ends its checks without a FAIL line.
echo "$out" | grep -q "^js errors: 0" || fail "browser --jstest: $(echo "$out" | grep -m2 "page-console: error\|^js errors")"
ok "browser --jstest ($n passed)"

"$browser" --selftest --jsrevive 2>&1 | grep -q "JSREVIVE PASS" || fail "browser --jsrevive"
ok "browser --jsrevive"
# Reboot stand-in (tasks/aslr.md): child exe copy at another ASLR base, DLLs recorded 64 GB away.
moved="${browser%.exe}-moved.exe"
cp -p "$browser" "$moved" && cp -p "${browser%.exe}.map" "${moved%.exe}.map" 2>/dev/null
SARKO_CHILD_EXE="$moved" SARKO_TEST_DLL_SHIFT=1000000000 "$browser" --selftest --jsrevive 2>&1 | grep -q "JSREVIVE PASS" || fail "browser --jsrevive after a simulated reboot"
rm -f "$moved" "${moved%.exe}.map"
ok "browser --jsrevive after a simulated reboot"
# Flaky about 1 run in 8 (tasks/aslr.md): a stale word in a freed block reads as a pointer into a
# DLL's data and the revive is refused (the app reloads that tab). Up to three tries.
dll_update() { SARKO_TEST_DLL_UPDATE=1 "$browser" --selftest --jsrevive 2>&1 | grep -q "JSREVIVE PASS"; }
dll_update || dll_update || dll_update || fail "browser --jsrevive after a simulated system DLL update"
ok "browser --jsrevive after a simulated system DLL update"
"$browser" --selftest --pagestate 2>&1 | grep -q "PAGESTATE PASS" || fail "browser --pagestate (state back when a tab reloads instead of reviving)"
ok "browser --pagestate"
SARKO_TEST_SLOT_MB=600 "$browser" --selftest --sleep 2>&1 | grep -q "OOM PASS" || fail "browser --sleep with a small slot limit (a script filling it must not abort)"
ok "browser out of slot memory"

if [ -n "$host" ]; then
  "$host" --selftest >/dev/null 2>&1 || fail "sarko-host --selftest"
  ok "sarko-host --selftest"
fi

# Real-site gate (tasks/quality-gates.md): replayed owner sites in the real window, compared
# with the master baseline. Skipped when the archives are not on this machine.
if [ -d "${SARKO_SITE_ARCHIVES:-E:/Software/sarko/site-archives}/panes" ]; then
  scripts/gate.sh "$browser" || fail "site gate (scripts/gate.sh; REGRESS lines above)"
  ok "site gate"
else
  echo "skip: site gate (no site archives; node scripts/gate/run.mjs --record)"
fi
if [ -n "${SARKO_CHECK_CORPUS:-}" ]; then
  list="$SARKO_CHECK_CORPUS"; [ -f "$list" ] || list=spikes/blitz-arena/tests/corpus-top30.txt
  rm -rf .verify/check-corpus
  CORPUS_MAX_CRASH_PCT="${SARKO_CHECK_CORPUS_MAX_CRASH_PCT:-2}" "$corpus" "$list" .verify/check-corpus --jobs 4 >/dev/null 2>&1     || fail "corpus crash rate above ${SARKO_CHECK_CORPUS_MAX_CRASH_PCT:-2}% (.verify/check-corpus/summary.md)"
  ok "corpus $(grep -m1 '^| crash' .verify/check-corpus/summary.md)"
fi

if [ "${1:-}" = "--quick-bench" ] && [ -n "$bench" ]; then
  "$bench" --quick || fail "bench --quick"
  ok "bench --quick (compare with the previous report: bench --compare <old.json>)"
fi
echo "all gates passed"
