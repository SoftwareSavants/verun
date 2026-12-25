#!/bin/bash
set -e

unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL \
  GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL GIT_PREFIX

# Both halves run by default (`make check`). The pre-commit hook sets these to
# 0 for the half the staged files cannot affect.
CHECK_RUST="${CHECK_RUST:-1}"
CHECK_FRONTEND="${CHECK_FRONTEND:-1}"

if [ "$CHECK_FRONTEND" = "1" ]; then
  echo "→ Checking frontend types..."
  pnpm check
fi

if [ "$CHECK_RUST" = "1" ]; then
  echo "→ Ensuring MCP relay sidecar placeholder..."
  node src-tauri/scripts/copy-relay-sidecar.mjs

  echo "→ Checking Rust..."
  cargo check --manifest-path src-tauri/Cargo.toml

  echo "→ Running Rust tests..."
  cargo test --manifest-path src-tauri/Cargo.toml
fi

if [ "$CHECK_FRONTEND" = "1" ]; then
  echo "→ Running frontend tests..."
  pnpm test
fi

if [ "$CHECK_RUST" = "1" ]; then
  echo "→ Clippy..."
  cargo clippy --manifest-path src-tauri/Cargo.toml -- -D warnings
fi

echo "✓ All checks passed"
