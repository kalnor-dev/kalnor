# `kalnor chat` (Paket R19, Punkt 1 der Parität)

Stand 2026-11-12. Interaktive Unterhaltung im Terminal. `kalnor` ohne
Argumente startet dasselbe.

## Architektur

- **Keine zweite Laufmaschine.** Jede Eingabe ist ein Lauf: `chat` startet
  `kalnor run` als Kindprozess (wie die Arbeitsfläche) und liest die
  Ereignisse live aus dem Ledger. Backend-Prüfung, Vertraulichkeit,
  Arbeitskopie, Sitzungen und Verbrauch laufen unverändert.
- **Folgeauftrag = dieselbe Unterhaltung wie im Web.** Die zweite Eingabe
  ruft `run --resume <session> --follows <letzter Lauf>` auf. Damit trägt
  `task_submitted` die `parent_run_id`, und die Arbeitsfläche zeigt die
  Kette als eine Unterhaltung.
- **Prompt über stdin.** Das Kind bekommt den Auftrag über das neue
  `run --prompt-stdin` (Argumentgrenze des Kernels, Anhänge bis 1 MiB).
- `chat` ruft für `/changes`, `/apply`, `/discard` direkt die Funktionen
  von `kalnor changes|apply|discard` auf, für `/model` die Modellliste der
  Arbeitsfläche (`web::modelle::backend_liste`), für `/status` den
  Kontingent-Kern von `kalnor quota` und für `/cost` und die Fußzeile den
  Berichtskern von `kalnor report`.

## Aufruf

```
kalnor chat [--backend B] [--model M] [--access none|read|write|exec]
             [--effort low|medium|high|xhigh|max|off] [--cwd DIR]
             [--resume RUN | --continue]
```

- Standard: Backend `claude`, Zugriff `read`, `--cwd` = aktueller Ordner.
- `--resume RUN` nimmt die Unterhaltung, zu der `RUN` gehört, am jüngsten
  Lauf (jüngster direkter Zweig) wieder auf; Backend, Modell, Zugriff,
  Reasoning und Ordner kommen aus diesem Lauf, ausdrücklich gesetzte
  Optionen gewinnen. Wechselt dabei Backend oder Modell, startet ein neuer
  Kontext (siehe unten). Der Lauf muss beendet sein.
- `--continue` nimmt die letzte Unterhaltung im Arbeitsordner (jüngster Lauf
  mit `run_started` in diesem Ordner).

## Windows, macOS und Linux

Für einen nativen Chat mit lokalen Aufträgen benötigt der aktuelle Harness Linux.
Runner und Arbeitskopien nutzen unter anderem `cgroup v2`, `pidfd`, `bwrap` und
`openat2`. Von Windows Terminal, macOS Terminal und Linux aus kannst du den Chat
mit OpenSSH auf einem Linux-Rechner mit installiertem Kalnor öffnen. Ersetze
`mein-linuxhost` durch deinen SSH-Hostnamen.

```sh
ssh -t mein-linuxhost kalnor chat
```

Der Start über ein echtes SSH-PTY, die sichtbare Warteliste und `/quit` wurden
mit einem isolierten OpenSSH-Client und -Server unter Linux geprüft.
`--cwd`, `@datei` und `@bild.png` beziehen sich auf das Dateisystem des
Linux-Rechners. Für Strg+V und `/image` liest Kalnor dort über `wl-paste`
oder `xclip` die Zwischenablage einer erreichbaren grafischen Sitzung. Ein
Bild vom Client kannst du als Datei in den entfernten Arbeitsordner kopieren
und mit `@bild.png` anhängen.

## Wechsel zwischen Terminal und Arbeitsfläche

Beide Ansichten verwenden bei gleichem Datenordner dieselbe Unterhaltung.
Beim nächsten Befehl oder Auftrag holt der offene Terminalchat neu hinzugekommene
Läufe nach. Ein noch laufender Auftrag wird währenddessen beobachtet, danach
übernimmt der Chat dessen Einstellungen und Sitzung. Für Desktop-Eingaben, die
hinter einem Terminal-Lauf eingereiht wurden, beobachtet die Arbeitsfläche
dessen Abschluss im Ledger.

