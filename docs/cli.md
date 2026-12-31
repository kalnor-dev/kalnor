# CLI

Das Binary `kalnor` (Crate `crates/kalnor`) ist der Kommandozeilen-Einstieg
des Kalnor-Kerns. In Phase 1a ist der CLI-Prozess selbst der Supervisor:
`run` startet einen Lauf ueber `runner::claude`, `runner::codex` oder den
Provider-Adapter `kalnor-provider` (deepseek/kimi/local), haelt das Lease und
uebersetzt SIGINT/SIGTERM in das Abbruch-Handle.

## Befehle

`kalnor --help` zeigt den Schnelleinstieg und alle Befehle. Mit
`kalnor BEFEHL --help` siehst du die jeweils verfügbaren Optionen.
`kalnor models` zeigt die Modellliste aus Web und Terminal-Chat mit
Standardmodellen und Startstatus. Über `--backend` lässt sich die Ausgabe
eingrenzen. `--json` liefert die Backend-Einträge mit Modell-IDs für Skripte.

```
kalnor run --cwd <dir> [--backend claude|codex|agy|<anbieter>|local] [--model <m>] [--timeout <s>]
            [--class <k>] [--effort <level>] [--agent <name>] [--stream-input] [--resume <session>] [--follows <run_id>]
            [--target-session SERVER:TARGET --target-minutes <n>]
            [--egress-proxy [--egress-allow HOST]...]
            [--access none|read|write|exec]                   (alle Backends, Standard read)
            [--allow-command-net]                              (nur codex mit --access exec)
            [--worktree [--worktree-branch <branch>]]          (claude/codex/agy, Git-Repos bei write/exec)
            [--max-turns <n>]                                  (nur deepseek/kimi/local)
            [--image <datei>]...                              (PNG, JPEG, WebP, GIF)
            [--stream[=on|off|auto]]                           (nur deepseek/kimi/local/Registry)
            -- <prompt>
kalnor run ... --prompt-stdin                          (Prompt von stdin statt nach `--`)
kalnor chat [--backend <b>] [--model <m>] [--access none|read|write|exec] [--effort low|medium|high|xhigh|max|off]
             [--cwd <dir>] [--resume <run> | --continue] [--stream[=always|auto|never]]
kalnor                                                (ohne Argumente: wie `kalnor chat`)
kalnor models [--backend <b>] [--json]
kalnor status [<run>]
kalnor events <run> [--json]
kalnor kill <run>
kalnor recover [--wait] [--run <run>]
kalnor resolve <run> <state> --reason <text>
kalnor report [--run <run>] [--from <ts> --to <ts>] [--json]
kalnor report --by-model [--period today|week|month|all] [--origin all|kalnor|external] [--json]
kalnor report --by system|model|month [--period today|week|month|all] [--origin all|kalnor|external] [--json]
kalnor quota [--json] [--refresh]
kalnor provider list [--json]
kalnor provider show <id> [--json]
kalnor provider check [--json]
kalnor usage check <file> [--json]
kalnor usage import <file> [--json]
kalnor usage archive [--json]
kalnor usage forget <machine> --yes
kalnor usage sync [--path <dir>] [--machine <name>] [--no-git] [--json]
kalnor usage import-ledger <file> [--machine <name>] [--json]
kalnor backup [--keep <n>] [--state-dir <dir>] [--backup-root <dir>] [--json]
kalnor backup --verify [--backup-dir <dir>] [--backup-root <dir>] [--json]
kalnor knowledge index [--compact] [--json]
kalnor knowledge check [--include-drafts] [--json]
kalnor knowledge search <query> [--scope private|work|public] [--status draft|active|deprecated] [--include-archive] [--limit <n>] [--json]
kalnor knowledge read <id> [--json]
kalnor knowledge install-hook [--repo <path>] [--force] [--print-ci github|gitea] [--json]
kalnor knowledge drift-check [--stale-days <n>] [--scope private|work|public] [--json]
kalnor changes <run> [--json] [--diff <path>]
kalnor apply <run> [--state <hash>] [--force-conflicts] [--json]
kalnor discard <run> [--json]
kalnor worktree status <run> [--json]
kalnor worktree merge <run> [--commit-dirty] [--keep] [--json]
kalnor worktree discard <run> [--json]
kalnor selftest [--backend claude|codex|<anbieter>|local] [--offline] [--log <file>]
kalnor web [serve] [--port <n>] [--preview-port <n>] [--bind <ip>] [--allow-host <host>]...
kalnor web login
```

`run` prueft zuerst die Vertraulichkeit (Klasse aus `--class` oder der
Konfiguration, fehlende Klasse wird als `subscription` mit Hinweis `nachfragen`
behandelt; die Backends claude und codex haben Klasse `subscription`, deepseek und
kimi verlangen `--class external` und werden ohne diese Option mit Exit 3
abgelehnt, lokal hat Klasse `local` und akzeptiert Auftraege jeder Klasse), schreibt eine `routing_decision` mit fester Wahl aus
`config/routing.started_at.json` (gekennzeichnet als ungemessen; `chosen` ist das
mit `--backend` gewaehlte Backend, `candidates` sind alle Backends) und
startet dann den Lauf. Lease-Owner ist
`cli-<pid>-<starttime>`. Auf stderr erscheinen Lauf-ID und Endzustand, auf
stdout der letzte `assistant_text`. Exit 0 gibt es nur bei `succeeded`. Scheitert ein Lauf mit
bekannter Fehlerklasse (Vertrag 0.20.0), folgt auf `status:` eine Zeile `fehler: <Meldung>` mit
Klasse, Anbieter, Modell, HTTP-Status und, falls bekannt, Wartezeit oder Reset-Zeit (UTC); `status <run>`
zeigt dieselbe Meldung als `Fehler:`, `events` die Klasse als `class=`, Chat und Web (Lauf-Detail,
Feld `failure` mit `message`) ebenso. Ein Kettenschritt, der so scheitert, nennt die Ursache im
Detail des Kettenendes.
`run: <id>` ist die erste Zeile auf stderr; ein Autostart eines gestoppten verwalteten
Servers (`local: verwalteter Server NAME ist gestoppt, wird gestartet …`, danach `bereit nach …`)
folgt als Teil des Laufs. Scheitert er, endet der Lauf `failed` mit Exit 2 und
`detail: llama:<category>`; Abbruch (`kill`, SIGTERM) und `--timeout` greifen auch dabei.
Vertraulichkeit und Profilwerte (Modell, Werkzeuge, Regeln, Session) werden
vor jedem Seiteneffekt geprueft; erst danach entstehen Datenverzeichnis,
Datenbank und `routing_decision`.

`--backend` waehlt `claude` (Standard), `codex`, `agy`, `deepseek`, `kimi` oder
`local`. Bei `--backend agy` waehlt `--agent <name>` optional einen Agenten
aus `agy agents`; `--stream-input` schaltet explizit `--input-format stream-json`
ueber stdin ein (bei fuehrendem `-` oder Prompts ueber 32 KiB automatisch aktiv);
Bildanhaenge werden read-only in die Sandbox eingebunden und
erfordern mindestens `--access read`.
`--target-session SERVER:TARGET --target-minutes N` (1–60 Minuten, mit
`--mcp SERVER --mcp-write SERVER`) erlaubt dem Broker zeitlich begrenzt Aufrufe
auf genau dieses Ziel. Dazu muss im lokalen Katalog unter
`target_bindings.<Server>.<Originalwerkzeug>` der einzige zulässige
Zielparameter stehen. Nur ein einzelner passender Zeichenketten- oder
Ganzzahlwert genügt. Die Großschreibung zählt. Ohne Bindung, bei zusätzlichen
Argumenten oder einem abweichenden Ziel fragt der Broker einzeln nach.
Details stehen in `docs/werkzeugkatalog-spec.md`.
`--egress-proxy` startet einen Host-Allowlist-HTTP-Egress-Proxy fuer `claude`,
`codex` oder `agy` (`HTTP_PROXY`/`HTTPS_PROXY` im Kind; `--egress-allow HOST`
wiederholbar, SSRF-Schutz und Credential-Injection auf `/upstream/<route>/...`).
`--access none|read|write|exec` (Standard `read`) gilt fuer alle Backends
mit derselben Bedeutung (`docs/arbeitskopie-spec.md`, Abschnitt R20); `run`
leitet daraus Werkzeuge, Regeln und Sandbox ab. `--tools`, `--allow`,
`--sandbox` und `--read-sandbox` gibt es nicht mehr. `claude`, `codex` und `agy`
laufen immer in einer bwrap-Huelle mit Projektion (Overlay-Arbeitskopie oder
mit `--worktree` in Git-Repositories bei `write`/`exec` ein isolierter
Git-Worktree auf eigenem Branch `kalnor/<kurz-id>`, optional `--worktree-branch`)
und schreiben nie direkt ins Projekt (`changes`/`apply`/`discard` bzw. `worktree`).
`--access none` mit `--mcp` oder `--skills` ist ein Bedienfehler. Bei codex laufen
Befehle unter einem Rechteprofil (`read` Projekt lesend, `write` und `exec`
schreibend in der Arbeitskopie bzw. im Worktree; `permissions.kalnor.network.enabled=false`
ist standardmaessig auf **allen** Stufen aktiv, einschliesslich `exec`; Befehlsnetz
erfordert ausdruecklich `--allow-command-net` zusammen mit `--backend codex --access exec`;
`CODEX_HOME/auth.json` ist fuer Befehle unlesbar; Websuche immer aus; bei `none` kein
Projekt, alle Werkzeug-Features aus); ohne `--model` waehlt die codex-CLI das Modell. `--resume` nimmt die Thread-ID (die `session_id` aus
`run_started`) und rechnet den Verbrauch gegen den im Ledger gefundenen Stand
der Sitzung in Deltas um (`docs/runner-codex.md`). `--follows <run_id>`
setzt die optionale `parent_run_id` in `task_submitted`. Ein regulärer
Folgeauftrag darf damit keine Ketten-Arbeitskopie übernehmen. Ein direkter
Verweis auf einen solchen Schritt wird abgelehnt. Auch bei entfernteren
Vorgängern bleiben Kettenkopien von der Vererbung ausgeschlossen. `--cwd` wird bei codex
absolut gemacht. Das Programm kommt aus `KALNOR_CODEX_BIN` (Standard `codex`
im `PATH`).

`--backend deepseek|kimi` liest den Schluessel aus `DEEPSEEK_API_KEY` bzw.
`KIMI_API_KEY` aus der Prozessumgebung; fehlt er, endet `run` vor jedem
Seiteneffekt mit Exit 1 und einer klaren Meldung. `--backend local` braucht
keinen Schluessel (Standard `http://kalnor.localhost:11434/v1`, ueberschreibbar per
`KALNOR_LOCAL_BASE_URL`). Der Provider-Adapter
startet die drei Lesewerkzeuge immer in einer Lese-Sandbox ohne Netz
(`docs/provider.md`) und erhaelt `--model` sowie `--max-turns` (Standard
20). `--access none|read|write|exec` (Standard `read`) schaltet bei `none`
alle Werkzeuge ab, bei `write` die Werkzeuge `write_file` und `replace_file` frei;
`exec` schliesst `write` ein und ergaenzt `execute_command`.
Schreiben und Ausfuehren laufen ueber die Overlay-Arbeitskopie der Session,
nicht direkt im Arbeitsordner. `--resume <session>` setzt
eine vom Provider gespeicherte Unterhaltung fort; Anbieter und Modell muessen
zum gespeicherten Verlauf passen. Fuer Integrationstests laesst
sich die Basis-URL
beider Anbieter mit `KALNOR_PROVIDER_BASE_URL` ueberschreiben (nur fuer
Tests, nicht fuer den Produktivbetrieb); die Variable gilt in jedem Build nur mit
Loopback-Adresse, eine fremde Adresse endet mit Bedienfehler (Exit 2), nie mit stillem
Rueckfall auf den Standard; Klasse `external` und Lese-Sandbox bleiben dabei erzwungen.

Die Huelle von claude und codex (immer, ohne eigene Option) startet das CLI ueber
`/usr/bin/bwrap` mit verdecktem `$HOME`: sichtbar bleiben `/usr`, `/etc`, das
Projekt als Overlay-Arbeitskopie an seinem echten Pfad, das Verzeichnis des
Programms und bei codex `CODEX_HOME` bzw. `~/.codex` (schreibbar), bei claude
`~/.claude/.credentials.json` und die Sitzungsablage
`KALNOR_DATA/claude-sessions/<kodierter Pfad>` (in der Huelle als
`~/.claude/projects`). Das Netz der CLI ist offen. `--cwd` darf nicht `/` oder
`$HOME` sein. Das Kalnor-Datenverzeichnis und die Pfade aus
`KALNOR_READ_FORBIDDEN` (absolut, durch `:` getrennt) bleiben unsichtbar; ein
Konflikt mit einem eingeblendeten Pfad ergibt Exit 2. Fehlt `/usr/bin/bwrap`,
sind alle Stufen ausser `none` gesperrt. Bei `--access exec` laeuft claudes
Bash nur in claudes eigener Befehls-Sandbox (`--settings`), Befehle ohne Netz.

`status` listet ohne Argument alle Laeufe neueste zuerst (Lauf-ID, Zustand,
Start, Lease-Owner, Supervisor-PID falls bekannt). Mit Lauf zeigt es Zustand,
Start, Lease, die Uebergaenge und die Kettenpruefung. `status`, `events` und
`report` oeffnen die Datenbank nur lesend und legen nichts an; fehlt die
Datenbank, erscheint eine klare Meldung.

`events` gibt die Ereignisse eines Laufs als knappe Zeilen oder mit `--json`
als JSON-Zeilen aus.

`kill` signalisiert dem Supervisor per SIGTERM (PID aus der PID-Datei,
zuerst pidfd oeffnen, dann die Startzeit ueber `/proc/<pid>/stat` pruefen und
ueber genau diesen pidfd signalisieren). Der Lauf endet als `killed` und
damit im Zustand `cancelled`.

