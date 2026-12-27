# Kontingente, Guthaben und Verbrauch je Modell

Spezifikation für den Überblick über Abo-Kontingente, API-Guthaben und
den Token-Anteil je Modell für alle angeschlossenen Backends.

## Verbrauch je Modell

- Bericht und Web-API schlüsseln Tokens (Eingabe ungecacht, Cache gelesen,
  Cache geschrieben, Ausgabe, Reasoning), Anfragen, Läufe und Kosten
  zusätzlich **je Backend und Modell** auf. Das Modell kommt aus
  `usage.model` (bzw. dem bedienten Modell des Anbieters), ersatzweise aus
  `run_started.model`; fehlt beides: „unbekannt“.
- Zeiträume: heute, diese Woche, dieser Monat, gesamt.
- CLI: `kalnor report --by-model [--period today|week|month|all] [--json]`.
- Web: `GET /api/report?group=model&period=…`. Die Ansicht „Kosten“ wird
  zu „Verbrauch“ mit Umschalter „Tokens / Kosten“ und Gruppierung „Backend /
  Modell“; je Zeile ein Anteilsbalken (Prozent der Tokens bzw. Kosten im
  Zeitraum) und Tokens pro Sekunde des Modells. Die Startseite zeigt die
  drei Modelle mit dem größten Anteil heute.

## Quellen für Kontingente und Guthaben

Die Guthabenart eines Registry-Anbieters steht im eingebetteten Eintrag (`balance.kind`:
`deepseek`, `kimi`); die Anbieter erscheinen in Registry-Reihenfolge vor codex, claude und local.
Ein Anbieter ohne `balance` ist `unknown` (Quelle `unknown`, Meldung „Keine Guthabenabfrage“).

| Backend | Quelle | Frische |
|---|---|---|
| deepseek | `GET <base>/user/balance` (Bearer `DEEPSEEK_API_KEY`); `is_available`, `balance_infos[]` mit `currency`, `total_balance`, `granted_balance`, `topped_up_balance` | live beim Abruf |
| kimi | `GET <base>/users/me/balance` (Bearer `KIMI_API_KEY`, Basis wie im Adapter, z. B. `https://api.moonshot.ai/v1`); `data.available_balance`, `voucher_balance`, `cash_balance` (USD bei `.ai`, CNY bei `.cn`) | live beim Abruf |
| codex | `rate_limits` aus den Codex-Sitzungsprotokollen (`$CODEX_HOME/sessions/**/rollout-*.jsonl`, jüngste Zeile mit `rate_limits`) und aus dem `codex exec --json`-Strom der Kalnor-Läufe: `primary`/`secondary` mit `used_percent`, `window_minutes`, `resets_at`. Nur diese Felder lesen, nie `auth.json`. | Zeitpunkt der letzten Meldung |
| claude | `rate_limit`-Ereignisse im Ledger (`status`, `window`, `utilization`, `resets_at`) und Rückweisungen | Zeitpunkt der letzten Meldung |
| local | je lokalem Server (`docs/lokale-server-spec.md`): erreichbar, geladene Modelle, Kontext | live |

Keine Abfrage über OAuth-Tokens der Abo-CLIs (Abo-Regel des Gesamtplans).
Unbekanntes steht als „unbekannt“ mit Alter der letzten Meldung da, nie als
0 oder 100 %.

## Verhalten

- Live-Abfragen nur auf Anforderung (Ansicht öffnen, „Aktualisieren“,
  `kalnor quota`), Ergebnis 60 s im Speicher, Frist 10 s je Anbieter.
  Schlüssel nur aus der Prozessumgebung, nie in Antwort, Log oder Ledger.
- Jede Abfrage schreibt `quota_observed` (contract MINOR) mit Backend, Art
  (`balance` | `window`), Werten und Quelle, damit Verlauf und Router sie
  nutzen können.
- Warnstufen: Guthaben unter 1 USD bzw. 7 CNY → `low`, `is_available` false
  oder ≤ 0 → `empty`; Fenster über 80 % → `low`, Rückweisung → `exhausted`
  bis Reset.