Gewöhnliche Folgeaufträge reservieren beim Start ihren Vorgänger
prozessübergreifend und prüfen, ob er noch das Ende des Zweigs ist. Bei
einem Startkonflikt muss der Auftrag am aktuellen Stand erneut gesendet
werden. Explizite Verzweigungen bleiben möglich.
## Anzeige

Im interaktiven Terminal stehen das Kalnor-Zeichen, der Name des
Arbeitsordners und gegebenenfalls der Git-Branch im Kopf. Ab 110 Spalten
steht die Warteliste rechts neben dem Verlauf. Im schmaleren Arbeitsbereich
rückt sie als Band über die Eingabe. Bei wenig Höhe bleiben der Zähler und
der nächste Titel sichtbar. Status und Tastenhilfe stehen unten. Modell,
Reasoning und Zugriff stammen aus der aktiven Sitzung. Der Wochenrest
erscheint nur bei gültiger Beobachtung aus dem letzten Lauf.

- Antworttext nach stdout, alles andere (Werkzeugzeilen, Hinweise, Fußzeile)
  nach stderr. Mit Terminal gedämpfte Farben; `NO_COLOR` schaltet sie ab.
- Werkzeugaufruf als eine Zeile: `> read_file src/main.rs  (0,12 s)`;
  Fehler tragen `[Fehler]`.
- Fußzeile je Lauf: `[neu 1.234 | Cache 5.000 | 84 Tokens/s | 4,6 s]`. Neu,
  Cache und Tokens/s kommen aus dem Berichtskern (Neu = Eingabe ungecacht +
  Cache geschrieben + Ausgabe), die Dauer ist die Wandzeit des Auftrags.
