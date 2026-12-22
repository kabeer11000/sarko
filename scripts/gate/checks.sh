# Sourced by scripts/gate.sh and scripts/nightly.sh: selftests and WPT compare, one line each.
# Sets status=1 on a failure. Needs $exe; scratch under target-agents/gate-runs (never C:).
scratch=E:/Software/sarko/target-agents/gate-runs/checks
mkdir -p "$scratch"

# selftests <flag>...   ("" = the cross-process revive selftest). Pass = exit 0, no FAIL line,
# and for the revive selftest both pixel-identity lines (as scripts/check.sh checks them).
selftests() {
  for t in "$@"; do
    local log="$scratch/selftest${t:-revive}.log" r=PASS
    rm -rf "$scratch/data"
    SARKO_DATA="$scratch/data" "$exe" --selftest $t > "$log" 2>&1 || r=FAIL
    grep -E '\bFAIL(ED)?\b' "$log" | grep -qvE '\b0 FAIL' && r=FAIL
    if [ -z "$t" ] && ! { grep -q "tab 0 pixels identical to parent: true" "$log" && grep -q "tab 2 pixels identical to parent: true" "$log"; }; then r=FAIL; fi
    [ $r = PASS ] || status=1
    echo "selftest ${t:-(revive)}: $r ($log)"
  done
  rm -rf "$scratch/data"
}

# wpt <reftest|testharness> <dir>...: run, then compare with tests/wpt/expect ("no subtest
# regresses"; scripts/wpt/report.py).
wpt() {
  local mode=$1; shift
  for d in "$@"; do
    local out="$scratch/wpt-${mode}-${d//\//_}.json" flag=""
    [ "$mode" = reftest ] && flag=--wpt-reftest
    rm -rf "$scratch/data"
    SARKO_DATA="$scratch/data" SARKO_WPT_OUT="$out" "$exe" --selftest --wpt "$d" $flag --wpt-jobs 6 > "$out.log" 2>&1
    if python -I scripts/wpt/report.py compare "$out" > "$out.cmp" 2>&1; then r=PASS; else r=FAIL; status=1; fi
    echo "wpt ${mode} ${d}: $r ($(tail -1 "$out.cmp"))"
  done
  rm -rf "$scratch/data"
}
