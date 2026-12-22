# Runner-Codex

`crates/runner/src/codex/` führt einen `codex exec --json`-Lauf als Kindprozess
aus, liest dessen JSONL-Strom zeilenweise und hängt die gemappten Ereignisse
an den Ledger. Supervisor, Ledger, Lease und Recovery sind dieselben wie bei
`claude`: der Lauf-Kern liegt in `crates/runner/src/gemeinsam.rs`, beide
Adapter geben ihm nur Argumente, Umgebung und einen Mapper. Es gibt keinen
automatischen Neustart.

## Argument-Schema

`codex_args` baut eine feste Argumentliste. Die Reihenfolge ist Vertrag.

Neuer Lauf:

```
exec --json --ignore-user-config --skip-git-repo-check -s <read-only|workspace-write> -C <cwd> [-m <modell>] <prompt>
```

Wiederaufnahme (`resume` kennt weder `-C` noch `-s`: das Arbeitsverzeichnis
kommt aus dem Prozess, die Sandbox aus `-c`):

```
exec resume --json --ignore-user-config --skip-git-repo-check -c sandbox_mode="<modus>" [-m <modell>] <thread_id> <prompt>
```

Prompt, Modell und Thread-ID dürfen nicht leer sein bzw. nicht mit `-`
beginnen (sonst Fehler vor dem Start). Das Arbeitsverzeichnis muss absolut
sein; die CLI macht es per `canonicalize` absolut, weil ein relatives `-C`
sonst im schon gewechselten Arbeitsverzeichnis noch einmal aufgelöst würde.
stdin ist `/dev/null`; Codex meldet dazu auf stderr `Reading additional input
from stdin...`, das wird nur als `stderr_lines` gezählt.

## Abo-Policy und Umgebung

`pruefe_codex_policy` läuft vor dem Start, ein Verstoß verhindert ihn.
Verboten sind:

- Umgebung: `OPENAI_*` (insbesondere `OPENAI_API_KEY`, `OPENAI_BASE_URL`) und
  `CODEX_API_KEY`.
- Flags: `--dangerously-bypass-approvals-and-sandbox`, `--oss`,
  `--local-provider`.
- Konfiguration per `-c`/`--config` (alle Schreibweisen): `model_provider`,
  `model_providers.*`, `openai_base_url`.
- Sandbox `danger-full-access` oder fehlender Sandbox-Modus.
- `-c mcp_servers…` für alles außer `mcp_servers.kalnor.{command,args,tool_timeout_sec,
  startup_timeout_sec,default_tools_approval_mode}` (der Proxy; kein `env`) und
  `features.apps`/`features.plugins` auf etwas anderes als `false`.

Pflicht sind `--json` und `--ignore-user-config`; so kann die Benutzer-
Konfiguration weder Anbieter noch Sandbox ändern, der Login bleibt über
`CODEX_HOME` bzw. `~/.codex` (`auth.json`) erhalten. Jeder Lauf bekommt zusätzlich
`-c features.apps=false -c features.plugins=false` (Connector-Apps und Plugins bringen
eigene MCP-Server mit, die `--ignore-user-config` nicht abschaltet); mit Broker
außerdem `-c mcp_servers.kalnor.{command,args,tool_timeout_sec,startup_timeout_sec}`
(plus `default_tools_approval_mode` bei schreibenden Servern) und immer die Lese-Hülle.
Item `mcp_tool_call` wird zu `tool_call`/`tool_result` mit dem Namen
`mcp__<server>__<werkzeug>` (Server `kalnor`: der echte Server aus dem
Werkzeugnamen). Siehe `werkzeugkatalog-spec.md`, R19b.

Die Kind-Umgebung ist eine Allowlist: `HOME`, `CODEX_HOME` (falls gesetzt),
`PATH`, `LANG`, `LC_ALL`, `LC_CTYPE`, `USER`, `LOGNAME`, `SHELL`, `TERM`,
`TMPDIR`. Explizit gesetzt (ab R20, wegen der Hülle mit eigenem `/tmp`): `TMPDIR=/tmp`.

## Mapping

