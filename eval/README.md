# Eval-Messreihe: Kalnor gegen andere Harnesses

Reproduzierbare Messreihe, um Kalnor (Kette und Einzellauf) mit anderen
Coding-Harnesses (Claude Code, Codex, opencode) auf denselben Aufgaben zu
vergleichen. Das Verzeichnis ist nicht Teil des Cargo-Workspace. Die Prüfung
braucht Linux mit User-Namespaces, `bwrap`, `prlimit`, Python 3 (Stdlib),
`git`, `bash` und je nach Aufgabe `cargo` oder `node` (ab 24, führt `.ts`
direkt aus). Die Werkzeuge müssen im Systempfad unter `/usr` installiert sein.

## Wichtig: echte Läufe kosten Geld und Kontingent

`lauf.py` mit einem echten Harness startet ein Modell je Aufgabe. Das verbraucht
Abo-Kontingent oder API-Guthaben (19 Aufgaben x Harness, je bis zu 15 Minuten).
Vorher immer `--trocken` ansehen und klein anfangen (`--nur`, `--max-laeufe`).
Der Selbsttest und die Fake-Harnesses rufen dagegen nie ein Modell auf.

## Aufbau

```
eval/
  aufgaben/<id>/
    repo/            Startprojekt, eigenständig baubar (das sieht der Agent)
    auftrag.md       Auftrag an den Agenten, wie ein Mensch ihn schreiben würde
    pruefung/        versteckte Prüfung (der Agent sieht sie nie)
      pruefe.sh      Exit 0 = gelöst
    referenz.patch   Referenzlösung (git-Diff gegen repo/)
    meta.json        id, sprache, art, stufe (1-4), erwartete_dauer
  lauf.py            Runner
  auswertung.py      Tabellen nach stdout und bericht.md
  selftest.py        Selbsttest ohne Modelle
  ergebnisse/        Ausgaben (in .gitignore, nur .gitkeep ist versioniert)
```

Stufen: 1 trivial, 2 klein, 3 mittel (mehrere Teile), 4 braucht einen Plan.
Arten: bugfix, feature, refactoring, testschreiben, doku-und-code.
Sprachen: python, rust, typescript, shell.

### Ablauf eines Laufs (Aufgabe x Harness)

1. Frische Kopie von `repo/` in ein Temp-Verzeichnis, `git init` plus Startcommit.
2. Harness-Befehl mit der Kopie als Arbeitsverzeichnis starten; Zeit messen. Harte
   Zeitgrenze (Standard 900 s), bei Ablauf wird die ganze Prozessgruppe beendet.
3. Ergebnis in einer eigenen Bubblewrap-Sandbox als Diff gegen die ursprüngliche
   Aufgabenvorlage sichern (`logs/<id>__<harness>.diff`). Git verwendet dabei
   eine frische Konfiguration. Der Arbeitsbaum ist nur lesbar. `.kalnor`,
   `.claude`, `.codex`, `.opencode` und `.pruefung` werden ausgeschlossen.
4. In einer eigenen Bubblewrap-Sandbox ohne Hostnetz, Benutzerverzeichnisse oder
   geerbte Umgebungsvariablen eine zweite Kopie auf einem 1-GiB-tmpfs anlegen,
   Diff anwenden, `pruefung/` als `.pruefung/` hineinlegen und
   `bash .pruefung/pruefe.sh` im Wurzelverzeichnis der Kopie ausführen.
   Die Prüfung bricht bei Fehlern der Isolation ab. Pro Prozess gelten unter
   anderem 4 GiB Adressraum, 128 MiB je Datei und die Prüfzeit als CPU-Limit.
   Pro Nutzer gilt für die Prüfprozesse ein Limit von 4096 Threads/Prozessen.
   Das Prüfprotokoll enthält höchstens das erste MiB der Ausgabe.
5. Eine Zeile in `ergebnisse/<datum>-<lauf>/ergebnisse.jsonl`.

Die Prüfung schreibt eigene Tests über das Verzeichnis `tests/` bzw. `test/`
der Kopie (vom Agenten angelegte Testdateien dort werden überschrieben). Bei den
Aufgaben zum Testschreiben läuft die Prüfung stattdessen gegen die korrekte
Implementierung und mehrere absichtlich fehlerhafte Varianten (Mutanten): die
Tests des Agenten müssen die korrekte Variante bestehen und jeden Mutanten
erkennen.

