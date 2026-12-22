# Runner-Claude

`crates/runner/src/claude/` fuehrt einen `claude`-Lauf als Kindprozess aus,
liest dessen `--output-format stream-json`-Strom zeilenweise und haengt die
gemappten Ereignisse an den Ledger. Kein automatischer Neustart und kein
eigener Limit-Automatismus; die reine Funktion `naechster_versuch` bleibt beim
Aufrufer.

## Argument-Schema

`claude_args` baut eine reduzierte, fest verdrahtete Argumentliste, damit der
Lauf deterministisch im Abo-Modus laeuft und keine Fremdkonfiguration hineinragt.
Reihenfolge ist Vertrag:

- `-p <prompt>`; leer oder mit `-` beginnend wird abgelehnt.
- `--output-format stream-json`
- `--include-partial-messages` (Pflicht, liefert `message_start`/`message_delta`).
- `--verbose`
- `--setting-sources ""`
- `--strict-mcp-config`
- `--permission-mode dontAsk`
- `--model <modell>`
- `--tools <liste>`: genau die erlaubten Werkzeuge, kommagetrennt; leer deaktiviert. Erzeugt `run` aus `--access` (kein eigener CLI-Schalter mehr).
- `--allowedTools <regeln>`: erlaubte Regeln, kommagetrennt, ebenfalls aus `--access` erzeugt; mit Broker zusätzlich `mcp__kalnor__*`.
- `--settings <json>` nur bei `--access exec`, immer mit der festen Sandbox-JSON (`BEFEHLS_SANDBOX_EINSTELLUNGEN`, claudes Befehls-Sandbox, Befehle ohne Netz); `--setting-sources ""` bleibt.
- `--mcp-config <json>` nur mit Broker (`--mcp` oder gewählte Skills), nach `--allowedTools`.
- `--resume <session>` nur bei Wiederaufnahme, immer als letztes Argument.

`run` leitet aus `--access` Werkzeuge und Regeln ab: `read` ergibt
`Read, Grep, Glob, LS` mit `Read(./**)`, `write` zusätzlich `Edit, Write` mit
`Edit(./**)`, `exec` zusätzlich `Bash`; `none` hat keine Werkzeuge. Die
Leseregel begrenzt die Lesewerkzeuge auf das Arbeitsverzeichnis (live geprueft am
2026-11-11 mit claude 2.1.322: Read, Grep und Glob auf Pfade ausserhalb des
cwd werden in `dontAsk` verweigert, innerhalb funktioniert Read). Grep/Glob
koennen innerhalb des cwd dadurch ebenfalls gesperrt sein (fail-closed,
ungeprueft). Seit R20 laeuft `claude` immer in der bwrap-Huelle mit Overlay-Arbeitskopie (`docs/arbeitskopie-spec.md`, Abschnitt R20).

## Abo-Policy und Umgebung

`pruefe_abo_policy` wird vor dem Start geprueft; ein Verstoss ist ein eigener
Fehler und verhindert den Start. Verboten sind gesetzte `ANTHROPIC_API_KEY`,
`ANTHROPIC_AUTH_TOKEN` und `ANTHROPIC_BASE_URL` im Kind-Env sowie die Flags
`--bare`, `--settings` und `--dangerously-skip-permissions`. `--mcp-config` ist nur
als Proxy-Konfiguration erlaubt: genau einmal, als JSON mit genau einem Server `kalnor`
(stdio, ohne `env`), der nur `mcp-proxy --socket <abs. Pfad>` startet (siehe
`werkzeugkatalog-spec.md`, R19b).
Pflicht sind `--setting-sources ""`, `--strict-mcp-config` und
`--include-partial-messages`; ein gesetztes `--permission-mode` muss `dontAsk`
sein.

Die Kind-Umgebung entsteht ueber eine Allowlist (`env_erlaubt`). Erlaubt sind:

- `HOME`: Abo-Login/OAuth liegt in `~/.claude` und `~/.claude.json`.
- `PATH`: zum Finden von `claude` und der Werkzeuge.
- `LANG`, `LC_ALL`, `LC_CTYPE`: Locale.
- `USER`, `LOGNAME`: Identitaet fuer Login und Anzeige.
- `SHELL`: das Bash-Werkzeug nutzt die Shell.
- `TERM`: Terminaldarstellung, unschaedlich im stream-json-Betrieb.
- `TMPDIR`: temporaere Dateien.

Weil die Liste eine Allowlist ist, kommen Marker einer umgebenden
Claude-Code-Sitzung (`CLAUDECODE`, `CLAUDE_CODE_*`, `ANTHROPIC_*`) nie an.
Einzige bewusste Ausnahme ist `env_explizit`, das
`CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` setzt (dazu `SHELL=/usr/bin/bash` und `TMPDIR=/tmp`
wegen der Hülle ab R20) und damit das Auto-Memory der CLI
abschaltet: maschinengebundene Notizen sind im Abo-Betrieb unerwuenscht. Die
Policy prueft diese Variable als Pflicht; weitere `CLAUDE_CODE_*`-Variablen
sind unzulaessig.

