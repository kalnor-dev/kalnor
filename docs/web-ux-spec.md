# Arbeitsfläche (Web): UX-Spezifikation

Ziel: Aus der Formularseite wird ein Profi-Werkzeug. Was man wählen kann,
wählt man, und niemand muss etwas eintippen außer dem Auftrag selbst. Die
Sicherheitsvorgaben aus `docs/architektur.md` (Abschnitt Arbeitsfläche) und
`docs/web.md` gelten unverändert: CSP, nur `textContent`, keine
Inline-Skripte und keine `style=`-Attribute, nur `127.0.0.1`, POST mit
Origin und `X-Kalnor`.

## API-Vertrag (Server, `crates/kalnor/src/web/mod.rs`)

Ohne Rückwärtskompatibilität: Was nicht passt, wird ersetzt.

### GET /api/backends

Liste wie bisher (`backend`, `klasse`, `startbar`, `grund`), dazu:

- `anbieter`: Text für Menschen, z. B. "Anthropic (Abo)", "OpenAI (Abo)",
  "DeepSeek (API)", "Kimi (Moonshot) (API)", "Ollama auf diesem Rechner".
- `klasse_text`: eine Zeile, wohin die Daten gehen, z. B. "Daten gehen an
  Anthropic, Abo-Bedingungen", "Daten gehen an DeepSeek, Anbieter darf sie
  für Training nutzen", "Daten verlassen den Rechner nicht".
- `modelle`: Liste `{id, name, beschreibung, standard}` (genau ein Eintrag
  mit `standard: true`, sofern die Liste nicht leer ist).
  - claude: fest im Code: `claude-fable-5-2` (Fable 5.2, stärkstes Modell),
    `claude-opus-5-5` (Opus 5.5, sehr stark), `claude-sonnet-5-5` (Sonnet 5.5,
    ausgewogen), `claude-haiku-5-5` (Haiku 5.5, schnell und günstig,
    Standard).
  - codex: aus `$HOME/.codex/models_cache.json` (Feld `models`, nur
    `visibility == "list"`; `slug` -> id, `display_name` -> name,
    `description` -> beschreibung). Standard ist der Wert `model` aus
    `$HOME/.codex/config.toml`, falls vorhanden und in der Liste, sonst der
    erste Eintrag. Datei fehlt oder ist kaputt: leere Liste, die Seite bietet
    dann "Standard der CLI" an. Nur diese Felder lesen, nichts anderes aus
    `~/.codex` (dort liegt auch `auth.json`, die wird nie geöffnet).
  - deepseek, kimi: alle Modelle des Anbieters aus der Preistabelle
    (`konfig::preise()`); beschreibung nennt den Preis je 1 Mio. Tokens für
    Eingabe und Ausgabe in USD. Standard aus `standard_modell_fuer`.
  - lokal: live aus Ollama `GET /api/tags` (Frist 1 s), id = `name`,
    beschreibung = Parametergröße und Dateigröße in GB. Nur Modelle mit
    Fähigkeit `completion` (falls `capabilities` vorhanden). Standard aus
    `standard_modell_fuer("lokal")`, falls installiert, sonst der erste.
- `zugriff` (seit R20 einheitlich, Stand der Web-API: `access`): alle Backends
  nennen immer die vier Stufen `none`, `read`, `write`, `exec` (Standard
  `read`). Je Stufe liefert der Server `tools`, `labels`, `notes`,
  `commands_network` und `working_copy`; nicht verfügbare Stufen stehen mit
  Grund in `blocked` (leer, außer wenn `/usr/bin/bwrap` fehlt). `direct` ist
  immer `false`. Tabelle Stufe × Backend: siehe `docs/arbeitskopie-spec.md`,
  Abschnitt R20; Kurzfassung:

  | Backend | `none` | `read` | `write` | `exec` |
  |---|---|---|---|---|
  | deepseek, kimi, local | keine Werkzeuge | read_file, list_directory, search | + write_file, replace_file (Arbeitskopie) | + execute_command, ohne Netz |
  | claude | keine Werkzeuge | Read, Grep, Glob, LS | + Edit, Write (Arbeitskopie) | + Bash in claudes Befehls-Sandbox, ohne Netz |
  | codex | Shell aus | Shell, `read-only` | Shell, `workspace-write`, ohne Netz (Arbeitskopie) | wie `write`, mit Netz |

### POST /api/laeufe

Body `{backend, cwd, prompt, modell?, zugriff?, timeout_s?}`.

- Das Feld `werkzeuge` entfällt, ebenso `klasse`: der Server leitet die
  Klasse aus dem Backend ab (claude/codex `abo-cli`, deepseek/kimi
  `api-extern`, lokal `local-only`) und übergibt sie an `kalnor run`.
- `zugriff` (heute `access`): `none`, `read`, `write` oder `exec` für alle
  Backends; fehlt er, gilt der Standard `read`. Der Server übergibt nur
  `--access` an `kalnor run`; Werkzeuge, Regeln und Sandbox leitet `run` ab.
- `modell`: muss in `modelle` des Backends stehen (bei leerer Liste nur
  weglassen erlaubt), sonst 400. Für lokal wird die Ollama-Liste beim Start
  frisch abgefragt.
- Alle bestehenden Prüfungen bleiben (cwd, NUL, Längen, 413, 429, Fristen,
  Kindbetreuung).

### GET /api/verzeichnisse?pfad=<absolut>

Verzeichnisauswahl für den Dialog. Ohne `pfad` gilt `$HOME`.

Antwort `{pfad, anzeige, eltern, waehlbar, eintraege: [{name, pfad, git}]}`:

- `anzeige`: Pfad mit `~` statt `$HOME`.
- `eltern`: kanonischer Elternpfad, `null` bei `$HOME`.
- `waehlbar`: ob genau dieser Pfad als cwd akzeptiert würde (dieselbe
  Funktion `pruefe_cwd`, `$HOME` selbst ist nicht wählbar).
