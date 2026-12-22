#!/usr/bin/env python3
"""Auswertung der Messreihe: Markdown-Tabellen nach stdout und bericht.md im Ergebnisordner.

Aufruf: python3 -I eval/auswertung.py <ergebnisordner|ergebnisse.jsonl>
"""
import json
import os
import statistics
import sys


def lade(pfad):
    if os.path.isdir(pfad):
        pfad = os.path.join(pfad, "ergebnisse.jsonl")
    with open(pfad, encoding="utf-8") as f:
        return pfad, [json.loads(z) for z in f if z.strip()]


def quote(zeilen):
    if not zeilen:
        return "-"
    ok = sum(1 for z in zeilen if z["erfolg"])
    return f"{100 * ok / len(zeilen):.0f} % ({ok}/{len(zeilen)})"


def dauer(zeilen):
    werte = [z["dauer_s"] for z in zeilen if z.get("dauer_s") is not None]
    return f"{statistics.median(werte):.0f} s" if werte else "-"


def kosten(zeilen):
    bekannt = [z["kosten_usd"] for z in zeilen if z.get("kosten_usd") is not None]
    if not bekannt:
        return "n/a"
    text = f"{sum(bekannt):.2f} $"
    return text if len(bekannt) == len(zeilen) else f"{text} ({len(bekannt)}/{len(zeilen)} bekannt)"


def tokens(zeilen):
    ein = [z["tokens_ein"] for z in zeilen if z.get("tokens_ein") is not None]
    aus = [z["tokens_aus"] for z in zeilen if z.get("tokens_aus") is not None]
    if not ein and not aus:
        return "n/a"
    return f"{sum(ein) / 1000:.0f}k / {sum(aus) / 1000:.0f}k"


def tabelle(kopf, zeilen):
    out = ["| " + " | ".join(kopf) + " |", "|" + "|".join("---" for _ in kopf) + "|"]
    out += ["| " + " | ".join(str(c) for c in z) + " |" for z in zeilen]
    return out


def bericht(daten):
    harnesses = sorted({z["harness"] for z in daten})
    stufen = sorted({z["stufe"] for z in daten})
    sprachen = sorted({z["sprache"] for z in daten})
    aufgaben = sorted({z["aufgabe"] for z in daten})
    je = lambda h: [z for z in daten if z["harness"] == h]
    out = ["# Messreihe: Auswertung", "", f"{len(daten)} Laeufe, {len(aufgaben)} Aufgaben, {len(harnesses)} Harnesses.", "",
           "## Gesamt", ""]
    out += tabelle(["Harness", "Erfolg", "Median-Dauer", "Kosten", "Tokens ein/aus", "Zeitlimits"],
                   [[h, quote(je(h)), dauer(je(h)), kosten(je(h)), tokens(je(h)),
                     sum(1 for z in je(h) if z.get("zeitlimit"))] for h in harnesses])
    out += ["", "## Erfolg je Stufe", ""]
    out += tabelle(["Harness"] + [f"Stufe {s}" for s in stufen],
                   [[h] + [quote([z for z in je(h) if z["stufe"] == s]) for s in stufen] for h in harnesses])
    out += ["", "## Erfolg je Sprache", ""]
    out += tabelle(["Harness"] + sprachen,
                   [[h] + [quote([z for z in je(h) if z["sprache"] == s]) for s in sprachen] for h in harnesses])
    arten = sorted({z["art"] for z in daten})
    out += ["", "## Erfolg je Art", ""]
    out += tabelle(["Harness"] + arten,
                   [[h] + [quote([z for z in je(h) if z["art"] == s]) for s in arten] for h in harnesses])
    out += ["", "## Je Aufgabe", "", "Zelle: Ergebnis, Dauer, Diff-Zeilen.", ""]
    zeilen = []
    for a in aufgaben:
        zelle = []
        for h in harnesses:
            z = next((x for x in daten if x["aufgabe"] == a and x["harness"] == h), None)
            zelle.append("-" if z is None else f"{'ok' if z['erfolg'] else 'FAIL'}, {z['dauer_s']:.0f} s, {z['diff_zeilen']}")
        meta = next(x for x in daten if x["aufgabe"] == a)
        zeilen.append([a, meta["stufe"]] + zelle)
    out += tabelle(["Aufgabe", "Stufe"] + harnesses, zeilen)
    fehl = [z for z in daten if not z["erfolg"] and z.get("fehler")]
    if fehl:
        out += ["", "## Fehlschlaege (gekuerzt)", ""]
        for z in fehl:
            text = " ".join(z["fehler"].split())[:200]
            out.append(f"- `{z['aufgabe']}` x `{z['harness']}`: {text}")
    out += ["", "Kosten: nur soweit vom Harness gemeldet (n/a = keine Angabe, Abo-Laeufe ohne Preis). "
            "Tokens: Summe aller gemeldeten Laeufe."]
    return "\n".join(out) + "\n"


def main(argv):
    if len(argv) != 1:
        print("Aufruf: auswertung.py <ergebnisordner|ergebnisse.jsonl>", file=sys.stderr)
        return 2
    pfad, daten = lade(argv[0])
    if not daten:
        print("keine Ergebnisse", file=sys.stderr)
        return 1
    text = bericht(daten)
    print(text)
    with open(os.path.join(os.path.dirname(pfad), "bericht.md"), "w", encoding="utf-8") as f:
        f.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