## Mapping

`ClaudeMapper::zeile` ordnet jede Rohzeile zu: entweder erzeugt sie ein oder
mehrere Ereignisse, oder sie ist eine bekannt-redundante Teilzeile und wird
nur gezählt. Der Runner speichert `stdout` und `stderr` getrennt und schwärzt
erkannte Geheimnisse vor der Kompression. Der Filter berücksichtigt auch
aktive Schlüssel ab sechs Zeichen, die erst nach dem Öffnen des Rohstroms
registriert wurden. Typisierte Payloads werden über einen synthetischen
Umschlag gegen den Ereignis-Vertrag geprueft; ein Verstoss wird `unknown`.

- `system/init` -> `run_started` mit `backend: "claude"`, `session_id`, `model`
  und `cwd`; fehlende Werte werden `"unknown"`.
- `assistant` je Content-Block: `text` -> `assistant_text`, `tool_use` ->
  `tool_call`; Denkbloecke (`thinking`) werden `unknown`. Die Zwischen-usage
  dieser Zeile wird ignoriert.
- `user`/`tool_result` -> `tool_result` mit `call_id`, `output`, `is_error` und
  `exit_code: "unknown"`.
- `rate_limit_event` -> `rate_limit`; `window` aus `rateLimitType`,
  `utilization` aus `unifiedWindows[rateLimitType]` in Promille, `resets_at`
  aus `resetsAt`. `rejected` wird fuer den Abschluss gemerkt.
- `stream_event`/`message_start` und `message_delta` werden ausgewertet (Id,
  Modell und Endzaehler), erzeugen aber kein eigenes Ereignis.
  `content_block_start/delta/stop` und `message_stop` sind redundant.
- Nur Kanal `stdout` wird gemappt. `stderr` landet im Rohstrom, wird als
  `stderr_lines`/`stderr_bytes` gezaehlt und in `run_finished.detail`
  ausgewiesen; er erzeugt keine Ereignisse und beeinflusst den Abschluss nicht.
- `result` ist eine verarbeitete Zeile: sie wird mit eigenem Zaehler
  (`result_lines`) gezaehlt, nicht als `unknown`.
- Defekte `message_start`/`message_delta` (fehlende Id, Delta ohne offene
  Nachricht) werden `unknown` mit Grund; die Id der aeusseren Zeile
  (`api_message_id`) hat Vorrang vor der offenen Nachricht.
- Alles andere, auch Nicht-JSON und Hook-Zeilen, wird `unknown` mit `raw_line`;
  ebenso unbekannte `stream_event`-Typen.

Redundante Teilzeilen werden vom Mapper gezaehlt; die Anzahl steht in
`run_finished.detail` als `redundant_lines:<n>`. Verarbeitete `result`-Zeilen
stehen als `result_lines:<n>`, gezaehlter `stderr` als `stderr_lines:<n>` und
`stderr_bytes:<n>`.

## Usage

Genau ein `usage`-Ereignis je physischer Anfrage = je `assistant.message.id`.
Id und Modell kommen aus `stream_event`/`message_start` (`event.message.id`
und `event.message.model`), die Endzaehler aus `stream_event`/`message_delta`
(`event.usage`). Die Zwischen-usage der `assistant`-Zeilen ist kein Endwert
und wird ignoriert.

- `provider`: `"anthropic"`, `provider_request_id`: `message.id`.
- `input_tokens`: `usage.input_tokens` (ungecacht), `cache_read_tokens`:
  `cache_read_input_tokens`, `cache_write_tokens`:
  `cache_creation_input_tokens`, `output_tokens`: `usage.output_tokens`.
- `reasoning_tokens`: `output_tokens_details.thinking_tokens`, sonst `unknown`.
- `models`: `[message.model]`; `cost_micro_usd` bleibt je Anfrage `unknown`.
- `raw`: das Usage-Objekt aus `message_delta` verbatim.
- Endet der Strom ohne `message_delta` fuer eine begonnene Nachricht, kommt
  `usage` mit den bekannten Zaehlern aus `message_start` und
  `output_tokens`/`reasoning_tokens` `unknown`; nie der Zwischenstand als
  Endwert.
- Synthetische Null-Usage (Modell `<synthetic>`) bleibt echter Wert `0`.

## Gemeldete Laufkosten

`result.total_cost_usd` wird an der Grenze in ganzzahlige Mikro-USD gerundet
und als optionales Feld `reported_cost_micro_usd` (`Wert<u64>`) in
`run_finished` gefuehrt. Fehlt ein `result`, fehlt auch das Feld. Je Anfrage
bleibt `cost_micro_usd` `unknown`. Ist `total_cost_usd` nicht endlich,
negativ oder ueber `u64` hinaus, ist das Feld vorhanden und `unknown`.

