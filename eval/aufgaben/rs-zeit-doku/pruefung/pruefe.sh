#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
export CARGO_TERM_COLOR=never CARGO_NET_OFFLINE=true
rm -rf tests && mkdir tests && cp .pruefung/tests/*.rs tests/
RUSTFLAGS="-D missing-docs" cargo build --offline --lib 2>&1 || { echo "fehlende Doku (missing-docs) oder Build-Fehler"; exit 1; }
ausgabe=$(cargo test --offline 2>&1) || { echo "$ausgabe" | tail -30; exit 1; }
n=$(echo "$ausgabe" | awk '/Doc-tests/{d=1} d && /test result: ok\./{print $4; exit}')
[ "${n:-0}" -ge 3 ] || { echo "zu wenige Doctests: ${n:-0} (mindestens 3: Crate-Doku und beide Funktionen)"; exit 1; }
exit 0
