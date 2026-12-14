#!/bin/sh
# Format, lint and test exactly as CI should. Run before committing.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all --check
# rustfmt cannot discover removable modules through cfg.
if [ -d src/shell/compact ]; then
    rustfmt --edition 2024 --check src/shell/compact/*.rs
fi
cargo machete
cargo clippy --all-targets --locked -- -D warnings
uvx ruff format --check scripts
uvx ruff check scripts
npx --yes jscpd@5.4.3 --min-lines 8 --min-tokens 70 --threshold 0 src scripts
if [ "${1:-}" != --lint-only ]; then
    cargo test --locked
fi