`recover` laeuft fuer alle PID-Dateien `runner::recover`; ist der Supervisor
tot, wird der Lauf ueber `lebenszyklus` mit genau einem `orphaned` auf
`unknown` gesetzt; das gilt auch, wenn die cgroup bereits verschwunden ist.
Die PID-Datei wird erst nach dem erfolgreichen Ledger-Schritt geloescht.
`--wait` wartet, bis keine Ueberlebenden mehr da sind. `--run <run>`
beschraenkt das Aufraeumen auf genau diese Lauf-ID. Ein zweiter Aufruf
aendert nichts. Nicht aufgeloeste Zustaende (Ueberlebende, Rest, unbekannter
Supervisor oder abgelaufene Wartefrist) ergeben Exit 1.

`resolve` loest einen Lauf im Zustand `unknown` in einen Zielzustand
(`cancelled-by-operator`, `tombstoned` oder `superseded`) mit Grund auf.

`report` baut einen Bericht aus der Projektion: Tokens je Art, die beiden
Kostenspalten, Anzahl unbekannter Werte je Feld und verworfene Duplikate.

`report --by-model` zeigt je Backend und Modell Tokens, Anfragen, Läufe,
Kosten und Tokens/s. `--period` filtert nach dem Zeitpunkt des Verbrauchs:
`today`, `week` (ab Montag), `month` oder `all` (Standard). Kalendergrenzen
gelten in UTC. `--from`/`--to` und `--period` schließen sich aus.

`report --by system|model|month` wählt die Gruppierung (`--by-model` bleibt
als Alias für `--by model`, ohne Angabe gilt `model`; beide zusammen sind
ein Bedienfehler). `--by system` fasst je System (Backend) Kalnor-Läufe,
Live-Index und Archive zusammen. `--by month` zeigt eine Zeile je UTC-Monat
mit Tokens neu je System, Summe, Cache gelesen und berechneten Kosten;
`--period` begrenzt die Monate. Unter den Tabellen stehen Zeilen „Daten
seit“ je Quelle (Kalnor-Ledger, Claude Code live, Codex live, je Archiv-
Maschine) mit frühestem und spätestem Tag. `--json` liefert zusätzlich zu
`by_model` und `by_backend` die Felder `by_month`, `by_machine` und `coverage`.

`usage check FILE` prüft eine Archivdatei mit denselben Formatgrenzen
wie der Import. Die Ausgabe nennt nur die Anzahl der Quellzeilen und
Tagesaggregate und im JSON-Format zusätzlich den Zeitraum. JSON kennzeichnet
den Umfang ausdrücklich mit `scope: "archive_file"` und
`live_comparison_performed: false`. Die Prüfung erstellt keinen Index und
liefert keine Gesamtsumme aus Live- und Archivdaten.

Unter Windows öffnet `usage check` nur reguläre Dateien auf festen, lokalen
NTFS-Laufwerken. Reparse Points, Hardlinks und gleichzeitig beschreibbare
Dateien werden abgewiesen. `usage import`, `usage archive` und `usage forget`
bleiben gesperrt, bis der persistente Verbrauchsindex samt SQLite-
Begleitdateien unter Windows abgesichert ist.

`usage` verwaltet das Verbrauchsarchiv: die Altdaten des früheren Python-
Dashboards (Archivdatei `format_version` 2, minutengenaue Zeilen für `claude`,
`codex`, `kimi`), übernommene `ledger.sqlite`-Bestände sowie den optionalen
Multi-Machine-Abgleich (`usage_sync`). `usage import FILE` prüft die Datei an der Vertrauensgrenze
(`format_version` 2, `spalten` exakt, Zahlen ganzzahlig 0 bis unter 10^12, `ts`
als `JJJJ-MM-TTThh:mm` in UTC, `agent` aus der Positivliste, `model` höchstens
200 Zeichen, höchstens 1.000.000 Zeilen und 64 MiB, `maschine` nach
`^[a-z0-9][a-z0-9._-]{0,63}$`) und schreibt Zähler je (Maschine, Agent, UTC-Tag,
Modell) in die Tabelle `archive_rows` des Index `extern-usage.sqlite`. Projekt,
Branch und Effort werden verworfen. Ein erneuter Import ersetzt in einer
Transaktion genau die Zeilen dieser Maschine und zählt nie doppelt.
`input` der Datei ist die ungecachte Eingabe (`inp`), `cache_read` und
`cache_write` stehen daneben, `messages` sind die Anfragen. `usage archive`
listet die Maschinen mit Zeitraum, Zeilen und Importzeit; `usage forget`
entfernt nur die Archivzeilen einer Maschine und verlangt `--yes`. Im Bericht
erscheinen Archivzeilen als Herkunft `external` mit `source` `archive` und
`machine` (Kosten als API-Gegenwert, Sitzungen unbekannt). Auf der Maschine,
deren Hostname dem `host` der Datei entspricht, zählen Claude und Codex nur für
Tage vor dem ersten Tag der Live-Quelle (`claude_code`, `codex_cli`) im Index;
Kimi und fremde Maschinen zählen vollständig. `usage sync` exportiert bei
konfiguriertem `usage_sync` in `sources.json` (oder `--path`) die eigene
Maschine nach `<path>/<machine_id>/<YYYY-MM>.jsonl`, importiert fremde
Maschinen ins Archiv und führt optional `git_sync` aus; `usage import-ledger`
übernimmt Anfragen aus einer vorhandenen `ledger.sqlite` unter `--machine`.

`quota` fragt Guthaben und Kontingente aller fünf Backends ab. Der gemeinsame
Kern hält Ergebnisse 60 Sekunden im Prozessspeicher; `--refresh` umgeht
diesen Cache. Ein neuer CLI-Prozess fragt damit erneut ab. Jede tatsächliche
Abfrage protokolliert `quota_observed` im Ledger. Schlüssel kommen nur aus
der Prozessumgebung. Unbekannte Werte bleiben als solche sichtbar.

`backup` sichert vorhandene `ledger.sqlite` und `extern-usage.sqlite` mit
SQLite `VACUUM INTO`. Ein Lauf bereitet alle Dateien in einem privaten
Verzeichnis vor (Ordner `0700`, Dateien `0600`). Erst nach Integritätsprüfung,
Prüfsummen und Manifest wird der komplette Stand atomar als
`KALNOR_DATA/backups/YYYY-MM-DD/` sichtbar. Ein vorhandener Tagesstand darf
nur durch eine vollständige Sicherung derselben Quelle ersetzt werden.
Unterstützt das Dateisystem den atomaren Verzeichniswechsel nicht, bricht
der Befehl ab. Das bestehende Tagesbackup bleibt dabei erhalten.

`--keep` behält standardmäßig die letzten sieben eigenen Tagesstände.
`--keep 0` schaltet die Bereinigung ab. Fremde Datumsordner, Verzeichnisse
mit zusätzlichen Dateien und ältere Sicherungen mit im neuen Stand fehlenden
Datenbanken oder Ledger-Tabellen bleiben bestehen. `--verify` vergleicht
Dateiliste, Größe und SHA-256 mit dem Manifest und `SHA256SUMS`. Eine Kopie
im privaten Temp-Ordner muss `PRAGMA integrity_check` bestehen und dieselben
Tabellenstände aufweisen. `--json` liefert eine einzelne JSON-Zeile.

`schedule add`, `schedule remove` und `schedule run-due` sperren gemeinsam
den Zeitplan vom Einlesen bis zum Speichern. Bei belegter Sperre schlägt
der konkurrierende Aufruf fehl und kann danach wiederholt werden.

`schedule add --budget-equiv-usd` setzt den API-Gegenwert pro Lauf
(Standard 1,00 USD). Vor dem Start vergleicht Kalnor die Schätzung des
Router-Profils für die Umsetzung mit dem Budget. Ein fehlender Preis, ein
unbekanntes Modell oder eine zu hohe Schätzung verhindern den Start.
Lokale Modelle haben den Gegenwert null. Provider prüfen das Restbudget
vor weiteren Anfragen. Bei Abo-CLIs überwacht Kalnor den gemeldeten
Verbrauch alle 250 ms. Unbekannter oder überhöhter Endverbrauch lässt
den Job fehlschlagen. Laufende Anfragen und verzögerte Meldungen können
die Schwelle überschreiten.

Unter Windows ist `backup --verify` für vorhandene, eigenständige SQLite-
Sicherungen auf festen lokalen NTFS-Laufwerken verfügbar. Den Ordner wählt
`--backup-dir` oder der jüngste Tagesordner unter `--backup-root` bzw.
`KALNOR_DATA/backups`. Die Prüfung lädt dieselben Bytes, die gehasht werden,
in eine schreibgeschützte In-Memory-Datenbank. Sie prüft Manifest,
Prüfsummen, Integrität und Tabellenzähler ohne Restore-Datei oder
SQLite-Begleitdateien. Die Grenzen sind 64 KiB je Metadatendatei, 256 MiB
je Datenbank und 4.096 Einträge bei der Tagesordnersuche. Reparse Points,
Hardlinks und konkurrierende Schreiber am gelesenen Objekt werden abgewiesen.
Erstellung und Retention von Backups erfordern weiterhin den Linux-Build.

`wissen` verwaltet und durchsucht die Wissensquelle
nativ ueber die Freigaben in `KALNOR_CONFIG/sources.json` (Standard
`~/.config/kalnor/sources.json`): `index` generiert `INDEX.md` deterministisch
aus dem Frontmatter, `check` prueft Schema, Wiki-Links, `stale_after`,
offene `KONFLIKT`-Bloecke, Geheimnisse und UTF-8-BOM (Exit 1 bei Befunden),
`search` liefert geordnete Treffer mit durch den Geheimnisfilter geschwaerzten
Fundausschnitten, und `read` liest eine einzelne Notiz ohne Symlink-Folge.

Unter Windows schreibt `wissen index` in explizit schreibfreigegebene
Wurzeln auf festem lokalem NTFS. Die Quellenfreigabe und die Zielpfadkette
werden anhand ihrer ACLs geprüft. Zielordner und vorhandene Indizes
benötigen private ACLs. Getrennte Scopes benötigen getrennte Wurzeln. Ein
gemeinsamer Legacy-Index benötigt alle drei Schreibfreigaben für dieselbe
Wurzel. Je Lauf sind bis zu 5.000 Notizen mit höchstens 1 MiB je Datei,
32 MiB verarbeitetem Text insgesamt und 4 MiB je Index möglich. Kalnor
bereitet alle Indizes vor und legt fehlende Dateien atomar an. Bytegleiche
Indizes gelten als aktuell. Abweichende vorhandene Dateien führen zu einem
Fehler. Für ihre automatische Aktualisierung fehlt die atomare bedingte
Ersetzung der geprüften Datei. Ein späterer Schreibfehler kann bereits
angelegte Indizes bestehen lassen.

### Knowledge Search, Compact Index, Hooks, `daily_dir`, and Drift Check

All new `kalnor knowledge` features are strictly opt-in, backwards-compatible,
and non-destructive:

- **SQLite FTS5 search (`kalnor knowledge search`):** Uses a derived,
  rebuildable cache at `$KALNOR_DATA/knowledge.sqlite` (mode `0600` on Unix,
  outside every vault). Supports diacritic-insensitive matching
  (`unicode61 remove_diacritics 2`), BM25 ranking (`title > tags > headings >
  body`), `active`-before-`draft` prioritization, `--scope`, `--status`,
  `--include-archive` (archive directories and `status: deprecated` excluded by
  default), `--limit`, `--json`, and secret-redacted section snippets with
  heading and line range. Incremental updates track `(mtime_ns, sha256)` and
  prune deleted notes.
- **Compact index (`kalnor knowledge index --compact`):** Opt-in mode for large
  vaults. Filters live notes by configurable `compact_types` in `sources.json`
  (default: `["area", "bereich", "project", "projekt"]`) or `compact: true` in
  frontmatter, and points readers to `kalnor knowledge search`. Standard
  `kalnor knowledge index` remains unchanged.
- **Portable hook installer (`kalnor knowledge install-hook`):** Installs a
  portable POSIX `sh` `.git/hooks/pre-commit` hook (`# kalnor-managed-hook`)
  that fails closed if `kalnor` is missing or `kalnor knowledge check` exits
  non-zero. Refuses to overwrite unmanaged hooks unless `--force` is passed.
  Use `--print-ci github` or `--print-ci gitea` to print a CI workflow template
  without modifying the repository.
- **Optional `daily_dir` in `sources.json`:** Redirects new `kalnor hook flush`
  daily files to an external absolute directory (e.g.
  `~/.local/state/kalnor/daily`). Existing `daily/` files inside a vault are
  never migrated, modified, or deleted.
- **Read-only drift check (`kalnor knowledge drift-check [--stale-days 14] [--scope ...] [--json]`):**
  Never writes to the vault or Git. Lists notes with `stale_after <= today + N`,
  open drafts, open conflict blocks, and optional `tracks:` mismatches (e.g.
  `repo:example-app@1.0.0`, `compose:infra`, `file:example-app:README.md`)
  against local checkouts mapped in `sources.json:tracks_repos`. Vaults without
  `tracks:` report `0` tracked drift findings.
- **Optional local embeddings (`sources.json:embeddings`):** Strictly opt-in
  and validated to accept only loopback hosts (`127.0.0.1`, `localhost`,
  `[::1]`). Private notes are never sent to external embedding endpoints.

`hook` fuehrt die Agenten-Hooks nativ ueber JSON auf stdin aus: `session-start`
liefert den SessionStart-Kontext (Notizzahl in `kalnor-wissen`, Profil aus
`KALNOR_CONFIG/profile`, `INDEX.md`-Einstieg), `secrets-guard` und
`archive-guard` pruefen PreToolUse-Befehle (Exit 2 bei Blockierung), `flush`
loest die Wissens-Extraktion am Sitzungsende abgekoppelt im Hintergrund aus,
und `agy-adapter` uebersetzt Antigravity-Events (`SessionStart`, `PreToolUse`,
`Stop`). State-Dateien liegen unter `KALNOR_DATA/hooks/`.

Unter Windows liefert `kalnor hook session-start` eine Themenkarte der
freigegebenen Wissensscopes. Bei Teilfreigabe verweist der Kontext auf
`kalnor wissen search` und `kalnor wissen read`. Ein lokaler Indexpfad
erscheint bei vollständiger Freigabe und sicher geöffneter Indexdatei.

