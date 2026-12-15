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
data=E:/Software/sarko/target-agents/gate-runs/selftest-data
status=0
node scripts/gate/run.mjs --suite nightly --exe "$exe" "$@" || status=1
for t in "" --jstest --anim --forms --interaction --cdp; do
  if SARKO_DATA="$data" "$exe" --selftest $t > "$data.log" 2>&1; then r=PASS; else r=FAIL; status=1; fi
  echo "selftest ${t:-(revive)}: $r ($(grep -cE 'FAIL' "$data.log" || true) FAIL lines)"
done
echo "nightly: $([ $status = 0 ] && echo PASS || echo FAIL)"
exit $status
