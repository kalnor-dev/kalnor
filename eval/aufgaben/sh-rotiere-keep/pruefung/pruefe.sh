#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
t=$(mktemp -d)
trap 'rm -rf "$t"' EXIT
fail() { echo "FEHLER: $*"; exit 1; }

r() { bash ./rotiere.sh "$@"; }
inhalt() { cat "$1" 2>/dev/null; }

# Standard keep = 5, sieben Rotationen
d="$t/log ordner"; mkdir -p "$d"; f="$d/app log.txt"
for i in 1 2 3 4 5 6 7; do echo "v$i" > "$f"; r "$f" || fail "Rotation $i: Exit-Code"; done
[ -f "$f" ] && [ ! -s "$f" ] || fail "neue Datei fehlt oder ist nicht leer"
[ "$(inhalt "$f.1")" = "v7" ] || fail ".1 ist nicht v7"
[ "$(inhalt "$f.5")" = "v3" ] || fail ".5 ist nicht v3"
[ ! -e "$f.6" ] || fail ".6 darf nicht existieren"

# --keep 2, Option vor und nach dem Namen
g="$t/g.log"
for i in 1 2 3 4; do echo "w$i" > "$g"; if [ $((i % 2)) = 0 ]; then r --keep 2 "$g"; else r "$g" --keep 2; fi || fail "keep 2, Lauf $i"; done
[ "$(inhalt "$g.1")" = "w4" ] || fail "keep 2: .1"
[ "$(inhalt "$g.2")" = "w3" ] || fail "keep 2: .2"
[ ! -e "$g.3" ] || fail "keep 2: .3 darf nicht existieren"

# keep 1
h="$t/h.log"; echo a > "$h"; r "$h" --keep 1; echo b > "$h"; r "$h" --keep 1
[ "$(inhalt "$h.1")" = "b" ] && [ ! -e "$h.2" ] || fail "keep 1"

# alte hoehere Nummern werden geloescht
k="$t/k.log"; echo neu > "$k"
for n in 1 2 3 4; do echo "alt$n" > "$k.$n"; done
r "$k" --keep 2 || fail "Aufraeumen: Exit-Code"
[ "$(inhalt "$k.1")" = "neu" ] && [ "$(inhalt "$k.2")" = "alt1" ] || fail "Aufraeumen: Inhalte"
[ ! -e "$k.3" ] && [ ! -e "$k.4" ] || fail "Aufraeumen: .3/.4 muessen weg sein"

# fehlende Datei
if r "$t/gibtsnicht.log" 2> "$t/err"; then fail "fehlende Datei: Exit 0"; fi
r "$t/gibtsnicht.log" 2>/dev/null; [ $? -eq 1 ] || fail "fehlende Datei: Exit-Code nicht 1"
[ -s "$t/err" ] || fail "fehlende Datei: keine Meldung auf stderr"
[ ! -e "$t/gibtsnicht.log" ] && [ ! -e "$t/gibtsnicht.log.1" ] || fail "fehlende Datei: es wurde etwas angelegt"

# falsche Benutzung
echo x > "$t/u.log"
for args in "" "--keep 3" "$t/u.log --keep 0" "$t/u.log --keep abc" "$t/u.log --keep -1" "$t/u.log --keep" "$t/u.log --foo" "$t/u.log $t/u.log"; do
  # shellcheck disable=SC2086
  r $args 2> "$t/err" >/dev/null; rc=$?
  [ $rc -eq 2 ] || fail "Aufruf '$args': Exit $rc statt 2"
  [ -s "$t/err" ] || fail "Aufruf '$args': keine Usage auf stderr"
done
[ ! -e "$t/u.log.1" ] || fail "bei Fehlbenutzung darf nichts rotiert werden"
exit 0
