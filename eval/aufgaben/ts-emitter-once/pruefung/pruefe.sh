#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
rm -rf test && mkdir test && cp .pruefung/*.test.ts test/
exec node --test "test/*.test.ts" 2>&1
