#!/bin/bash
# Tests for the staged-file scoping in scripts/pre-commit.
# Run: bash scripts/pre-commit.test.sh
set -e
cd "$(dirname "$0")/.."
VERUN_PRE_COMMIT_SOURCE_ONLY=1 source scripts/pre-commit

fail=0
expect() {
  local want="$1"; shift
  local got
  got=$(printf '%s\n' "$@" | check_scope)
  if [ "$got" != "$want" ]; then
    echo "FAIL: [$*] => '$got', want '$want'"
    fail=1
  fi
}

expect "0 0" README.md CHANGELOG.md docs/guide/x.png
expect "1 0" src-tauri/src/stream.rs
expect "1 0" src-tauri/Cargo.toml README.md
expect "0 1" src/components/ChatView.tsx
expect "0 1" package.json pnpm-lock.yaml
expect "1 1" src/lib/ipc.ts src-tauri/src/ipc.rs
# Capabilities JSON is imported by a frontend test and read by tauri-build.
expect "1 1" src-tauri/capabilities/default.json
# Unknown paths run everything.
expect "1 1" scripts/check.sh
expect "1 1" Makefile
expect "0 0"

[ "$fail" = "0" ] && echo "✓ pre-commit scope tests passed"
exit $fail
