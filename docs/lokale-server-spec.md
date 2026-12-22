# Lokale Server (Backend `local`)

Stand 2026-11-12. Das Backend `local` ist ein allgemeiner Typ für lokale,
OpenAI-kompatible Server (`/v1/chat/completions`, Werkzeugaufrufe, `usage`).
Ollama und Strata sind getestet; LM Studio und llama.cpp laufen ohne
Sonderlogik als `openai`-artige Server.

## Konfiguration

- Datei `~/.config/kalnor/local-servers.json` (`KALNOR_CONFIG` überschreibt
  den Ordner): `{"version":1,"servers":[{"name","kind","base_url"}]}`.
  `kind`: `ollama`, `strata`, `lmstudio`, `llamacpp`, `openai`. `name`:
  a-z, 0-9, `-`, `_`; dient als Modellpräfix.
- Fehlt die Datei, erkennt Kalnor auf 127.0.0.1 (Frist 1 s je Server,
  parallel): Ollama 11434 (`/api/tags`, `/api/ps`), Strata 8080 und 8090
  (`GET /health` mit `service:"strata"`, `GET /v1/models`), llama.cpp 8080,
  LM Studio 1234. Ollama steht immer in der Liste. Sobald die Datei existiert,
  gilt nur sie. Die Datei legt nur ein Plan `adopt` mit Vorschau an (`kalnor settings adopt` oder `kalnor local add` ohne Datei, Assistent P3, E4): er trägt alle erkannten, erreichbaren Server ein, nicht nur Ollama, außer solchen auf Ports anderer Benutzer. Ein vorhandener Name wird nur mit `--replace` ersetzt (sonst Bedienfehler, Exit 2; Web: 409, Feld `replace`). Lesen, Ändern und Schreiben der Liste laufen unter einer `flock`-Sperre (`local-servers.json.lock`); der Konflikt kommt aus `hinzufuegen` selbst, ohne Vorabprüfung.
- `KALNOR_LOCAL_BASE_URL` (Tests) ersetzt beides durch einen Ollama-Eintrag.

## Sicherheitsgrenze

Die Klasse `local` geht nur an Loopback (127.0.0.0/8, ::1, localhost). Die
Adresse wird geprüft beim Laden der Datei, bei `local add`, beim Auflösen von
`--model` (vor jedem Seiteneffekt), in `provider_lauf` vor dem Start und im
Transport vor jeder Anfrage; dort ohne HTTP-Weiterleitungen. URLs mit
Zugangsdaten (`user@host`) und Nicht-http(s) werden abgelehnt (Exit 2).

## Modelle

IDs tragen den Server als Präfix: `strata:qwen3.8-flash-next-q2_0`,
`ollama:qwen3-coder:30b`. Getrennt wird beim ersten `:`, aber nur, wenn der
Kopf ein bekannter Servername ist; sonst gilt die ID als unpräfixiert und
bleibt Ollama (bisheriges Verhalten). `run_started` trägt `server` und
`server_kind` (contract 0.14.0, optional); `model` ist der Name beim Server.
Folgeläufe aus der Arbeitsfläche setzen den Präfix wieder davor.

## Backend-Name

`Backend::name()` ist jetzt `local` (vorher `lokal`); `external_name` entfällt.
Alte Ledger-Einträge mit `lokal` gelten beim Lesen (Bericht, Web, Sitzungen)
als `local`.

## Provider-Verhalten

Die Schleife arbeitet standardmäßig ohne Streaming (`stream:false`); `usage` kommt daher
immer in der Antwort. Mit `run --stream` bzw. `chat --stream=always` holt sie die Antwort
als SSE-Strom (`stream:true` mit `stream_options.include_usage`); lehnt ein Server das
Feld mit 400/422 ab, folgt genau ein zweiter Versuch ohne das Feld, und fehlt die Usage am
Ende, schreibt der Lauf `usage` mit `unknown`-Zählern (`docs/provider.md`). Ein Textaufruf
(Qwen-XML, Hermes-JSON) wird erst auf dem aggregierten Text gerettet; die Live-Anzeige
zeigt ab der ersten Marke nichts mehr. `reasoning_content`
(Strata, xhigh als Standard) wird verworfen und nicht zurückgeschickt; die
Reasoning-Tokens stecken in `completion_tokens` (`reasoning_tokens`:
unbekannt). `--reasoning low|medium|high` sendet `reasoning_effort`, nur für
Server der Art `ollama`, `strata`, `lmstudio`, `openai`.

## CLI und Web (Parität, `docs/funktionen.md`)

- `kalnor local list [--json]`, `local add NAME --kind K --url U [--replace]`,
  `local remove NAME`; `run --backend local --model SERVER:MODEL
  [--reasoning L]`.