## Oberfläche und CLI (Parität)

- CLI: `kalnor quota [--json] [--refresh]`: eine Zeile je Backend.
- Web: `GET /api/quotas` (`?refresh=1`). Kopfleiste: Zustandssymbol je
  Backend (Form plus Text, nicht nur Farbe); Ansicht „Kontingente“ neben
  „Verbrauch“: je Backend eine Karte mit Guthaben bzw. Balken je Fenster
  (5 h, Woche), Reset als relative Zeit, Quelle und Alter. Im Dialog „Neuer
  Lauf“ zeigt die Backend-Karte den Zustand; „leer“ macht sie nicht
  startbar mit Grund.
- Einstellungen (P2 des Einstellungs-Assistenten): Die Verwaltung der lokalen Server und die
  Anbieter-Registry ziehen aus „Kontingente“ in die Ansicht „Einstellungen“ (`#/einstellungen`);
  die Karte „Lokal“ behält einen Link „Verwalten“. Die Schlüsselprobe je Backend
  (`kalnor settings check`, `POST /api/settings/backends/{backend}/check`) hat typisierte
  Ergebnisse (`ok`, `key_rejected`, `rate_limited`, `provider_error`, `network_error`,
  `invalid_response`) mit Fehlerklasse nach `contract 0.20.0`, ist bei gesetzter
  Basis-URL-Überschreibung gesperrt und ruft nie `Kontingente::laden`.

## R18b: Abo-Kontingente live

- Codex: bei Abfrage startet `kalnor` `codex app-server` (stdio, JSON-RPC;
  Pfad per `KALNOR_CODEX_BIN` überschreibbar), sendet `initialize`, die
  Notification `initialized` und `account/rateLimits/read`, beendet den
  Prozess und bricht nach 10 s ab. Nur Ratelimit-Felder werden übernommen:
  alle Töpfe (`buckets`: `id`, `name`, `primary`/`secondary` mit
  `used_per_mille`, `window_minutes`, `resets_at`, `credits`, `plan_type`),
  das Hauptfenster aus `rateLimits` zusätzlich flach, dazu
  `ordinary_usage_allowed` und `reset_credits_available`. Quelle
  `codex_app_server`. Schlägt der Aufruf fehl, gilt wie bisher die jüngste
  Sitzungsdatei (`codex_session`) bzw. das Ledger (`codex_exec_json`).
  Zugangsdaten liest nur codex selbst; `kalnor` greift nie auf
  `auth.json` oder Usage-Endpunkte zu. `codex app-server` ist ein Fremdprogramm
  und läuft als Sonde `CodexAppServer` (`einstellungen/sonde.rs`, Profil `authenticated`) in
  einer bwrap-Hülle: Umgebung nach derselben Erlaubtliste wie der Codex-Lauf
  (`HOME`, `CODEX_HOME`, `PATH` (in der Hülle fest `/usr/bin:/bin`), Sprache, `USER`, `LOGNAME`, `SHELL`,
  `TERM`, `TMPDIR=/tmp`; kein `OPENAI_*`, kein `CODEX_API_KEY`, kein Schlüssel von DeepSeek oder
  Kimi, nichts von Kalnor), Netz offen, `HOME` als tmpfs mit nur `auth.json` (aus `CODEX_HOME`
  bzw. `~/.codex`) eingeblendet, Programmdatei samt `codex-*`-Geschwistern (s. u.), leeres Arbeitsverzeichnis, eigener
  PID-Namespace. Datenordner und Konfiguration von Kalnor sind nie sichtbar. Vom Programm kommen nur die Datei und ihre Geschwister `codex-*` (normale
  Dateien desselben Eigentümers, Standalone-Paket) hinein, nie der Ordner; dieselbe Regel wie im `codex`-Lauf
  (`codex::programm_binds`, `codex::huelle_pfade_pruefen`). `auth.json`, die einzige schreibbare Quelle, darf kein Symlink
  sein und wird nach derselben Kettenprüfung am kanonischen Pfad gebunden (`CODEX_HOME` in der Hülle
  zeigt dorthin); sonst `probe_refused`. Ist ein Glied der Pfadkette der Datei für Gruppe oder alle
  schreibbar oder fremd besessen (umask-002-Installationen, linuxbrew: bewusst fail-closed), startet die
  Abfrage nicht (`probe_refused`, Einzelheiten `docs/lokale-server-spec.md`). Die Ausgabegrenze gilt nach jedem
  Lesen vor jeder JSON-Verarbeitung (höchstens Restbudget plus ein Prüfbyte wird gelesen). Die Frist von 10 s
  beendet die ganze Hülle samt allen Nachkommen (auch solchen, die mit `setsid` die Prozessgruppe
  verlassen), und die gelesene Ausgabe ist auf 1 MiB begrenzt (mehr gilt als Fehler). Ein relatives
  `KALNOR_CODEX_BIN` mit Verzeichnisanteil wird gegen das Arbeitsverzeichnis des Aufrufers
  aufgelöst. Das gilt auch für `GET /api/quotas`. Scheitert die Hülle (etwa weil codex weitere
  Pfade im Home braucht), gilt die Abfrage als fehlgeschlagen und es greift der Rückfall auf
  Sitzungsdatei und Ledger; ein Lauf ohne Hülle findet nie statt.
  In der schmalen `/etc`-Sicht der Hülle kommen für dieses Profil zusätzlich `/etc/resolv.conf`
  und `/etc/hosts` lesend hinein (Namensauflösung; ohne sie scheitert codex mit „error sending
  request“ und es gilt der Rückfall). Weitere Freigaben braucht codex nicht: `config.toml`,
  Sitzungen und das übrige `~/.codex` bleiben unsichtbar (Home ist tmpfs).
  **Manueller Live-Nachweis (2026-11-14, kein automatischer Test):** mit temporärem
  `KALNOR_DATA`/`KALNOR_CONFIG`, echtem `HOME` und echter Anmeldung liefert
  `kalnor quota --refresh --json` für codex `source: codex_app_server`. Ohne
  `resolv.conf`/`hosts` in der Hülle lieferte derselbe Aufruf `codex_session` (Rückfall).
