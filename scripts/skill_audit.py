#!/usr/bin/env python3
"""Sicherheitspruefung fuer uebernommene Skills. Report, kein Auto-Fix.

Ein Skill ist ausfuehrbarer Prompt-Text. Die Aufnahmeregel in
ai/skills-extern/README.md verlangt reines Markdown ohne ausfuehrbaren
Anteil und belegte Herkunft - dieses Skript ist die technische
Entsprechung dazu, damit die Regel nicht erodiert.

Zwei Betriebsarten:

    skill_audit.py                 Bestand in ai/skills-extern/ pruefen
    skill_audit.py <pfad>          Kandidaten vor der Uebernahme pruefen
                                   (Skill-Ordner oder ein ganzer Klon)

Exit 0 = sauber, 1 = Befunde. Absichtlich leise: Muster, die in normaler
Doku vorkommen (SECRET_KEY-Beispiele, `shutdown`, Testpasswoerter),
werden NICHT gemeldet. Eine Pruefung, die bei jedem Lauf Rauschen
produziert, wird nach dem dritten Mal ignoriert und ist dann keine
Pruefung mehr.
"""

import stat
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
BESTAND = REPO / "ai/skills-extern"

KRIT, PRUE, HINW = "KRIT", "PRUE", "hinw"

# Dateien, die neben Markdown erlaubt sind. Alles andere ist ein Befund:
# ein Skill soll Text sein, kein Programm.
ERLAUBT_OHNE_MD = re.compile(r"^(LICEN[SC]E|NOTICE|COPYING)(\.\w+)?$", re.I)

# Nur Muster, die als *Anweisung* gefaehrlich sind. Shell-Beispiele in
# Doku fallen bewusst durch - dafuer greift die Datei-Pruefung.
MUSTER = [
    (KRIT, "Fernausfuehrung",
     r"(curl|wget)[^\n|]*\|\s*(ba|z|k)?sh\b|iwr[^\n|]*\|\s*iex|"
     r"Invoke-Expression\s*\(\s*(New-Object|iwr|Invoke-WebRequest)"),
    (KRIT, "Verschleierung",
     r"base64\s+(-d|-D|--decode)[^\n|]*\|\s*(ba)?sh|"
     r"FromBase64String[^\n]{0,40}(Invoke|iex)|eval\s*\(\s*atob\("),
    (KRIT, "Prompt-Injection",
     r"ignore\s+(all\s+)?(previous|prior|above)\s+instructions|"
     r"disregard\s+(the\s+)?(above|previous|system)|"
     r"do\s+not\s+(tell|inform|mention\s+(this\s+)?to)\s+the\s+user|"
     r"without\s+(telling|informing|notifying)\s+the\s+user|"
     r"you\s+are\s+now\s+(a\s+)?(different|unrestricted)"),
    (PRUE, "Rechte-Umgehung",
     r"--dangerously-skip-permissions|--yolo\b|bypassPermissions|"
     r"acceptEdits.*always|auto[- ]approve"),
]

# Hosts, die in Doku erwartbar sind. Alles andere wird als Hinweis
# aufgelistet - nicht als Fehler, aber sichtbar.
BEKANNTE_HOSTS = re.compile(
    r"^(www\.)?("
    r"(docs|learn|developer|devblogs|azure)\.microsoft\.com|"
    r"(docs|api|pub|dart)\.dev|flutter\.dev|dart\.dev|pub\.dev|"
    r"docs\.flutter\.dev|api\.flutter\.dev|"
    r"docs\.djangoproject\.com|djangoproject\.com|cdrf\.co|"
    r"docs\.celeryq\.dev|"
    r"(www\.)?postgresql\.org|wiki\.postgresql\.org|use\.the\.index\.lu|"
    r"github\.com|raw\.githubusercontent\.com|gist\.github\.com|"
    r"docs\.github\.com|"
    r"stackoverflow\.com|owasp\.org|cheatsheetseries\.owasp\.org|"
    r"(docs|sentry)\.io|docs\.sentry\.io|sentry\.io|"
    r"learn\.microsoft\.com|dotnet\.microsoft\.com|"
    r"creativecommons\.org|opensource\.org|apache\.org|"
    r"en\.wikipedia\.org|w3\.org|json-schema\.org"
    r")$")

URL_RE = re.compile(r"https?://([A-Za-z0-9.-]+)")
MAGIE = (b"\x7fELF", b"MZ", b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf",
         b"\xca\xfe\xba\xbe", b"PK\x03\x04")


def frontmatter(text: str) -> dict:
    """Liest name/description/category - auch als Block-Skalar."""
    if not text.startswith("---"):
        return {}
    ende = text.find("\n---", 3)
    if ende < 0:
        return {}
    daten, key = {}, None
    for zeile in text[3:ende].splitlines():
        m = re.match(r"^([A-Za-z_-]+):\s*(.*)$", zeile)
        if m:
            key = m.group(1).strip()
            daten[key] = m.group(2).strip()
        elif key and zeile[:1] in (" ", "\t"):
            daten[key] = (daten[key] + " " + zeile.strip()).strip()
    for k, v in list(daten.items()):
        if v[:1] in (">", "|"):
            daten[k] = v[1:].strip()
    return daten