- Web: `GET /api/local/servers`, `POST /api/local/servers`,
  `POST /api/local/servers/{name}/remove`; Kontingente: je Server eine Zeile
  (Link „Verwalten“); Einstellungen, Reiter „Lokale Server“: Verwaltung und Lagebild der
  erkannten und eingetragenen Server (`kalnor settings`, `GET /api/settings`); „Neuer Lauf“: Modelle je Server gruppiert (Erreichbarkeit,
  geladen, Kontext), Reasoning-Auswahl.
- Kontingent-Snapshot `local`: `values.servers[]` mit `name`, `kind`,
  `base_url`, `reachable`, `loaded`, `model_count`, optional `context`,
  `error`; `values.models` listet die geladenen Modelle mit Präfix.

## Verwaltete llama.cpp-Server (R22L, umgesetzt 2026-11-13)

Ziel: Kalnor startet `llama-server` selbst, mit den Stellschrauben, die
Ollama nicht oder nur grob anbietet, nutzt dabei die vorhandenen
Ollama-Modelle ohne zweiten Download und misst die Leistung gegen Ollama.
Auf Wunsch vom Nutzer (2026-11-13).

### Konfiguration

Eintrag in `local-servers.json` mit `kind: "llamacpp"` und zusätzlich
`managed`:

```json
{"name":"llama","kind":"llamacpp","base_url":"http://127.0.0.1:8091/v1",
 "managed":{"model":"ollama:qwen3-coder:30b","alias":"qwen3-coder-30b",
   "ctx":32768,"gpu_layers":"auto","cpu_moe":0,"flash_attn":true,
   "cache_type_k":"q8_0","cache_type_v":"q8_0","threads":null,
   "draft_model":null,"draft_max":16,"idle_stop_min":15,"extra_args":[]}}
```

- `model`: Pfad zu einer `.gguf`-Datei oder `ollama:NAME:TAG`. Kalnor
  löst Ollama-Namen über das Manifest (`OLLAMA_MODELS`, sonst
  `/var/lib/ollama`, sonst `~/.ollama/models`) zur Modell-Datei
  (Medientyp `application/vnd.ollama.image.model`) auf und bindet sie nur
  lesend ein. Projektor-/Adapter-Schichten (Vision, LoRA) bleiben in R22L
  außen vor; ein Modell mit solchen Schichten wird mit Hinweis abgelehnt.
- Stellschrauben, je auf eine `llama-server`-Option abgebildet:
  `gpu_layers` (`-ngl`, Zahl oder `auto`), `cpu_moe` (`--n-cpu-moe N`:
  Experten der ersten N Schichten im RAM, für MoE-Modelle bei wenig VRAM),
  `ctx` (`-c`), `flash_attn` (`-fa`), `cache_type_k/v` (`-ctk/-ctv`),
  `threads` (`-t`), `draft_model` und `draft_max` (spekulatives Decoding,
  `-md`, `--draft-max`; Modell ebenfalls Pfad oder `ollama:`), immer
  `--jinja` (Werkzeugaufrufe) und `--host 127.0.0.1 --port P`.
  `extra_args`: nur Optionen aus einer festen Erlaubtliste (keine
  Pfad-Optionen, kein `--host`, kein `--api-key-file`).
- Die genaue Optionsschreibweise wird bei der Umsetzung gegen
  `llama-server --help` der installierten Version geprüft.

### Lebenszyklus

- `kalnor local start NAME`, `local stop NAME`, `local status NAME`.
  Ein Lauf mit `--model NAME:…` startet einen gestoppten verwalteten Server
  selbst (Wartezeit bis `/health` ok, Frist 180 s) und meldet das. **Der Autostart
  ist Teil des Laufs** (Entscheidung 2026-11-14): `run` schreibt zuerst `routing_decision`,
  `task_submitted` und die Zeile `run: <id>`, startet den Lauf (`run_started`) und startet den Server
  dann im Lauf, nach dem Anlegen der Lauf-cgroup und der PID-Datei, vor der Werkzeugschleife und
  vor der ersten Modellanfrage. Damit gilt: die Lauf-ID steht sofort auf stderr (die Arbeitsfläche
  wartet nur darauf, nicht auf den Modellstart); Lease und Zeitlimit des Laufs laufen mit,
  die Startfrist ist `min(180 s, Restzeit bis `--timeout`)`; `kalnor kill`, Abbrechen in der
  Arbeitsfläche und SIGTERM brechen Sperrenwarten und Startwartezeit ab (der selbst gestartete
  Server wird wieder angehalten, kein Waise, keine Sperre) und der Lauf endet `killed`;
  läuft die Restzeit ab, endet er `timeout` (egal, an welchem Schritt die Frist ablief: Server-,
  GPU- oder Klonsperre, `llama-server --help`, Startwartezeit). Scheitert der Start, endet der Lauf mit
  `run_finished.status: error` und `detail: llama:<category>` (feste Kategorie, nie Freitext oder
  Pfad); es gibt keine Modellanfrage und keine Kosten. Der Volltext der Diagnose steht nur auf stderr
  (CLI, stderr-Datei eines Kettenschritts), davor die Marke `kalnor-llama-kategorie: <category>`;
  der Volltext und die Fortschrittszeilen laufen wie alle Fremdtexte der CLI durch den Steuerzeichen-Filter
  (`docs/cli.md`, Abschnitt Terminalausgabe), die Marke bleibt unverändert.
  Exit von `kalnor run` bei gescheitertem Start bleibt 2 (Abbruch und Zeitlimit: 1). Der Lauf hat
  keine Sitzungsdatei und ist nicht fortsetzbar. Ein bereits laufender Server wird nur markiert.