`kalnor hook pre-tool-use` blockiert unter Windows jeden Aufruf mit Exit 2.
Der Befehl liest das Payload nicht und führt keine Datei- oder Git-Operation aus.
Die Windows-Registrierung bindet diesen Befehl nicht ein. Erfolgreiche CLI-Hilfe
belegt keine Guard-Verfügbarkeit.
Für eine Freigabe fehlen die Zuordnung der Client-Tools und die Auswertung
ihrer Shell-Syntax, eine vertrauenswürdige, begrenzte Git-Messung des
tatsächlichen Staging- oder Commit-Umfangs sowie sichere Archivpfad-Prüfungen
über Windows-Pfadaliase, Reparse Points und noch nicht existierende Ziele hinweg.

Ein belegbar eingebautes Lesewerkzeug könnte ausschließlich die beiden
Änderungsguards passieren lassen. Die Dateizugriffsregeln und die
Sandbox des Clients müssen danach weiter entscheiden. Ein bloßer Name wie
`Read` im JSON liefert dafür keinen plattform- und clientübergreifenden
Nachweis. Shell-Befehle fallen auch dann aus diesem Teilumfang, wenn ihr
Name auf einen Lesezugriff hindeutet.

Kleinster nächster Prüfschritt ist ein einzelner Client mit festgehaltener
Version und isoliertem Profil. Testfälle müssen einen eingebauten Leseaufruf,
einen Schreibaufruf, ein unbekanntes Werkzeug und ein ungültiges Ereignis
enthalten. Der Adapter braucht einen begrenzten, strikten Decoder und
muss bei unbekannter Tool-ID, fehlenden oder doppelten Feldern und
ungültigem Payload verweigern. Der Client-Test muss zeigen, dass selbst
ein von den Änderungsguards durchgelassener Leseaufruf an der normalen
Dateizugriffspolitik scheitert, wenn der Client den Zielpfad sperrt.
Startfehler, Prozessabbruch und Timeout müssen ebenfalls geprüft werden.
Bei agy erfordert eine Verweigerung eine JSON-Entscheidung auf stdout mit
Exit 0. Ein Fehlercode allein lässt den Hook dort wirkungslos.
[Claude Code Hooks](https://code.claude.com/docs/en/hooks#pretooluse)
[Antigravity Plugin-Hooks](https://antigravity.google/docs/build-plugins/#lifecycle-hooks)

Vor der Registrierung folgen separat synthetische Nachweise für den
Archivmarker und die Windows-Pfadidentität, einschließlich Pfadwechseln
zwischen Prüfung und Ausführung, sowie für die begrenzte Git-Messung mit
fest identifiziertem Binary und unverändertem Index und Arbeitsbaum.

Der native Windows-Build bietet noch keinen `SessionEnd`-/Flush-Hook.
Die Übergangsregistrierungen für `SessionEnd` und `PreCompact` verwenden
weiterhin den Python-Hook. Ein isolierter Windows-Test des Übergangs
mit synthetischem Transkript und lokalem Backend-Ersatz hat den
abgekoppelten Worker, den Offset-Rollback bei Backend-Fehler, den
erneuten Versuch und die Deduplizierung konkurrierender Ereignisse
bestätigt. Eine schreibgeschützte Quelle blieb unverändert. Dieser Test
erfasst die Ausführung des Hooks durch die Clients nicht.

Die native Portierung braucht drei zusammenhängende Nachweise.

1. Erst im Desktop-Profil mit ausdrücklich schreibbarem privatem Scope
   ein Transkript aus dem erwarteten Client-Verzeichnis öffnen. Das
   Transkript über ein festgehaltenes Windows-Handle und anhand der
   Dateiidentität lesen. Eingabe in Bytes und Zeilen begrenzen und nur
   vollständige Nachrichten verarbeiten. Die Sitzungs-ID als opaken
   Schlüssel verwenden. Eventfelder gehören weder in Pfade noch
   ungefiltert in Logs oder Markdown.
2. Offset und Tagesnotiz unter gesicherten Verzeichnishandles schreiben.
   Parallele Ereignisse derselben Sitzung müssen dedupliziert werden.
   Bei einer Rotation des Transkripts, einem Worker-Abbruch oder einem
   Neustart zwischen Reservierung und Append darf ein alter Worker
   keinen neueren Offset zurücksetzen oder Text verlieren. Ziel- und
   Zustandsdateien sollen sich ohne Reparse-Wechsel und ohne
   Überschreiben konkurrierender Änderungen aktualisieren lassen.
3. Den Worker so starten, dass er das Ende des Client-Prozesses
   überlebt und keine Client-Pipes erbt. Der separate Backend-Prozess
   braucht ein fest identifiziertes Programm, begrenzte Ein- und
   Ausgaben und einen zeitlich begrenzten Job. Der vorhandene
   Windows-Prozesshelfer wartet synchron auf seinen Job und deckt
   damit die Lebensdauer des abgekoppelten Workers nicht ab.

Der erste Ende-zu-Ende-Test für den nativen Port soll mit einem
lokalen Backend-Ersatz gleichzeitig `SessionEnd` und `PreCompact`
auslösen und einen Worker-Abbruch zwischen Reservierung und
Append erzwingen. Die Registrierung setzt danach den Nachweis des
tatsächlichen Windows-Client-Lifecycles voraus.

`changes <run>` loest die Lauf-ID auf die Unterhaltung auf und zeigt die
Aenderungen der Arbeitskopie; ohne Arbeitskopie endet der Befehl mit Exit 1.
Mit `--diff <path>` erscheint nur der Zeilendiff. `--json` liefert dieselbe
Form wie die Web-Route, inklusive `{working_copy: false}` ohne Arbeitskopie.

`changes --json` liefert zusätzlich `state_hash` (SHA-256 über die sortierten
Einträge mit Pfad, Art, Typ, Größe und Rechten) und `permissions` je Eintrag
(`null` oder `{old, new}` als Oktaltext; bei neuen ausführbaren Dateien
`old: null`). Diff-Ausgaben nennen ebenfalls `permissions`.
`apply --state <hash>` prüft diesen Stand unter der Sperre; bei
Abweichung endet es ohne Änderung mit Exit 6. Ohne `--state` bleibt der
CLI-Aufruf möglich.

`apply <run>` wendet alle uebernehmbaren Eintraege der Arbeitskopie an
und haengt `changes_applied` an den letzten Lauf der Unterhaltung. Ohne
`--force-conflicts` bricht der Befehl bei unbestätigten Konflikten mit Exit 4
und der Konfliktliste ab; laeuft gerade ein Lauf der Unterhaltung, Exit 5.
`--json` gibt den Bericht `{new, changed, deleted, bytes,
skipped_blocked, skipped_ignored, conflicts_overridden,
target_display}` aus; bei Konflikten `{conflicts: [<path>, ...]}`.

`discard <run>` legt `oben` und `arbeit` der Arbeitskopie leer neu an und
haengt `changes_discarded` an den letzten Lauf der Unterhaltung. `--json`
gibt `{discarded: <anzahl>}` aus; bei laufendem Lauf Exit 5.

`worktree` verwaltet isolierte Git-Worktrees und Aufgaben-Branches, die mit
`kalnor run --worktree [--worktree-branch BRANCH]` (fuer `claude`, `codex`
und `agy` in Git-Repositories bei `--access write|exec`; Standard-Branch
`kalnor/<kurz-id>`, Ablage unter `KALNOR_DATA/git-worktrees/<id>/` mit
`meta.json`, `baum/`, `bwrap-gitfile` und `flock`-Sperre) angelegt wurden.
Folgeauftraege mit `--resume`/`--follows` arbeiten im selben Worktree weiter.
`worktree status <run> [--json]` zeigt Branch, Basis-Branch, Commits voraus und
offene Aenderungen (Exit 2, wenn kein Git-Worktree vorliegt).
`worktree merge <run> [--commit-dirty] [--keep] [--json]` uebernimmt den
Aufgaben-Branch ins Basis-Repository und raeumt Worktree sowie Branch auf
(`--commit-dirty` committet offene Aenderungen vorab, `--keep` behaelt
Worktree und Branch nach dem Merge. Ignorierte Dateien werden nie automatisch
committet. Liegen solche Dateien im Worktree, bleibt er nach dem Merge
erhalten (`cleaned_up: false`). Exit 4 bei Konflikt oder uncommitteten
Aenderungen, Exit 5 bei laufendem Lauf). `worktree discard <run> [--json]`
entfernt Worktree und Aufgaben-Branch (Exit 5 bei laufendem Lauf).

`files <run> [--json]` listet die Ergebnisse der Unterhaltung: alle Dateien,
die sie angelegt oder geaendert hat, mit relativem und absolutem Pfad, Groesse,
Art (`new`/`changed`/`deleted`) und Zustand (`open` in der Arbeitskopie,
`applied`, `discarded`, `unknown` = beruehrt ohne Ereignis dazu) sowie
`in_project` (liegt jetzt im Projektordner) und `downloadable`. Quellen:
offene Aenderungen der Arbeitskopie, `changes_applied`/`changes_discarded` mit
Dateiliste (ab contract 0.17.0; bei aelteren Ereignissen gelten die davor
beruehrten Dateien als uebernommen bzw. verworfen), Werkzeugaufrufe
`write_file`/`replace_file` (auch `datei_schreiben`/`datei_ersetzen`), claude
`Write`/`Edit`/`MultiEdit`/`NotebookEdit` und codex `file_change`. Mit
Lesezugriff (`--access read`) entstehen keine Dateien; der Code steht dann in
der Antwort. `export <run>` schreibt mit `--zip OUT.zip` alle lesbaren
Ergebnisdateien als ZIP (Methode stored, hoechstens 200 MiB), mit `--file PATH
--to FILE` eine einzelne (hoechstens 50 MiB), mit `--answer OUT.md` die
Antwort des Laufs als Markdown und mit `--code-blocks DIR` jeden Codeblock der
Antwort als Datei (Name aus Infozeile, Text davor oder Sprach-Tag).
Gelesen wird nur, was `files` nennt, deskriptorbasiert und ohne Symlinks.
`open <run>` oeffnet den Projektordner per `xdg-open` (eigener Prozess, ohne
Shell).

`ui-check [--root <DIR>] [--profile <FILE>] [--preset tool-dense|business-clean|game-diegetic] [--url <LOOPBACK_URL>] [--screenshots <DIR>] [--copy-dump <FILE>] [--no-browser] [--native-test] [--json]`
prueft UI-Konsistenz, Design-Tokens, AI-Slop und Entwickler-Jargon in
UI-Texten (`docs/ui-check.md`). Exit `0` ohne Fehler, Exit `1` bei Befunden der
Schwere `error`, Exit `2` bei Bedien-/Schemafehler (oder nicht-lokaler URL).

`standards show [--cwd <DIR>] [--json]`, `standards help [--json]` und
`standards check [--root <DIR>] [--commits <N>] [--json]` zeigen, erklären und
prüfen konfigurierbare Entwicklungsstandards (`~/.config/kalnor/standards.v1.json`,
optional `.kalnor/standards.json`): Clean Code, Conventional Commits,
SemVer/CalVer, Changelog, Branch-Modell, Security-Baseline, Tests, ADRs und
UI-Default-Preset/-Anrede (`schemas/standards.schema.json`). Exit `0` ohne Fehler,
`standards check` liefert Exit `1` bei Befunden der Schwere `error`, Exit `2` bei
Bedien-/Schemafehler.

`selftest` faehrt die Abnahme-Pruefpunkte von Phase 1a (mit `--backend
codex` dieselben Pruefpunkte mit codex statt claude, mit `--backend
deepseek|kimi|local` der Provider-Pfad mit `read_file` statt Read) in einem eigenen, frischen
Datenordner unter `KALNOR_DATA` (`selftest-<zeitstempel>`); die
normalen Daten bleiben unberuehrt. Schritt A startet einen kurzen Lauf mit
Werkzeug Read und prueft Zustand `succeeded`, Kette, Ereignisreihenfolge,
Werkzeug-Runde, usage, genau ein `run_finished`, Bericht und Restfreiheit;
die Diagnose aus `run_finished.detail` wird angezeigt. Schritt B startet
sich selbst als Kindprozess `kalnor run`, toetet ihn nach Erreichen von
`running` per SIGKILL und prueft den Waisenfall: claude lebt weiter,
`recover --wait` raeumt auf, der Lauf steht auf `unknown` mit genau einem
`orphaned`, ein zweites `recover` aendert nichts und `resolve tombstoned`
schliesst ab. `--offline` nutzt statt echtem claude das `fakeclaude`-Binary
(bei codex `fakecodex`, bei deepseek/kimi/local den `fakeanbieter`-HTTP-Server)
neben dem kalnor-Binary (Tests bauen es bei Bedarf selbst) und kostet
nichts. Bei deepseek/kimi/local verlangt Schritt B mehrere Werkzeugrunden; endet
der Lauf vor dem Kill, meldet der Pruefpunkt das ehrlich als nicht
durchführbar statt bestanden. Auf stdout erscheint je Pruefpunkt eine Zeile mit `✓` oder `✗` und
einem Satz Erklaerung, am Ende die Gesamtzeile `Abnahme 1a: bestanden` oder
`Abnahme 1a: nicht bestanden (n Punkte)` (bei codex `Selbsttest codex:
bestanden` bzw. `Selbsttest codex: nicht bestanden (n Punkte)`); Exit 0 nur bei bestanden. Das
Markdown-Protokoll (Zeitpunkt, Version/Commit, Pruefpunkte, Lauf-IDs,
Diagnose) liegt standardmaessig im Selbsttest-Datenordner; `--log`
setzt einen anderen Pfad. Nach dem Lauf werden das temporaere
Arbeitsverzeichnis und die zugehoerige claude-Sitzung unter
`~/.claude/projects` entfernt, der Datenordner bleibt als Beleg. Codex-
Sitzungen unter `~/.codex` bleiben bestehen. Provider-Selbsttests brauchen
eine echte API und eine nutzbare cgroup/bwrap-Umgebung; mit `--offline`
laufen sie gegen den Fake-Anbieter.

`web` startet die lokale Arbeitsflaeche (R13) aus `docs/architektur.md`,
Abschnitt „Arbeitsflaeche (Web)“. Der Server bindet standardmaessig an
`127.0.0.1` (optional `--bind <LAN-oder-Tailscale-IP>` mit `--allow-host <host>`
fuer unverschluesseltes HTTP ueber verschluesselte Overlays wie Tailscale oder
SSH-Portweiterleitung; oeffentliche IPs werden abgewiesen); Standardport ist `8741`, mit `--port 0` waehlt das System
einen freien Port. Der Vorschau-Listener laeuft standardmaessig auf dem
Hauptport plus 1 (bei Hauptport 0 ebenfalls auf einem freien Port) und kann
mit `--preview-port <n>` gesetzt werden, `0` waehlt frei. Beim Start
entsteht ein zufaelliges 32-Byte-Token in
`KALNOR_DATA/web/token` (Rechte 0600, 2 Minuten gültig) und die einmalige Anmelde-Adresse
wird auf stdout ausgegeben. Das Token ist nach der ersten erfolgreichen
Anmeldung verbraucht; bei Ablauf oder beim Beenden (SIGINT oder SIGTERM) wird die Datei
ebenfalls geloescht. Der tatsaechliche Port steht waehrend des Serverlaufs in
`KALNOR_DATA/web/port` (Rechte 0600) und wird beim Beenden geloescht.
`kalnor web login` erzeugt fuer einen laufenden Server ein neues
Einmal-Token und gibt die Anmelde-Adresse aus; `kalnor web open [--app]`
erzeugt dasselbe Einmal-Token ohne stdout-Ausgabe und oeffnet die
Arbeitsflaeche direkt im Browser (mit `--app` im App-Fenster). Laeuft kein Server, endet der
Befehl mit Exit 1. Details zu Anmeldung,
Abmeldung, Sicherheitsmodell, API und Grenzen stehen in `docs/web.md`.

### chat

`kalnor chat` (und `kalnor` ohne Argumente) öffnet im interaktiven Terminal
die Unterhaltung mit Projekt und Git-Branch im Kopf. Die Warteliste steht
ab 110 Spalten rechts vom Verlauf, bei geringerer Breite über der Eingabe.
Während eine Antwort entsteht oder ein Werkzeug arbeitet, kannst du den
nächsten Auftrag schreiben. Enter stellt ihn ans Ende der Warteliste. Nach
Erfolg des laufenden Auftrags startet der erste wartende Auftrag. Es können
zehn Aufträge gleichzeitig warten. Ist die Liste voll, bleibt deine Eingabe
editierbar. Ein Entwurf, den du beim Laufende noch bearbeitest, bleibt mit
seinen Bildanhängen am Prompt. Mit `/queue` kannst du auch vor dem ersten
Start mehrere Aufträge sammeln. Eine Leerzeile startet die Serie.
Unter der Eingabe
stehen Zustand, Zugriff, Backend, Modell und Version. Meldet der letzte Claude- oder
Codex-Lauf ein gültiges Wochenkontingent, erscheint auch der Wochenrest.
Die letzte Zeile zeigt die Tastenhilfe. Jede Auftragseingabe startet einen
`kalnor run`, jede Folgeeingabe einen Folgeauftrag mit `--resume` und `--follows` (`parent_run_id`), also dieselbe Unterhaltungwie in der Arbeitsfläche. Antwort und Werkzeugzeilen erscheinen live,
darunter eine Fußzeile mit Neu, Cache, Tokens/s und Dauer. Strg+C bricht den
laufenden Auftrag ab, ein zweites Strg+C oder Strg+D beendet die Sitzung.
`--resume <run>` setzt eine Unterhaltung fort, `--continue` die letzte im
Arbeitsordner. Slash-Befehle: `/model [id]`, `/backend [name]`,
`/access read|write|exec`, `/reasoning [Stufe|off]`, `/changes`,`/apply`, `/discard`, `/cost`, `/status`, `/new`, `/runs`, `/help`, `/exit`. `/mcp [NAMEN|none|write
NAMEN]` und `/skills [all|none|NAMEN]` wählen MCP-Server und Skills für die folgenden
Aufträge (ohne Argument: Liste mit Einstufung und Auswahl); Freigaben für schreibende
Werkzeuge fragt der Chat inline (`[j/N]`, ohne Terminal: abgelehnt). Eingabe: Zeilenende `\` oder
Alt+Enter für mehrere Zeilen, Verlauf in `<Datenordner>/chat-history.txt`
(0600), `@pfad` hängt Datei oder Ordner an (nur im Arbeitsordner, 256 KiB je
Datei, 1 MiB gesamt).

`/runs` zeigt gespeicherte Läufe, die neuesten zuerst. Archivierte Läufe
bleiben verfügbar. Wähle im Terminal eine Nummer oder verwende
`/runs <Lauf-ID>`. Der Chat zeigt die gespeicherten Nachrichten und setzt
den gewählten Gesprächszweig mit dem nächsten Auftrag fort. Papierkorb und
endgültig gelöschte Gespräche bleiben ausgeblendet. Eine mit `--access` oder
`/access` gewählte Zugriffsstufe gilt beim Öffnen weiterhin.

`/reasoning` (auch `/effort`) zeigt die aktuelle Einstellung und die verfügbaren
Stufen für Backend und Modell. Mit `/reasoning medium` gilt die Stufe für die
folgenden Aufträge, mit `/reasoning off` gilt wieder der Standard. Beim Start
setzt `kalnor chat --backend codex --model gpt-6.2-sol --effort medium` dieselbe
Einstellung.

Bei der Eingabe eines Slash-Befehls erscheint eine Vorschau der passenden
Befehle. `/s` zeigt etwa `/skills` und `/status`. Tab ergänzt einen
eindeutigen Treffer oder öffnet die Trefferliste. Bei bekannten Argumenten
wie `/access r` bietet der Editor passende Werte an. Farben lassen sich
mit `NO_COLOR=1` abschalten. Der Akzent der Statusleiste übernimmt die
gemeinsame Palette aus `<Datenordner>/appearance.json`; ohne Auswahl gilt
der neutrale Kalnor-Standard.
Bilder im Arbeitsordner hängen über `@bild.png` oder
`@"Bild mit Leerzeichen.png"` am Auftrag. **Strg+V** fügt ein kopiertes PNG
als nummerierte Marke wie `[Bild #1]` am Cursor ein. Du kannst direkt
weiterschreiben. Enter sendet den Entwurf. Löschen der Marke entfernt das
Bild. Am ruhenden Prompt verwirft Strg+C den Entwurf. `/image` hängt ein kopiertes PNG
aus der Linux-Zwischenablage an den nächsten Auftrag. Enter sendet das Bild
auch bei leerer Eingabe. Die Zwischenablage funktioniert unter Wayland mit
`wl-paste` und unter X11 mit `xclip`. Das Modell muss Bildanhänge unterstützen.
Für einzelne Läufe gibt es `kalnor run --image DATEI`. Relative Bildpfade
beziehen sich auf `--cwd`. Erlaubt sind bis zu zehn PNG-, JPEG-, WebP- oder
GIF-Dateien mit je höchstens 5 MiB.

`/queue` fragt die Folgeaufträge einzeln ab. Enter bei leerer Eingabe
startet die gesammelte Liste. Alternativ können die Aufträge direkt unter
`/queue` stehen, jeweils auf einer neuen Zeile mit Alt+Enter. Der Chat
arbeitet bis zu zehn Aufträge in Reihenfolge ab und stoppt bei einem
Fehler oder Abbruch.
Token-Streaming (R23, `docs/provider.md`): deepseek, kimi und Registry-Einträge mit
`dialect.stream: true` holen die Antwort als Strom, `local` und eigene Einträge nur mit
`--stream`. In `chat` erscheint der Antworttext dann während der Erzeugung (`--stream=auto`, Standard:
nur wenn stdout ein Terminal ist; ohne Terminal bleibt es bei vollständigen Antworten je
Modellanfrage, damit Skripte keine halben Antworten sehen; `always` zeigt auch dort Deltas und
lässt local streamen; `never` schaltet Strom und Delta-Anzeige ab). `run --stream=on|off|auto`
und `KALNOR_STREAM=0|1` steuern den Transport (Flag vor Umgebung vor Voreinstellung des
Anbieters). Kettenschritte streamen nicht (Abweichung von E7: ein Abbruch nach dem ersten
Token wäre nicht wiederholbar, und `usage` unknown stoppte Ketten mit Budget). Der
Abbruch (Strg+C, `kalnor kill`, `chain cancel`) wirkt auch mitten im Strom sofort.

Ist stdin kein Terminal, liest `chat` die Aufträge zeilenweise von stdin und
schreibt nur die Antworten nach stdout (Werkzeugzeilen und Fußzeile nach
stderr); eine Zeile ist ein einzelner Lauf, weitere Zeilen sind Folgeaufträge.
`kalnor run` nimmt dagegen genau einen Prompt nach `--` oder mit
`--prompt-stdin` von stdin (höchstens 4 MiB; die Arbeitsfläche nutzt das für Aufträge mit
Anhängen, damit der Inhalt nicht in der Prozessliste steht). claude und codex bekommen den Prompt
als ein Argument der Kommandozeile (Linux: höchstens 128 KiB je Argument), deepseek, kimi und
local nicht. `run --reasoning off` schaltet die vom Vorlauf
(`--follows`) geerbte Stufe ab. Aufbau, Grenzen und Lücken gegenüber der
Arbeitsfläche: `docs/chat-spec.md`.

```fish
echo "Fasse @README.md zusammen" | kalnor chat --backend local --model ollama:qwen3:8b
kalnor chat --continue
```

### katalog

`kalnor catalog [--json] [--check] [--compare]` zeigt MCP-Server
(Name, Transport, Einstufung) und Skills (Name, Beschreibung).
Ohne `--check` wird kein Server gestartet. Mit `--check` verbindet
Kalnor jeden Server einmal mit insgesamt 20 Sekunden Frist und zeigt
Erreichbarkeit, Werkzeuganzahl und Anzahl mit `readOnlyHint: true`.
Fehler werden je Server gemeldet; Serverdiagnosen und Zugangswerte
erscheinen nicht in der Ausgabe.

Die Konfiguration liegt in `~/.config/kalnor/catalog.v1.json`
(alternativ im vorhandenen `KALNOR_CONFIG`-Verzeichnis):

```json
{
  "registry": "~/repos/wissen/ai/environment.json",
  "skills": ["~/repos/wissen/ai/skills"],
  "profile": "desktop",
  "servers": {
    "beispiel": {
      "provides_private": false,
      "provides_untrusted": true,
      "can_send": false
    }
  }
}
```

`kalnor catalog --json` liefert je Server `name`, `transport`, `note`
(`hinweis` der Registry, auf 200 Zeichen gekürzt), `classification` und
`check`; `classification` ist ein Objekt mit den drei Schlüsseln oder
`"unknown"`.

Der Ort der Registry wird ueber `catalog.v1.json` (Eintrag `registry`) bzw.
`KALNOR_CONFIG/environment.json` (oder `env_dir` aus `sources.json`) bestimmt;
fehlt die Einrichtung, bricht `kalnor catalog` mit „Registry nicht eingerichtet“ ab.
Einen geratenen Standardpfad gibt es nicht. In der Weboberfläche setzt Einstellungen, Abschnitt „Wissens-Repo
(Registry)“, den Eintrag `registry`. Ohne Datei gelten Profil
`desktop` und die konfigurierten Skill-Ordner.
Berücksichtigt werden nur Einträge mit Agent `native` und passendem
Profil. Fehlende Einstufungen erscheinen als `unbekannt`; intern gelten
dann alle drei Risikofaktoren als zutreffend. `{repo}`, `~` und `${NAME}`
werden zur Laufzeit aufgelöst; Variablen stammen aus `secrets/mcp.env`
des Wissens-Repos. Befehle, Umgebungswerte und URLs werden nicht ausgegeben.

`--compare` vergleicht ausschließlich Servernamen der Registry mit
`~/.claude.json` und `~/.codex/config.toml` und nennt fehlende Namen je
Seite. Codex-Unterabschnitte wie `.env` und `.tools` zählen nicht als Server.
Der Befehl verändert keine Client-Konfiguration.

### MCP, Skills und Freigaben im Lauf

Für alle Backends. `deepseek`, `kimi`, `anthropic-api`, eigene Registry-Anbieter
und `local` sprechen direkt mit den MCP-Servern; `claude`, `codex` und `agy`
bekommen über den MCP-Broker genau einen Server `kalnor`
(`kalnor mcp-proxy --socket PFAD`, ein Relay zum Broker im Lauf), der dieselben
Regeln anwendet (siehe unten). Ohne `--mcp`, `--wissen` und ohne ausdrücklich
gewählte Skills bekommen `claude`, `codex` und `agy` keinen MCP-Server und keine
Skills. Nur `--research-browser` und `--desktop-session` sind weiterhin auf
`claude` und `codex` begrenzt.

- `kalnor run --mcp NAME[,NAME…]` gibt dem Lauf genau diese MCP-Server aus der
  Registry (`catalog`). Sie werden beim Laufstart gestartet (`initialize` 20 s,
  je Aufruf 60 s, Antwortgrenze 1 MiB), laufen außerhalb der Werkzeug-Sandbox
  in der Lauf-cgroup mit bereinigter Umgebung plus genau ihren Variablen und
  werden am Laufende beendet. Das Modell sieht ihre Werkzeuge als
  `mcp__<server>__<tool>`; angeboten werden nur Werkzeuge mit
  `readOnlyHint: true`. Jeder Aufruf steht als `tool_call`/`tool_result` im
  Ledger.
- `--mcp-write SERVER` (der Server muss in `--mcp` stehen) bietet auch die
  schreibenden Werkzeuge an, jeder Aufruf braucht eine Freigabe: `approval_requested`,
  Zustand `waiting_input`, dann `approval_decided` (`decision` allow oder deny,
  `decided_by`). Entscheiden kann man im Terminal (stdin ist ein TTY: Abfrage
  `[j/N]`), mit `kalnor approve RUN APPROVAL --allow|--deny` oder in der
  Arbeitsfläche. Ohne TTY und ohne `--approval-external` wird sofort abgelehnt
  (`decided_by` policy); mit `--approval-external` wartet der Lauf auf
  `approve` bzw. die Arbeitsfläche. Nach 10 Minuten ohne Entscheidung gilt der
  Aufruf als abgelehnt (`decided_by` timeout). Das Modell bekommt eine
  Ablehnung als Fehlertext.
- Trifecta-Regel: ein Lauf bekommt nie zugleich private Daten
  (`provides_private`), nicht vertrauenswürdigen Inhalt (`provides_untrusted`)
  und einen Abflussweg (`can_send`); gezählt wird über alle gewählten Server,
  und ein Netz des Laufs zählt als fremd und sendend. Klasse `external`
  (deepseek, kimi) bekommt keinen Server mit `provides_private`. Ein Server
  ohne Einstufung in `catalog.v1.json` gilt als alles drei und ist nur mit
  `--mcp-allow-risk` wählbar (dann aus der Zählung genommen, bei `external`
  trotzdem abgelehnt).
- `--skills all|none|NAME[,NAME…]` (Standard `all`): Der Systemprompt enthält
  nur den Index (Name und Beschreibung, höchstens 200 Zeichen). Die Werkzeuge
  `load_skill {name}` und `read_skill_file {name, path}` liefern SKILL.md bzw.
  eine Datei im Skill-Ordner (relativer Pfad, keine Symlinks, höchstens
  256 KiB). Bei `--access exec` sind die gewählten Skill-Ordner nur lesend in
  der Sandbox sichtbar.

### MCP-Broker für claude, codex und agy

`kalnor run --backend claude|codex|agy --mcp NAME[,NAME…]` startet die echten Server im Prozess
von `run` (Broker, außerhalb jeder Modell-Sandbox) und gibt dem Lauf nur einen MCP-Server
`kalnor`: `kalnor mcp-proxy --socket PFAD`, ein Byte-Relay zum Socket des Brokers ohne
Konfiguration, Auswahl und Geheimnisse (claude: `--mcp-config` mit einem JSON, dazu
`--strict-mcp-config` und `--allowedTools mcp__kalnor__*`; codex: `-c mcp_servers.kalnor.…`,
globale Server bleiben dank `--ignore-user-config`, `-c features.apps=false` und
`-c features.plugins=false` aus; `agy`: eigene MCP-Konfiguration im isolierten Profil).
Werkzeuge heißen beim Modell `mcp__kalnor__<server>__<werkzeug>`, im Ledger wie im
Provider-Pfad `mcp__<server>__<werkzeug>`. `--research-browser` und `--desktop-session`
sind derzeit noch auf `claude` und `codex` begrenzt (`--target-session`, `--wissen`,
`--mcp` und `--skills` laufen für alle drei Gateway-Backends).

- `--mcp-write SERVER` braucht bei `claude`, `codex` und `agy` `--approval-external`; entschieden wird
  mit `kalnor approve`, in der Arbeitsfläche oder im Chat. Der Broker schreibt
  `approval_requested`/`approval_decided` direkt als Teil des Laufs.
- `--skills all|none|LIST` gibt `load_skill`/`read_skill_file` über den Broker; ohne die
  Option keine Skills.
- `claude`, `codex` und `agy` laufen immer in der Hülle (Home, Datenordner,
  Konfiguration und `secrets/` unsichtbar; eingeblendet sind der Socket-Ordner, der Proxy und
  von `CODEX_HOME` nur `auth.json` und `sessions/`). Alle Bindquellen und `CODEX_HOME` werden
  gegen Datenordner, Konfiguration, Registry-Repo, `~/.ssh` und `~/.gnupg` geprüft: ein
  Ordner *in* einem geschützten Pfad (oder `$HOME` selbst bzw. ein Vorfahr davon) wird mit
  Exit 2 abgelehnt; ein Ordner, der einen geschützten Pfad nur *enthält* (`--cwd ~/dev` mit
  dem Registry-Repo), läuft, der Pfad erscheint in der Hülle als leere, nur lesende Fläche.
- claude mit Broker: Die frühere Einschränkung auf Datei-/Web-Werkzeuge entfällt, weil die
  Hülle den Datenordner verdeckt. Werkzeuge und Regeln (`Read(./**)`, `Edit(./**)`) erzeugt
  `run` aus `--access`; WebFetch/WebSearch gibt es nicht mehr.
- Datenordner, Konfigurationsordner und das Repo der Registry dürfen sich nicht mit
  Arbeitsverzeichnis, `/tmp`, `/var/tmp`, `/dev/shm` oder `$TMPDIR` überschneiden (Exit 2; beim
  Arbeitsverzeichnis nur, wenn es in ihnen liegt, enthält es sie, werden sie ausgeblendet);
  `KALNOR_DATA` also nicht unter `/tmp` legen. Der Ordner des Sockets liegt unter
  `$XDG_RUNTIME_DIR/kalnor` (oder `KALNOR_RUNTIME_DIR`).
- Trifecta und Klassenregel zählen das Netz der Befehle mit (`lauf_hat_netz`): standardmäßig
  haben Befehle auf keiner Stufe und bei keinem Backend Netz; nur `codex` mit `--access exec`
  und ausdrücklichem `--allow-command-net` schaltet Befehlsnetz frei.
- `${NAME}` in `command` oder `args` eines Servers ist nicht erlaubt (Argumente stehen in der
  Prozessliste); Geheimnisse nur in `env`. `catalog --check` meldet es.
- `kalnor mcp-proxy --socket PFAD` ist der Einstieg des Proxys und nicht für den
  Handbetrieb gedacht. Rückfall `--mcp-direct` ist nicht gebaut (offen, siehe
  `werkzeugkatalog-spec.md`).

### Auftragsketten (`chain`)

Spezifikation: `auftragsketten-spec.md`. Eine Kette lässt einen Auftrag in festen Schritten durch
mehrere Modelle laufen und endet bei „bereit zur Übernahme“, nie bei „fertig“.

```
kalnor chain run --cwd DIR [--class C] [--plan B[:M][@E]] [--implement B[:M][@E]]
                  [--review B[:M][@E]] [--plan-effort L] [--implement-effort L]
                  [--review-effort L] [--access write|exec] [--check-json ARGV]...
                  [--max-repairs 0|1] [--budget-usd X] [--budget-equiv-usd X]
                  [--route auto|fixed] [--max-tier NAME|N]
                  [--allow-escalation MODELL[,MODELL]...]
                  [--max-steps N] [--timeout S] [--profile full|fast]
                  [--write-path PATH]... (-- "Auftrag" | --prompt-stdin)
kalnor chain status [RUN] [--json]
kalnor chain cancel RUN
kalnor chain report [RUN] [--last N] [--since TS] [--by role|model|verdict] [--json]
kalnor chain route --explain [--cwd DIR] [--class subscription|external|local]
                  [--plan B[:M][@E]] [--implement B[:M][@E]] [--review B[:M][@E]]
                  [--plan-effort L] [--implement-effort L] [--review-effort L]
                  [--access write|exec] [--max-tier NAME|N]
                  [--allow-escalation MODELL[,MODELL]...] [--budget-usd X]
                  [--budget-equiv-usd X] [--json]
```

- **Ablauf:** Planen (nur lesen), Umsetzen (alle Tickets in einem Lauf), Prüfen (der Host führt
  die vor dem ersten Modelllauf geladenen Prüfbefehle in einer Sandbox ohne Netz aus), Review
  (anderes Modell, je Kriterium ein Urteil), bei Mängeln höchstens eine Reparatur mit erneutem
  Prüfen und Review. Jeder Schritt ist ein `kalnor run`-Kindprozess mit Schrittfreigabe, frischer
  Session, ohne MCP und Skills (`parent_run_id` = Ketten-`run_id`).
- **Profil (`--profile`, `--write-path`):** Standard ist `full` (`--write-path` ist damit ein
  Bedienfehler, Exit 2). Mit `--profile fast` entfällt Plan- und Review-LLM: Der Host erzeugt
  einen 1-Ticket-Plan (`T1`) mit `--write-path PATH` (wiederholbar, 1..8) oder den sauberen
  Top-Level-Einträgen des Ordners und wertet das Review deterministisch aus dem Prüfstand aus
  (`reviewer.backend = "host"`, `profile_id = "fast-check"`). `--profile fast` verlangt mindestens
  einen Prüfbefehl (`--check-json` oder `.kalnor/checks.json`, sonst Exit 2); `--max-repairs 1`
  bleibt wirksam.
- **Rollen:** Seit R23 P5 wählt der Router die Rollen (Standard `--route auto`, siehe unten);
  `--plan`, `--implement`, `--review` geben eine Rolle als `BACKEND[:MODELL][@EFFORT]` fest vor,
  `--*-effort` setzt den Effort. Mit `--route fixed` gelten die Rollen je Klasse aus
  `chains.v1.json` (eingebettet, überschreibbar unter `~/.config/kalnor/chains.v1.json`), die
  Angaben überschreiben sie. Klasse `local` verlangt im Modus fixed alle drei Rollen mit Modell.
  Ohne `--class` gilt `subscription`.
- **Router (`--route`, `router-spec.md`, R23 P4 und P5):** Standard ist seit P5 `auto` (Entscheidung
  6): Der Router wählt aus `router.v1.json` je Schrittlauf Backend, Modell und Effort,
  unmittelbar vor der Schrittfreigabe (die Freigabe bindet die gewählte Rolle): Planer Versuch 2
  eine Stufe höher (`plan_retry`, sonst derselbe Eintrag), Review Versuch 2 derselbe Reviewer,
  Review Runde 2 neu gegen den Umsetzer der Reparatur, Reparatur eine Stufe höher (Eskalation).
  `--route fixed` ist das Verhalten vor R23: Rollen wie oben, Ablauf, Ereignisse und Exitcodes
  unverändert (R21, byte-gleich). Wer R21 braucht, setzt `--route fixed` ausdrücklich.
  - **Grenzen (nur mit `--route auto`; mit `fixed` ein Bedienfehler, Exit 2, mit Hinweis):**
    `--max-tier NAME|N` ist die höchste Stufe, die der Router wählen darf (Stufenname der Politik,
    etwa `light`, `standard`, `strong`, `frontier`, oder die Nummer einer Stufe); sie gilt für alle
    Rollen, auch den Reviewer, und eine zu niedrige Grenze lässt keinen Umsetzer mit Reviewer übrig
    (Startfehler mit Hinweis). `--allow-escalation MODELL[,MODELL]...` (auch wiederholbar) gibt
    Modelle frei, auf die die Reparatur eskalieren darf, obwohl die Politik sie nicht automatisch
    wählt (`auto: false`); je Wert `MODELL` oder `BACKEND:MODELL`, ohne Effort. Bedienfehler (Exit 2):
    ein Modell, das in keiner Leiter steht, ein bloßes `MODELL`, das unter mehr als einem Backend
    steht (dann `BACKEND:MODELL`), ein Wert mit `@`, ein leerer Wert. Die Freigabe gilt für die
    Eskalation der Reparatur, nicht für den Planer-Retry (O3). `--budget-equiv-usd X` ist das
    Budget auf den API-Gegenwert (Listenpreis, auch für Abo-Läufe; Format wie `--budget-usd`) und
    wird vom Budget-Gate des Routers vor jedem Schritt geprüft; es steht in
    `chain_started.router.budget_equiv_micro_usd`. Obergrenze und Freigaben stehen nicht im
    Ereignis (der Vertrag bleibt bei 0.19.0).
  - **Ablauf:** Ist die Eskalation blockiert, repariert derselbe Umsetzer auf gleicher Stufe und
    `chain_ready.note` beginnt mit `escalation_blocked(<grund>)` (endet die Kette ohne
    `chain_ready`, steht der Hinweis am Ende des Details von `run_finished`); nur beim Grund
    `needs_allow_escalation` endet die Kette ohne Reparatur mit `changes_remaining`; dann hilft
    `--allow-escalation`. `--plan`, `--implement` und `--review` pinnen eine Rolle; der Router
    prüft den Pin (Reviewer-Regel, Budget), wählt aber nichts anderes, auch nicht bei der
    Reparatur. Vor dem Start: Ordnermerkmale aus dem Basis-Baum-Lauf, Messwerte aus den letzten
    Ketten des Ledgers, ein Kontingent-Snapshot (schreibt `quota_observed`, fragt bis zu 10 s je
    Anbieter ab). Startfehler mit Exit 2, ohne Reservierung und ohne Lauf: ungültige Politik,
    Lesefehler der Messwerte, ein Planer ohne Besetzung oder keine Arbeitsklasse mit Umsetzer und
    Reviewer; liegt es an erschöpften Kontingenten, nennt die Meldung die Auswege `--route fixed`,
    feste Rollen (`--plan`, `--implement`, `--review`) oder `--class external`. Kann der Router
    einen späteren Schritt nicht besetzen, endet die Kette: Budgetgründe als `timeout` mit
    `budget`, unbekannte Kosten mit `unknown_cost`, sonst `error`.
  - **Anzeige:** `chain status` und `chain report` zeigen je Schritt die tatsächliche Rolle
    (`role_spec` bzw. der Schrittlauf); `roles` ist im Modus auto die Startbesetzung, `router` in
    `chain status --json` die Grundlage aus `chain_started.router` (im Modus fixed `null`). Eine
    Reparatur mit anderer Rolle als der Umsetzer ist eskaliert: der Schritt trägt `escalation`
    (`state: escalated`, `from`, `to`, `reason: quality_gate`, `trigger: check_failed` oder
    `review_findings`) und die Textausgabe „(eskaliert von …; Grund: …, Auslöser: …)“. Blieb sie
    wegen einer blockierten Eskalation auf der Rolle, steht `state: blocked` mit `reason`;
    `escalation_blocked` in `chain status --json` trägt den Grund auch ohne Reparatur. Ereignisse:
    `docs/ledger.md`.
  - **Ausfallpfad (seit P8):** Scheitert ein Schrittlauf mit einer Fehlerklasse (`overloaded`,
    `rate_limited`, `quota_window`, `billing`, `context_length`), weicht die Kette nach den Regeln
    `failover` der Politik auf einen Ersatz derselben Stufe aus oder wartet bis zum Reset und
    startet denselben Eintrag noch einmal; `auth`, `policy`, `invalid_request` und `other` enden
    die Kette. Ein gescheiterter Umsetzer wird verworfen, eine Reparatur mit Änderungen endet.
    `chain status` zeigt Klasse, „ausgewichen nach …“, „wartet bis …“ (`waiting` im JSON);
    `chain cancel` weckt das Warten sofort; lebt der Supervisor nicht mehr, zeigt der Status kein
    „Wartet bis“, sondern den Hinweis auf `kalnor recover` (`supervisor_gone`). Gewartet wird nur,
    wenn danach noch mindestens 5 Minuten oder 20 % der Kettenzeit (`--timeout`) bleiben, sonst
    wird ausgewichen oder die Kette endet. **Kosten:** Ein Ausweichen von einem Abo-Backend
    (`claude`, `codex`) auf einen Anbieter mit echtem Geld (`api_metered`) ist ohne gesetztes
    `--budget-usd` gesperrt (Grund `sidestep_requires_budget`, in `chain route --explain` am
    Kandidaten sichtbar); mit Budget ist es erlaubt, steht in der Fortschrittszeile („ausgewichen
    auf deepseek:… (API, echtes Geld)“) und im Status (`after_failure.cost_change`, Text „Wechsel
    der Kostenart: Abo auf API, echtes Geld“). `--route fixed` kennt keinen Ausfallpfad. Ablauf:
    `docs/router-spec.md`, „Umsetzung P8“.
  - **Tests:** Tests, die das Verhalten vor R23 prüfen, setzen `--route fixed`; kein Test fragt
    durch den Standardwechsel Kontingente ab (der Testhaken `KALNOR_CHAIN_TEST_QUOTA`, nur
    Debug-Builds, ersetzt die Abfrage).
- **Prüfbefehle:** `--check-json '["cargo","test","--offline"]'` (wiederholbar, höchstens 16) oder
  `.kalnor/checks.json`. Ohne Prüfbefehle heißt das beste Urteil `pass_unchecked`.
- **Urteil:** `pass`, `pass_unchecked` oder `changes_remaining` (Lauf endet `completed`, die
  Arbeitskopie ist ansehbar). Exit 0 nur bei `pass` und `pass_unchecked`; bei Mängeln, Fehler,
  `timeout` und Abbruch Exit 1; Exit 5, wenn der Ordner reserviert oder in Benutzung ist.
  Stdout: `run:`, `status:`, `verdict:`, `changed:`, `next:`.
- **Budget:** `--budget-usd` (Dezimalzahl, höchstens 6 Nachkommastellen, intern Mikro-USD); Abo-Läufe
  kosten 0. Mit `--route auto` kommt `--budget-equiv-usd` dazu (Gegenwert zum Listenpreis, auch
  für Abo-Läufe; mit `--route fixed` ein Bedienfehler). Unbekannte Kosten bei gesetztem Budget stoppen. Mit `--route auto` stoppt vor einem
  Schritt nicht mehr „Budget erreicht“, sondern das Router-Gate (bisherige Kosten plus Schätzung
  des Kandidaten höchstens das Budget): nach einem API-Umsetzer, der das Budget genau verbraucht,
  darf ein Abo-Review mit Schätzung 0 noch laufen. `--max-steps` (Standard 6) zählt
  Schrittläufe, `--timeout` (Standard 3600 s) die Kettenzeit. Ein Stopp endet als `timeout` mit dem
  Grund `chain_time`, `budget`, `unknown_cost` oder `max_steps` im Detail.
- **Kosten:** `chain status` zeigt Beträge wie `report`: zwei Nachkommastellen (`0,02 $`, unter
  einem halben Cent `< 0,01 $`, `≥` bei unbekannten Anteilen). Abo-Läufe (claude, codex) stehen als
  „Abo“, mit dem vom Backend gemeldeten API-Gegenwert, wenn es einen gibt (`Abo (API-Gegenwert
  1,23 $)`); lokale Läufe als „lokal“. In `--json` trägt jeder Schritt `cost.billing`
  (`subscription`, `local`, `api`) und `cost.reported_micro_usd`; die Summe `subscription_steps`,
  `local_steps` und `reported_micro_usd`. Die Web-Oberfläche zeigt dieselben Angaben
  (`docs/web.md`).
- **Disposition:** `chain status` zeigt nach `apply` oder `discard` „übernommen“ bzw. „verworfen“
  statt „bereit zur Übernahme“. `--json` trägt `disposition` (`open`, `applied`, `discarded`;
  `null`, solange die Kette kein `chain_ready` hat). Sie wird aus `changes_applied` und
  `changes_discarded` der Ketten- und Schrittläufe mit derselben `workcopy_id` abgeleitet, das
  jüngste Ereignis gilt. Die Schrittläufe von Planer und Review (nur lesen) geben keinen
  Hinweis „offene Änderungen“ aus.
- **Auswertung:** `chain report` ist eine reine Projektion über die vorhandenen Ereignisse (keine
  neuen Ereignisse, keine Vertragsänderung). Mit `RUN` ein Bericht samt Schritttabelle (Dauer,
  Zeitanteil, Requests, Tokens neu/Cache gelesen/Cache geschrieben/Ausgabe, Cache-Quote, Kosten);
  ohne `RUN` die letzten N Ketten (Standard 20, `--last`, `--since` als UTC-Datum oder -Zeit) mit
  Summe. `--by role|model|verdict` fasst zusammen (Ketten, Schritte, Summe/Median/p80 von Dauer und
  Kosten, `ok_rate`, `repair_rate`, Kosten je Kriterium). Kosten: die berechnete Größe
  (Preistabelle, API-Gegenwert, auch für Abo-Läufe) hat Vorrang, der gemeldete Wert dient als
  Gegenprobe und Rückfall; `cost_basis` je Schritt (`computed`, `reported`, `unknown`, `none` für
  Host-Schritte). Ein Codex-Request ist ein Turn mit mehreren Modellaufrufen
  (`requests_kind: "turn"`). Fehlende Werte stehen als `null` (Text `–`), nie als 0. Der Auftrag
  erscheint gekürzt, Prüfausgaben nie. Exit 0; unbekannte Kette, ungültiges `--since` oder
  `--by` Exit 2. Startzeit (`started` in `status` und `report`, Auswahl, Sortierung, `--since`, `wall_ms`) ist einheitlich das
  `run_started` der Kette, ersatzweise das erste Ereignis. Das Web liefert dasselbe JSON (`GET /api/chains/{run}/report`, `GET /api/chains/report`, `docs/web.md`).
- **Router-Erklärung:** `chain route --explain` zeigt, wie der Router (`router-spec.md`,
  Politik `router.v1.json`, eingebettet, überschreibbar unter `~/.config/kalnor/router.v1.json`
  bzw. `KALNOR_CONFIG`; ein Override ersetzt die Datei vollständig, ein ungültiger oder
  unlesbarer fällt nie auf den Standard zurück) die Rollen besetzen würde: bis zu zehn Szenarien
  (Planer, Planer-Wiederholung, dann für die Arbeitsklassen `routine` und `hard` je Umsetzer,
  Review, Reparatur mit Eskalation und Review der zweiten Runde; fällt eine Voraussetzung aus,
  entfallen die abhängigen Einträge) mit allen Kandidaten und dem
  Filtergrund je Kandidat. `--explain` ist Pflicht (weitere Modi folgen). Seit P5 ist die Erklärung
  der Probelauf eines Aufrufs: `--plan`, `--implement`, `--review` (feste Rollen, wie bei `chain
  run`), `--plan-effort`, `--implement-effort`, `--review-effort`, `--access`, `--max-tier`,
  `--allow-escalation`, `--budget-usd` und `--budget-equiv-usd` werden wie im Kettenstart im Modus
  auto geprüft (Bedienfehler Exit 2 bei Klasse, codex mit exec, Effort je Backend, unbekannter
  Stufe, Modell in keiner Leiter, mehrdeutigem Modell, `@`) und gehen in den Kontext der
  Entscheidungen ein; das JSON zeigt sie unter `pins`, `effort_overrides`, `access` und `limits`,
  der Text in einer Zeile „Vorgaben“. Ohne `--cwd` sind die
  Ordnermerkmale unbekannt (der aktuelle Ordner wird nicht gelesen); mit `--cwd` zählt der Host
  Dateien und Bytes mit den Regeln des Basis-Baum-Hashes, ohne Inhalte zu lesen. Die Messwerte
  stammen aus den letzten 50 Ketten des Ledgers (Fenster über alle Klassen); fehlt das Ledger,
  stehen keine Messwerte da und es wird nichts angelegt. Die Kontingente liest die Erklärung (O9) lesend aus den
  jüngsten `quota_observed`-Ereignissen des Ledgers (je Backend die Beobachtung mit dem größten
  `observed_at`; der Status folgt aus den gespeicherten Werten wie bei `kalnor quota`, ohne
  Netzabfrage, ohne `Kontingente::laden`, ohne Schreiben): `quota.source: ledger`; fehlt für ein
  Backend eine Beobachtung oder war die Abfrage gescheitert, bleibt der Status `unknown`; ohne
  Ledger ist die Quelle `not_queried`. Die Beobachtung kann alt sein: Ein erschöpftes
  Fenster gilt nur bis zum Reset (ohne Reset höchstens 5 h ab Meldung), ein leeres Guthaben bis
  zur nächsten Beobachtung (`kalnor quota --refresh` schreibt eine neue). Rein lesend: kein Lauf, kein Backend, keine Netzabfrage, kein
  Ledger-Ereignis, keine Änderung am Ledger (`ledger.sqlite` bleibt byte-gleich), keine sonstige
  Datei im Daten- oder Konfigurationsordner; `chain run` liest
  `router.v1.json` nur im Modus auto (Standard). Das Ledger wird wie bei `chain report` nur lesend geöffnet; dabei
  dürfen die von SQLite verwalteten, leeren Hilfsdateien `ledger.sqlite-wal` und
  `ledger.sqlite-shm` entstehen. Nur „Datei nicht gefunden“ ergibt `no_ledger` (ohne neue Datei,
  auch der Datenordner wird nicht angelegt); jeder andere Zugriffsfehler ist ein Fehler. Alte
  Unterordner des Datenordners (`sitzungen`, `arbeitskopien`) werden nicht umbenannt. Exit 0
  auch bei blockierten Entscheidungen. Exit 2 bei fehlendem `--explain`,
  ungültigem `--class` oder `--cwd` (kein Verzeichnis), ungültigen Vorgaben (Flags wie oben),
  ungültigem Override und bei jedem Fehler
  des Ordnerlaufs (Grenze 2 GiB oder 200.000 Dateien, Ein- und Ausgabe, Git). Exit 1 bei
  Fehlern der Preistabelle und bei Lesefehlern am Ledger: nicht lesbare Ereignisse einer Kette
  oder eines Schrittlaufs brechen ab, es gibt keine Erklärung mit unvollständigen Messwerten
  (`chain report` bleibt dort tolerant). `--json` gibt das JSON der Spec aus (Felder
  `policy`, `class`, `access`, `pins`, `effort_overrides`, `limits`, `spent`, `features`,
  `quota`, `measurements`, `decisions`); ohne `--json` gibt es deutschen Text mit Kopfzeile,
  einer Zeile je Entscheidung und einer je Kandidat (Stufe, Eintrag, Rang, Gegenwert, Filtertext).
  Das Web liefert dasselbe JSON (`GET /api/chains/route`, `docs/web.md`).
- **Übernehmen:** `kalnor changes|apply|discard RUN` mit der Ketten-`run_id`. Während einer Kette
  (und nach einem Supervisor-Absturz bis `kalnor recover`) sind `apply`, `discard`, Schreibläufe
  und eine zweite Kette auf denselben Ordner abgelehnt (Exit 5).
- **Abbruch:** `chain cancel` setzt die Abbruchmarke und beendet den laufenden Schritt bzw. die
  Prüfung; das Ende ist `killed`. Ist der Supervisor schon tot, räumt `cancel` wie `recover` auf.
- **`recover`:** erkennt Ketten am Owner (PID plus Startzeit), beendet überlebende Schrittläufe und
  Prüfungen, setzt offene Schrittläufe und die Kette auf `orphaned` (Zustand `unknown`, das Urteil
  bleibt sichtbar) und gibt die Reservierung nur nach bestätigtem Aufräumen frei. Wiederholbar; es
  gibt keine Fortsetzung.
- **Bericht:** `kalnor report --run KETTE` summiert die Schrittläufe.

### local (lokale Server, verwaltete llama.cpp-Server)

```
kalnor local list [--json]
kalnor local add NAME --kind KIND --url URL [--replace] [--yes]
kalnor local add NAME --model MODELL [--url URL] [--alias A] [--ctx N] [--gpu-layers N|auto]
            [--cpu-moe N] [--flash-attn on|off] [--cache-type-k T] [--cache-type-v T]
            [--threads N] [--draft-model M] [--draft-max N] [--idle-stop-min MIN] [--gpu N]
            [--extra-arg ARG]... [--replace] [--yes]
kalnor local remove NAME
kalnor local start NAME [--replace]
kalnor local stop NAME
kalnor local status [NAME] [--json]
kalnor local bench --model ID [--servers a,b] [--prompt-tokens N] [--gen-tokens N] [--runs N] [--json]
kalnor local suggest --model ID [--cache-type f16|q8_0] [--gpu N] [--ctx N] [--json]
```

Verwaltete Server (`--model`, Art `llamacpp`) startet Kalnor selbst: `llama-server` (Standard
`/usr/bin/llama-server`) laeuft in einer bwrap-Huelle und eigenen cgroup; `MODELL` ist ein
absoluter `.gguf`-Pfad oder `ollama:NAME:TAG` (Aufloesung ueber das Ollama-Manifest, nur
lesend). Ein vorhandener Name wird nur mit `--replace` ersetzt (sonst Exit 2; Ausgabe
`ersetzt` statt `eingetragen`). Ohne `--url` waehlt `add` den ersten freien Port ab 8091. `run --backend local
--model NAME:...` startet einen gestoppten Server selbst, als Teil des Laufs (Frist 180 s, hoechstens
die Restzeit bis `--timeout`); nach `--idle-stop-min`
Minuten ohne Anfrage haelt die Aufsicht ihn an. Je GPU laeuft hoechstens ein verwalteter
Server; ein zweiter Start braucht `--replace`. `kalnor recover` raeumt verwaiste Server
(Aufsicht tot) mit auf. `local bench` haengt die Messwerte an `KALNOR_DATA/local-bench.jsonl`;
`local suggest` schreibt nichts; `--ctx N` rechnet für diesen Zielkontext (256 bis 4194304, auf den Modellkontext gekappt; ohne Angabe gilt der größte Kontext, der ganz in den VRAM passt); `--json` liefert `hardware`, `model`, `suggestion` (`gpu_layers`, `cpu_moe`, `ctx`, `fit`, `ram_mib`, `reasons`) und `cache_type` mit englischen Feldnamen. Die Begründung nennt die Fremdbelegung im Klartext. Einzelheiten: `docs/lokale-server-spec.md`.

### provider (Anbieter-Registry, nur lesend)

```
kalnor provider list [--json]
kalnor provider show ID [--json]
kalnor provider check [--json]
```

Zeigt die Anbieter-Registry (`config/providers.v1.json`, Schema `schemas/providers.schema.json`): `deepseek`, `kimi` und
`anthropic-api` sind eingebettet, `~/.config/kalnor/providers.v1.json` (`KALNOR_CONFIG`)
ergänzt je `id` (neue `id` kommt hinzu, gleiche `id` ersetzt den eingebetteten Eintrag
vollständig, kein Feld-Merge). Die Befehle lesen nur: kein Netz, kein Schreiben, keine
Schlüsselwerte (angezeigt wird nur der Name der Umgebungsvariable und ob sie gesetzt ist).
`list` und `show` zeigen in der Textausgabe die volle `base_url`, `--json` nur den Host (Form
von `GET /api/providers` und `GET /api/providers/{id}`). Hinweise (feste Liste): `key_missing`,
`not_in_ladders`, `no_price`, `free_price`, `insecure_http`, `key_env_shadows_cli`, `override_active`.
`check` prüft Registry, Router-Politik und Preise und endet mit Exit 2, wenn eine der Dateien
nicht ladbar ist; eine ungültige `providers.v1.json` lässt auch `list` und `show` mit Exit 2
enden, es gibt keinen Rückfall auf die eingebettete Registry. `run`, `chat`, `chain` (Router)
und `settings` nutzen die Registry produktiv: eigene OpenAI-kompatible Einträge aus
`providers.v1.json` sind direkt mit `kalnor run --backend <id>` startbar (in Router-Leitern,
sobald `router.v1.json` sie nennt).

### settings (Lagebild der Einstellungen; Plan, Übernehmen, Verlauf)

```
kalnor settings [--refresh] [--json]
kalnor settings help BACKEND [--json]
kalnor settings check BACKEND [--json]
kalnor settings adopt [--yes] [--json]
kalnor settings apply PLAN_ID [--sha256 HASH] [--yes] [--json]
kalnor settings history [--json]
kalnor settings history show CHANGE_ID [--json]
kalnor settings undo [CHANGE_ID] [--yes] [--json]
kalnor settings hardware [--gpu N] [--refresh] [--json]
kalnor settings optimize --server NAME [--target speed|balanced|context] [--yes] [--json]
```

Das Lagebild
(`settings`, `help`, `check`) ändert keine Konfiguration; `adopt`, `optimize`, `apply` und `undo` schreiben
nur nach Vorschau und Bestätigung, und zwar nur `local-servers.json`.
`settings` zeigt auf einen Blick, welche Backends und Anbieter da sind (`claude`, `codex`,
Anbieter der Registry einschließlich eigener aus `providers.v1.json`, `local`), ob Schlüssel und
Abos gültig aussehen, Guthaben und Kontingente, die lokalen Server mit Modellen und Port-Besitzer
und Hinweise, was fehlt und wie man es behebt. Zustand je Backend: `ready`, `found`, `not_found`,
`missing_key`, `key_rejected`, `improvable`, `unreachable`, `invalid`, `unknown`. Abo-Zustand und
Schlüsselzustand stammen nur lesend aus dem Ledger (letzte `quota_observed`), nie aus
`Kontingente::laden`; die Übersicht fragt keinen Anbieter ab. Fremdprogramme laufen nur als
Sonde `CliVersion` (`<programm> --version`, bwrap-Profil `isolated`, Zwischenspeicher 60 s,
`--refresh` leert ihn). Lokale Server: Datei, `KALNOR_LOCAL_BASE_URL` (`list_mode: env`) oder
automatische Erkennung; erkannte, nicht eingetragene Server und installierte, nicht laufende
Dienste erscheinen als Hinweis; Eintragen läuft als Plan (`settings adopt`), nicht als kopierter Befehl.
Die Textausgabe nennt Programmpfade und die UID eines fremden Port-Besitzers; `--json` (Form von
`GET /api/settings`) nennt nie Pfade, Schlüssel, Konto-Namen oder Rohantworten, Modelle nur als
Dateiname.

`settings help BACKEND` zeigt die Einrichtung (`claude`, `codex`, `local` oder die `id` eines
Registry-Anbieters): Schritte, kopierbare Befehle mit festem Platzhalter `<dein-schlüssel>` und
Datenschutzhinweis. Kalnor liest Schlüssel nur aus der Umgebung und speichert sie nie.

`settings check BACKEND` fragt genau ein Backend ab: `deepseek` und `kimi` (Guthabenabfrage am
Standardhost des Anbieters) oder `codex` (`codex app-server`, Profil `authenticated`). Ergebnis
(Kategorie, dazu `failure_class` nach den Fehlerklassen aus `contract 0.20.0`): `ok`,
`key_rejected` (401, 403: `auth`), `rate_limited` (429), `provider_error` (sonstiger Status),
`network_error`, `invalid_response`, für codex `connection_failed`. Exit 0 bei `ok`, sonst 1;
ein Backend ohne Probe ergibt Exit 2. Ist eine Basis-URL-Überschreibung gesetzt
(`KALNOR_PROVIDER_BASE_URL`, bei eingebetteten Anbietern auch `DEEPSEEK_BASE_URL` und
`KIMI_BASE_URL`), endet die Probe ohne Abfrage mit `override_active` und Exit 1: der Schlüssel
ginge sonst an einen anderen Host (E7). Die Probe schreibt ihre Beobachtung ins Ledger
(`quota_observed`, bei Fehlern Quelle `settings_check`); sonst schreibt `settings` nichts.

**Plan, Übernehmen, Zurücknehmen (P3).** Jede Änderung an `local-servers.json` läuft durch den
Schreiber (`einstellungen/schreiber.rs`), auch `local add` und `local remove`:

- `settings adopt` trägt die erkannten, erreichbaren, noch nicht eingetragenen Server als Plan
  ein (Server auf Ports anderer Benutzer nie; sie stehen unter `unchanged`, `port_owner_other`).
  Fehlt die Datei, legt nur dieser Plan sie an (Flag `ends_autodetect`: ab dann gilt nur die
  Liste); `local add` ohne Datei zeigt denselben Plan mit dem neuen Server dabei (E4).
- `settings optimize --server NAME` (Paket P6) rechnet für einen **verwalteten** llama.cpp-Server aus
  Hardware (`settings hardware`), GGUF-Kopf und Rechenkern einen Plan `optimize` für das Ziel
  `--target`: `speed` (Wunschkontext 16384), `balanced` (Standard, 32768) oder `context` (65536).
  Vorgeschlagen werden nur `ctx`, `cache_type_k/v` (q8_0 nur, wenn die Platzierung damit besser
  wird; f16 bleibt sonst), `flash_attn` (nur wenn q8_0 es braucht), `gpu_layers` und `cpu_moe`, je
  Zeile mit Begründung und `source: "estimate"` (Flag `estimate_only`). Die Empfehlung bleibt
  immer im VRAM-Budget; passt der Wunschkontext nicht, gilt die größte Stufe darunter, die noch
  passt (auch mit Auslagerung). `threads`, `draft_model`, `extra_args`, `model`, `alias`, `gpu`
  und `idle_stop_min` fasst der Befehl nie an; Entwurfsmodell und `extra_args` wirken nur auf die
  Rechnung. Vom Anwender gesetzte Cache-Typen (gemischt oder nicht f16/q8_0) bleiben
  (`user_cache_type`); speicherwirksame `extra_args` machen den Server „nicht bewertbar“
  (`extra_args_unrated`). Gegen Pendeln bleiben ein Kontext knapp unter der Empfehlung (weniger
  als eine Stufe) sowie `gpu_layers` und `cpu_moe` knapp (unter zwei Schichten) auf der sicheren
  Seite stehen (`unchanged`, `fits`). Ist nichts zu ändern, nicht bewertbar (auch GPU oder Modell
  nicht lesbar, Modell zu groß), gibt es keinen Plan (JSON mit `status`: `nothing_to_change` oder
  `not_rated`, `plan_id: null`), Exit 0. Ein nicht verwalteter oder unbekannter Server ist Exit 2.
  Läuft der Server, trägt der Plan `restarts_needed` und eine Warnung (sein eigener Anteil zählt
  als Fremdbelegung, der Vorschlag fällt eher zu vorsichtig aus, E13). Übernommen wird wie bei
  `adopt` (Vorschau, `[j/N]`, `--yes`, `--json` nur Plan); die neuen Werte gelten erst nach einem
  Neustart des Servers. Zahlen sind Schätzungen; `kalnor local bench --servers NAME …` prüft sie.
- `adopt`, `optimize` und `undo` legen den Plan unter `KALNOR_DATA/settings/plans/` ab (0600, 60 Minuten,
  höchstens 20), zeigen ihn und fragen `[j/N]`. `--yes` übernimmt ohne Frage, `--json` gibt nur
  den Plan aus und schreibt nie. Ohne Terminal und ohne `--yes` oder `--json` endet der Befehl mit
  Exit 2, bevor etwas gerechnet oder abgelegt wird. Der Plan trägt `plan_id` und `plan_sha256`;
  `settings apply PLAN_ID [--sha256 HASH]` übernimmt genau diesen Plan und rechnet nicht neu.
- Übernehmen: `flock` (5 s, sonst `lock_busy`, Exit 5), Stand-Hash gegen `base.sha256` (sonst
  `config_changed`, Exit 6, die Datei bleibt bytegleich), Sicherung vorher und nachher
  (`KALNOR_DATA/settings/backups/`, 0600), Transaktionseintrag, Temp-Datei, `fsync`, `rename`
  (Commit-Punkt), Verlaufszeile in `history.jsonl`. Ein Absturz an jeder Stelle wird beim nächsten
  Zugriff nachgeholt (`recovery: committed`) oder verworfen; passt keiner der beiden Hashes, steht
  die Zeile als `recovery: unknown` im Verlauf und ist nicht zurücknehmbar. Ein Verweis als Ziel
  (`config_symlink`), ein fremder oder für alle schreibbarer Konfigordner (`config_unsafe`),
  `KALNOR_LOCAL_BASE_URL` (`config_overridden`) und eine ungültige Datei (`config_invalid`)
  verhindern jedes Schreiben. Scheitert nur die Nachbereitung, endet der Befehl mit 0 und dem
  Satz „Übernommen, Nachbereitung fehlgeschlagen; wird beim nächsten Zugriff nachgeholt.“
- `local remove NAME` ohne `local-servers.json` endet mit Exit 2 („nicht in local-servers.json“):
  Es gibt nichts zu entfernen, und die automatische Erkennung lässt sich nicht pro Server
  abschalten. Das frühere Verhalten (Datei anlegen und `ollama` weglassen) gibt es bewusst nicht
  mehr; wer die Erkennung ersetzen will, legt die Liste mit `settings adopt` an und entfernt dann
  Einträge. Ein Aufruf ohne Wirkung (etwa `local add --replace` mit gleichem Inhalt) schreibt
  nichts, legt keine Verlaufszeile an und lässt die Sicherungen unberührt („keine Änderung“).
- `settings history` zeigt die Änderungen (neueste zuerst, ohne Werte), `history show CHANGE_ID`
  die Felder vorher und nachher aus den Sicherungen (Modelle nur als Dateiname). Die letzten 20
  Änderungen sind sicht- und zurücknehmbar, ältere zeigen `backup_pruned`.
- `settings undo [CHANGE_ID]` stellt den Stand vor der Änderung (ohne Angabe: der letzten) aus der
  Sicherung bytegleich her; war die Datei vorher nicht da, wird sie entfernt und die automatische
  Erkennung gilt wieder (`starts_autodetect`). Ist die Datei seit der Änderung erneut geändert
  worden, trägt der Plan `later_changes`. Bei ungültiger Datei stellt `undo` ohne Angabe die
  jüngste gültige Sicherung her. Ein Zurücknehmen ist selbst ein Verlaufseintrag.
- `settings hardware` (Paket P4, nur lesend) zeigt alle NVIDIA-GPUs (`nvidia-smi` über den
  Sondenläufer, Profil `isolated`) mit Index, Name, VRAM gesamt, belegt und frei sowie Treiber,
  den Hersteller weiterer GPUs aus `/sys/class/drm` (AMD und Intel ohne VRAM), RAM, CPU (Name,
  Kerne, Threads), den freien Platz je Modellablage (`ollama`, `lmstudio`) und das VRAM-Budget
  für Modelle der GPU `--gpu` (Standard 0): freies VRAM minus 1536 MiB Puffer, mit der Fremdbelegung
  im Klartext („Andere Programme belegen gerade 1,9 GiB, für Modelle bleiben etwa 8,2 GiB.“).
  `gpu_status`: `ok`, `none`, `tool_missing` (NVIDIA erkannt, `nvidia-smi` fehlt), `unsupported`
  (nur AMD oder Intel), `timeout`. `managed_server_running` zeigt, ob auf der GPU ein
  verwalteter Server läuft (dann ist das Budget zu vorsichtig). Das JSON enthält nie Pfade
  (Ablagen nur als Kennung); die Textausgabe nennt sie. Testhaken (nur Debug-Build):
  `KALNOR_DRM_ROOT` (Ersatz für `/sys/class/drm`), `KALNOR_NVIDIA_SMI`.
- Rechenkern (`einstellungen/passung.rs`, Grundlage für „Was passt“ und „Optimieren“): rechnet für
  Zielkontext, getrennte Cache-Typen für K und V (f16, q8_0), Entwurfsmodell und `extra_args`
  Gewichte, KV-Cache, GPU-Schichten, `cpu_moe` sowie VRAM- und RAM-Bedarf (`fit`: `full_gpu`,
  `partial`, `cpu_only`, `too_large`; Grenze für ausgelagerte Teile 80 % des verfügbaren RAM).
  Der Puffer zählt einmal, im Budget. Speicherwirksame `extra_args` (`--cpu-moe`, `-nkvo`, `-b`,
  `-ub`, `--swa-full`, `-sm`, `-mg`) und andere Cache-Typen ergeben „nicht bewertbar“ statt einer
  Rechnung mit Ersatzwerten. Alle Zahlen sind Schätzungen (etwa ±15 %).
- Neue Kategorien (englisch, feste Kurztexte): `config_changed`, `lock_busy`, `plan_unknown`,
  `plan_expired`, `plan_mismatch`, `config_invalid`, `config_symlink`, `config_unsafe`,
  `config_overridden`, `rule_violation`, `backup_failed`, `write_failed`, `startlist_needed`,
  `backup_pruned`, `nothing_to_change`, `change_unknown`. Das Schema `revision` erlaubt
  `new_sha256: null` (Datei entfernt).

## Installation

Auf Arch Linux und CachyOS baut das Skript das Paket aus dem aktuellen
Checkout mit `makepkg`. Dafür brauchst du `base-devel`, Fish und Python
ab 3.11. Fehlende Paketabhängigkeiten und das fertige Paket installiert pacman
mit Rootrechten.

```fish
fish scripts/install.fish
```

Das Paket installiert `/usr/bin/kalnor`, `/usr/bin/kalnor-desktop-mcp`,
die Electron-Shell unter `/usr/share/kalnor/desktop-shell` und den Starter
im Anwendungsmenü. Auch Updates laufen über denselben Befehl.
`fish packaging/arch/build.fish` baut nur die Paketdatei. Eine bereits
gebaute Datei installierst du mit `sudo pacman -U ./DATEI.pkg.tar.zst`.
`pacman -Ql kalnor` listet den Paketinhalt, `sudo pacman -R kalnor`
entfernt das Paket. Auf Systemen ohne pacman verwendet das Skript weiterhin
`cargo install` für die CLI im Benutzerverzeichnis.

Im grafischen Linux-Desktop erscheint das Kalnor-Symbol beim Start der
Desktop-App, eines interaktiven Chats, Laufs oder einer Auftragskette.
Der Benutzerdienst `kalnor-web.service` aktiviert das Symbol auch ohne
offenes Fenster. Läuft der Dienst schon bei der grafischen Anmeldung,
übernimmt `kalnor-tray-login.service` die Aktivierung. Über das Symbol
öffnest du die Arbeitsfläche. „Desktop beenden“ beendet den Tray.
Ein separat verwalteter Webdienst läuft weiter.

Bei SSH, Pipe-Eingabe und separaten Testprofilen startet die CLI keinen
Tray. Die Windows- und macOS-Desktop-Shell verwendet beim App-Start die
jeweilige Systemanzeige. Die beiden systemd-Benutzerdienste gelten für
Linux-Desktop-Pakete.

## Terminalausgabe und Fremdtext

Texte aus Modellen, lokalen oder externen Servern, GGUF-Dateien, Skill- und
Konfigurationsdateien, Dateinamen des Projekts und Ausgaben fremder Programme sind
nicht vertrauenswürdig. Die Textausgaben der CLI (stdout und stderr, auch
Fehlermeldungen) entfernen daraus Steuerzeichen und Escape-Sequenzen (CSI, OSC, DCS,
C1, Bidi-Overrides). Einzeilige Angaben wie Namen, Pfade, Labels, Ereigniszeilen
(`events`) und die Felder von `chain status` zeigen Zeilenumbrüche als `\n` und `\r`,
sodass fremder Text keine Zeilen vortäuschen kann. Gespeicherte Daten (Ledger,
Konfiguration) bleiben unverändert; gefiltert wird erst an der Ausgabestelle.

Mehrzeilige Fehlermeldungen (zum Beispiel das Log-Ende von `llama-server` bei
einem gescheiterten `local start`) verlieren Steuerzeichen und Escape-Sequenzen,
behalten ihre Zeilenumbrüche, zeigen aber jede Folgezeile eingerückt (mindestens zwei
Leerzeichen). Nur die erste Zeile beginnt am Zeilenanfang; Fremdtext kann in einer
Meldung keine eigene Kalnor-Zeile vortäuschen.

- Die Antwort von `run` auf stdout wird nur gefiltert, wenn stdout ein Terminal ist.
  In Pipe oder Datei bleibt sie byte-genau erhalten.
- `--json` bleibt maschinenlesbar und verändert keine Werte. Bei den Befehlen
  `local list|status|bench|suggest` und `catalog` sind zusätzlich DEL, C1 und
  Bidi-Zeichen als `\uXXXX` maskiert (C0 maskiert `serde_json` ohnehin); das gelesene
  JSON ist identisch, die Bytes auf dem Terminal sind harmlos. Bei den übrigen
  `--json`-Ausgaben (zum Beispiel `events`, `status`, `report`, `changes`, `files`,
  `chain status`) maskiert nur `serde_json` die C0-Zeichen; DEL, C1 und Bidi stehen
  unmaskiert im Text und gehören zum Verbraucher.

### Einstufung der Ausgabestellen

Jede Textausgabe der CLI (`println!`, `eprintln!`, `schreibe_stderr`, `melde`) ist
einer von drei Klassen zugeordnet:

- **gefiltert:** Fremdtext läuft an der Ausgabestelle durch `terminal_sicher_zeile`
  (einzeilig) oder `meldung_sicher` (mehrzeilige Fehlermeldung).
  Das betrifft `local list|status|start|bench|suggest` (Modell-IDs, Fehlertexte,
  Beschreibungen, GGUF-Name, GPU-Name, Log von `llama-server`), der Autostart von
  `run --backend local` (Fortschrittszeilen mit Servername und der Volltext eines gescheiterten
  Starts samt Log-Ende von `llama-server`, mehrzeilig über `meldung_sicher`), `catalog`, `events`,
  `chain run|status|cancel` samt Fortschrittszeilen, `recover`, `report`, `quota`,
  `files`, `export --code-blocks`, `open`, `changes`, `apply`, `discard`, `selftest`
  (Protokollpfad, Erklärungen), die Freigabe-Aufforderung des Brokers, die
  Hinweise zu Skill-Ordnern und MCP-Werkzeugen sowie alle Fehlermeldungen
  (`melde`, `schreibe_stderr`).
- **unkritisch:** nur eigener fester Text oder validierte Werte. Die Kategorie-Marke
  `kalnor-llama-kategorie: <category>` des Autostarts (feste Vokabeln aus `Kategorie::name`; sie
  bleibt unverändert und maschinenlesbar am Zeilenanfang, der Volltext steht erst danach), Run-IDs
  (`parse_run_id`), Zustände und Zeitstempel aus dem Ledger (feste Vokabeln, vom
  Zustandsautomaten geschrieben), Lease-Owner (`cli-<pid>-<startzeit>`),
  Servernamen aus der Konfiguration (`Server::pruefen`: `a-z0-9-_`), die Architektur
  einer GGUF-Datei (`[A-Za-z0-9_-]`, `gguf::lesen`), die Quantisierung (feste
  Tabelle), die Begründungen von `local suggest` (nur Zahlen und feste Sätze),
  Maschinennamen und Agenten des Verbrauchsarchivs (`maschinenname_gueltig`, feste
  Liste), `--cache-type` (`f16` oder `q8_0`), Zahlen, Token und Ports sowie
  Pfade, die der Bediener selbst als Argument angegeben hat (`export --to|--zip|--answer`).
- **bewusst roh:** die Nutzlast von `run` in Pipe oder Datei und die
  maschinenlesbaren `--json`-Ausgaben (siehe oben).

## Exitcodes

| Code | Bedeutung |
|---|---|
| 0 | Erfolg; bei `run` endete der Lauf `succeeded`; bei `selftest` sind alle Pruefpunkte bestanden. |
| 1 | Fehler; bei `run` endete der Lauf nicht `succeeded`, dazu Speicher-/Prozessfehler und nicht aufgeloeste Recovery. Bei `selftest`: nicht bestanden. |
| 2 | Bedienfehler: ungueltige oder fehlende Argumente, auch Profilwerte mit fuehrendem `-`; die Pruefung liegt vor jedem Seiteneffekt. |
| 3 | Durch die Vertraulichkeitspruefung abgelehnt. |
| 4 | `apply` hat unbestätigte Konflikte gefunden. |
| 5 | `apply`/`discard` scheitern an der Arbeitskopie-Sperre eines laufenden Laufs oder an der Reservierung einer Kette; `chain run`: Ordner reserviert oder in Benutzung; `settings apply`, `local add`, `local remove`: Schreibsperre auf `local-servers.json` nach 5 s nicht erhalten (`lock_busy`). |
| 6 | `apply --state` hat einen abweichenden Stand gefunden; `settings apply`: `local-servers.json` hat sich seit der Vorschau geändert (`config_changed`). |

Die Exitcodes stehen auch in `kalnor --help`.

## Datenorte

- `KALNOR_DATA` (Standard `~/.local/state/kalnor`): `ledger.sqlite`,
  `pid/`, `roh/`, `worktrees/`, `git-worktrees/`, `chains/` (Owner, Abbruchmarke, Freigaben, Prüfergebnisse und Reservierungen je Kette) sowie waehrend eines `kalnor web`-Serverlaufs
  `live/<run_id>.jsonl` (flüchtiger Antworttext laufender Läufe, 0600, am Laufende gelöscht),
  `web/token`, `web/port`, `web/audit.jsonl` und `web/sessions.json`
  (Sitzungen ueberleben einen Neustart), `local-managed/` (PID-, Log- und Sperrdateien
  verwalteter llama.cpp-Server) und `local-bench.jsonl` (Messwerte von `local bench`).
- `KALNOR_CONFIG` (Standard `~/.config/kalnor`): `routing.started_at.json`,
  `confidentiality.json`, `prices.v3.json` und `sandbox.v1.json`. Fehlen Dateien, gelten die
  eingebetteten Standarddateien aus `config/`. `providers.v1.json` (Anbieter-Registry, Schema
  `schemas/providers.schema.json`) ergänzt die eingebettete Registry je `id`, ein vorhandener,
  aber ungültiger Override ist ein Fehler (Exit 2 bei `provider list|show|check`). Dazu `chains.v1.json` (Rollenbelegung der Ketten)
  und `router.v1.json` (Politik des Router-Kerns, Schema `schemas/router.schema.json`,
  Spec `docs/router-spec.md`). Diese beiden ersetzt ein Override vollständig; ein vorhandener,
  aber unlesbarer oder ungültiger Override ist ein Fehler, kein Rückfall. `chains.v1.json` gilt
  nur mit `chain run --route fixed`; `router.v1.json` lesen `chain route --explain` und `chain run`
  (Standard `--route auto`).

## Beispiele (Fish)

```fish
# Lauf in einem Projekt starten.
kalnor run --cwd $PWD --access exec --model claude-haiku-5-5 -- "baue die Tests"

# Lauf mit codex, nur lesend (Huelle mit verdecktem Home immer aktiv).
kalnor run --backend codex --access read --cwd $PWD -- "lies README.md"

# Lauf mit DeepSeek (Schluessel aus DEEPSEEK_API_KEY).
kalnor run --backend deepseek --class external --cwd $PWD -- "lies README.md"

# Lauf mit Kimi und abweichendem Modell.
kalnor run --backend kimi --class external --model kimi-k3 --cwd $PWD -- "lies README.md"

# Lauf mit dem lokalen Modell (Ollama, Standard qwen3:8b).
kalnor run --backend local --cwd $PWD -- "lies README.md"

# Lokales Modell mit abweichendem Modell und eigener Basis-URL.
kalnor run --backend local --model qwen3-coder:30b --cwd $PWD -- "refaktoriere"

# Denselben codex-Thread weiterfuehren (Thread-ID aus run_started).
kalnor run --backend codex --resume <thread_id> --cwd $PWD -- "weiter"

# Alle Laeufe auflisten.
kalnor status

# Ereignisse des neuesten Laufs als JSON-Zeilen.
set run_id (kalnor status | head -n1 | string split ' ')[1]
kalnor events $run_id --json

# Haengenden Lauf beenden.
kalnor kill $run_id

# Verwaiste Laeufe nach kill -9 aufraeumen und aufloesen.
kalnor recover --wait
kalnor resolve $run_id tombstoned --reason "kill -9 test"

# Bericht als JSON.
kalnor report --json

# Aenderungen einer Provider-Unterhaltung ansehen, apply oder discard.
kalnor changes $run_id --json
kalnor apply $run_id --json
kalnor discard $run_id --json

# Abnahme von Phase 1a mit einem Befehl (live, echter claude).
kalnor selftest

# Abnahme ohne Kosten gegen den Fake-Runner.
kalnor selftest --offline

# Abnahme live mit codex (verbraucht Abo-Kontingent).
kalnor selftest --backend codex

# Abnahme des Provider-Pfads (echte API, Lese-Sandbox und cgroup noetig).
kalnor selftest --backend deepseek

# Provider-Abnahme ohne Kosten gegen den Fake-Anbieter.
kalnor selftest --offline --backend deepseek

# Lokale Arbeitsflaeche auf dem Standardport starten; die Adresse mit dem
# Token erscheint auf stdout.
kalnor web

# Freien Port waehlen lassen (fuer Tests und parallele Instanzen).
kalnor web --port 0

# Vorschau-Port fest setzen oder frei waehlen lassen.
kalnor web --preview-port 9000
kalnor web --preview-port 0

# Abnahme des lokalen Modells (Ollama, kein Schluessel).
kalnor selftest --backend local

# Lokaler Provider-Selbsttest ohne Ollama gegen den Fake-Anbieter.
kalnor selftest --offline --backend local

# Abnahme mit Protokoll an eigenem Ort.
kalnor selftest --log /tmp/abnahme.md
```

Alte Konfigurationsnamen (`vertraulichkeit.json`, `preise.v3.json`,
`katalog.v1.json`) werden nur gelesen, wenn der neue Name fehlt; stderr
meldet den Rückfall. Dabei werden die alten Schlüssel übersetzt.
Vorhandene Datenordner `sitzungen/` und `arbeitskopien/` werden beim Start
nach `sessions/` bzw. `worktrees/` umbenannt, wenn das Ziel fehlt.