- `eintraege`: nur Verzeichnisse, alphabetisch (Groß-/Kleinschreibung
  egal), ohne Namen mit führendem `.`, ohne `KALNOR_DATEN` und ohne alles,
  was nach Kanonisierung außerhalb von `$HOME` liegt; Symlinks werden
  aufgelöst und nur aufgenommen, wenn das Ziel diese Regeln erfüllt.
  Höchstens 1000 Einträge, dann `abgeschnitten: true`. `git`: ob
  `<eintrag>/.git` existiert.
- `pfad` außerhalb von `$HOME`, mit Punkt-Bestandteil, in `KALNOR_DATEN`,
  nicht existent oder kein Verzeichnis: 400 mit generischer Meldung.
  Lesefehler (z. B. keine Rechte): 403 "Verzeichnis nicht lesbar".
- Audit nur bei Abweisung (wie andere Abweisungen, gekürzt).

### GET /api/verzeichnisse/zuletzt

Die bis zu 8 zuletzt benutzten, verschiedenen cwd aus `run_started` im
Ledger (neueste zuerst), die heute noch `pruefe_cwd` bestehen:
`[{pfad, anzeige, git, zuletzt}]` (`zuletzt` = ts des letzten Laufs).

### GET /api/laeufe

Zusätzlich je Lauf `cwd_anzeige` (mit `~`) und `titel`: die erste Zeile des
Prompts, gekürzt auf 120 Zeichen, falls der Prompt im Ledger steht; sonst
`null`. (Prüfen, wo der Prompt liegt; steht er nicht im Ledger, bleibt
`titel` `null` und das steht im Bericht.)

## Oberfläche (`index.html`, `app.css`, `app.js`)

Anspruch: ein Werkzeug, das sich wie ein gutes Profi-Produkt anfühlt
(Vorbilder im Gefühl, nicht im Aussehen: Linear, Raycast, Vercel). Ruhig,
dicht, schnell, klar. Kein Bootstrap-Look.

### Aufbau (Desktop ab 960 px)

- **Kopfleiste** (schmal): Name "Kalnor", daneben laufende Läufe als
  Zähler, Kosten heute (berechnet, Mikro-USD als USD mit 4 Nachkommastellen,
  unbekannt als "–"), rechts Knopf "Neuer Lauf" (Taste `N`) und ein Menü mit
  Abmelden.
- **Linke Spalte** (ca. 340 px): Laufliste. Oben Suchfeld (Taste `/`,
  filtert nach Titel, Lauf-ID, Ordner, Modell) und die Filterreihe nach Zustand (Textreihe, aktive Wahl als Tintenfläche, keine Pillen)
  (Alle, Laufend, Fertig, Fehler) und Backend. Je Eintrag: Statuspunkt
  (Farbe plus Form oder Icon, nicht nur Farbe) und Zustand als Text, Titel
  oder ersatzweise die letzte Antwort, darunter klein Backend · Modell ·
  Ordner · relative Zeit ("vor 3 Min.") · Kosten. Laufende Einträge zeigen
  eine mitlaufende Dauer. Tastatur: Pfeil hoch/runter wählt, Enter öffnet.
- **Hauptbereich**: Detail des gewählten Laufs.
  - Kopf: Titel, Zustand als Badge, Backend, Modell, Ordner, Dauer, Tokens,
    Kosten (berechnet und gemeldet), Knopf "Abbrechen" (nur laufend, mit
    Bestätigung in einem eigenen Dialog, kein `confirm()`), Lauf-ID zum
    Kopieren.
  - Darunter der **Verlauf** je Auftrag (Abschnitt je Lauf): der Auftrag als Block von „Du“
    (Uhrzeit, 2-px-Kante in `text_3`), dann **eine Faltzeile** („Dauer 4:12 · 6 Werkzeugaufrufe ·
    Ein … · Aus …“, eingeklappt, Chevron), in der Routing, Lauf gestartet, Verbrauch, Limits,
    Werkzeugaufrufe und das normale Ende stehen; Rohdaten je Zeile wie zuvor. Läuft der Lauf, zeigt
    die Faltzeile Zustand und Dauer live (Takt 1 s). Sichtbar bleiben Antworten, Freigaben,
    Übernahmen und Enden außer „abgeschlossen“. Die **Antwort** hat keinen Rahmen, keine Blase und
    keinen Seitenstreifen; Absender ist „Backend · Modell“ (z. B. „Claude · Opus“, „Lokal ·
    qwen3:8b“), nie „Kalnor“ und nie „Ergebnis“; Kopieren steht an der letzten Antwort eines
    beendeten Laufs. Lesebreite 740 px.
  - **Markdown** (`mdZerlege`/`mdBauen` in `app.js`, getestet in `tests/js/markdown_render.js`):
    Absätze, Überschriften (H1 wird `h3`, unter der Seitenstruktur), Listen auch verschachtelt,
    Zitate, Trennlinie, Tabellen (Ausrichtung per Klasse), Codeblöcke (Zaun am Zeilenanfang, Index
    wie beim Server, Kopieren, Datei laden), Inline-Code, fett, kursiv, Links. Nur
    `createElement` und `textContent`; Links nur `http`/`https` mit `rel="noopener noreferrer"` und
    `target="_blank"`, alles andere (auch `javascript:`, `data:`, relative Ziele) bleibt Text.
    Unbekannte Syntax (z. B. `~~`, Bilder, rohes HTML) bleibt sichtbarer Text.
  - **Ergebniskarte Dateiänderungen** unter der letzten Antwort (nur wenn der letzte Lauf beendet
    ist und Änderungen auf Übernahme warten): „n Dateien geändert“, Zählchips, Ziel, Zustand
    „Wartet auf Übernahme“ (Signalfarbe mit Form) und Knopf „Anzeigen“ (öffnet den Reiter
    Änderungen im Arbeitsbereich). Der git-Stand fehlt, weil `/api/runs/{id}/changes` ihn nicht
    liefert.
  - **Zustandsfarben im Verlauf:** „Fertig“ und „Abgeschlossen“ neutrale Tinte mit Haken, „Fehler“
    Orangerot mit Form, „wartet auf dich“ Signalfarbe (Beere), „unbekannt“ und „abgebrochen“
    neutral; Ocker nur für Vollzugriff. Badges ohne Fläche und ohne Pille.
  - Laufende Läufe aktualisieren live (Abfrage alle 2 s, nur für den
    sichtbaren Lauf das Detail), neue Ereignisse erscheinen unten, Ansicht
    folgt, solange man unten ist. Der laufende Antworttext (R23) kommt für den sichtbaren
    laufenden Lauf alle 300 ms über `GET /api/runs/{id}/live?offset=N` und steht
    (nur über `textContent`) als letzter Block der Zeitleiste, bis der `assistant_text`
    des Ledgers ihn ersetzt; ein abgebrochenes Segment bleibt als „unvollständig“.
  - Kein Lauf gewählt: Startansicht mit großem Knopf "Neuer Lauf",
    Kurzbericht (Kosten heute, diese Woche, je Backend) und den letzten
    Ordnern als Schnellstart.