- Nach `idle_stop_min` Minuten ohne Anfrage hält Kalnor ihn an
  (gibt VRAM frei). Höchstens ein verwalteter Server je GPU läuft zugleich;
  ein zweiter Start scheitert mit Hinweis, außer mit `--replace`.
- Prozess in einer eigenen cgroup, PID-Datei, Aufräumen über `recover`
  wie bei Läufen.

### Sandbox

`llama-server` läuft in bwrap: Modell-Dateien nur lesend, `/usr` und
nötige `/etc`-Dateien lesend, GPU-Geräte (`/dev/nvidia*`, `/dev/dri`),
eigenes leeres HOME, keine Zugangsdaten und keine Umgebungsvariablen mit
Schlüsseln, kein Zugriff auf `KALNOR_DATA` oder Projekte. Netz: der Host-
Netz-Namensraum bleibt (Bind auf 127.0.0.1), ausgehende Verbindungen sind
nicht nötig; R22L dokumentiert das als Restrisiko, ein eigener
Netz-Namensraum mit weitergereichtem Socket folgt, wenn es ohne Root geht.

### Messen

`kalnor local bench [--servers a,b] --model ID [--prompt-tokens N]
[--gen-tokens N] [--runs 3]`: gleicher Prompt, Kaltstart getrennt
ausgewiesen, Prompt-Verarbeitung und Generierung in Tokens/s aus den
Server-Angaben (llama.cpp `timings`, Ollama `eval_count`/`eval_duration`,
sonst Wanduhr), dazu VRAM-Belegung (nvidia-smi) und Ladezeit. Ergebnisse
in `KALNOR_DATA/local-bench.jsonl` (Hardware-Kennung und `hardware_detail`, Server, Modell,
Einstellungen, Werte, Datum). Neue Zeilen tragen englische Feldnamen in `hardware_detail`; alte
Zeilen bleiben unverändert. Grundlage für Einstellungs-Assistent,
„Optimieren“ und Router.

### Empfehlung (Vorstufe des Assistenten)

`kalnor local suggest --model ID`: liest VRAM, RAM, Kerne und die
Modellgröße (GGUF-Kopf: Schichten, Experten, Quantisierung) und schlägt
`gpu_layers`, `cpu_moe` und `ctx` vor, mit Begründung; schreibt nichts. Die Rechnung liegt im
Rechenkern `einstellungen/passung.rs` (Zielkontext, getrennte Cache-Typen für K und V,
Entwurfsmodell, speicherwirksame `extra_args` als „nicht bewertbar“; `docs/cli.md`, `settings
hardware`); `--ctx N` setzt den Zielkontext.
„Optimieren“ eines verwalteten Servers (Plan mit Vorschau, Übernehmen über den Schreiber) ist
`kalnor settings optimize --server NAME` bzw. der Knopf „Optimieren …“ je Server (`docs/cli.md`,
`docs/web.md`).

### Web

Einstellungen → Lokale Server: verwalteten llama.cpp-Server anlegen
(Modell aus Ollama-Liste oder Datei, Stellschrauben mit Erklärung),
Start/Stopp/Status, „Messen“ mit Ergebnistabelle, „Vorschlag“. Parität in
`docs/funktionen.md`. Die Serverzeile zeigt von Dateimodellen nur den Dateinamen (Regel unter „Web-Fehler“).

### Entscheidungen bei der Umsetzung (R22L)

Stand 2026-11-13, gegen `llama-server` 0.9.0-dev (build 12110, Paket llama-cpp 0.9.0-1 mit
ggml-cuda), Ollama-Dienst mit `OLLAMA_MODELS=/var/lib/ollama`.

