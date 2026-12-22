#!/usr/bin/env python3
"""Setzt `core.hooksPath=.githooks` in allen Repos, die ihre Git-Hooks mitbringen (Archiv-Schutz, ADR-0014).

Ein Repo zaehlt, wenn es `.githooks/pre-commit` UND `.archive-frozen` enthaelt. Gesucht wird unter den Repo-Basen
(`repo_basis` in env/environment.json, Layout <basis>/<host>/<owner>/<repo>, frueher <basis>/<owner>/<repo>)
oder unter explizit uebergebenen Basen. Symlinks (Uebergangs-Links nach dem Umzug) werden uebersprungen.
Idempotent: gleicher Wert -> nichts; anderer Wert -> nur Hinweis, nie ueberschreiben (Absicht des Nutzers).

    py -3 scripts/ensure_repo_hooks.py [--dry-run] [--base PFAD ...]
"""

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

WANTED = ".githooks"
HERE = Path(__file__).resolve().parent


def default_bases() -> list[Path]:
    try:
        env_file = HERE.parent / "env/environment.json"
        if not env_file.is_file():
            env_file = HERE.parent / "ai/environment.json"
        data = json.loads(env_file.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []
    basis = data.get("repo_basis") or {}
    candidates = []
    for profile in ("desktop", "server"):
        value = basis.get(profile)
        if isinstance(value, dict):
            candidates.append(value.get("windows" if os.name == "nt" else "linux"))
        elif isinstance(value, str):
            candidates.append(value)
    return [Path(c).expanduser() for c in candidates if c and Path(c).expanduser().is_dir()]


def candidate_repos(base: Path, ebene: int = 0):
    """Repos mit Hooks bis drei Ebenen tief: <repo>, <owner>/<repo>, <host>/<owner>/<repo>."""
    if not base.is_dir():
        return
    for eintrag in sorted(p for p in base.iterdir()
                          if p.is_dir() and not p.is_symlink() and not p.name.startswith(".")):
        if (eintrag / ".git").exists():
            if (eintrag / ".githooks" / "pre-commit").is_file() and (eintrag / ".archive-frozen").is_file():
                yield eintrag
        elif ebene < 2:
            yield from candidate_repos(eintrag, ebene + 1)


def git(repo: Path, *args: str) -> subprocess.CompletedProcess:
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_") or k.upper() == "GIT_EDITOR"}
    return subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, env=env, timeout=30)


def ensure(repo: Path, dry_run: bool) -> str:
    current = git(repo, "config", "--local", "--get", "core.hooksPath").stdout.strip()
    if current == WANTED:
        return "ok"
    if current:
        return f"uebersprungen (core.hooksPath ist bereits '{current}')"
    if dry_run:
        return "wuerde setzen"
    result = git(repo, "config", "--local", "core.hooksPath", WANTED)
    return "gesetzt" if result.returncode == 0 else f"FEHLER: {result.stderr.strip()}"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--base", action="append", type=Path, help="Repo-Basis (mehrfach moeglich)")
    args = ap.parse_args(argv)
    bases = [b.expanduser() for b in args.base] if args.base else default_bases()
    if not bases:
        print("Keine Repo-Basis gefunden (environment.json oder --base).", file=sys.stderr)
        return 1
    failed, seen = False, 0
    for base in bases:
        for repo in candidate_repos(base):
            seen += 1
            status = ensure(repo, args.dry_run)
            failed |= status.startswith("FEHLER")
            print(f"{repo}: {status}")
    if not seen:
        print("Kein Repo mit .githooks + .archive-frozen gefunden.")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