## Abschluss

`abschluss` baut `run_finished` aus dem Supervisor-Ergebnis und dem Strom:

- Abbruch-Handle -> `killed`, Timeout -> `timeout`, Kind durch fremdes Signal
  beendet -> `crashed`; diese bleiben unveraendert.
- Fehlt ein Beleg (Ausgabe unvollstaendig, Rohstrom-Fehler, Ziel blockiert) ->
  `error`.
- Sonst `rate_limited`, wenn ein `rate_limit rejected` gesehen wurde und der
  Lauf nicht erfolgreich endet. `run_finished.failure` (Vertrag 0.20.0) hat dann die Klasse
  `quota_window` und `resets_at` aus dem spätesten `resetsAt` der abgelehnten Fenster; jeder
  andere Fehler (`error`) hat die Klasse `other`. Eine Überlast-Klasse für `claude` gibt es
  nicht, solange keine aufgenommene Ausgabe sie belegt (Entwurf 4.2, „Text vor Umsetzung an
  Aufnahmen prüfen“).
- `error` bei `result` mit Fehler oder fehlendem `result` (`no_result`).
- `completed` nur bei Exit 0 und fehlerfreiem `result`.
- `exit_code` kommt ausschliesslich aus der echten Beendigung; ohne echten
  Exitcode ist das Feld `null` (`signal` nur bei Signal, `killed`/`timeout`
  erhalten ein synthetisches Signal).
- `detail` traegt zusaetzlich `redundant_lines:<n>`, sobald redundante
  Teilzeilen gezaehlt wurden.

Zusaetzlich haengt `claude_lauf` die Nachlauf-Diagnose des Supervisors an
`run_finished.detail` an. Endet die Kindwurzel selbst, meldet der Supervisor
die zu diesem Zeitpunkt noch in der Lauf-cgroup verbliebenen Prozesse
(`rest_nach_wurzel:<n>[comm,...]`, hoechstens 16 Eintraege), die Dauer von
Wurzelende bis zum Leerlaufen der cgroup (`nachlauf_ms:<n>`) und ob
`cgroup.kill` noetig war (`cgroup_kill:true`). Bleibt kein Prozess zurueck,
steht nur `nachlauf_ms:<n>` im Detail.

## Limit

`naechster_versuch` ist rein und startet nichts neu: bekannter Reset -> Reset
plus 30 s, sonst exponentiell ab 60 s mit Deckel 1 h. `versuch` ist die Anzahl
bereits erfolgter Versuche; nach drei Versuchen kommt `None`.

## Lauf-Funktion

`claude_lauf` verbindet Profil, Policy, Supervisor (Trampolin, cgroup, Abbruch,
Timeout), Mapper und Lebenszyklus/Ledger: Argumente bauen, Policy pruefen, Lauf
anlegen und nach `running` ueberfuehren, Supervisor starten, Ereignisse ueber
einen ZeilenZiel-Adapter in den Speicher geben und atomar abschliessen. Die
Zustaende `queued -> starting -> running` werden ueber `StateStore` gefuehrt;
das `run_started`-Ereignis kommt aus dem Mapper (`system/init`).

## Abgleich: Summe der Anfragen gegen `result`

Geprueft an den Teststroemen in `testdaten/claude/`:

| Strom | `input_tokens` | `cache_read` | `cache_write` | `output_tokens` |
|---|---|---|---|---|
| `claude-partial.jsonl` | 2 = 2 | 649 = 649 | 3012 = 3012 | 5 = 5 |
| `claude-run.jsonl` | 4 = 4 | 65224 = 65224 | 42639 = 42639 | unknown != 152 |
| `claude-resume.jsonl` | 2 = 2 | 54021 = 54021 | 58 = 58 | unknown != 12 |
| `claude-ratelimit.jsonl` | 0 = 0 | 0 = 0 | 0 = 0 | 0 = 0 |

Mit `--include-partial-messages` liefert `message_delta` die Endzaehler; in
`claude-partial.jsonl` stimmen `output_tokens` und `thinking_tokens` exakt mit
`result.usage` ueberein. Ohne Partial-Zeilen (alte Aufnahmen) ist der
End-`output_tokens` nur im `result` sichtbar und die Anfrage meldet ihn als
`unknown`, statt den zu niedrigen Zwischenstand der `assistant`-Zeile als
Endwert zu fuehren. Deshalb traegt jede Anfrage ihre eigenen Zaehler, und die
Laufkosten kommen ausschliesslich aus `result.total_cost_usd`.

## Grenzen

- `total_cost_usd` ist der vom CLI gemeldete Listenpreis, keine Abo-Abrechnung.
- `claude` selbst wird in Tests nie live aufgerufen; die Live-Pruefung macht der
  Auftraggeber separat.