- **Optionsabbildung gegen `llama-server --help` geprüft.** `-fa` nimmt `on|off|auto`
  (`flash_attn` true/false wird `on`/`off`; ältere Versionen mit nacktem Schalter erkennt der
  Dialekt-Detektor aus der Hilfe). `--n-cpu-moe`, `-ctk/-ctv`, `-t`, `-c`, `-np`, `--alias`,
  `--jinja`, `--no-webui`, `--slots` stimmen. Das Entwurfsmodell ist `-md`, die Länge
  `--spec-draft-n-max` (`--draft-max` ist entfernt). `-ngl` bleibt bei `auto` weggelassen
  (Standard der Version ist `auto`). Vor jedem Start prüft Kalnor jede erzeugte Option gegen
  die Hilfe der installierten Version und bricht bei Unbekanntem mit Hinweis ab.
- **Erlaubtliste `extra_args`** (nur diese, Werte geprüft, keine Pfade/Adressen/Schlüssel):
  `--no-warmup`, `--no-kv-offload`/`-nkvo`, `--swa-full`, `--no-context-shift`, `--cpu-moe`,
  `-lm/--load-mode` (ersetzt `--no-mmap`/`--mlock`), `-b/-ub/-tb`, `--cache-reuse`, `-mg`,
  `--spec-draft-n-min`, `--reasoning-budget`, `-sm/--split-mode`, `--numa`.
- **Zusätzliches Feld `gpu`** (Standard 0): „ein verwalteter Server je GPU“ braucht die
  Zuordnung. `CUDA_VISIBLE_DEVICES` in der Hülle folgt ihm.
- **`-np 1`, `--no-webui`, `--slots` immer gesetzt.** Ein Slot, damit der Kontext ganz einem Lauf
  gehört; keine Web-Oberfläche; `/slots` für die Leerlauf-Erkennung.
- **Aufsicht statt Daemon im Aufrufer.** `local start` startet `kalnor __kalnor_llama_aufsicht__
  NAME` (eigene Prozessgruppe, ignoriert SIGHUP). Sie ist der „Supervisor“ der PID-Datei
  (`KALNOR_DATA/local-managed/NAME.pid`, Format wie bei Läufen, bwrap als Kind), legt die cgroup
  `kalnor/llama-NAME-<Hash des Datenordners>` an und führt `llama-server` über das vorhandene
  Trampolin in ihr aus. `--die-with-parent` nimmt den Server mit, wenn die Aufsicht stirbt;
  `kalnor recover` räumt cgroup und PID-Datei wie bei Läufen ab (`runner::recover`).
- **Leerlauf:** die Aufsicht fragt alle 1 s `/slots` (`is_processing`) und liest die Marke
  `NAME.use`, die jeder Lauf beim Start setzt. Zählt erst ab `/health` ok. `idle_stop_min` 0
  schaltet es ab.
- **Hülle:** eigene bwrap-Argumente (`llama/huelle.rs`) statt der `LeseSandbox`, die weder
  GPU-Geräte noch eine leere Umgebung kennt: `--clearenv`, nur PATH/HOME/LANG/
  CUDA_VISIBLE_DEVICES, `/usr` und eine feste `/etc`-Auswahl lesend, `/opt/cuda` und `/sys`
  lesend (CUDA zählt GPUs über `/sys` auf), `--dev-bind` für `/dev/nvidia*`, `/dev/dri`,
  `/dev/kfd`, leeres HOME `/home/llama`, `/tmp` als tmpfs, Modell-Dateien einzeln lesend.
  Modellpfade laufen gegen die geschützten Pfade (Datenordner, Konfiguration, Registry, `.ssh`).
  Restrisiko wie in der Spec: Host-Netz-Namensraum (`--share-net`). Bekannt und bewusst
  offen: `llama-server` sieht darüber die abstrakten Unix-Sockets des Hosts (etwa
  `@/tmp/.X11-unix/X0`, `@/tmp/.ICE-unix/...`); ein `connect()` darauf geht auch aus der Hülle.
  Ein eigener Netz-Namensraum bräuchte für die Aufsicht und die Läufe eine Weiterleitung von
  `127.0.0.1:<Port>` (ohne Root nur mit `pasta`/`slirp4netns` oder einem Socket-Proxy, die nicht
  zum Mindestumfang gehören); der Server verarbeitet nur Modelldateien und Anfragen
  von Kalnor, keine Eingaben des Modells als Befehl. Wird nachgezogen, sobald die Weiterleitung
  ohne neue Abhängigkeit geht.
- **Ollama-Auflösung** sucht `OLLAMA_MODELS`, `/var/lib/ollama`, `~/.ollama/models` der Reihe
  nach und nimmt den ersten Ordner, der das Manifest kennt (ein veraltetes `OLLAMA_MODELS` in
  der Shell blockiert so nicht).
