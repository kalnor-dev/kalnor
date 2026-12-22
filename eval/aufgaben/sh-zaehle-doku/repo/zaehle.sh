#!/usr/bin/env bash
for f in "$@"; do
  z=$(wc -l < "$f")
  w=$(wc -w < "$f")
  echo "$z $w $f"
done
