#!/usr/bin/env bash
# Nightly quality run (tasks/quality-gates.md): every site in tests/sites/sites.txt, memory
# after 60 s, the low-power profile (4 cores + WARP) per site, then the stream selftests.
#   scripts/nightly.sh <browser.exe> [--compare old.json] [--out new.json]
set -uo pipefail
cd "$(dirname "$0")/.."
# E: filled up once (2026-12-15): refuse to start under 20 GB free.
free_gb=$(df -BG --output=avail /e | tail -1 | tr -dc 0-9)
if [ "${free_gb:-0}" -lt 20 ]; then echo "gate: only ${free_gb} GB free on E: (need 20); not running"; exit 2; fi
exe="${1:?usage: scripts/nightly.sh <browser.exe> [run.mjs options]}"; shift
export TMP=E:/Software/sarko/target-agents/gate-runs/tmp TEMP=E:/Software/sarko/target-agents/gate-runs/tmp
mkdir -p "$TMP"
status=0
node scripts/gate/run.mjs --suite nightly --exe "$exe" "$@" || status=1
. scripts/gate/checks.sh
selftests "" --jstest --anim --forms --interaction --cdp --iframes --media
wpt testharness ${SARKO_NIGHTLY_WPT:-dom/ css/cssom/ html/semantics/}
wpt reftest ${SARKO_NIGHTLY_REFTEST:-css/}
echo "nightly: $([ $status = 0 ] && echo PASS || echo FAIL)"
exit $status
