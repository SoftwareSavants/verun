#!/bin/bash
set -e

unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL \
  GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL GIT_PREFIX
  
echo "→ Ensuring MCP relay sidecar placeholder..."
node src-tauri/scripts/copy-relay-sidecar.mjs

echo "→ Checking frontend types..."
pnpm check

# Clippy is a superset of `cargo check` (same type-check pass plus lints), so a
# separate `cargo check` step would only compile the crate a second time.
echo "→ Checking Rust (clippy)..."
cargo clippy --manifest-path src-tauri/Cargo.toml -- -D warnings

echo "→ Running Rust tests..."
cargo test --manifest-path src-tauri/Cargo.toml

echo "→ Running frontend tests..."
pnpm test

echo "✓ All checks passed"
