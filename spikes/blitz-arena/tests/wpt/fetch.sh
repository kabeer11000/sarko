#!/usr/bin/env bash
# Download the curated WPT files (MANIFEST.txt), their META scripts and data resources.
set -u
cd "$(dirname "$0")"
base=https://raw.githubusercontent.com/web-platform-tests/wpt/master
get() {
  # testharnessreport.js is served by the runner (webstd/wpt.rs); WebIDLParser.js is a symlink upstream.
  case "$1" in resources/testharnessreport.js) return;; resources/WebIDLParser.js) set -- "$1" resources/webidl2/lib/webidl2.js;; esac
  mkdir -p "$(dirname "$1")"; [ -s "$1" ] || curl -sfL "$base/${2:-$1}" -o "$1" </dev/null || echo "missing $1" >&2
}
get resources/testharness.js
grep -v '^#' MANIFEST.txt | tr -d '\r' | while read -r f; do
  [ -n "$f" ] || continue
  get "$f"
  dir=$(dirname "$f")
  # META: script=... dependencies (absolute or relative to the test).
  grep -o '^// META: script=.*' "$f" 2>/dev/null | sed 's#^// META: script=##' | while read -r s; do
    case "$s" in /*) get "${s#/}";; *) get "$dir/$s";; esac
  done
  # Data files the tests fetch or load (resources/*.json, images, scripts... next to the test).
  grep -o -E "resources/[A-Za-z0-9_.-]+\.(json|png|jpg|gif|svg|css|js|txt|html|xml|webm|mp4)" "$f" 2>/dev/null | sort -u | while read -r j; do get "$dir/$j"; done
  # idlharness: idl_test([specs], [deps]) fetches /interfaces/<spec>.idl.
  sed -n '/idl_test(/,+3p' "$f" 2>/dev/null | grep -o "'[a-z0-9-]*'" | tr -d "'" | sort -u | while read -r n; do get "interfaces/$n.idl"; done
  # Same-origin src=/href= references of HTML tests (helpers, subframes, images), and one
  # more level from fetched helper .js/.html files.
  refs() { grep -ho -E "(src|href)=['\"][^'\"{}]+['\"]" "$1" 2>/dev/null | sed -E "s/^(src|href)=['\"]//; s/['\"]$//; s/[?#].*//" | grep -v -E '^([a-z]+:|$)'; }
  case "$f" in *.html)
    refs "$f" | sort -u | while read -r s; do
      case "$s" in /*) r="${s#/}";; *) r="$dir/${s#./}";; esac
      get "$r"
      case "$r" in *.js|*.html) refs "$r" | sort -u | while read -r s2; do d2=$(dirname "$r"); case "$s2" in /*) get "${s2#/}";; *) get "$d2/${s2#./}";; esac; done;; esac
    done;;
  esac
done
