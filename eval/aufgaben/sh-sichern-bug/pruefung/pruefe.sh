#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FEHLER: $*"; exit 1; }

mkdir -p "$t/mein quelle"
echo a > "$t/mein quelle/a b.txt"
echo c > "$t/mein quelle/c.txt"
echo n > "$t/mein quelle/-n.txt"
echo x > "$t/mein quelle/ignorieren.md"
out=$(bash ./sichere.sh "$t/mein quelle" "$t/ziel ordner/unter") || fail "Exit-Code ungleich 0"
[ "$out" = "gesichert: 3" ] || fail "Ausgabe war: $out"
for n in "a b.txt" "c.txt" "-n.txt"; do
  [ -f "$t/ziel ordner/unter/$n" ] || fail "fehlt im Ziel: $n"
done
[ ! -e "$t/ziel ordner/unter/ignorieren.md" ] || fail ".md darf nicht kopiert werden"
[ "$(cat "$t/ziel ordner/unter/a b.txt")" = "a" ] || fail "Inhalt falsch"
mkdir "$t/leer"
out=$(bash ./sichere.sh "$t/leer" "$t/z2") || fail "leere Quelle: Exit-Code ungleich 0"
[ "$out" = "gesichert: 0" ] || fail "leere Quelle, Ausgabe war: $out"
exit 0