- Basis-URL: `fetch_balance` (Guthaben von DeepSeek und Kimi) lehnt eine
  `KALNOR_PROVIDER_BASE_URL` ausserhalb Loopback ab (Grund
  „Basis-URL-Überschreibung ist keine Loopback-Adresse“); der Schlüssel geht nie an die fremde
  Adresse. `DEEPSEEK_BASE_URL` und `KIMI_BASE_URL` gelten wie bisher.
- Tests starten nie das echte `codex` und fragen keine echten Anbieter ab: Im
  Test-Binary der Bibliothek ist der Standard von `codex_programm()` ein Pfad
  ohne Programm. Integrationstests starten kalnor nur über
  `gemeinsam::kalnor_befehl()` (`tests/gemeinsam/mod.rs`); der Starter setzt
  `KALNOR_CODEX_BIN` auf einen Pfad ohne Programm und `KALNOR_LOCAL_BASE_URL` auf
  einen toten Loopback-Port (keine Suche nach echten lokalen Servern auf den
  Standardports) und vererbt `DEEPSEEK_API_KEY`, `KIMI_API_KEY` und die
  Proxy-Variablen (`ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, auch klein geschrieben; ureq liest
  sie selbst) nicht (ohne Schlüssel fragt die Guthabenabfrage kein Netz ab). Das gilt auch für
  `kalnor chain run` mit dem Standard `--route auto`, für `kalnor quota` und für
  `chat` (`/status`), die `Kontingente::laden` aufrufen. Ein Test mit leerer Umgebung
  startet über `gemeinsam::kalnor_befehl_leer()` (setzt dieselben Sperren nach dem
  Leeren); `env_clear()` am Starter würde sie löschen. Ein Test, der einen Fake
  braucht, setzt die Variablen danach selbst. Einzige Ausnahme: `kette_route.rs`
  entfernt `KALNOR_CODEX_BIN` und stellt ein eigenes `codex` (Marke je Aufruf) vor
  den `PATH`. `tests/kein_echter_codex.rs` prüft beide Starter (Variablen und
  Laufzeitprobe mit `codex`-Falle im `PATH` und `kalnor quota`, die auch die
  abgefragte lokale Adresse prüft), die Ausnahmeliste und per Text, dass kein Test das
  Binary am Starter vorbei startet oder `env_clear()` nutzt; `tests/kein_proxy.rs` prüft
  mit einer Proxy-Falle (Kindprozess mit Proxy-Variablen), dass die Starter keine
  Verbindung zum Proxy auslösen; die Textprüfung ersetzt
  nicht den Volltest mit ausführbarer Falle (ein `codex` im `PATH`, das jeden
  Aufruf protokolliert und mit Exit 1 endet): `cargo test --workspace` unter
  dieser Falle muss 0 Aufrufe zeigen.
- Claude, Ledger: Der Mapper schreibt je Eintrag in `unifiedWindows`
  (`five_hour`, `seven_day`, `seven_day_<modell>`, beliebige weitere) ein
  `rate_limit`-Ereignis. Der Snapshot zeigt je Fenster die jüngste Meldung
  (Auslastung 0..1 → Prozent, Reset, Status); unbekannte Schlüssel erhalten
  einen lesbaren Namen („Woche · Opus“).
- Claude, interaktive CLI: `kalnor statusline` wird in Claude Code als
  `statusLine`-Kommando eingetragen (Einrichtung durch den Nutzer, nicht
  durch `kalnor`). Es liest das Statuszeilen-JSON von stdin, schreibt, wenn
  `rate_limits` (`five_hour`, `seven_day` mit `used_percentage`, `resets_at`)
  vorhanden ist, höchstens einmal je 60 s ein `quota_observed`
  (Quelle `claude_statusline`) und gibt eine Zeile aus
  (`Modell | 5 h x % | Woche y %`). Es scheitert nie (Exit 0). Der Snapshot
  nimmt je Fenster die jüngere Meldung aus Ledger-Läufen oder Statuszeile.
  Unter Windows zeigt der native Befehl Modell und Rate Limits aus demselben
  JSON an. Dafür sind weder eine Konfiguration noch ein Ledger nötig. Die
  Werte bleiben auf die Ausgabe beschränkt. Beide Plattformen akzeptieren
  höchstens 1 MiB UTF-8 und zeigen bei ungültiger Eingabe `Claude`.
- Web: je Backend mehrere Töpfe bzw. Fenster untereinander mit Balken; Plan
  und Credits, sofern bekannt; sonst „unbekannt“.

## Verbrauch außerhalb von Kalnor

Der Bericht (`kalnor report`, `GET /api/report`, Ansichten „Verbrauch“ und
„Kosten“) zeigt auch Arbeit in interaktiven Sitzungen von Claude Code und
Codex, damit der Gesamtverbrauch aller Systeme sichtbar ist.

**Herkunft.** `origin: kalnor | external | all`, Standard `all`. CLI:
`--origin`, Web: Auswahl „Herkunft“, jede Zeile trägt `origin` und `source`
(`ledger`, `claude_code`, `codex_cli`). Externe Zeilen haben keine Laufanzahl
(`run_count` 0), dafür `request_count` und `session_count`. Tokens/s ist
„unbekannt“, weil keine Dauer vorliegt. Mit `--run` entfällt Externes.

**Quellen.** `~/.claude/projects/**/*.jsonl` (bzw. `$CLAUDE_CONFIG_DIR`,
inklusive `subagents/`) und `~/.codex/sessions/**/rollout-*.jsonl` (bzw.
`$CODEX_HOME`). Kein Netz, kein Ledger-Eintrag.

**Datenschutz.** Gelesen werden nur Usage-Zähler, Modell, Zeitstempel,
Sitzungs-ID und Request-ID. Texte, Pfade und Inhalte werden nicht geparst und
nicht gespeichert; auch der Dateipfad wird nur als SHA-256 im Index geführt.
`auth.json` und `.credentials.json` werden nie gelesen.

**Zählregeln.**
- Claude Code: Zeilen `type: assistant` mit `message.usage`. Je `requestId`
  zählt genau eine Anfrage (ohne `requestId` die `message.id`). Claude
  schreibt je Inhaltsblock eine Zeile derselben Anfrage, die Zähler wachsen beim
  Streaming; je Zähler gilt der höchste Stand. Der Schlüssel gilt global über
  alle Dateien, weil fortgesetzte Sitzungen Historie kopieren. `<synthetic>`
  wird ignoriert. Cache-Schreiben ist `cache_creation_input_tokens`, Reasoning
  `output_tokens_details.thinking_tokens` (steckt in der Ausgabe).
- Codex: Events `event_msg/token_count` mit `info.last_token_usage`; das Modell
  steht im jeweils letzten `turn_context`, die Sitzung in `session_meta.id`.
  `input_tokens` enthält die gecachten Tokens (OpenAI-Semantik, wie im Runner:
  ungecacht = Eingabe minus gecacht). Wiederholt sich `total_token_usage` oder
  Zeitstempel plus Werte unverändert, ist das Event ein Duplikat. Geprüft: Die
  Summe der deduplizierten `last_token_usage` entspricht dem kumulativen Stand.
- Keine Doppelzählung: Läufe, die Kalnor über `claude` oder `codex` startet,
  landen ebenfalls in `~/.claude/projects` bzw. `~/.codex/sessions` (der
  Runner setzt weder `--no-session-persistence` noch `--ephemeral`). Ihre
  Sitzungs-IDs stehen im Ledger (`run_started.session_id`); der Bericht schließt
  sie bei der Abfrage aus.

**Index und Tempo.** SQLite `extern-usage.sqlite` im Datenordner: Lese-Offset je
Datei (nur vollständige Zeilen) und je Anfrage eine Zeile mit UTC-Tag, Quelle,
Modell und Zählern; der Bericht aggregiert je Tag, Quelle, Backend und Modell.
`report` liest nur Neues nach, nur Dateien mit Änderung seit Periodenbeginn,
neueste zuerst, mit Größenlimit (1 GiB) und Frist (8 s) je Aufruf. Bleibt Rest,
steht `external_import.complete: false` samt `pending_files` im Bericht, und der
nächste Aufruf liest weiter. `report` legt den Datenordner für diesen Index an.

**Kosten.** Externe Kosten sind ein „API-Gegenwert“ zum Listenpreis aus
`prices.v3.json` (Provider `anthropic` bzw. `openai`, Modellname exakt;
Reasoning wird nicht zusätzlich bepreist). Abo-Nutzung kostet pro Token nichts;
der Betrag ist nur ein Vergleichswert. Fehlt ein Preiseintrag, bleibt der
Wert unbekannt, nie 0. Der Index aggregiert je Tag und Modell und kennt die
Promptlänge je Request nicht; `claude-haiku-5-5` (Preisfenster nach
Promptlänge, `docs/ledger.md`) bleibt deshalb im externen API-Gegenwert unbekannt.

Preisstand (Abruf 2026-11-13): Anthropic laut Pricing-Seite der Claude-Doku
(Cache-Write als 1-Stunden-Tarif), OpenAI laut developers.openai.com/api/docs/pricing
(Standard, Short Context; Cache-Write `unknown`; `gpt-5.6-sol` ist ein
Aktionspreis bis 2026-11-30), Kimi und DeepSeek laut Herstellerseite. Die
Zuordnung ist ein exakter Treffer auf Anbieter und Modell-ID: Datumssuffixe
(`claude-haiku-4-5-20251001`) brauchen einen eigenen Eintrag, ein Praefix-
Matching gibt es nicht. Modelle fremder Anbieter hinter Claude Code oder
Codex (`deepseek-flash` unter `claude`/`codex`) werden nicht gefunden, weil
der Bericht nur `anthropic` bzw. `openai` abfragt. Ohne belegten Preis
bleiben `k3` (Alias), `kimi-for-coding`, `kimi-for-coding-highspeed`, `k3-256k` und
`codex-auto-review` unbekannt.
