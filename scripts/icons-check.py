#!/usr/bin/env python3
"""Check the bundled original icon catalog's coverage, bounds and inert path syntax.

This is a build-time catalog check, not the runtime import validator. Paths in
this catalog deliberately use only absolute SVG commands and fixed 24-unit space.
"""

import argparse
import copy
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent.parent
CATALOG = ROOT / "config/icons.v1.json"
SOURCE = ROOT / "crates/kalnor/src/web/index.html"
COMMANDS = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "T": 2, "A": 7, "Z": 0}
TOKEN = re.compile(r"[MLHVCSQTAZ]|[-+]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)")
ALLOWED = re.compile(r"[MLHVCSQTAZ0-9., +\-]+\Z")


def unique_object(items):
    """Reject duplicate IDs before JSON could silently replace their values."""
    result = {}
    for key, value in items:
        if key in result:
            raise ValueError(f"duplicate ID: {key}")
        result[key] = value
    return result


def validate_path(value):
    """Validate the bundled absolute-command subset without loading XML or SVG."""
    if not isinstance(value, str) or not 1 <= len(value.encode("utf-8")) <= 4096:
        raise ValueError("path must be a nonempty string of at most 4096 UTF-8 bytes")
    if not ALLOWED.fullmatch(value):
        raise ValueError("path contains unsupported characters or active content")
    tokens = TOKEN.findall(value)
    if not tokens or tokens[0] != "M":
        raise ValueError("path must begin with M")
    cursor = 0
    command = None
    while cursor < len(tokens):
        if tokens[cursor] in COMMANDS:
            command = tokens[cursor]
            cursor += 1
            if command == "Z":
                command = None
                continue
        if command is None:
            raise ValueError("missing path command")
        arity = COMMANDS[command]
        numbers = tokens[cursor:cursor + arity]
        if len(numbers) != arity or any(item in COMMANDS for item in numbers):
            raise ValueError(f"wrong number of arguments for {command}")
        values = [float(item) for item in numbers]
        if any(not 0 <= number <= 24 for number in values):
            raise ValueError("coordinate or radius exceeds 0..24")
        if command == "A" and (values[2] != 0 or values[3] not in (0, 1) or values[4] not in (0, 1)):
            raise ValueError("arc rotation/flags are invalid")
        cursor += arity
        if command == "M":
            command = "L"


def validate_catalog(catalog, expected):
    """Check exact symbol coverage and limits for the shipped catalog."""
    if not isinstance(catalog, dict) or set(catalog) != expected:
        missing = expected - set(catalog) if isinstance(catalog, dict) else expected
        extra = set(catalog) - expected if isinstance(catalog, dict) else set()
        raise ValueError(f"symbol coverage differs: missing={sorted(missing)}, extra={sorted(extra)}")
    for name, paths in catalog.items():
        if not isinstance(paths, list) or not 1 <= len(paths) <= 8:
            raise ValueError(f"{name}: expected 1..8 path strings")
        for value in paths:
            validate_path(value)


def selftest(catalog, expected):
    """Exercise missing/extra IDs, active data, bounds and path grammar in memory."""
    cases = []
    missing = copy.deepcopy(catalog)
    missing.pop(next(iter(missing)))
    cases.append(missing)
    extra = copy.deepcopy(catalog)
    extra["i-unregistered"] = ["M2 2 L4 4"]
    cases.append(extra)
    for bad_path in ["M2 2<script/>", "M2 2 url(test)", "M2 2 L25 2", "M2 2 L-1 2", "M2", "L2 2", "M2 2 A2 2 0 2 0 3 3", "M2 2" + " " * 4097]:
        bad = copy.deepcopy(catalog)
        bad["i-plus"] = [bad_path]
        cases.append(bad)
    for paths in [[], ["M2 2"] * 9, [None]]:
        bad = copy.deepcopy(catalog)
        bad["i-plus"] = paths
        cases.append(bad)
    for case in cases:
        try:
            validate_catalog(case, expected)
        except ValueError:
            continue
        raise AssertionError("invalid catalog was accepted")
    try:
        json.loads('{"i-x":[],"i-x":[]}', object_pairs_hook=unique_object)
    except ValueError:
        pass
    else:
        raise AssertionError("duplicate key was accepted")
    return len(cases) + 1


def main():
    """Validate the repository catalog and optionally run isolated rejection cases."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args()
    expected = set(re.findall(r'<symbol id="([ist]-[a-z0-9-]+)"', SOURCE.read_text()))
    catalog = json.loads(CATALOG.read_text(), object_pairs_hook=unique_object)
    validate_catalog(catalog, expected)
    checks = selftest(catalog, expected) if args.selftest else 0
    print(f"{len(catalog)} icons, {sum(map(len, catalog.values()))} paths; exact coverage, inert syntax and 0..24 bounds verified; {checks} rejection cases")


if __name__ == "__main__":
    main()