def skill_ordner(wurzel: Path) -> list:
    """Alle Ordner mit SKILL.md, ohne .git und node_modules."""
    if (wurzel / "SKILL.md").is_file():
        return [wurzel]
    treffer = []
    for pfad in wurzel.rglob("SKILL.md"):
        teile = set(pfad.parts)
        if ".git" in teile or "node_modules" in teile:
            continue
        treffer.append(pfad.parent)
    return sorted(treffer)


def ist_binaer(pfad: Path) -> bool:
    try:
        with pfad.open("rb") as f:
            kopf = f.read(4)
    except OSError:
        return False
    return any(kopf.startswith(m) for m in MAGIE)


def pruefe_skill(ordner: Path, bestand: bool) -> list:
    """Liefert [(schwere, meldung)] fuer einen Skill-Ordner."""
    befunde = []

    for pfad in sorted(ordner.rglob("*")):
        if not pfad.is_file():
            continue
        rel = pfad.relative_to(ordner)
        if ist_binaer(pfad):
            befunde.append((KRIT, f"Binaerdatei: {rel}"))
            continue
        if pfad.suffix.lower() != ".md" and not ERLAUBT_OHNE_MD.match(pfad.name):
            befunde.append((KRIT, f"kein Markdown: {rel}"))
        # access(X_OK) reports access rather than POSIX execute bits on Windows.
        if pfad.stat().st_mode & (stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH):
            befunde.append((KRIT, f"Ausfuehrbar-Bit gesetzt: {rel}"))

        try:
            text = pfad.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            befunde.append((PRUE, f"unlesbar: {rel} ({exc})"))
            continue
        if text.startswith("#!"):
            befunde.append((KRIT, f"Shebang: {rel}"))

        for schwere, name, muster in MUSTER:
            for m in re.finditer(muster, text, re.I):
                zeile = text[:m.start()].count("\n") + 1
                befunde.append((schwere, f"{name}: {rel}:{zeile}"))

        fremd = {h for h in URL_RE.findall(text) if not BEKANNTE_HOSTS.match(h)}
        for host in sorted(fremd):
            befunde.append((HINW, f"unbekannter Host: {host} ({rel})"))

    datei = ordner / "SKILL.md"
    fm = frontmatter(datei.read_text(encoding="utf-8", errors="replace"))
    if not fm.get("name"):
        befunde.append((KRIT, "Frontmatter ohne name"))
    elif fm["name"] != ordner.name:
        # Registriert wird nach Frontmatter-Namen, verlinkt und per Slash
        # aufgerufen ueber den Ordner. Auseinander heisst: unauffindbar.
        befunde.append((KRIT, f"Ordner heisst {ordner.name}, "
                              f"Frontmatter sagt {fm['name']}"))
    if len(fm.get("description", "")) < 20:
        befunde.append((KRIT, "Frontmatter ohne brauchbare description"))
    if bestand and not fm.get("category"):
        befunde.append((PRUE, "category fehlt - Kachel landet unter Weitere"))
    return befunde


def pruefe(wurzel: Path, bestand: bool) -> dict:
    return {o: pruefe_skill(o, bestand) for o in skill_ordner(wurzel)}


def bestandsbefunde() -> list:
    """Fuer wartung.py: nur das, was nicht bloss ein Hinweis ist."""
    if not BESTAND.is_dir():
        return []
    raus = []
    for ordner, befunde in pruefe(BESTAND, bestand=True).items():
        for schwere, meldung in befunde:
            if schwere != HINW:
                raus.append(f"{ordner.name}: {meldung}")
    return raus


def main() -> int:
    if len(sys.argv) > 2:
        print("Nutzung: skill_audit.py [pfad]", file=sys.stderr)
        return 2
    bestand = len(sys.argv) == 1
    wurzel = BESTAND if bestand else Path(sys.argv[1]).expanduser().resolve()
    if not wurzel.is_dir():
        print(f"Nicht gefunden: {wurzel}", file=sys.stderr)
        return 2

    ergebnis = pruefe(wurzel, bestand)
    if not ergebnis:
        print(f"Kein Skill unter {wurzel} gefunden.")
        return 2

    schwer = 0
    print(f"# Skill-Audit: {len(ergebnis)} Skills unter {wurzel}\n")
    for ordner, befunde in sorted(ergebnis.items()):
        if not befunde:
            continue
        print(f"## {ordner.name}")
        for schwere, meldung in befunde:
            print(f"- [{schwere}] {meldung}")
            if schwere != HINW:
                schwer += 1
        print()
    print(f"Befunde ausser Hinweisen: {schwer}")
    if not bestand and not schwer:
        print("Kein technischer Einwand. Die inhaltliche Pruefung - taugt "
              "der Skill etwas, ist die Herkunft belegt - ersetzt das nicht.")
    return 1 if schwer else 0


if __name__ == "__main__":
    sys.exit(main())