- **Bericht**: eigener Reiter oder Ansicht "Kosten" in der Kopfleiste mit
  Tabelle je Backend (Läufe, Tokens, Kosten berechnet/gemeldet, Anteil als
  Balken aus CSS, Breite über Klassen in Stufen von 5 %, da `style=`
  verboten ist).

### Einstellungen (Ansicht `#/einstellungen`, Taste `,`)

- Kopfleistenknopf „Einstellungen“ (Zahnrad, in der breiten Ansicht mit Text). Zwei Reiter als
  Segmentschalter: **Backends** und **Lokale Server**; die Wahl liegt in `localStorage` (try/catch).
- **Wortwahl Kontingente:** Fenster zeigen „x % verbraucht“ (nicht „belegt“), im Tooltip am Ring und in der
  Kontingentansicht. **Geldbeträge** erscheinen in der Anzeigewährung (Einstellungen, Bedienung; Standard EUR)
  als „≈ 18,40 €“ mit genau zwei Nachkommastellen; der Tooltip nennt Original und Kursdatum („19,99 USD, Kurs EZB
  21.11.2026“), ohne Kurs bleibt der Originalbetrag mit „Kurs nicht verfügbar“ (`docs/web.md`).
- „Backends“: Zusammenfassung („4 von 5 Backends startbereit · 2 Hinweise“, `aria-live`), eine
  Karte je Backend im Muster der Kontingent-Karten mit Zustand als Form (Symbol) und Text, einem
  Satz und genau einer Hauptaktion: „So richtest du es ein“ (Dialog mit Schritten, Kopierknöpfen
  für Befehle mit Platzhalter, Datenschutzhinweis; „Erneut prüfen“ sagt bei weiter fehlender
  Variable „läuft noch mit der alten Umgebung“) und „Schlüssel prüfen“ bzw. „Verbindung
  prüfen“ (`POST …/check`, gesperrt bei Basis-URL-Überschreibung mit Begründung). Darunter die
  Hinweise und der Abschnitt „Anbieter-Registry“.
- „Lokale Server“: Zustand je Server (eingetragen, erkannt, nicht eingetragen) mit Port-Besitzer
  (bei fremdem Konto gewarnt), Modelle als Namen, Hinweise zu installierten, nicht laufenden
  Diensten und kopierbare `kalnor local add`-Befehle; darunter die Formulare für lokale und
  verwaltete llama.cpp-Server. Das Web zeigt nie Pfade, Schlüssel oder Modellpfade.

### Neuer Lauf (Dialog, `<dialog>` mit `showModal()`)

Reihenfolge und Verhalten:

1. **Backend** als Karten (Name, Anbieter, Klassentext als kleine Zeile mit
   Schild-Icon, Kosten-Hinweis "Abo" oder "API, Cent-Beträge" oder
   "kostenlos"). Nicht startbare Karten deaktiviert mit Grund. Zuletzt
   gewähltes Backend vorbelegt (localStorage, in try/catch).
2. **Modell** als Auswahlliste aus `modelle`, Standard vorbelegt, zu jedem
   Modell die Beschreibung sichtbar unter der Auswahl. Leere Liste: Hinweis
   "Standard der CLI".
3. **Arbeitsordner**: Feld mit dem gewählten Ordner (nur Anzeige mit `~`)
   und Knopf "Ordner wählen …", der einen zweiten Dialog öffnet:
   Brotkrumen-Pfad, Liste der Unterordner (Git-Repos mit Icon markiert),
   Doppelklick oder Enter öffnet, Knopf "Diesen Ordner wählen" (deaktiviert,
   wenn `waehlbar` false), "Nach oben", Filterfeld für die aktuelle Liste,
   Tastatur bedienbar. Oberhalb: "Zuletzt benutzt" als Chips aus
   `/api/verzeichnisse/zuletzt`. Ohne Wahl ist "Starten" deaktiviert.
4. **Zugriff** als Segmentschalter mit allen vier Stufen für jedes Backend
   (`none`, `read`, `write`, `exec`). Nicht verfügbare Stufen bleiben sichtbar,
   deaktiviert, mit Grund (`access.blocked`). Beschriftung und Hinweis kommen je
   Backend vom Server (`labels`, `notes`), z. B. bei codex „Schreiben (Codex
   schreibt über Befehle)“. Darunter in einer Zeile, was die Stufe bedeutet
   und welche Werkzeuge das Modell dann benutzen kann (`tools`). Immer der
   Hinweis „Änderungen landen in einer Arbeitskopie; du übernimmst sie.“ Bei
   `none` werden MCP und Skills ausgeblendet.
   Erklärtext: "Das Modell entscheidet selbst, welche Werkzeuge es benutzt.
   Du legst nur fest, was es darf."
5. **Zeitlimit** als Auswahl: 5 Min., 15 Min., 30 Min. (Standard), 1 Std.,
   2 Std., 4 Std.
