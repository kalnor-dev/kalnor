#!/usr/bin/env bash
set -u
cd "$(dirname "$0")/.." || exit 1
export PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=.
exec python3 -m unittest discover -s .pruefung -p 'test_*.py'
