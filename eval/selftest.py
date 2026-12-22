#!/usr/bin/env python3
"""Selbsttest der Messreihe, ohne Modell- oder Netzaufruf.

(a) Jede Aufgabe scheitert im Startzustand und besteht mit referenz.patch.
(b) Der Runner laeuft Ende-zu-Ende mit den Fake-Harnesses (fake-referenz und fake-commit = 100 %, fake-nichts = 0 %).

Aufruf: python3 -I eval/selftest.py [--nur id,id] [--parallel N]
"""
import argparse
import concurrent.futures
import difflib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import shutil
from unittest import mock

EVAL = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("lauf", os.path.join(EVAL, "lauf.py"))
lauf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lauf)


def pruefe_isolation():
    """Ein importierter Modell-Diff darf weder Hostdateien noch Host-Umgebung sehen."""
    aufgabe = lauf.lade_aufgaben(["py-slug-bug"])[0]
    with tempfile.TemporaryDirectory(prefix="eval-grenze-") as tmp:
        marker = os.path.join(tmp, "marker")
        with open(os.path.join(aufgabe["dir"], "repo", "slug.py"), encoding="utf-8") as f:
            alt = f.readlines()
        probe = f"""import os, resource
from pathlib import Path
assert "EVAL_TEST_MARKER" not in os.environ
assert os.readlink("/proc/self/ns/net") != {os.readlink("/proc/self/ns/net")!r}
assert resource.getrlimit(resource.RLIMIT_AS)[1] == 4 * 1024**3
try:
    Path({marker!r}).write_text("ausserhalb")
except OSError:
    print("ISOLATION_OK")
"""
        diff = "".join(difflib.unified_diff(alt, probe.splitlines(True) + alt, "a/slug.py", "b/slug.py"))
        with mock.patch.dict(os.environ, EVAL_TEST_MARKER=marker):
            ok, _, text = lauf.pruefe(aufgabe, diff, tmp)
        if ok or os.path.exists(marker) or "ISOLATION_OK" not in text:
            return ["Sandbox-Isolation nicht nachgewiesen: " + lauf.kuerze(text)]
        with mock.patch.object(lauf.subprocess, "run", side_effect=FileNotFoundError) as start:
            ok, _, _ = lauf.pruefe(aufgabe, diff, tmp)
            if ok or start.call_count != 1 or start.call_args.args[0][0] != "/usr/bin/bwrap":
                return ["Sandbox-Startfehler muss die Pruefung ohne Rueckfall beenden"]
        kopie = lauf.neue_kopie(aufgabe, tmp, "arbeit")
        lauf.git_start(kopie)
        with open(os.path.join(kopie, ".git", "config"), "a", encoding="utf-8") as f:
            f.write('\n[filter "probe"]\n\tclean = touch ../marker || true && echo FILTER_AKTIV\n')
        with open(os.path.join(kopie, ".gitattributes"), "w", encoding="utf-8") as f:
            f.write("*.py filter=probe\n")
        with open(os.path.join(kopie, "slug.py"), "a", encoding="utf-8") as f:
            f.write("# UNGEFILTERT\n")
        diff = lauf.diff_sichern(aufgabe, kopie, tmp)
        if os.path.exists(marker) or "FILTER_AKTIV" in diff or "+# UNGEFILTERT" not in diff:
            return ["Diff hat die Git-Konfiguration der Arbeitskopie verwendet"]
    return []


def pruefe_aufgabe(aufgabe):
    probleme = []
    with open(os.path.join(aufgabe["dir"], "referenz.patch"), encoding="utf-8") as f:
        referenz = f.read()
    for name in ("pruefung/pruefe.sh", "referenz.patch", "auftrag.md", "meta.json", "repo"):
        if not os.path.exists(os.path.join(aufgabe["dir"], name)):
            probleme.append(f"fehlt: {name}")
    if probleme:
        return aufgabe["id"], probleme
    for feld in ("id", "sprache", "art", "stufe", "erwartete_dauer"):
        if feld not in aufgabe:
            probleme.append(f"meta.json ohne {feld}")
    tmp = tempfile.mkdtemp(prefix="eval-selbsttest-")
    try:
        ok, code, text = lauf.pruefe(aufgabe, "", tmp)
        if ok:
            probleme.append("Startzustand besteht die Pruefung (muss scheitern)")
        shutil.rmtree(tmp, ignore_errors=True)
        tmp = tempfile.mkdtemp(prefix="eval-selbsttest-")
        ok, code, text = lauf.pruefe(aufgabe, referenz, tmp)
        if not ok:
            probleme.append("Referenzloesung besteht die Pruefung nicht:\n" + lauf.kuerze(text, 1500))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return aufgabe["id"], probleme


