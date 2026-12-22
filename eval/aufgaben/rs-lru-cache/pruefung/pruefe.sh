#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
export CARGO_TERM_COLOR=never CARGO_NET_OFFLINE=true
rm -rf tests && mkdir tests && cp .pruefung/tests/*.rs tests/
exec cargo test --offline 2>&1
