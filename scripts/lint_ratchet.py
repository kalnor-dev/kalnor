#!/usr/bin/env python3
"""Ratchet check for doc and function-length lints across workspace production code.

Counts compiler warnings for missing_docs, clippy::missing_errors_doc, and
clippy::too_many_lines across `--workspace --lib --bins` and fails if any count
exceeds scripts/lint-ratchet-baseline.json. Pass `--update` to lower the baseline.
"""

from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
BASELINE_PATH = ROOT / "scripts" / "lint-ratchet-baseline.json"
TRACKED = (
    "allow_too_many_lines",
    "clippy::missing_errors_doc",
    "clippy::too_many_lines",
    "missing_docs",
)
ALLOW_TOO_MANY_LINES_RE = re.compile(r"#!?\[allow\([^)]*clippy::too_many_lines[^)]*\)\]")


def count_allow_too_many_lines() -> int:
    """Count `#[allow(clippy::too_many_lines)]` in production Rust files outside `#[cfg(test)]`."""
    total = 0
    crates_dir = ROOT / "crates"
    for path in crates_dir.rglob("*.rs"):
        rel_parts = path.relative_to(crates_dir).parts
        if "tests" in rel_parts or "target" in rel_parts:
            continue
        if path.name == "tests.rs" or path.name.endswith("_tests.rs"):
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        # Stop scanning inside trailing `#[cfg(test)] mod tests { ... }`.
        in_test_mod = False
        brace_depth = 0
        saw_cfg_test = False
        for line in text.splitlines():
            stripped = line.strip()
            if in_test_mod:
                brace_depth += line.count("{") - line.count("}")
                if brace_depth <= 0:
                    in_test_mod = False
                continue
            if stripped == "#[cfg(test)]":
                saw_cfg_test = True
                continue
            if saw_cfg_test:
                if stripped.startswith("mod ") or " mod " in stripped:
                    if "{" in line:
                        in_test_mod = True
                        brace_depth = line.count("{") - line.count("}")
                    saw_cfg_test = False
                    continue
                if stripped.startswith("fn ") or stripped.startswith("pub ") or stripped.startswith("use "):
                    saw_cfg_test = False
                    continue
                if not stripped.startswith("#[") and stripped:
                    saw_cfg_test = False
            if ALLOW_TOO_MANY_LINES_RE.search(stripped):
                total += 1
    return total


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
    result = {k: counts.get(k, 0) for k in sorted(TRACKED)}
    result["allow_too_many_lines"] = count_allow_too_many_lines()
    return result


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