### Felder in ergebnisse.jsonl

`aufgabe`, `harness`, `sprache`, `art`, `stufe`, `erfolg`, `dauer_s`, `exit`
(des Harness), `zeitlimit`, `diff_zeilen`, `kosten_usd` und `tokens_ein`/`tokens_aus`
(nur falls der Harness sie meldet, sonst `null`), `pruef_exit`, `fehler`
(gekürzt) sowie harness-spezifisch `harness_run_id`, `apply_exit`, `urteil`,
`kosten_roh`. Die Ausgaben liegen in `logs/` neben der JSONL-Datei.

## Backlog: Wissensbeleg, Routing und Wiederholung im selben Auftrag (P2)

Einen bestehenden Eval-Auftrag ausführen oder eingrenzen, bei dem ein
synthetischer Wissensbeleg einen veralteten Stand überholt und der erste
Tool-Versuch kontrolliert abbricht. Dieselbe Eingabe einmal unter der
bestehenden Routing-Policy und einmal mit der freigegebenen günstigen
Variante übergeben. Verdeckte Prüfung und Fake-Harnesses wiederverwenden.
Die abnehmende Person kann im Ergebnis den stützenden Beleg öffnen und
sieht bei Konflikt beide Stände. Eine nicht freigegebene Quelle bleibt
unzugänglich. Die Messung zeigt pro Variante Route, Wiederholungsgrund,
letzten bestätigten Zustand, Kosten bis zur Abnahme und aktive Nacharbeit.
Timeout oder Abbruch darf eine schon bestätigte Wirkung beim Wiederholen
nicht duplizieren. Eine teurere nicht freigegebene Route hält am bestehenden
Budget- und Policy-Gate. Der Vergleich nutzt den
[Router-Vertrag](../docs/router-spec.md) und ändert keine Regeln.

