#!/usr/bin/env python3
"""Ratchet check for doc and function-length lints across workspace production code.

Counts compiler warnings for missing_docs, clippy::missing_errors_doc, and
clippy::too_many_lines across `--workspace --lib --bins` and fails if any count
exceeds scripts/lint-ratchet-baseline.json. Pass `--update` to lower the baseline.
"""

from collections import Counter
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
BASELINE_PATH = ROOT / "scripts" / "lint-ratchet-baseline.json"
TRACKED = ("clippy::missing_errors_doc", "clippy::too_many_lines", "missing_docs")


def measure() -> dict[str, int]:
    proc = subprocess.run(
        [
            "cargo",
            "clippy",
            "--workspace",
            "--lib",
            "--bins",
            "--message-format=json",
            "--",
            "-W",
            "missing_docs",
            "-W",
            "clippy::missing_errors_doc",
            "-W",
            "clippy::too_many_lines",
        ],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        sys.exit(proc.returncode)

    counts: Counter[str] = Counter()
    for line in proc.stdout.splitlines():
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if obj.get("reason") != "compiler-message":
            continue
        code = (obj.get("message", {}).get("code") or {}).get("code")
        if code in TRACKED:
            counts[code] += 1
    return {k: counts.get(k, 0) for k in sorted(TRACKED)}


def main() -> int:
    update = "--update" in sys.argv[1:]
    current = measure()
    if update:
        BASELINE_PATH.write_text(json.dumps(current, indent=2) + "\n", encoding="utf-8")
        print("Updated baseline:", json.dumps(current))
        return 0

    baseline = json.loads(BASELINE_PATH.read_text(encoding="utf-8"))
    failed = False
    for key in sorted(TRACKED):
        cur = current[key]
        base = int(baseline[key])
        status = "OK" if cur <= base else "REGRESSION"
        print(f"  {key}: {cur} / {base} ({status})")
        if cur > base:
            failed = True
        elif cur < base:
            print(f"    tip: run `python3 scripts/lint_ratchet.py --update` to lower baseline")
    if failed:
        print("FAIL: one or more tracked lint counts exceeded the ratchet baseline.", file=sys.stderr)
        return 1
    print("PASS: all tracked lint counts are within the ratchet baseline.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