6. **Auftrag**: großes Textfeld, wächst mit, Zeichenzähler (max. 20000).
   `Enter` startet (alte Belegung: `Strg+Enter`, siehe „Startansicht und Composer“).
7. Fußzeile: Zusammenfassung in einer Zeile ("Claude · Haiku 5.5 · ~/dev/x ·
   Lesen · 30 Min."), Knöpfe "Abbrechen" und "Starten". Nach dem Start
   schließt der Dialog, der neue Lauf ist gewählt und läuft live.

Fehler aus der API erscheinen im Dialog an der passenden Stelle, nie als
`alert()`.

### Mobil (bis 960 px, ab 320 px)

Eine Spalte: Laufliste als Startseite, Detail als eigene Ansicht mit
Zurück-Knopf, "Neuer Lauf" als schwebender Knopf; Dialoge im Vollbild.
Kein horizontales Scrollen, Bedienflächen mindestens 44 px.

### Gestaltung

- Dunkles Farbschema als Standard nach `prefers-color-scheme`, helles
  ebenso sauber. Farben als CSS-Variablen in `:root`.
- Systemschrift (`-apple-system, "Segoe UI", Inter, system-ui, sans-serif`),
  Monospace für IDs, Pfade, Code (`ui-monospace, "JetBrains Mono",
  monospace`). Keine externen Schriften (CSP).
- Icons als Inline-SVG in `index.html` (`<svg><symbol id=…>`) und
  Verwendung per `<use href="#…">` im HTML; im JS nur durch Klonen von
  `<template>`-Elementen aus `index.html` (`content.cloneNode(true)`), nicht
  per `setAttribute`.
- Zustandsfarben: laufend blau mit Puls-Animation (respektiert
  `prefers-reduced-motion`), erfolgreich grün, Fehler rot, abgebrochen grau,
  unbekannt gelb. Kontrast mindestens 4.5:1 für Text.
- Weiche Übergänge (120–180 ms), sichtbarer Fokusring, Skeleton-Zustände
  beim Laden statt leerer Flächen, leere Zustände mit einem Satz und einer
  Aktion.
- Zahlen tabellarisch (`font-variant-numeric: tabular-nums`).

### Technische Regeln für das JS

- Nur `textContent`, `classList`, `dataset`, `hidden`, `disabled`, `value`,
  `<template>`-Klone. Verboten bleibt alles aus dem Strukturtest in
  `crates/kalnor/tests/web.rs` (u. a. `innerHTML`, `setAttribute`, `.href=`,
  `.src=`, `eval(`, `on…=`-Attribute, `style=`).
- Kein Framework, keine Abhängigkeit, ein Modul `app.js`.
- Alle fetch mit `credentials: "same-origin"`, POST mit `X-Kalnor: 1`.
- Abfragen pausieren, wenn der Tab unsichtbar ist (`visibilitychange`).

## R15: Schreiben, Folgeaufträge, Kennzahlen

### CLI-Vertrag (`kalnor run`)

- `--zugriff lesen|schreiben` (damals nur deepseek/kimi/lokal; seit R20
  ersetzt durch `--access none|read|write|exec` für alle Backends, Standard
  `read`).
  Bei `schreiben` bekommt das Modell zusätzlich `datei_schreiben`
  (`pfad`, `inhalt`; legt an oder überschreibt, Elternordner werden
  angelegt) und `datei_ersetzen` (`pfad`, `alt`, `neu`; `alt` muss genau
  einmal vorkommen). Das Werkzeug-Kind läuft dann mit dem Arbeitsordner als
  einzigem beschreibbaren Pfad, weiter ohne Netz, alles andere wie bisher.
  Pfade außerhalb des Arbeitsordners, Symlinks nach außen und
  Punkt-Verzeichnisse auf oberster Ebene (`.git`, `.ssh` …) sind für
  Schreibwerkzeuge gesperrt.
- Überholt durch R20: `--tools`, `--allow`, `--sandbox` gibt es nicht mehr;
  claude und codex schreiben in die Arbeitskopie (`--access write|exec`), nie
  direkt ins Projekt.
- `--resume <session>` gilt jetzt auch für deepseek/kimi/lokal. Der Adapter
  vergibt je Unterhaltung eine Session-ID (`sess_` + 32 hex), meldet sie in
  `run_started.session_id` und speichert den Nachrichtenverlauf nach jedem
  Lauf unter `KALNOR_DATEN/sitzungen/<session>.json` (0600, Ordner 0700,
  atomar geschrieben). Mit `--resume` wird der Verlauf geladen und der neue
  Auftrag angehängt; Anbieter und Modell müssen zum Verlauf passen.
- `--folgt-auf <run_id>`: steht als optionales Feld `parent_run_id` in
  `task_submitted` (contract MINOR).
- `usage` bekommt das optionale Feld `duration_ms` (Dauer der Anfrage beim
  Anbieter, `unknown` wenn nicht messbar). Der Provider-Adapter misst sie.

### Web-API

- `zugriff.stufen` enthält für alle Backends zusätzlich `schreiben`
  (Standard bleibt `lesen`); `zugriff.werkzeuge` wird zu einem Objekt je
  Stufe (`{keiner: [], lesen: [...], schreiben: [...]}`). Ab R20 siehe oben:
  immer alle vier Stufen.
- `POST /api/laeufe/{id}/folge` mit `{prompt, zugriff?, timeout_s?}`:
  nur wenn der Lauf beendet ist und eine Session-ID hat (sonst 409 mit
  Meldung). Backend, Modell und cwd kommen aus dem Vorgänger (cwd erneut
  durch `pruefe_cwd`), gestartet wird mit `--resume` und `--folgt-auf`.
  Antwort 202 mit neuer Lauf-ID.
- `GET /api/laeufe` und Detail: `vorgaenger` (Lauf-ID oder null),
  `fortsetzbar` (bool), `zugriff` nicht (wird nicht gespeichert).
  Kennzahlen je Lauf unter `tokens`: `eingabe`, `cache_gelesen`, `ausgabe`,
  `reasoning` (je bekannt/unbekannt wie bisher) und `ausgabe_pro_s`
  (Ausgabe-Tokens geteilt durch die Summe der `duration_ms` der Anfragen;
  null, wenn keine Dauer bekannt ist), `anfragen` (Anzahl usage-Ereignisse).
- `GET /api/laeufe/{id}` liefert `unterhaltung`: die Lauf-IDs der ganzen
  Unterhaltung in Reihenfolge (über `parent_run_id`). Die Prüfung
  der Hash-Kette heißt `kettenpruefung` (`{ok, fehler}`).

### Oberfläche

- Zugriff: Stufe „Schreiben“ mit ruhigem Hinweis („Änderungen landen in
  einer Arbeitskopie; du übernimmst sie.“, ab R20 für alle Backends). Werkzeug-Chips je Stufe.
- Unterhaltung: Das Detail zeigt die ganze Kette als eine fortlaufende
  Ansicht (je Lauf: Auftrag, Zeitleiste, Ergebnis). Unten ein fest
  stehendes Eingabefeld „Folgeauftrag …“ mit Zugriffswahl (vorbelegt mit
  der zuletzt benutzten Stufe der Unterhaltung, lokal gemerkt) und
  `Enter` (Tastenregel siehe Startansicht und Composer); deaktiviert mit Grund, solange ein Lauf läuft oder
  `fortsetzbar` false ist. In der Laufliste erscheint eine Unterhaltung als
  ein Eintrag (Titel des ersten Auftrags, Zähler „3 Aufträge“, Zustand des
  letzten Laufs).
- Kennzahlen statt Kosten im Vordergrund: Kacheln im Kopf sind Dauer,
  Eingabe-Tokens (klein darunter „davon Cache …“), Ausgabe-Tokens (klein
  „Reasoning …“), Tokens/s. Kosten klein in der Meta-Zeile. Laufliste zeigt
  Dauer · Tokens gesamt · Tokens/s. Kopfleiste zeigt „Heute: n Läufe ·
  x Tokens“; Kosten bleiben in der Ansicht „Kosten“.

## P1c-Struktur: Fenstergerüst (GUI-Konzept 2026-11, Richtung A „Werkbuch“)

Grundlage: `private/projekte/kalnor-gui-konzept-2026-11.md` im Wissens-Repo, Abschnitte 5, 8
und 9 (Zeile P1c-Struktur). Dieser Abschnitt ersetzt „Aufbau (Desktop ab 960 px)“, „Mobil (bis
960 px)“ und bei Schrift und Farben „Gestaltung“; die Inhalte der Ansichten bleiben unverändert.

### Zonen

- **Icon-Leiste** (56 px, `--breite-rail`): oben das Haus-Symbol als Link zur Startseite, „Gespräche“ (öffnet die Liste und setzt den Fokus
  hinein) und „Kosten & Verbrauch“; unten Kontingente, Einstellungen und das Menü
  (Tastenkürzel, Abmelden). Ausblendbar über „Ansicht“.
- **Kopfleiste**: Schalter Liste, Kurzstatus, Schalter Arbeitsbereich und Details, Menü
  **Ansicht**; in der Fokus-Ansicht nur Kurzstatus und „Wiederherstellen“.
- **Liste** (260–640 px, Standard 340, `--breite-links`): Kopf mit „Neuer Lauf“, Suche und
  Filtern, darunter der Bereich „Läufe“.
- **Verlauf** (`#haupt`): Startansicht, Laufansicht mit Kopf (voller Titel, Zustand,
  Abbrechen, Freigabe-Band), Zeitleiste und Folgeauftrag, Einstellungen, Kosten. Er fällt nie
  unter 520 px.
- **Arbeitsbereich** (360 px bis 70 % der Fensterbreite, Standard 560,
  `--breite-arbeitsbereich`): die bisherigen Reiter Änderungen, Vorschau und Ergebnisse,
  Inhalt unverändert. Nur in der Laufansicht. Die Adresse `#/lauf/<id>/<reiter>` öffnet ihn;
  „Schließen“ geht zurück auf `#/lauf/<id>`. Ohne gewählten Reiter steht ein Satz statt einer
  leeren Fläche.
- **Details** (260–480 px, Standard 320, `--breite-details`): Bereiche „Kontext“ (Backend,
  Modell, Ordner, Lauf-ID, Antwort speichern) und „Kosten“ (Dauer, Eingabe, Ausgabe, Tokens pro
  Sekunde). Ohne Lauf: „Kein Lauf gewählt.“ Eingeklappt zur Leiste (40 px) mit einem Knopf je
  Bereich.

### Breiten, Griffe, Verdrängung

- Je Zone eine CSS-Variable auf `:root`; geschrieben nur in `layoutCssSetzen` per
  `document.documentElement.style.setProperty` (Strukturtest).
- Griff `<div role="separator" tabindex="0">` mit 8 px Trefferfläche: Zeiger mit
  `setPointerCapture`, Pfeile 16 px, Umschalt 64 px, Pos1/Ende = Minimum/Maximum, Enter und
  Doppelklick = Standard. `aria-valuenow/-min/-max` über Reflexionseigenschaften. Das Maximum
  lässt dem Verlauf 520 px.
- Standard nach Fensterbreite: Arbeitsbereich ab 1500 px offen, darunter zu; Details ab
  1280 px offen, darunter zur Leiste (solange man sie nicht selbst öffnet).
- Bei Platzmangel ohne Arbeitsbereich: erst Details zur Leiste, dann Liste bis 260 px, sonst
  Liste als Überlagerung über dem Verlauf.
- Geht der Arbeitsbereich auf und fehlt Platz (Entscheidung 21.11.): zuerst weicht die Liste
  (Modus „weicht“, vorher bis 260 px schmaler), dann wird der Arbeitsbereich schmaler bis
  360 px, dann klappen die Details zur Leiste, erst darunter (etwa 975 px Fensterbreite) wird
  der Arbeitsbereich Überlagerung über den Details. Die weichende Liste lässt sich über den
  Kopfknopf flüchtig über dem Verlauf vorholen; bei Überlagerung holt der Knopf „Details
  verdeckt“ die Details nach vorn. Beides wird nie gespeichert. Esc schließt der Reihe nach:
  vorgeholte Liste, vorn liegende Details, Arbeitsbereich-Überlagerung, Liste-Überlagerung.
  Die Details schweben nie über dem Verlauf.

### Klappen, Fokus, Ansicht

- Jede Zone ein- und ausblendbar (Kopfleiste, Menü „Ansicht“, `Strg+B` für die Liste); jeder
  Bereich klappt über seinen Kopf (Chevron, Titel, `aria-expanded`) und zeigt eingeklappt eine
  Zusammenfassung in einer Zeile.
- Fokus-Ansicht (`Strg+Umschalt+F`, Vorlage „Fokus“): nur Verlauf und Folgeauftrag;
  „Wiederherstellen“ bzw. dieselbe Taste stellt den vorherigen Zustand wieder her. Die Kürzel
  sind im Zielfenster noch nicht auf Kollisionen getestet und haben deshalb keine Kappe.
- Menü „Ansicht“: Vorlagen Fokus, Standard, Überblick (Details 480, Liste 260, Arbeitsbereich
  zu), Dichte bequem/kompakt, Zonen ein/aus, „Auf Standard zurücksetzen“. Vorlagen und
  Zurücksetzen wirken sofort und zeigen die Hinweiszeile „… · Rückgängig“ für 10 s
  (Live-Region, steht bei Tastaturfokus still; `Strg+Z` außerhalb von Textfeldern).
- Panel-Registry `BEREICHE` in `app.js`: `id`, Titel, Standard-Zone, Position, Standard-Zustand,
  Symbol, Zusammenfassung. Ein neuer Bereich braucht einen Eintrag und ein
  `<section data-bereich="…">`. Verschieben zwischen Spalten und Umordnen folgen in P2d.

### Speicher

Ein JSON unter `localStorage["kalnor.layout"]`: `{version: 1, desktop: {...}, mobil: {...}}`
mit Breiten, Zonen, Fokus, Dichte und dem Zustand je Bereich. Jeder Zugriff in try/catch; ohne
Speicher gilt der Standard. Unbekannte Bereiche werden ignoriert, neue erscheinen mit ihrem
Standard, Breiten werden auf ihre Grenzen gesetzt. Zurücksetzen entfernt die Geräteklasse.

### Handy und schmale Fenster

Bei `(pointer: coarse)` oder unter 720 px: eine Zone zur Zeit (`data-mobil` = `liste`,
`haupt`, `arbeit`, `details`), Icon-Leiste unten, keine Griffe, gespeicherte Breiten gelten
nicht. „Zurück“ führt aus Arbeitsbereich und Details zum Verlauf, aus dem Verlauf zur Liste.

### Startansicht und Composer (P1c-Inhalt, Teil 1)

Entscheidungen vom Nutzer (22.11.): **Senden** mit Enter, Umschalt+Enter bricht um, Strg+Enter reiht
während eines laufenden Laufs einen Folgeauftrag ein (sonst sendet es ebenfalls). Die Einstellung
„Senden mit Strg+Enter (alte Belegung)“ (Einstellungen, Reiter „Bedienung“, `localStorage`-Schlüssel
`sendenStrg` unter `kalnor.ui.v1`, try/catch, ohne Speicher gilt die neue Belegung) stellt zurück:
dann sendet nur Strg+Enter, Enter bricht um. Eine IME-Komposition (`isComposing`, `keyCode 229`)
sendet nie. Die Regel steht als reine Funktion `sendeAktion` in `app.js` (Abschnitt „Sendetaste:
Logik“, Test `tests/js/sendetaste.js`) und gilt für den Composer, den Folgeauftrag und das Feld im
Dialog. Der Kern kennt keine Warteschlange für Folgeaufträge (`EINREIHEN_MOEGLICH = false`): Strg+Enter
sendet daher ebenfalls; im offenen Lauf ist das Feld ohnehin gesperrt, solange ein Lauf aktiv ist.
**Ergebnisse und Vorschau stehen nur im Arbeitsbereich rechts; die Vorlage „Klassisch“ entfällt.**

- **Startansicht** (`#ansicht-start`): Arbeitsstand statt Begrüßung und Kennzahlkarten. Abschnitte
  „Braucht dich“ (Läufe im Zustand „Wartet auf Eingabe“), „Laufende Läufe“ und „Zuletzt“ (bis 5) als
  Haarlinien-Zeilen (Zustand, Projekt, Titel, Backend · Modell, Dauer); leere Abschnitte entfallen,
  ohne Gespräche steht „Noch kein Gespräch. Beschreibe unten, was erledigt werden soll.“ Kein
  Autofokus im Feld (außer nach „Neuer Lauf“). Offen (braucht den Kern): Fortsetzungen
  „Änderungen zum Übernehmen“ und offene Freigaben in „Braucht dich“ (`/api/attention`).
- **Composer** (`#composer`, immer unten, wachsend per `field-sizing`): Fußzeile in einer Zeile mit
  den Chips Arbeitsordner, Backend · Modell, Denktiefe (nur wenn das Modell sie kennt), Zugriff,
  „Weitere Optionen“ und Senden. Der Zugriff trägt immer sein Wort; **Ocker und Dreieck nur für
  die höchste Stufe** (`exec`, „Ausführen“; im Web gibt es keine Stufe „Vollzugriff“), alle anderen
  Stufen neutral. Chips öffnen ein Popover (`role="listbox"`, Optionen `role="option"`): Pfeile,
  Pos1/Ende, Enter/Leertaste wählen, Tab schließt, **Esc schließt nur das Popover** und gibt den Fokus
  an den Chip zurück; Klick außerhalb schließt. Unter 640 px Boxbreite zeigt Senden nur das Symbol.
- **Browser-Chip** (`#c-browser`, neben Zugriff): „Browser aus“ (Vorgabe), „Browser: eigener“,
  „Browser: mit Anmeldungen“ (ocker wie die höchste Zugriffsstufe). Setzt dieselbe MCP-Auswahl wie der Dialog,
  Bestätigungszeile bei „mit Anmeldungen“, Sperren mit Grund, Reiter „Browser“: siehe `docs/web.md`, Abschnitt
  „Browser“.
- **Ohne Projekt („Allgemein“):** Der Ordner-Chip bietet als ersten Eintrag „Ohne Projekt (Allgemein)“
  (Gespräche wie in einem Chat, ohne Arbeitsordner). Dann zeigt der Chip „Allgemein“, der Zugriff ist
  fest „Kein Zugriff“ (Chip zeigt das Wort, nicht wählbar, andere Stufen im Popover und im Dialog
  gesperrt) und das Feld ist sofort sendebereit; der Body enthält kein `cwd`, der Server legt den
  Gesprächsordner an (`docs/web.md`). Vorbelegung bei einer neuen Startansicht: Allgemein, wenn es
  noch keinen benutzten Ordner gibt oder das jüngste Gespräch ohne Projekt war, sonst der zuletzt
  benutzte Ordner. Solche Gespräche stehen in Listen mit Projektname „Allgemein“ (`cwd_display`,
  `general`); ihr Folgeauftrag bleibt bei „Kein Zugriff“ (nur diese Stufe im Auswahlfeld). Backends
  ohne Stufe „none“ blockieren Allgemein mit einem Satz unter dem Feld. Der Hinweis zu externen
  API-Backends (Datenziel) bleibt unverändert.
- **Gemeinsame Logik** mit dem Dialog „Neuer Lauf“, nicht dupliziert: Zustand `N`, `waehleBackend`,
  `renderNeuZugriff`, `pruefeNeu`, `neuBody`, `neuAbgeschickt`, `neuFehlerFeld`, `neuPromptGrund`.
  Fehler des Servers (auch „cwd enthält geschützte Daten …“) erscheinen am betroffenen Chip
  (`aria-invalid`) und immer als Satz unter dem Feld, nie als „Start fehlgeschlagen“.
- **Dialog „Neuer Lauf“** bleibt für Ketten, Zeitlimit und Werkzeuge/MCP („Weitere Optionen“, der
  getippte Auftrag zieht mit und kommt bei Abbruch zurück). Zeitlimit und MCP-Wahl aus dem Dialog
  gelten auch für Aufträge aus dem Feld und stehen im Chip „Weitere Optionen · …“. Alle Knöpfe
  „Neuer Lauf“ und die Taste `N` führen zur Startansicht mit Fokus im Feld (`neuerAuftrag`).
- **Folgeauftrag** im Lauf nutzt dieselbe Optik (`.composer-box`) und Tastenregel.
- **Anhänge** (Composer und Folgeauftrag): Büroklammer-Knopf (`#c-anhang`, `#folge-anhang`) und
  Drag-and-drop auf die Box (`.anhang-ziel` zeigt das Ziel). Erlaubt PDF, txt, md, csv, json, log bis
  10 MB, höchstens 10 je Auftrag; Bilder werden mit Hinweis abgelehnt. Jede Datei geht sofort einzeln
  hoch und steht als Chip (`.anhang-chip`: Name, Größe, Zeichenzahl oder „lädt …“, „entfernen“; Fehler
  im Chip, Vorschau im Tooltip). Senden ist gesperrt, solange ein Anhang lädt oder einen Fehler hat.
  Bei Backends der Klasse `external` erscheint vor dem Senden eine Bestätigungszeile (`.anhang-extern`)
  „Die Anhänge gehen an <Anbieter> (externe API). Senden?“ mit Senden und Abbrechen; im Folgeauftrag
  kommt sie aus der Serverantwort (`reason: external_confirm_required`). Im Verlauf steht unter dem
  Auftrag die Zeile „Anhänge: name1, name2“, der Inhalt nicht. Der Dialog „Neuer Lauf“ nimmt keine
  Anhänge. API und Grenzen: `docs/web.md`.

### Titel

Titel brechen um und werden nie abgeschnitten: `min-width: 0` und `overflow-wrap: anywhere`
an Titel und Flex-Elternteil. Liste „bequem“ höchstens zwei Zeilen mit sichtbarem „…“, „kompakt“
eine Zeile; der volle Titel steht im Tooltip der Zeile und ungekürzt im Kopf der Laufansicht.

### Barrierefreiheit

Eine visuell versteckte Live-Region (`#live`, `aria-live="polite"`) meldet Layoutwechsel und
Laufenden („Lauf „…“: fertig“). Reiterleisten (`role="tablist"`) folgen dem APG: Pfeile
wechseln, Pos1/Ende springen, nur der gewählte Reiter ist Tab-Stopp.

### Schrift und Farben

IBM Plex Sans 400/500/600 und Mono 400 als Latin-Subset, umbenannt in Kalnor Sans/Mono
(`docs/lizenzen.md`), über `/schrift/` mit `font-src 'self'` (`docs/web.md`). Farb- und
Maß-Tokens der Richtung A hell und dunkel; hell ist das Grundschema, dunkel folgt
`prefers-color-scheme`. Radien 3/4/6 px.

## Änderungsverlauf

- 2026-11-21, P1c-Struktur: Fenstergerüst mit Icon-Leiste, Liste, Verlauf, Arbeitsbereich und
  Details (Abschnitt oben). Die Reiter Änderungen, Vorschau und Ergebnisse wandern unverändert in
  den Arbeitsbereich, „Verlauf“ ist kein Reiter mehr. Kopfdaten des Laufs (Backend, Modell,
  Ordner, Kennzahlen, Lauf-ID) stehen in den Details. Die Mobilschwelle 960 px entfällt
  (jetzt `pointer: coarse` oder unter 720 px). Systemschrift und Inter entfallen zugunsten der
  gebündelten Schrift. **Zustandsfarben bewusst geändert:** die bisherigen Variablen zeigen auf
  die Werkbuch-Tokens; „laufend“ ist neutrale Tinte statt Blau, „erfolgreich“ das Diff-Grün,
  „Fehler“ Orangerot, „unbekannt/wartet“ vorerst Ocker. Die volle Zustandsdarstellung nach
  Konzept (nur Signal und Fehler farbig, Formen) folgt mit P1c-Inhalt bzw. P2c.
- 2026-11-22, P1c-Inhalt Teil 1: Startansicht mit Arbeitsstand und Composer unten, Chips mit
  Popover, Tastenregel (Enter sendet) mit Schalter für die alte Belegung, Folgeauftrag in
  Composer-Optik, Kennzahlkarten und „Top 3 Modelle“ der Startansicht entfallen; Dialog „Neuer
  Lauf“ nur noch über „Weitere Optionen“; „Effort“ heißt im Dialog „Denktiefe“.
- 2026-11-22, Browser: Chip „Browser“ im Composer (aus, eigener Browser, mit Anmeldungen), Bestätigungszeile,
  lesbare Browser-Zeilen im Verlauf und Reiter „Browser“ (Schrittliste mit Bildschirmfotos aus dem Gateway, `docs/web.md`).
- 2026-11-22, P1c-Inhalt Teil 2 (Verlauf eines Gesprächs): Antwortkarte ohne Streifen mit Absender
  „Backend · Modell“, Markdown-Renderer als DOM-Knoten (JS-Test mit bösartigen Eingaben), Faltzeile
  der Schritte mit Live-Stand, Auftrag als „Du“, Ergebniskarte für Dateiänderungen, Zustandsfarben
  nach Konzept (`z-ok` neutral, `z-wait` Signal, `z-unk` neutral). Behoben: eine fehlende `}`
  nach `.live-hinweis` in `app.css` hatte alle folgenden Regeln in einen offenen Block gezogen.
- 2026-11-22, P1c-Inhalt Teil 3 (Liste und Stilreste): Liste links nach Projekt gruppiert
  (Projektname = letzter Ordnerteil von `cwd_display`, „Allgemein“ ohne Projekt und zuletzt;
  gleiche Namen in verschiedenen Ordnern erscheinen mit vollem Pfad), jedes Gespräch genau einmal,
  Folgeaufträge und Kettenschritte sind keine eigenen Einträge (Server liefert dafür `predecessor`
  und `chain_id`, keine Serveränderung nötig). Abschnitte einklappbar mit Zahl; Umschalter
  „Projekte | Zuletzt“ (flach nach Zeit, mit Ordner in der Metazeile); Wahl und eingeklappte
  Abschnitte im `localStorage` (`kalnor.ui.v1`: `listeAnsicht`, `listeZu`). Reine Logik
  (`gruppiereNachProjekt`, `fensterTitel`) getestet in `tests/js/liste_projekte.js`.
  Kopf: „Braucht dich n“ (Beere, nur bei n > 0, Popover mit den Gesprächen im Zustand
  `waiting_input`, das ist heute auch die offene Freigabe); `document.title` ist wie im Konzept
  „Kalnor · 1 läuft · 1 wartet“, Teile mit 0 entfallen, ohne Aktivität „Kalnor“. Filterreihe ohne Pillen; Nullzähler entfallen.
  Stilreste: Listenmarker der Markdown-Listen ausdrücklich `outside`, Ketten-Urteil ohne Seitenstreifen (der Auftrag „Du“ behält die 2-px-Kante nach Werkbuch) (auch der Randstreifen der gewählten Listenzeile entfällt),
  Kennzahlkarten der Details „Kosten“ sind eine Wertezeile, alle Pillen (`border-radius: 999px`)
  auf 3 px, Grün nur noch im Diff (`--ok` ist neutral, Diff-Regeln nutzen `--diff_plus`).
- 2026-11-22, Wissen Stufe A (lesen): Icon „Wissen“ ohne Zähler und Reiter „Wissen“ im
  Arbeitsbereich (auch ohne geöffneten Lauf: `#/wissen`, dann steht der Arbeitsbereich neben der
  Startansicht). Zurück, Vor, Brotkrume; Übersicht nach Projekt, Filter „Titel und Text“;
  Notizansicht mit Metazeile („Entwurf · privat · gehört zu homelab (abgeleitet) · Stand …“),
  Wiki-Links und Widerspruch-Block. Wortwahl nach Konzept: keine Ordnernamen, keine
  Kopfdaten-Wörter, Sichtbarkeit als „privat“, „Firma“, „öffentlich“. Details in `docs/web.md`.
- 2026-11-22, Terminal: Reiter „Terminal“ im Arbeitsbereich (nur Laufansicht, nur wenn in Einstellungen,
  Bedienung erlaubt; Standard aus). Kopfzeile mit Status („Wird gestartet …“, „Verbunden“, „Beendet“) und „Neu
  starten“ nach dem Ende, Warnzeile „Diese Shell läuft als du, ohne Schutzhülle“, darunter die Fläche (68 dvh,
  mindestens 320 px, Farben aus `--flaeche-2` und `--text`, folgt hell/dunkel). Schalter „Terminal in der App
  erlauben“ mit Erklärung in Bedienung. Verhalten, Sicherheit und Grenzen: `docs/web.md`, Abschnitt Terminal.
- 2026-11-23, P2a Verwaltung: Kontextmenü je Gespräch und Projekt, eigene Namen, Anheften
  (Abschnitt „Angeheftet“ oben), Ungelesen (Punkt in Tinte, kräftiger Titel), Projekte mit Name und
  Symbol aus dem vorhandenen Icon-Satz statt Ordnerpfad, Archiv und Papierkorb als Listenansichten,
  Rückgängig statt Bestätigung (nur „Endgültig löschen“ fragt). Server: `gespraeche.v1.json` und
  `projects.v1.json`, kein Ledger-Ereignis, kein Contract-Wechsel (`docs/web.md`, Abschnitt
  Verwaltung). Strukturtest: zwei sanktionierte `.style`-Stellen (Breiten und Menüposition).