`CodexMapper::zeile` ordnet jede Rohzeile zu: ein Ereignis, eine gezählte
redundante Zeile (`turn.started`) oder `unknown` mit `raw_line`. Unbekannte
Typen werden nie verworfen.

- `thread.started` -> `run_started` mit `backend: "codex"`, `session_id` =
  `thread_id`. Der Strom nennt weder Modell noch Arbeitsverzeichnis: `model`
  ist das angeforderte Modell, sonst `unknown`; `cwd` ist das angeforderte
  Arbeitsverzeichnis. Ein zweites `thread.started` ist `unknown`.
- `item.started` mit `command_execution` -> `tool_call` (`call_id` = Item-ID,
  `name: "command_execution"`, `input: {"command": ...}`).
- `item.completed` mit `command_execution` -> `tool_result` (`output` =
  `aggregated_output`, `exit_code` = `exit_code`, `is_error` = Status nicht
  `completed` oder Exitcode ungleich 0).
- Bei `collab_tool_call` wird `item.started` zu einem `tool_call` mit
  Item-ID und Werkzeugnamen (`spawn_agent`, `send_input`, `wait` oder
  `close_agent`). `item.completed` ergibt ein `tool_result`. Bei einem
  einzeln gemeldeten Abschluss rekonstruiert der Mapper den zugehörigen
  Aufruf aus demselben Item. `input` und das JSON in `output` enthalten
  den Typmarker, Werkzeug, Sender, Empfängerliste, Prompt, Werkzeugstatus
  und die von Codex gemeldeten Agentenzustände. Ein erfolgreicher Spawn
  bestätigt den Aufruf. Der Zustand des Kindes steht in `agents_states`
  unter seiner Thread-ID. Ein Lauf sieht nur die Daten seines Exec-Stroms.
  Ältere passende `unknown`-Zeilen lassen sich beim Lesen projizieren.
  [Codex-Exec-Vertrag 0.175.0](https://github.com/openai/codex/blob/rust-v0.175.0/codex-rs/exec/src/exec_events.rs#L195-L242).
- `item.completed` mit `agent_message` -> `assistant_text`.
- `turn.completed` -> `usage` (siehe unten).
- Alles andere wird `unknown` mit Grund `<ereignis>:<item.type>` (etwa
  `item.completed:reasoning`, `item.started:file_change`, `item.updated:...`),
  `turn.failed`, `error` oder `type:<name>`; ebenso Nicht-JSON.
- `stderr` landet im Rohstrom und wird als `stderr_lines`/`stderr_bytes`
  gezählt. Er erzeugt keine Ereignisse. Vor der Kompression schwärzt der
  Runner in beiden Kanälen auch aktive Schlüssel ab sechs Zeichen, die
  erst nach dem Öffnen des Rohstroms registriert wurden.

`run_finished.detail` trägt `redundant_lines:<n>`, `turn_completed_lines:<n>`,
`stderr_lines:<n>`, `stderr_bytes:<n>` und die Nachlauf-Diagnose des
Supervisors (wie bei `claude`).

## Usage

Ein `usage`-Ereignis je `turn.completed`, nicht je physischer Anfrage: der
Strom nennt keine einzelnen Anfragen. Das ist eine Grenze gegenüber `claude`.

Die Zähler in `turn.completed.usage` sind **kumulativ je Thread**, nicht je
Zug. Das zeigen die Aufzeichnungen (`testdaten/codex/`: Lauf 50640 Input, 68
Output; Resume 81519 Input, 78 Output für eine Antwort von wenigen Tokens) und
der Live-Lauf. Der Adapter rechnet deshalb nach `docs/architektur.md` in
Deltas um:

- Neuer Thread: Basis 0. Wiederaufnahme: die CLI sucht im Ledger unter allen
  `usage`-Ereignissen (Anbieter `openai`) der Sitzung (`run_started.session_id`)
  den höchsten kumulativen Stand und übergibt ihn als
  `CodexLaufSpez::usage_basis`. Gewählt wird der Eintrag, der in keinem
  Zählerfeld kleiner ist als ein anderer, nicht der zeitlich letzte. Gibt es
  keinen solchen (unvergleichbare Stände) oder keinen Eintrag, sind alle Deltas
  `unknown` (Hinweis auf stderr), es wird nicht geraten. Verbrauch außerhalb von
  Kalnor und Zwischenläufe ohne `usage` landen im nächsten Delta.
- Springt ein Zähler zurück, ist dessen Delta `unknown`.
- `input_tokens` im Strom enthält die gecachten Tokens (OpenAI-Semantik). Das
  Schema verlangt ungecachten Input: `input_tokens` = Delta aus
  `input_tokens - cached_input_tokens`, `cache_read_tokens` = Delta aus
  `cached_input_tokens`, `cache_write_tokens` = Delta aus
  `cache_write_input_tokens` (in den Aufzeichnungen immer 0),
  `output_tokens` = Delta aus `output_tokens`, `reasoning_tokens` = Delta aus
  `reasoning_output_tokens` (`output_tokens` enthält die Reasoning-Tokens).
- `provider: "openai"`, `provider_request_id` = synthetische, stabile ID
  `codex:<thread_id>:<kumulativer input>:<kumulativer output>` aus dem
  `raw`-Stand des Zuges (so kollidieren Läufe derselben Sitzung nicht im
  `dedupe_key`, und ein Import aus Codex-Sessiondateien kann dieselbe ID
  bilden; fehlen Thread-ID oder Zähler, bleibt sie `unknown`), `models` =
  `[angefordertes Modell]` oder `["unknown"]`, `cost_micro_usd: "unknown"`.
- `raw` ist das Usage-Objekt des Stroms unverändert, also der kumulative
  Stand; er dient als Basis der nächsten Wiederaufnahme.

Kosten meldet der Strom nie: `run_finished.reported_cost_micro_usd` fehlt.

## Abschluss

- Abbruch -> `killed`, Timeout -> `timeout`, Signal -> `crashed`, fehlender
  Beleg (Ausgabe unvollständig, Rohstrom-Fehler, Ziel blockiert) -> `error`;
  wie bei `claude`.
- `turn.failed` gesehen -> `error` mit `detail` `turn.failed:<Text>` (auch bei
  Exit 0). Ein bloßes `error`-Ereignis (etwa Wiederverbindungsversuche) macht
  den Lauf nicht fehlerhaft.
- Exit 0 und `turn.completed` gesehen -> `completed`.
- Exit 0 ohne `turn.completed` -> `error` mit `no_result`.
- Exit ungleich 0 -> `error` mit `exit code <n>` (und letztem `error`-Text).
- Eine `usage limit`-Meldung im Strom (`error`-Ereignis) setzt ein internes
  Limit-Kennzeichen und erzeugt ein `rate_limit`-Ereignis mit Status
  `rejected` (Fenster, Auslastung und Reset unbekannt: die Meldung nennt nur
  eine Ortszeit ohne Zeitzone). Der Lauf endet dann als `rate_limited` mit
  Detail `usage_limit:<Text>`, auch bei Exit 0 (`mapper.rs`, `entscheidung`
  und `stream_fehler`). Eine strukturierte Meldung wie bei `claude` (mit
  `resets_at`) gibt es nicht. `run_finished.failure` (Vertrag 0.20.0) hat die Klasse
  `quota_window`; `resets_at` kommt aus der letzten beobachteten Fensterangabe mit voller
  Auslastung (`quota_observed`, `used_per_mille` 1000, bei mehreren Fenstern das späteste),
  sonst `unknown`. `error` ohne Limit hat die Klasse `other`.

## Lese-Sandbox

Seit R20 startet `kalnor run --backend codex` immer (ohne eigenen Schalter) über
`/usr/bin/bwrap` mit `LeseSandbox` (`docs/architektur.md`, Lese-Sandbox):

- `home` ist `$HOME` (leeres tmpfs), das Projekt ist als Overlay-Arbeitskopie
  eingehängt (bei `--access write|exec` schreibbar, sonst nur lesend).
- `nur_lesen`: die kanonische Programmdatei und ihre Geschwister `codex-*` (Standalone-Paket:
  `codex-code-mode-host`, `codex-exec-server`), je einzeln per `--ro-bind` und nur als normale
  Dateien desselben Eigentümers mit sicherer Pfadkette (`codex::programm_binds`), nie der
  Ordner; nichts, wenn das Programm unter `/usr` liegt. Ein Ordner wie `/tmp` oder
  `/run/user/<uid>` käme sonst mit seinen Sockets (D-Bus, X11/ICE) in die Hülle der vom Modell
  gesteuerten Befehle. Das Ziel hinter `--` ist der kanonische Pfad (hier: statisches ELF unter
  `~/.codex/packages/standalone/...`, Symlink aus `~/.local/bin`).
- Pfadkette: vor dem Bau der Hülle prüft `codex::huelle_pfade_pruefen` (dieselbe Funktion wie die
  Sonde `CodexAppServer`) das Programm (`kette_sicher`: jedes Glied root oder eigener Benutzer,
  kein g+w/o+w, kein Symlink, Sticky nur für höhere Vorfahren) und `auth.json` (kein Symlink,
  kanonischer Pfad, `kette_sicher`). Ein Programm direkt in `/tmp` bricht `run` mit Exit 2 ab.
  `CODEX_HOME` muss der kanonische Pfad sein (ein Symlink darauf wird abgelehnt, weil codex die
  Variable unverändert aus dem Host erbt).
- `lesen_schreiben`: nur `auth.json` aus `CODEX_HOME` bzw. `~/.codex` (Login), nicht das ganze Verzeichnis.
- `verboten`: immer das Kalnor-Datenverzeichnis (`KALNOR_DATEN` bzw. der
  Standard) und alle durch `:` getrennten absoluten Pfade aus
  `KALNOR_LESE_VERBOTEN`. Liegt ein eingeblendeter Pfad (etwa das
  Arbeitsverzeichnis) darin oder umgekehrt, bricht `run` mit Exit 2 ab.
- `netz: true`.

Offene, bewusste Grenze: `CODEX_HOME` ist schreibbar eingeblendet. Codex sieht
dort `auth.json` (Abo-Login), alle Sitzungen und `AGENTS.md`. Die Lese-Sandbox
schützt davor nicht.

Die Huelle ist `/usr/bin/bwrap`; ihre Argumente enden mit `--`, dem
Codex-Programm und den Codex-Argumenten. Der Lauf prüft das (`CodexHuelle`) und
lehnt eine abweichende Huelle vor dem Start ab. Policy und
Mapper sehen nur den Codex-Aufruf. Codex startet seine eigene Sandbox für
Werkzeuge innerhalb von bwrap; das funktioniert mit unprivilegierten
User-Namespaces (live geprüft, Lauf mit `cat` und Resume).

`run` leitet die Codex-Optionen aus `--access` ab. Statt `-s`/`sandbox_mode` (sie ueberstimmen ein
Rechteprofil und sind per Policy verboten) gilt das Profil `kalnor`: `-c default_permissions="kalnor"`,
`-c permissions.kalnor.filesystem={...}` (Projekt `read` bzw. `write`, Programmordner `read`,
`CODEX_HOME/auth.json` `none`) und `-c permissions.kalnor.network.enabled=false` (`read`, `write`)
bzw. `true` (`exec`). Die Websuche ist auf allen Stufen aus (`-c web_search="disabled"`). Bei `none`
sind alle Werkzeug-Features aus (`NONE_FEATURES_AUS`) und `project_doc_max_bytes=0`. Siehe
`docs/arbeitskopie-spec.md`, R20 Runde 2.

## Grenzen

- Usage je Zug statt je Anfrage; kein Modell, keine Kosten im Strom.
- Codex-Sitzungen bleiben unter `~/.codex`: `kalnor selbsttest --backend
  codex` räumt sie nicht auf, weil `state_5.sqlite` auf sie verweist.
- Die Anfrage-ID ist je Zug synthetisch (kumulativer Stand); echte
  Anfrage-IDs des Anbieters nennt der Strom nicht.
- `codex` selbst wird in Tests nie live aufgerufen; Live-Läufe verbrauchen
  Abo-Kontingent.