Zwei externe Vergleichsbeispiele aus der Portfolioprüfung liefern
Prüfideen: [OpenAI Agent SDK Dashboard für Wiederverbindung](https://github.com/cubetribe/OpenAI_Agent_SDK_Dashboard)
und [zfdw-ki-leitplanken für nachvollziehbaren Aufgaben-Scope](https://github.com/sitelookgmbh-arch/zfdw-ki-leitplanken).
Der Vergleich bleibt bei eigenen synthetischen Fällen. Für Kostenerfassung
und Replay dient [Warp in Latent Space, ca. 00:16:10 und 00:23:59](https://trackpodcasts.com/episodes/the-2026-software-factory-standard-zach-lloyd-warp-dev)
als Methodenreferenz.

## Laufen lassen

```
# anzeigen, was liefe (kein Prozess, kein Modell)
python3 -I eval/lauf.py --harness kalnor-kette,claude-code,codex --trocken

# klein anfangen: zwei Aufgaben, ein Harness
python3 -I eval/lauf.py --harness kalnor-kette --nur py-slug-bug,rs-bereiche-bug

# Einzellauf mit festem Backend/Modell (eigene Werkzeugschleife)
python3 -I eval/lauf.py --harness kalnor-run --run-backend deepseek --run-klasse external

# Auswertung eines früheren Laufs erneut ausgeben
python3 -I eval/auswertung.py eval/ergebnisse/<datum>-<lauf>
```

Budget-Schutz: `--max-laeufe N` (die Reihenfolge ist Aufgabe außen, Harness
innen, ein Abbruch liefert also vergleichbare Teilreihen), `--nur id,id`,
`--harness liste`, `--trocken`, `--zeitlimit S`, `--parallel N` (Standard 1;
parallele Läufe verfälschen Zeitmessungen und teilen sich Kontingent).

### Adapter

| Harness | Befehl (cwd = Kopie) |
|---|---|
| `kalnor-kette` | `kalnor chain run --cwd <kopie> --route auto -- <auftrag>`; danach `kalnor apply <run_id> --json` und `kalnor chain status <run_id> --json` (Kosten). Kein `--check-json`: die versteckte Prüfung bleibt unsichtbar. Die `run_id` kommt aus der Zeile `run: <id>` auf stderr. |
| `kalnor-run` | `kalnor run --cwd <kopie> --backend <B> --access write [--model M] [--class K] -- <auftrag>`; danach `apply` und `kalnor report --run <id> --json` (Kosten, best effort). Braucht `--run-backend`. |
| `claude-code` | `claude -p --permission-mode acceptEdits --output-format json --no-session-persistence --allowedTools Bash,Edit,Write,Read,Glob,Grep` mit dem Auftrag auf stdin. Kosten aus `total_cost_usd`. |
| `codex` | `codex exec --sandbox workspace-write --skip-git-repo-check --ephemeral --json -C <kopie> -` mit dem Auftrag auf stdin. Tokens aus `turn.completed`. |
| `opencode` | `opencode run --auto --format json --archived <auftrag>` |
| `fake-referenz` | wendet `referenz.patch` an (nur Selbsttest) |
| `fake-nichts` | tut nichts (nur Selbsttest) |

Binärpfade und Modelle sind per Kommandozeile änderbar (`--kalnor-bin`,
`--claude-bin`, `--codex-bin`, `--opencode-bin`, `--claude-modell`, `--codex-modell`,
`--opencode-modell`, `--run-backend`, `--run-modell`, `--run-klasse`,
`--claude-tools`). Beliebige Zusatzargumente je Harness:
`--extra 'kalnor-kette=--budget-equiv-usd 2'`.

Fairness: Die Harnesses laufen mit der lokalen Konfiguration des Nutzers (globale
Anweisungen, Skills, MCP). Für einen sauberen Vergleich entweder ein
separates Benutzerprofil verwenden oder die Konfiguration über `--extra`
neutralisieren. `claude-code` bekommt mit `acceptEdits` allein keine
Shell-Erlaubnis und könnte die Tests nicht ausführen; deshalb gibt der Adapter
standardmäßig `--allowedTools Bash,Edit,Write,Read,Glob,Grep` mit.

## Auswertung

`auswertung.py` erzeugt je Harness: Erfolgsquote gesamt, je Stufe, je Sprache
und je Art, Median-Dauer, Kosten (nur soweit gemeldet; Abo-Läufe ohne Preis
erscheinen als `n/a`), Tokens, dazu eine Matrix je Aufgabe und die gekürzten
Fehlermeldungen. Ausgabe nach stdout und als `bericht.md` im Ergebnisordner.
Bei wenigen Aufgaben (19) und Einzelläufen ist die Streuung groß; für belastbare
Aussagen Läufe wiederholen und die Ergebnisordner getrennt vergleichen.

## Selbsttest

```
python3 -I eval/selftest.py            # alle Aufgaben, 4 parallel
python3 -I eval/selftest.py --nur py-slug-bug
```

Prüft (a) jede Aufgabe scheitert im Startzustand und besteht mit
`referenz.patch`, (b) der Runner läuft Ende-zu-Ende mit `fake-referenz` (muss
100 % ergeben) und `fake-nichts` (0 %). Es erfolgt kein Modell- und kein
Netzaufruf; der Test muss nach jeder Änderung an Aufgaben oder Runner grün sein.

## Neue Aufgabe anlegen

1. `eval/aufgaben/<id>/repo/` mit einem kleinen, ohne Netz baubaren Projekt anlegen
   (eigene `.gitignore` für `target/`, `__pycache__/`, `node_modules/`;
   Rust-Crates mit leerer `[workspace]`-Tabelle in der `Cargo.toml`).
   Der Startzustand soll kompilieren und etwaige sichtbare Tests bestehen.
2. `auftrag.md`: so formulieren, wie ein Mensch es dem Agenten sagen würde. Alles,
   was die Prüfung verlangt, muss im Auftrag stehen (Namen, Fehlertypen,
   Formate). Die Prüfung darf nichts verlangen, was der Auftrag nicht nennt.
3. `pruefung/pruefe.sh`: läuft im Wurzelverzeichnis der Kopie, Prüfdateien liegen
   in `.pruefung/`. Exit 0 = gelöst. Prüfe Verhalten, nicht Implementierungsdetails.
4. `meta.json` mit `id`, `sprache`, `art`, `stufe`, `erwartete_dauer`.
5. Referenzlösung als Diff erzeugen: Lösung in einer Kopie von `repo/` umsetzen
   (`git init`, Startcommit vor der Änderung), dann
   `git add -A` und `git diff --cached --binary HEAD > referenz.patch`.
6. `python3 -I eval/selftest.py --nur <id>`.

Aufgaben sind selbst erfunden und keinem bekannten Benchmark entnommen.