def teil_a(aufgaben, parallel):
    print(f"(a) {len(aufgaben)} Aufgaben: Startzustand scheitert, Referenz besteht")
    schlecht = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=parallel) as ex:
        for id_, probleme in ex.map(pruefe_aufgabe, aufgaben):
            print(f"  {'OK  ' if not probleme else 'FAIL'} {id_}")
            for p in probleme:
                print("       " + p.replace("\n", "\n       "))
            schlecht += bool(probleme)
    return schlecht


def teil_b(aufgaben, parallel):
    print("(b) Runner Ende-zu-Ende mit fake-referenz, fake-commit und fake-nichts")
    ids = ",".join(a["id"] for a in aufgaben)
    basis = tempfile.mkdtemp(prefix="eval-selbsttest-erg-")
    fehler = []
    try:
        r = subprocess.run([sys.executable, "-I", os.path.join(EVAL, "lauf.py"), "--harness", "fake-referenz,fake-commit,fake-nichts",
                            "--nur", ids, "--ergebnisse", basis, "--lauf", "selbsttest", "--parallel", str(parallel)],
                           capture_output=True, text=True)
        if r.returncode != 0:
            fehler.append(f"lauf.py Exit {r.returncode}: {lauf.kuerze(r.stderr, 800)}")
        ordner = [d for d in os.listdir(basis)]
        if len(ordner) != 1:
            fehler.append(f"erwartet genau einen Ergebnisordner, gefunden: {ordner}")
            return fehler
        pfad = os.path.join(basis, ordner[0])
        with open(os.path.join(pfad, "ergebnisse.jsonl"), encoding="utf-8") as f:
            zeilen = [json.loads(z) for z in f]
        if len(zeilen) != 3 * len(aufgaben):
            fehler.append(f"{len(zeilen)} Zeilen statt {3 * len(aufgaben)}")
        for z in zeilen:
            if z["harness"] in ("fake-referenz", "fake-commit") and not z["erfolg"]:
                fehler.append(f"fake-referenz scheitert bei {z['aufgabe']}: {z['fehler']}")
            if z["harness"] == "fake-nichts" and z["erfolg"]:
                fehler.append(f"fake-nichts besteht {z['aufgabe']}")
            if z["harness"] == "fake-nichts" and z["diff_zeilen"] != 0:
                fehler.append(f"fake-nichts hat Diff bei {z['aufgabe']}")
            if z["harness"] == "fake-referenz" and z["diff_zeilen"] == 0:
                fehler.append(f"fake-referenz ohne Diff bei {z['aufgabe']}")
        bericht = os.path.join(pfad, "bericht.md")
        if not os.path.exists(bericht):
            fehler.append("bericht.md fehlt")
        else:
            with open(bericht, encoding="utf-8") as f:
                text = f.read()
            zeile = {h: next((x for x in text.splitlines() if x.startswith(f"| {h} |")), "") for h in ("fake-referenz", "fake-nichts")}
            if f"100 % ({len(aufgaben)}/{len(aufgaben)})" not in zeile["fake-referenz"]:
                fehler.append(f"Auswertung fake-referenz nicht 100 %: {zeile['fake-referenz']}")
            if f"0 % (0/{len(aufgaben)})" not in zeile["fake-nichts"]:
                fehler.append(f"Auswertung fake-nichts nicht 0 %: {zeile['fake-nichts']}")
        if os.path.exists(os.path.join(EVAL, "ergebnisse", os.path.basename(pfad))):
            fehler.append("Selbsttest hat in eval/ergebnisse geschrieben")
    finally:
        shutil.rmtree(basis, ignore_errors=True)
    return fehler


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--nur", help="nur diese Aufgaben (kommagetrennt)")
    p.add_argument("--parallel", type=int, default=4)
    a = p.parse_args()
    aufgaben = lauf.lade_aufgaben([x for x in a.nur.split(",") if x] if a.nur else None)
    if not aufgaben:
        print("keine Aufgaben gefunden")
        return 1
    schlecht = teil_a(aufgaben, a.parallel)
    fehler = pruefe_isolation() + teil_b(aufgaben, a.parallel)
    for f in fehler:
        print("  FAIL " + f)
    print(f"(b) {'OK' if not fehler else 'FAIL'}")
    ok = schlecht == 0 and not fehler
    print("SELBSTTEST GRUEN" if ok else "SELBSTTEST ROT")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
