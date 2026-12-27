#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FEHLER: $*"; exit 1; }

printf 'a b\nc\n' > "$t/eins.txt"
printf 'x y z\n' > "$t/zwei drei.txt"
out=$(bash ./zaehle.sh "$t/eins.txt" "$t/zwei drei.txt") || fail "Basisaufruf: Exit-Code"
[ "$out" = "2 3 $t/eins.txt
1 3 $t/zwei drei.txt" ] || fail "Basisausgabe geaendert: $out"

for opt in -s --summe; do
  out=$(bash ./zaehle.sh "$opt" "$t/eins.txt" "$t/zwei drei.txt") || fail "$opt: Exit-Code"
  [ "$out" = "2 3 $t/eins.txt
1 3 $t/zwei drei.txt
gesamt: 3 6" ] || fail "$opt: Ausgabe war: $out"
done

for opt in -h --help; do
  out=$(bash ./zaehle.sh "$opt") || fail "$opt: Exit-Code ungleich 0"
  case "$out" in "Verwendung: zaehle.sh"*) ;; *) fail "$opt: Hilfe beginnt nicht mit 'Verwendung: zaehle.sh'";; esac
  for w in "--summe" "-s" "--help" "-h"; do
    case "$out" in *"$w"*) ;; *) fail "$opt: Hilfe nennt $w nicht";; esac
  done
done

bash ./zaehle.sh --gibtsnicht >"$t/o" 2>"$t/e"; rc=$?
[ $rc -eq 2 ] || fail "unbekannte Option: Exit $rc statt 2"
grep -q "Verwendung" "$t/e" || fail "unbekannte Option: keine Hilfe auf stderr"

[ -f README.md ] || fail "README.md fehlt"
grep -q '^## Verwendung' README.md || fail "README: Abschnitt '## Verwendung' fehlt"
grep -q -- '--summe' README.md || fail "README nennt --summe nicht"
grep -q -- '--help' README.md || fail "README nennt --help nicht"
exit 0
