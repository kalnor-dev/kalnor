#!/usr/bin/env bash
# Aufruf: sichere.sh QUELLE ZIEL
# Kopiert alle .txt-Dateien aus QUELLE nach ZIEL und meldet die Anzahl.
quelle=$1
ziel=$2
mkdir -p $ziel
for f in $(ls $quelle/*.txt); do
  cp $f $ziel/
done
echo "gesichert: $(ls $ziel | wc -l)"
