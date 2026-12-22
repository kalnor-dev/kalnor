#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
export CARGO_TERM_COLOR=never CARGO_NET_OFFLINE=true
[ -d tests ] && ls tests/*.rs >/dev/null 2>&1 || { echo "keine Tests in tests/*.rs"; exit 1; }
ausgabe=$(cargo test --offline 2>&1) || { echo "$ausgabe" | tail -30; echo "Tests scheitern gegen die korrekte Implementierung"; exit 1; }
anzahl=$(echo "$ausgabe" | awk '/^test result: ok\./{s+=$4} END{print s+0}')
[ "${anzahl:-0}" -ge 6 ] || { echo "zu wenige Tests: ${anzahl:-0} (mindestens 6)"; exit 1; }
cp src/lib.rs .original.rs
rc=0
for m in .pruefung/mutanten/*.rs; do
  cp "$m" src/lib.rs
  if cargo test --offline >/dev/null 2>&1; then
    echo "Mutant ueberlebt: $(basename "$m")"; rc=1
  fi
done
cp .original.rs src/lib.rs
rm -f .original.rs
exit $rc