- **`local bench`:** Prompt mit eindeutiger Kennung vorn (kein Prompt-Cache-Treffer), llama.cpp
  mit `cache_prompt:false`; Ollama über `/api/generate` (`think:false`). Der erste Lauf gilt als
  Kaltstart, wenn Kalnor den Server dafür starten musste oder Ollama mehr als 1 s Ladezeit
  meldet; der Median zählt die warmen Läufe. Was Kalnor selbst startete oder in Ollama lud,
  hält es nach der Messung wieder an bzw. entlädt es (`keep_alive:0`), damit der nächste Server
  VRAM hat; der Ollama-Dienst läuft weiter.
- **`local suggest`:** Schichten und KV-Größe aus dem GGUF-Kopf (eigener Parser, Version 2/3,
  harte Grenzen für Zahlen, Texte, Arrays, Dateilänge), VRAM frei minus 1,5 GiB Puffer. Die
  Zahlen sind Schätzungen; `bench` prüft sie.
- **Web:** `GET/POST /api/local/managed`, `POST /api/local/servers/{name}/start|stop`,
  `POST /api/local/bench` (Hintergrundauftrag, siehe unten), `GET /api/local/suggest`.
  `GET /api/local/servers` und der Kontingent-Snapshot tragen `managed_state`; ein gestoppter
  verwalteter Server zeigt sein Modell in „Neuer Lauf“ (startet beim Lauf).

#### Nacharbeit nach dem Security-Review (R22L)

- **Modell-Dateien:** Endung, regulaere Datei und GGUF-Magic (erste 4 Bytes) gelten dem
  *kanonischen Ziel*, nie dem Namen eines Verweises. Das Ziel darf nicht in Datenordner,
  Konfiguration, Registry/`secrets/`, `~/.ssh`, `~/.gnupg`, `~/.claude`, `~/.codex`,
  `~/.config/kalnor`, `CODEX_HOME` oder `CLAUDE_CONFIG_DIR` liegen (gilt fuer `model`,
  `draft_model` und Ollama-Blobs). `geschuetzte_pfade()` selbst bleibt unveraendert.
- **GPU-Exklusivitaet:** `local-managed/gpu-<n>.lock` (flock) gehoert der Aufsicht fuer die ganze
  Laufzeit; sie nimmt die Sperre nicht-blockierend und bricht sonst ab. Damit ist auch der direkte
  Aufruf des Markers geschuetzt (zusaetzlich: lebende Aufsicht je Name, Port-Bind-Probe). `start`
  serialisiert Pruefen, Ersetzen und Starten je GPU ueber `gpu-<n>.start.lock`. Der Port wird vor
  dem Start per Bind geprueft; belegt heisst sauberer Fehler.
- **bench:** `servers` dedupliziert, hoechstens 4, `runs` 1 bis 5, Gesamtfrist 15 Minuten, Abbruch
  per Ctrl-C (CLI) bzw. `POST /api/local/bench/cancel`. Anfragen laufen in eigenem Thread, damit
  Abbruch und Frist sofort greifen; danach wird aufgeraeumt (selbst gestarteten Server anhalten,
  selbst geladenes Ollama-Modell entladen). Im Web ist die Messung ein Hintergrundauftrag (hoechstens
  einer je Prozess) mit Status-Endpunkt; ein Verbindungsabbruch haengt nichts mehr fest.
  Abgebrochene Messungen speichern nichts.
- **GGUF-Parser:** Gesamtbudget 2 Mio. Array-Elemente und 64 MiB Kopfbytes (echte Modelle liegen
  unter 1 Mio. Elementen), kleine Spruenge ueber den Lesepuffer; `suggest` laeuft hoechstens
  zweimal gleichzeitig je Prozess.
- **Web-Fehler:** strukturell statt per Textheuristik: `Fehler::Llama(Kategorie, Text)` ordnet Fehler
  an der Quelle einer festen Kategorie zu (`llama::Kategorie`); die Web-API liefert nur `category`
  und den festen Kurztext, nie Freitext, Pfade oder Logzeilen. Die volle Diagnose steht im
  Audit-Log (`detail`) und in der CLI. `GET /api/local/managed` enthaelt kein Log-Ende, nur
  `logs_hint` (`kalnor local status NAME`). Nicht zugeordnete Fehler ergeben `unknown`.
  Modellpfade (`model`, `draft_model`) zeigt das Web nie (Entscheidung vom Nutzer, 2026-11-14): nur der
  Dateiname (letzte Pfadkomponente, `llama::konfig::modell_anzeigename`), `ollama:NAME:TAG` bleibt sichtbar.
  Der volle Pfad steht weiter in `local-servers.json`, in der CLI und im Audit-Log. Form: `config` in
  `GET /api/local/managed` und `settings` im Messergebnis tragen `model_name` und `draft_model_name` statt
  `model` und `draft_model`, dazu `model_source`/`draft_model_source` (`file|ollama|null`; die Oberfläche
  entscheidet nach der Quelle, nicht nach dem Namen; Fremdnamen bleiben reiner Text, die Oberfläche nutzt `textContent`); die
  Beschreibung eines gestoppten verwalteten Servers in `GET /api/local/servers` und `GET /api/backends` nennt nur
  den Namen. Randfälle: abschließende `/` zählen nicht, `/` und leere Angabe ergeben einen leeren Namen.
  `POST /api/local/bench` braucht den Anzeigenamen nie zurück: ohne `model` löst der Server das Modell des einen
  genannten verwalteten Servers aus der gespeicherten Konfiguration auf (die Oberfläche tut das bei
  Dateimodellen; bei `ollama:`-Modellen sendet sie weiter den Modellnamen). Eingaben mit Pfad bleiben erlaubt,
  die Antworten geben ihn nicht zurück (auch nicht mit Präfix `NAME:/pfad` im Messergebnis). Fehler- und Logtexte zeigen nie Pfade. Kettenschritte schreiben bei gescheitertem llama-Autostart nur
  `llama:<category>` in `run_finished.detail`; der Volltext bleibt in der stderr-Datei des Schritts.