- **Granularität (R23):** Bei Anbietern mit Strom (deepseek, kimi, Registry mit
  `dialect.stream`; local mit `--stream=always`) erscheint der Antworttext
  während der Erzeugung: `chat` liest zusätzlich die Live-Datei des Laufs
  (`<Datenordner>/live/<run_id>.jsonl`, `docs/provider.md`) in derselben
  40-ms-Schleife und schreibt die Deltas ohne Zeilenumbruch nach stdout
  (Steuersequenzen gefiltert, auch über Deltagrenzen). Vor einer Werkzeugzeile
  und am Segmentende wird die Zeile geschlossen. Das Ledger bleibt maßgeblich:
  der `assistant_text` ersetzt das live Gezeigte der Reihe nach (nur der Rest wird
  nachgetragen). Ein abgebrochenes Segment bleibt stehen und trägt
  `[Antwort unvollständig]`; sein Text steht nie im Ledger (nur in der
  Sitzungsdatei, damit „mach weiter" geht). Ohne Terminal auf stdout
  (`--stream=auto`) und bei Anbietern ohne Strom gilt wie vorher: jede
  Assistentennachricht und jede Werkzeugzeile erscheint, sobald sie im Ledger steht.
  Auch fertige Antworten laufen durch den Geheimnisfilter, bevor sie angezeigt
  werden. „Live nie mehr als das Ledger“ gilt mit einer Ausnahme: der Teiltext eines
  abgebrochenen Segments steht nur auf dem Bildschirm und in der Sitzungsdatei (E3).

## Unterbrechen

Das Kind läuft in einer eigenen Prozessgruppe, Strg+C trifft nur `chat`.

- Strg+C während eines Auftrags: SIGINT an das Kind, das den Lauf sauber
  abbricht (Abbruch-Handle, Lease, Ledger). Ein zweites Strg+C im selben
  Auftrag löst den harten Abbruch aus (`cgroup.kill`); danach endet die
  Sitzung.
- Strg+C am Prompt: Hinweis; ein zweites Strg+C direkt danach (oder direkt
  nach einem abgebrochenen Auftrag) und Strg+D beenden die Sitzung.
- Nach einem Abbruch geht es mit der nächsten Eingabe als Folgeauftrag weiter.
  Fehlt der gesicherte Verlauf (Anbieter-Sitzung noch nicht geschrieben),
  startet der Folgeauftrag ohne früheren Kontext und sagt das.
- Schließt das Terminal oder wird `chat` per SIGTERM beendet, läuft ein
  laufender Auftrag zu Ende (eigene Prozessgruppe); `kalnor kill RUN` bricht
  ihn ab.

## Slash-Befehle

Alle Befehle sind Englisch und ASCII. Ein Slash-Befehl ist `/name` als erstes
Wort; Pfade wie `/etc/hosts erklären` bleiben Aufträge, `//text` sendet einen
Auftrag, der mit `/` beginnt. Mit `Tab` werden Befehle ergänzt.

| Befehl | Wirkung |
|---|---|
| `/model [id]` | ohne Argument nummerierte Liste aller Backends mit Modellen (lokale Server gruppiert, `[geladen]`, Kontext), Auswahl per Nummer; mit `id` direkt (wählt das passende Backend mit) |
| `/backend [name]` | ohne Argument Liste mit Startbarkeit und Auswahl; sonst direkt; nicht startbare Backends (fehlender Schlüssel, kein Server) werden abgelehnt |
| `/access none\|read\|write\|exec` | Zugriffsstufe; was das Backend nicht kennt, wird abgelehnt |
| `/reasoning [Stufe\|off]` (auch `/effort`) | ohne Argument aktuelle und verfügbare Stufen anzeigen. Die erlaubten Stufen richten sich nach Backend, Modell und bei `local` nach dem Server. `off` stellt den Standard wieder her. |
| `/changes` | offene Änderungen der Arbeitskopie (wie `kalnor changes`) |
| `/apply [yes]` | zeigt die Änderungen, fragt nach, übernimmt; bei Konflikten eigene Rückfrage |
| `/discard [yes]` | zeigt die Änderungen, fragt nach, verwirft |
| `/cost` | Verbrauch dieser Unterhaltung und aller Läufe heute (UTC) |
| `/status` | Backend, Modell, Zugriff, Reasoning, Ordner, Unterhaltung, Kontingent des Backends |
| `/new` | neue Unterhaltung (die alte bleibt im Ledger) |
| `/runs [Lauf-ID]` | gespeicherten Gesprächszweig per Nummer oder Lauf-ID öffnen und an der ausgewählten Stelle fortsetzen. Archivierte Läufe sind erreichbar, der Papierkorb ist ausgeschlossen. |
| `/queue` | bis zu zehn Folgeaufträge sammeln und nacheinander starten |
| `/help`, `/exit` (`/quit`) | Übersicht, Sitzung beenden |
| `/mcp`, `/skills` | Platzhalter: kommen mit dem MCP-Paket |

**Warteliste.** Während ein Auftrag läuft, kannst du den nächsten Text mit
Bildanhängen bearbeiten. Enter übernimmt ihn als Folgeauftrag in die Liste.
Die Reihenfolge richtet sich nach dem Abschicken. Sobald der Vorgänger
erfolgreich beendet ist, beginnt der erste wartende Auftrag. Der Zähler
zeigt bis zu zehn wartende Aufträge. Bei voller Liste bleibt der Entwurf
editierbar. Am Laufende bleibt ein ungesendeter Entwurf mit Cursor und
Bildanhängen erhalten. Freigabefragen öffnen eine eigene Eingabe.

Mit `/queue` kannst du mehrere Aufträge vorab sammeln. Eine Leerzeile oder der
zehnte Eintrag startet die Sammlung. Während der Ausführung steht der aktuelle
Auftrag mit seiner Position im Verlauf. Bei einem Fehler oder Strg+C stoppt
die Serie. Die übrigen Titel erscheinen als „Nicht gestartet“.

**Kontextwechsel.** Eine Anbieter-Sitzung gehört zu Backend und Modell.
Wechseln `/backend` oder `/model` den Kontext, startet der nächste Auftrag
ohne `--resume` (neue Sitzung), bleibt aber über `--follows` in derselben
Kette. Der bisherige Verlauf wird nicht übertragen; `chat` sagt das und warnt
vor offenen Änderungen der alten Arbeitskopie (die neue Sitzung sieht sie
nicht; vorher `/apply` oder `/discard`). Zugriff und Reasoning (gleicher
Server) behalten die Sitzung.

## Eingabe

- Strg+V im Terminal fügt ein PNG aus der Zwischenablage am Cursor als
  `[Bild #1]`, `[Bild #2]` usw. in den Entwurf ein. Enter sendet die
  Bilder mit dem Text. Das Entfernen einer Marke oder ein Abbruch verwirft
  den zugehörigen temporären Anhang. Der Verlauf speichert nur den Text.
  Unter Wayland liest Kalnor mit `wl-paste`, unter X11 mit `xclip`.

- Mehrzeilig: Zeilenende `\` (zählt auch ohne Terminal) oder Alt+Enter
  (Terminal).
- Verlauf: `<Datenordner>/chat-history.txt`, Rechte 0600, höchstens 1000
  Einträge, ohne direkte Dubletten. Enthält die abgeschickten Eingaben.
- `@pfad` hängt Datei- oder Ordnerinhalt an den Auftrag (`@"mit Leerzeichen"`
  für Leerzeichen). Die Marke bleibt im Text stehen; der Inhalt folgt als
  Block `--- Anhang: pfad (N Bytes) --- ... --- Ende Anhang ---`.
  - Nur innerhalb des Arbeitsordners: `..` ist verboten, absolute Pfade
    gelten nur innerhalb, Symlinks, die hinaus zeigen, werden abgelehnt
    (kanonischer Pfad geprüft). Verstoß: die ganze Eingabe wird abgelehnt,
    es startet kein Lauf.
  - Grenzen: 256 KiB je Datei, 1 MiB insgesamt; nur reguläre UTF-8-Dateien
    ohne NUL. Ordner: eine Ebene, sortiert, höchstens 200 Einträge,
    Symlinks nur genannt (`name@`), nie gefolgt.
  - Ein nicht vorhandener Pfad bleibt Text (mit Hinweis), damit `@name` in
    normaler Rede nichts kaputt macht. Satzzeichen am Ende (`@a.rs,`) fallen
    für die Suche weg.
  - Es gibt keine Sperrliste für Dateinamen: wer `@.env` schreibt, hängt sie
    an. Die Arbeitskopie und der Anbieter sind die Grenze, nicht `chat`.
- Beginnt ein Auftrag mit `-`, stellt `chat` einen Zeilenumbruch voran
  (`run` lehnt Prompts mit führendem `-` ab).

## Ohne Terminal

Ist stdin kein Terminal, liest `chat` Aufträge zeilenweise von stdin
(Zeilenende `\` verbindet Zeilen, leere Zeilen entfallen, Slash-Befehle
gelten). Eine Zeile ist ein einzelner Lauf; mehrere Zeilen sind
Folgeaufträge. Stdout enthält nur die Antworten (und die Ausgabe von
`/status`, `/cost` usw.), alles andere steht auf stderr. Rückfragen sind
nicht möglich: `/apply` und `/discard` brauchen `yes`; `/model` und
`/backend` ohne Argument zeigen nur die Liste. Exitcode 1, wenn ein Auftrag
nicht `succeeded` endete oder abgelehnt wurde, sonst 0.

`kalnor run` deckt Skripte nur teilweise ab: Es nimmt genau einen Prompt als
Argument nach `--` und kennt keine Folgeaufträge ohne Lauf-ID-Verwaltung. Neu
ist `run --prompt-stdin` (Prompt von stdin, bis 4 MiB, für lange Aufträge);
`echo "Frage" | kalnor chat --backend local` ist der kürzeste Weg für ein
Skript, `chat` mit mehreren Zeilen für eine Kette.

## Freigaben inline

`LaufStarter::ereignis_zeigen` (`chat/lauf.rs`) verarbeitet `approval_requested`.
`chat::FreigabeFrager::fragen(&FreigabeAnfrage)` liefert `Erlauben` oder
`Ablehnen`. Der `TerminalFrager` zeigt den Werkzeugnamen und sämtliche Argumente
ungekürzt als JSON an. Steuerzeichen und Zeichen für die Schreibrichtung sind
maskiert. Kann der Chat die Anfrage nicht vollständig darstellen oder enthält
die Eingabe einen Schwärzungsmarker, lehnt er den Aufruf ohne Rückfrage ab.
Auch ohne Terminal und bei Abbruch gilt Ablehnung. Der Chat speichert die
Entscheidung über dieselbe Kernfunktion wie `kalnor approve`.
## Terminal-Eingabe

`rustyline` übernimmt am ruhenden Prompt den Verlauf, die Vervollständigung
und die Mehrzeilenbearbeitung. Während ein Auftrag läuft, verarbeitet
`crossterm` die verfügbaren Terminalereignisse im Takt der synchronen
Laufbeobachtung. Der Entwurf gehört in beiden Fällen zur Eingabe. Bei der
Rückkehr zum Prompt wird er zum Weiterbearbeiten übernommen. Die Pipe liest
weiterhin vollständige Auftragszeilen aus stdin.

## Parität mit der Arbeitsfläche

| Kennung | CLI | Web-Gegenstück |
|---|---|---|
| `chat.session` | `kalnor chat`, `kalnor` | Dialog „Neuer Lauf“, Laufansicht mit Folgeauftrag |
| `chat.resume` | `chat --resume`, `chat --continue` | Laufliste, Laufansicht, Folgeauftrag |
| `chat.slash` | `/model` u. a. | Auswahlen Backend, Modell, Zugriff im Dialog; Änderungen, Verbrauch, Kontingente |

**Lücken (im Web nicht gebaut, hier benannt):**

1. Backend, Modell und Reasoning im laufenden Gespräch wechseln: das Web
   erbt beides im Folgeauftrag und lässt nur den Zugriff ändern.
2. `@pfad`-Anhänge: der Web-Auftrag ist reiner Text (bis 20 000 Zeichen).
3. `--continue` (letzte Unterhaltung im Ordner): das Web hat Laufliste und
   zuletzt genutzte Ordner, aber keinen direkten Einstieg.
4. `/reasoning off`: das Web kann eine geerbte Stufe im Folgeauftrag nicht
   abschalten. Dafür gibt es jetzt `run --reasoning off`, das Web nutzt es
   noch nicht.
5. `/cost` je Unterhaltung: `GET /api/report` kann einen Lauf (`run`), die
   Summe über eine Unterhaltungskette gibt es nur in `chat`.
6. Strg+C unterbricht einen Auftrag im Terminal.
7. Token-Streaming (R23): umgesetzt für `chat` und die Arbeitsfläche bei allen
   Provider-Backends einschließlich `anthropic-api` (SSE der Messages API, `dialect.stream`)
   und für `claude` (Textdeltas aus `--include-partial-messages`, Live-Datei im Runner).
   `codex` liefert keine Deltas. Teiltext nach Abbruch steht als `assistant_text` mit
   `partial: true` im Ledger (contract 0.25.0); `chat` und Arbeitsfläche gleichen ihn mit dem
   abgebrochenen Live-Segment ab und zeigen „Antwort unvollständig“.

Hinweis: Die Option zur Fortsetzung heißt `--continue`.

## Tests

- Einheit: Slash-Parser, `@pfad`-Auflösung mit `../`, absoluten Pfaden,
  Symlinks hinaus, zu großen Dateien und Gesamtgrenze, Ordnerliste, Argument-
  aufbau für `run`, Werkzeugziel und Dauer, stdin-Zeilen.
- `crates/kalnor/tests/chat_e2e.rs`: ohne Terminal gegen den Fake-Anbieter:
  zwei Eingaben (zweite mit `parent_run_id` und Verlauf in der Anfrage),
  `--continue`, Pfadangriff ohne Lauf.
