#!/bin/sh
set -eu

if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
  echo "Run this check in a native Apple silicon terminal on macOS." >&2
  exit 1
fi
if ! rustc -vV | grep -Fxq 'host: aarch64-apple-darwin'; then
  echo "Use the aarch64-apple-darwin Rust toolchain." >&2
  exit 1
fi

cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked -p local-first
