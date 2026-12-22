#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
export PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=.
[ -d tests ] || { echo "kein Verzeichnis tests/"; exit 1; }
ausgabe=$(python3 -m unittest discover -s tests 2>&1) || { echo "$ausgabe" | tail -20; echo "Tests scheitern gegen die korrekte Implementierung"; exit 1; }
anzahl=$(echo "$ausgabe" | sed -n 's/^Ran \([0-9]*\) tests\?.*/\1/p')
[ "${anzahl:-0}" -ge 5 ] || { echo "zu wenige Tests: ${anzahl:-0} (mindestens 5)"; exit 1; }
cp intervalle.py .original.py
rc=0
for m in .pruefung/mutanten/*.py; do
  cp "$m" intervalle.py
  if python3 -m unittest discover -s tests >/dev/null 2>&1; then
    echo "Mutant ueberlebt: $(basename "$m")"; rc=1
  fi
done
cp .original.py intervalle.py
rm -f .original.py
exit $rc
