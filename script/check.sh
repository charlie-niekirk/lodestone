#!/usr/bin/env bash
# Formatting, lints and tests — must pass before every push. Same steps as CI.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> cargo fmt --check"
cargo fmt --all -- --check

echo "==> cargo clippy (-D warnings)"
cargo clippy --workspace --all-targets --locked -- -D warnings

echo "==> cargo test"
cargo test --workspace --locked

if command -v cargo-deny >/dev/null 2>&1; then
  echo "==> cargo deny"
  cargo deny --log-level error check licenses bans sources
else
  echo "==> cargo deny: not installed, skipped (CI runs it)"
fi

echo "All checks passed."