- **Optionspruefung gegen `--help`:** nur Kompatibilitaetspruefung, keine Sicherheitsgrenze; die
  Erlaubtliste fuer `extra_args` bleibt die Grenze. Bei leerer oder unlesbarer Hilfe schlaegt der
  Start fehl (fail closed). Der Hilfe-Aufruf zählt gegen die Startfrist (höchstens 30 s) und
  weicht dem Abbruch: Fristablauf (30 s oder Rest der Startfrist) ergibt `timeout`, Abbruch `aborted`, nicht
  `config_invalid`; Startfehler und Ausgabegrenze der Hilfe bleiben `config_invalid`, auch wenn das Beenden der Sonde danach die Frist verstreichen lässt (der Grund kommt aus der Sonde, nicht aus einer Zeitmessung danach). Abbruch und Fristablauf, die
  erst während der Bereitschaftsprüfung (`/health`) eintreten, gehen der 200-Antwort vor: der selbst gestartete
  Server wird dann wieder angehalten, nicht als bereit gemeldet.
- **Sondenläufer (`einstellungen/sonde.rs`):** `llama-server --help` (Art `LlamaHelp`, Frist 30 s,
  Ausgabe je Strom höchstens 512 KiB) und `nvidia-smi` (Art `NvidiaQuery`, fester Pfad
  `/usr/bin/nvidia-smi`, im Debug-Build per `KALNOR_NVIDIA_SMI` ersetzbar, GPU-Index als `u8` 0 bis 15,
  Frist 5 s, 64 KiB) laufen als typisierte Sondenarten ohne freie Argumente in einer bwrap-Hülle
  (Profil `isolated`): leere Umgebung bis auf `PATH`, `HOME`, `LANG=C` und `TMPDIR` (kein
  Anbieterschlüssel, nichts von Kalnor), kein Netz, `HOME` als tmpfs, `/usr` und nur die Datei des
  Programms lesend (nie ihr Ordner: ein Ordner wie `/tmp` oder `/run/user/<uid>` brächte fremde
  Sockets wie D-Bus oder Wayland hinein; Bibliotheken kommen aus `/usr` und den GPU-Pfaden), leeres
  nur lesbares Arbeitsverzeichnis (`/tmp/kalnor-sonde`), eigener
  PID-Namespace mit `--die-with-parent`. Das Programm wird mit
  `canonicalize` aufgelöst, genau dieser Pfad geht an bwrap. Die ganze Pfadkette bis zur Wurzel muss
  root oder dem eigenen Benutzer gehören und darf weder für die Gruppe noch für alle schreibbar sein
  (sonst `probe_refused`; beim Start des Servers: Start abgelehnt mit Grund). Das lehnt bewusst
  umask-002-Installationen (g+w) und fremd besessene Pfade (etwa linuxbrew) ab (fail-closed). Ausnahme: ein
  höherer Vorfahre (nie der Ordner der Datei selbst) mit Sticky-Bit (`/tmp`) ist zulässig, wenn der
  Eintrag darunter root oder dem eigenen Benutzer gehört (Sticky verhindert Tausch durch Dritte); ein
  Programm direkt in `/tmp` startet also nicht. Die Sonden `LlamaHelp` und `NvidiaQuery`
  binden dieselben lesenden GPU-Pfade ein wie die Serverhülle (`llama::huelle::gpu_lesepfade`:
  `/opt/cuda`, `/sys`). Scheitert die Hülle, gibt es keinen Lauf
  ohne Hülle.
  Eine Frist gilt für Prozess, Nachkommen und beide Ströme: danach endet die Hülle, und weil sie die
  Wurzel des PID-Namespace ist, endet alles darunter, auch ein Nachkomme, der mit `setsid` die
  Prozessgruppe verlassen hat. Die Ausgabegrenze gilt je Strom und weist ab (`tool_output_invalid`),
  sie kürzt nie; nur UTF-8 gilt. Eine Ausgabe über der Grenze oder ohne UTF-8 zählt wie keine
  Ausgabe (für `--help`: Start abgelehnt, für `nvidia-smi`: keine GPU erkannt). Ein Nachkomme, der
  die Ausgabekanäle offen hält, verlängert den Aufruf nicht über die Frist.
  Beim Start eines Laufs ist die Frist von `--help` `min(30 s, Rest der Startfrist)`; ein gesetzter
  Abbruch des Laufs gilt wie ein Fristablauf (Prüfung im Takt der Leseschleife, höchstens 50 ms).
  Als zweite Sicherung trägt jeder Aufruf die Marke `KALNOR_HILFSPROZESS` und läuft in einer eigenen
  Prozessgruppe (`hilfsprozess::Gruppe`): TERM, nach 300 ms KILL, dann KILL an jeden Prozess mit der
  Marke (über einen pidfd). `codex app-server` nutzt dieselbe Sonde im Profil `authenticated`
  (`docs/kontingente-spec.md`). Testhaken (nur Debug-Build): `KALNOR_SONDE_LESEN` (durch `:`
  getrennte Pfade, die zusätzlich lesend in die Hülle kommen, etwa ein von einem Test-Skript
  aufgerufenes Programm). Ein relatives Programm mit Verzeichnisanteil (`KALNOR_NVIDIA_SMI=./x`,
  `KALNOR_LLAMA_SERVER=./x`) wird gegen das Arbeitsverzeichnis des Aufrufers aufgelöst. Folge für
  Tests: ein Test-Programm liegt in einem eigenen Ordner, nicht neben dem Datenordner, und schreibt
  nichts nach außen (Rückmeldung über die Ausgabe).
