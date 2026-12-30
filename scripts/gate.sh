#!/usr/bin/env bash
# Per-merge quality gate (tasks/quality-gates.md): the 12 owner sites replayed from their
# archives in sarko's real windowed GPU path, selftests and a WPT compare; one line each and a
# final PASS/FAIL.
#   scripts/gate.sh <browser.exe> [--compare old.json] [--out new.json] [--sites a,b] [--low-power]
# Archives: E:/Software/sarko/site-archives (SARKO_SITE_ARCHIVES); record missing ones with
#   node scripts/gate/run.mjs --record --sites <name>
#   scripts/gate.sh --live <browser.exe> [--sites a,b] [--work dir]
# runs only the live smoke (scripts/smoke/live.mjs: real sites, a few minutes, 2 GB free).
# Never on C: -- scratch, profiles and TMP live under target-agents/gate-runs.
set -euo pipefail
cd "$(dirname "$0")/.."
if [ "${1:-}" = --live ]; then shift; exec node scripts/smoke/live.mjs "$@"; fi
# E: filled up once (2026-12-15): refuse to start under 20 GB free.
free_gb=$(df -BG --output=avail /e | tail -1 | tr -dc 0-9)
if [ "${free_gb:-0}" -lt 20 ]; then echo "gate: only ${free_gb} GB free on E: (need 20); not running"; exit 2; fi
exe="${1:?usage: scripts/gate.sh <browser.exe> [run.mjs options]}"; shift
export TMP=E:/Software/sarko/target-agents/gate-runs/tmp TEMP=E:/Software/sarko/target-agents/gate-runs/tmp
mkdir -p "$TMP"
status=0
node scripts/gate/run.mjs --suite gate --exe "$exe" "$@" || status=1
# Selftests and WPT compare (SARKO_GATE_WPT / SARKO_GATE_REFTEST: dirs the change touches;
# defaults are a quick smoke set).
. scripts/gate/checks.sh
selftests "" --jstest --cdp
wpt testharness ${SARKO_GATE_WPT:-dom/nodes/}
wpt reftest ${SARKO_GATE_REFTEST:-css/css-flexbox/}
echo "gate: $([ $status = 0 ] && echo PASS || echo FAIL)"
exit $status
