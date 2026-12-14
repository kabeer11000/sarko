#!/usr/bin/env bash
# Download the curated WPT files (MANIFEST.txt), their META scripts and data resources.
set -u
cd "$(dirname "$0")"
base=https://raw.githubusercontent.com/web-platform-tests/wpt/master
get() { mkdir -p "$(dirname "$1")"; [ -s "$1" ] || curl -sfL "$base/$1" -o "$1" </dev/null || echo "missing $1" >&2; }
get resources/testharness.js
grep -v '^#' MANIFEST.txt | while read -r f; do
  [ -n "$f" ] || continue
  get "$f"
  dir=$(dirname "$f")
  # META: script=... dependencies (absolute or relative to the test).
  grep -o '^// META: script=.*' "$f" 2>/dev/null | sed 's#^// META: script=##' | while read -r s; do
    case "$s" in /*) get "${s#/}";; *) get "$dir/$s";; esac
  done
  # Data files the tests fetch (resources/*.json next to the test).
  grep -o "resources/[A-Za-z0-9_.-]*\.json" "$f" 2>/dev/null | sort -u | while read -r j; do get "$dir/$j"; done
done