- **Weitere Fremdprogramme ohne Hülle (Stand der Durchsicht, bewusst unverändert):** `git` in
  `kalnor-arbeitskopie` (braucht `HOME` und die Git-Konfiguration, liest nur den Projektordner, kein
  Schlüssel nötig, aber volle Umgebung und keine Frist), `xdg-open` für `kalnor open` (braucht die
  Desktop-Umgebung, ohne Ausgabe), MCP-Server über `catalog --check` (bereinigte Umgebung aus `PATH`, `HOME`,
  `LANG`, `TMPDIR` plus eigene Variablen, eigene Prozessgruppe, Frist in `kalnor-mcp`) und die
  `prlimit`-Probe der Kettenprüfung (`/usr/bin/true`, ohne Ausgabe). Der Start von `kalnor` durch sich
  selbst (Arbeitsflächen-Routen, Chat, Aufsicht) und alle Läufe mit Hülle gehören nicht dazu.

#### Vertrauensgrenze Modell-Dateien (Bindung an geprüfte Inhalte)

bwrap bindet Dateien über Pfade; ein Austausch zwischen Prüfung und Bind darf nicht wirken.
Je Modell-Datei (`model`, `draft_model`, Ollama-Blob) gilt nach der Prüfung auf dem geöffneten
Deskriptor (kanonisches Ziel, reguläre Datei, GGUF-Magic, kein geschützter Ordner; dev, ino, Größe,
mtime per `fstat`):

- **(a) Unveränderlich für den Nutzer:** Datei *und* jeder Elternordner bis `/` sind für den
  aktuellen Nutzer nicht beschreibbar (Eigentümer ungleich eigene UID, kein Schreibbit für Andere,
  keins für Gruppen, in denen der Nutzer Mitglied ist; Kette per `openat` mit
  `O_PATH|O_NOFOLLOW` und `fstat`, Ende muss dev/ino der geprüften Datei haben). Typisch der
  Ollama-Store (`/var/lib/ollama`, Eigentümer `ollama`). Dann wird der Pfad gebunden. Außerhalb der
  Vertrauensgrenze liegen Prozesse des Eigentümers dieser Ordner (`ollama`) und root. ACLs sind
  nicht berücksichtigt; Eigentümer und Schreibbit für Andere (auch mit Sticky-Bit) zählen im Zweifel
  als beschreibbar.
- **(b) Sonst:** Reflink-Klon (`FICLONE`, auf Btrfs auch über Subvolumes) aus dem *geprüften*
  Deskriptor nach `KALNOR_DATA/local-managed/models/<Server>/<Hash des Pfads>-<ino>.gguf`
  (Ordner 0700, Datei 0400). Identität des Klons wird geprüft, nur der Klon wird gebunden. Ein
  vorhandener Klon wird wiederverwendet, wenn die Quelle (dev, ino, Größe, mtime; Marke
  `.src`) gleich ist; sonst neu. Klone verschwinden beim Stoppen, beim Ende der Aufsicht und bei
  `recover`. Ohne Reflink (anderes Dateisystem) lehnt der Start ab: „Modell liegt in einem
  beschreibbaren Ordner auf einem Dateisystem ohne Reflink; Datei in einen nur lesbaren Ordner
  legen oder Ollama-Modell nutzen“. Ein Prozess mit derselben UID kann den Klon selbst ändern; das
  liegt außerhalb der Grenze (gleiche UID kann auch Kalnor selbst ändern).
- **Zusätzliche Schicht:** nach dem Hüllenstart, vor dem Bereit-Signal, vergleicht die Aufsicht die
  Identität der eingebundenen Datei über `/proc/<pid>/root/<Pfad>` (Prozess der cgroup in fremdem
  Mount-Namensraum, nicht mehr `bwrap`). Abweichung beendet die cgroup; `start` meldet „Modell-Datei
  wurde nach der Prüfung ausgetauscht“. Diese Prüfung allein wäre zu spät (der Server kann die
  Datei schon gemappt haben); die Bindung nach (a)/(b) ist die eigentliche Maßnahme.
- `--ro-bind-fd` von bwrap wird nicht genutzt: ein Deskriptor an bwrap ist ohne `unsafe` nur über
  stdin möglich und trägt mehrere Dateien nicht.
- Tests: `KALNOR_LLAMA_TEST_KLON=kopie|pfad` (nur Debug-Build) kopiert statt zu klonen bzw. bindet
  immer den Pfad.

#### Nachträge zu bench und Web-Meldungen

- Alle Teilschritte einer Messung zählen gegen die Gesamtfrist und prüfen den Abbruch: Sperren
  (Server- und GPU-Startsperre) werden mit Frist genommen, `start_mit` bricht beim Warten ab,
  `/api/ps` hat eine feste Frist von 5 s; ein Fehler, Timeout oder ungültiges JSON dort heißt
  „Zustand unbekannt“ (gemeldet, nie als „entladen“ gewertet). `post_roh` hat eine Gesamtfrist
  (Restzeit je read), der Abbruch wird nach dem Veröffentlichen des Sockets und vor dem Senden
  erneut geprüft; der chunked-Parser nutzt geprüfte Arithmetik.
- Anfragen laufen über einen eigenen Loopback-Socket (inkl. `chunked`); bei Abbruch oder Fristende
  wird die Verbindung geschlossen, die Generierung endet. Das Entladen eines selbst geladenen
  Ollama-Modells wiederholt bis 30 s und prüft über `/api/ps`; Fehler stehen im Ergebnis
  (`bereinigung`, `hinweis`) bzw. in der Abbruchmeldung, nie still verworfen. Gleiches gilt für das
  Anhalten eines selbst gestarteten Servers.
- Pfadschutz der Web-Antworten: ein Pfad beginnt mit `/` oder `~/` am Textanfang, nach Leerraum
  oder nach `= ( [ " ' ` , ;`. Ab dort wird bis zum letzten Wort der Zeile geschwärzt, das ein `/`
  enthält (Leerzeichen und Zeichen wie `(` gehören zum Pfad), höchstens bis zu einem
  Anführungszeichen; im Zweifel mehr als nötig. Gilt für Fehlermeldungen, das Log-Ende und alle Texte im
  Messergebnis.

#### Messwerte (Tower, RTX 4070 12 GB, 2026-11-13, je 3 Läufe, Prompt ~1000 Tokens, 128 Tokens)

| Modell | Server | Prompt t/s | Gen t/s | Laden | VRAM nach |
|---|---|---|---|---|---|
| qwen3:8b (Q4_K_M) | Ollama | 4651 | 83,6 | 1,2 s | 7331 MiB |
| qwen3:8b | llama.cpp, ctx 32768, q8_0-Cache | 4480 | 78,6 | 1,0 s | 9289 MiB |
| qwen3-coder:30b (MoE) | Ollama | 1199 | 50,4 | 7,2 s | 10879 MiB |
| qwen3-coder:30b | llama.cpp, `cpu_moe` 33 | 954 | 38,5 | 1,5 s | 9967 MiB |
| qwen3-coder:30b | llama.cpp, `cpu_moe` 28 | 1107 | 46,2 | 1,6 s | 11687 MiB |

(VRAM-Werte gesamt auf der GPU, Grundlast ca. 1,8 GiB; llama.cpp mit 32k Kontext.) Auf diesem
Rechner liegt llama.cpp bei gleichem Modell etwas unter Ollama; der Hebel liegt bei
Kontext, Cache-Typ und `cpu_moe` (28 statt 33 bringt +20 % Generierung).
