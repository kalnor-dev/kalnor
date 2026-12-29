# Arbeitsfläche (Web)

`kalnor web` liefert eine schlichte, lokale Arbeitsfläche aus: Läufe
ansehen, starten und abbrechen, Ereignisse und Berichte einsehen. Sie ist
aus Phase 5 vorgezogen und streng auf den lokalen Rechner beschränkt
(`docs/architektur.md`, Abschnitt „Arbeitsfläche (Web)“).

## Start

```fish
kalnor web            # Port 8741
kalnor web --port 0   # freien Port wählen lassen
kalnor web --port 9000
kalnor web --preview-port 0
kalnor web --preview-port 9000
```

Der Server bindet an `127.0.0.1`; als Host verwendest du ausschließlich
`kalnor.localhost:<port>`. Beim Start entsteht ein
zufälliges 32-Byte-Token und die einmalige Anmelde-Adresse wird auf stdout
ausgegeben, zum Beispiel:

```
http://kalnor.localhost:8741/login?token=…
```

Das Token liegt während des Serverlaufs als JSON (`token` und `expires_at`,
Rechte 0600, Verzeichnis 0700) unter `KALNOR_DATA/web/token` und ist 2 Minuten
gültig. Nach der ersten erfolgreichen Anmeldung, bei Ablauf oder beim Beenden
(SIGINT oder SIGTERM) wird es gelöscht. Vor dem Anlegen wird eine vorhandene
Datei entfernt und die neue mit `create_new` (folgt keinem Symlink) geschrieben.
Es wird kein Browser gestartet. Der Server schreibt außerdem seinen tatsächlichen
Port nach `KALNOR_DATA/web/port` (Rechte 0600) und löscht die Datei beim
Beenden.
`--preview-port` setzt den Port des Vorschau-Listeners; Standard ist der
Hauptport plus 1, `0` lässt einen freien Port wählen. Der tatsächlich
gewählte Vorschau-Port wird nur im laufenden Prozess gehalten und nicht
separat als Datei abgelegt.

## Neue Anmeldung oder direktes Öffnen ohne Neustart

```fish
kalnor web login
kalnor web open --app
```

`kalnor web login` liest den Port aus `KALNOR_DATA/web/port`, erzeugt ein neues
Einmal-Token in `KALNOR_DATA/web/token` (vorhandene Datei entfernt,
`create_new`, 0600, Verzeichnis 0700) und gibt die Anmelde-Adresse auf stdout
aus. `kalnor web open [--app]` erzeugt dasselbe Einmal-Token ohne Ausgabe auf
stdout und öffnet die Arbeitsfläche direkt im Browser (mit `--app` im eigenen
App-Fenster über Chromium/Chrome/Edge, sonst über `xdg-open`). Der laufende
Server prüft bei `GET /login` das Token gegen diese Datei; er hält selbst kein
Token im Speicher. Läuft kein Server (Port-Datei fehlt oder ist ungültig),
meldet der Befehl das klar und endet mit Exit 1.

## Anmeldung

- `GET /login?token=…` prüft das Token in konstanter Zeit.
- Bei Erfolg entsteht eine zufällige Sitzung (32 Byte) und ein Cookie ohne Domain-Attribut (host-only)
  `kalnor_session_<port>` mit `HttpOnly`, `SameSite=Strict`, `Path=/` und
  `Max-Age=1209600`; `<port>` ist der tatsächliche Port des Hauptservers,
  damit mehrere Instanzen im selben Browser nebeneinander laufen. Sitzungen
  gelten 14 Tage ab letzter Aktivität (gleitende Verlängerung, sobald weniger
  als 7 Tage Restlaufzeit verbleiben), höchstens jedoch 30 Tage absolut ab
  Anmeldung; höchstens 4 bleiben aktiv, die älteste fällt weg.
- Sitzungen überleben einen Serverneustart. Dafür liegt
  `KALNOR_DATA/web/sessions.json` (Rechte 0600, Verzeichnis 0700,
  atomar über eine temporäre Datei geschrieben) vor. Die Datei enthält je
  Sitzung nur den SHA-256-Hash der Sitzungs-ID, die Ablaufzeit (`expires_at`),
  das absolute Höchstalter (`max_expires_at`) und den Port, nie die
  Sitzungs-ID selbst. Beim Start werden nicht abgelaufene Einträge geladen;
  eine kaputte Datei führt zum Start ohne Sitzungen und einer Audit-Zeile.
  Abmelden, Ablauf und die Obergrenze von 4 pflegen die Datei. Der Vergleich
  läuft weiterhin konstant-zeitig über den Hash.
- Ohne `Secure`, weil die Oberfläche ausschließlich über HTTP auf dem
  Loopback läuft; der Cookie würde über HTTPS nicht gesendet.
- Die Antwort ist ein Redirect 303 auf `/`; das Token steht danach nie mehr
  in der URL. Das Token ist einmalig: Nach der ersten erfolgreichen Anmeldung
  ist die Datei gelöscht; eine weitere Anmeldung ist mit
  `kalnor web login` ohne Neustart möglich.
- `POST /logout` beendet die eigene Sitzung und löscht das Cookie.
  Scheitert das Schreiben der Sitzungsliste, meldet der Server HTTP 500.
  Die Widerrufsdatei `web/sessions.<port>.revoked` sperrt den alten Stand
  auch nach einem Neustart, bis ein neuer Stand sicher gespeichert wurde.
  Ist auch die Widerrufsdatei nicht schreibbar, ist nur der Widerruf im
  laufenden Prozess gesichert.
- Ohne gültige Sitzung antwortet jede Route außer `/login` mit 401.

## Spracheingabe

`POST /api/speech/transcribe` nimmt mit gültiger Sitzung, passendem Origin und
`X-Kalnor: 1` eine binäre `audio/wav`-Aufnahme entgegen. Der Server akzeptiert
maximal 60 Sekunden Mono-PCM mit 16 kHz und 16 Bit. Er gibt den lokal erkannten
Text als `{"text":"…"}` für den aktuellen Entwurf zurück. Ein Lauf beginnt erst
beim Absenden. Aufnahmen und Transkripte werden weder im Ledger noch im Audit
gespeichert. Pro Server kann eine Aufnahme gleichzeitig verarbeitet werden.

## Sicherheitsmodell

- **Erreichbarkeit:** nur `127.0.0.1`, ein anderer Bind-Wert wird abgelehnt.
- **Host:** Der `Host`-Header muss genau `kalnor.localhost:<port>` sein, sonst 421 (Schutz vor DNS-Rebinding).
- **Aktionen:** Jede Aktion ist ein POST und verlangt einen passenden
  `Origin` sowie den Header `X-Kalnor: 1`, sonst 403. Es gibt keine
  CORS-Header. GET löst keine Lauf- oder Anbieteraktion aus. Die ausdrücklich
  angeforderte Kontingentmessung unter `/api/quotas` schreibt ausschließlich
  append-only `quota_observed` als Messprotokoll (R18).
- **Header auf jeder Antwort** (auch Fehlerantworten):
  `Content-Security-Policy: default-src 'none'; font-src 'self';
  script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self';
  base-uri 'none'; form-action 'self'; frame-ancestors 'none'`,
  `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`,
  `Cache-Control: no-store`.
- **Schrift (P1c-Struktur):** `font-src 'self'` ist die einzige Erweiterung der
  CSP. Die Seite lädt vier woff2-Dateien (Sans 400/500/600, Mono 400) über
  `GET /schrift/<name>` desselben Origins, nur mit Sitzung; die Dateien sind per
  `include_bytes!` im Binary, andere Namen ergeben 404, es gibt keinen
  Dateisystemzugriff. `GET /schrift/OFL.txt` liefert den Lizenztext. Die
  Dateien sind ein Latin-Subset von IBM Plex (OFL-1.1) und heißen wegen des
  Reserved Font Name „Plex“ `Kalnor Sans` und `Kalnor Mono`; erzeugt mit
  `scripts/schrift-subset.py` (fontTools), siehe `docs/lizenzen.md`.
- **Ausgabe:** Die API liefert nur JSON. Die Seite setzt Texte ausschließlich
  über `textContent`; ein Strukturtest verbietet `innerHTML`,
  `outerHTML`, `insertAdjacentHTML`, `eval`, `new Function` und
  `document.write` in den eingebetteten Dateien. Ein weiterer Strukturtest
  stellt sicher, dass `app.js` weder `addEventListener("message")` noch
  `onmessage` verwendet; die Arbeitsfläche nimmt keine Nachrichten aus dem
  Vorschau-Rahmen an.
- **Starten/Abbrechen:** `kalnor web` führt `kalnor run` bzw.
  `kalnor kill` als Kindprozess aus (eigenes Binary, Argumente einzeln,
  keine Shell, Umgebung des Servers). Damit gelten alle Prüfungen der CLI
  unverändert: Vertraulichkeit, Abo-Policy, Sandbox-Pflicht und Schlüssel.
  Der Prompt und Pfade werden als einzelne Argumente übergeben. Das
  `kalnor run`-Kind gehört ab dem Spawn einem eigenen Tokio-Task; der
  Handler wartet nur bis zu 15 s über einen Kanal auf die Lauf-ID. Die Zeile
  `run: <id>` ist die erste stderr-Zeile des Kindes: Fortschrittszeilen davor gibt es
  nicht. Der Autostart eines gestoppten verwalteten llama.cpp-Servers (bis 180 s) läuft
  deshalb erst danach als Teil des Laufs (`docs/lokale-server-spec.md`): die Antwort
  kommt sofort mit der Lauf-ID, der Lauf steht als „läuft“ in der Liste (die
  Oberfläche zeigt nach 4 s Stille „Modell arbeitet …“), „Abbrechen“ wirkt auch
  während des Ladens, und ein gescheiterter Start endet den Lauf mit
  `Mit Fehler beendet · Lokaler Server: <fester Kurztext der Kategorie>` (im Ledger
  `detail: llama:<category>`, nie Pfad oder Freitext). Bricht
  der Client während des Starts ab, läuft der Lauf weiter und zählt korrekt;
  das Audit hält den Abbruch mit `client_closed` fest. Trennt er die Verbindung so früh, dass der Server die Anfrage noch nicht
  bearbeitet, verwirft der HTTP-Server sie (kein Lauf, kein Platz, keine
  Audit-Zeile). Der Laufzähler
  wird erst frei, wenn das Kind beendet und eingesammelt ist (das kann kurz
  nach dem Endzustand im Ledger sein; danach folgt die Audit-Zeile
  `child_exit`). Bei Fristablauf
  oder Fehler im Startpfad beendet der Server das Kind zuerst per SIGTERM
  (der Supervisor räumt seine cgroup mit allen Enkeln selbst), wartet 15 s,
  sendet erst dann SIGKILL und führt danach `kalnor recover` für genau diese
  Lauf-ID aus, falls sie bekannt ist.
- **cwd-Prüfung ist keine Sandbox:** `cwd` ist nur eine formale Prüfung des
  Arbeitsverzeichnisses. Die Grenze kommt aus der Zugriffsstufe (seit R20 für
  alle Backends gleich, siehe `docs/arbeitskopie-spec.md`): `claude` und
  `codex` laufen immer in einer bwrap-Hülle mit Overlay-Arbeitskopie und
  schreiben nie direkt ins Projekt; `deepseek`, `kimi` und `local` laufen mit
  Lese-Sandbox und Arbeitskopie. Der Server übergibt nur `--access`; Werkzeuge,
  Regeln und Sandbox leitet `kalnor run` daraus ab.
- **Validierung:** Backend aus fester Liste, `cwd` existierendes Verzeichnis
  unter dem kanonisierten `$HOME` (nicht `$HOME` selbst, ohne `..`, ohne
  versteckte Pfadbestandteile, nicht `KALNOR_DATA` und ohne es zu
  enthalten), Prompt 1–20000 Zeichen und nicht mit `-` beginnend, Klasse aus
  dem Backend abgeleitet. `access` ist `none`, `read`, `write` oder `exec`
  (für alle Backends), Standard ist `read`; eine nicht verfügbare Stufe wird abgelehnt
  (Grund in `access.blocked`). `none` zusammen mit `mcp` oder `skills`
  ist ein Fehler.
  `timeout_s` ist 1–86400. `model` hat höchstens 128 Zeichen, beginnt nicht
  mit `-` und muss in der aktuellen Modellliste des Backends stehen; bei
  leerer Liste ist nur ein weggelassenes Modell zulässig. Der Request-Body ist
  höchstens 64 KiB; ein zu großer Body ergibt einheitlich 413. Unbekannte
  JSON-Felder sowie NUL-Zeichen in `prompt`, `cwd`, `model` oder `access`
  werden mit 400 abgelehnt, bevor ein Kind gestartet wird. Höchstens 4
  gleichzeitig gestartete Kinder, danach 429.
- **Audit:** Jede Anmeldung (erfolgreich/fehlgeschlagen) und jede Aktion
  wird als JSON-Zeile in `KALNOR_DATA/web/audit.jsonl` angehängt (Rechte
  0600). Abgewiesene Anfragen stehen mit Grund und Pfad (Pfade auf 200
  Zeichen gekürzt) dort, Start mit Backend, Klasse, cwd, Lauf-ID und bei
  Schreibzugriff zusätzlich `access`; Folgeaufträge stehen mit `predecessor`
  und `access`, nie mit Prompt. Fehler mit Detail. Die erste stderr-Zeile
  des Kindes steht nur dann im Audit,
  wenn sie das Format `run: <RunId>` hat; sonst nur `unerwartete Ausgabe,
  <n> Zeichen`. stderr von `kalnor kill` wird auf 200 Zeichen gekürzt.
  Ist das Kind eines gestarteten Laufs oder einer gestarteten Kette beendet
  und eingesammelt, steht
  `{"action":"child_exit","result":"eingesammelt","run_id":...}` im Audit;
  sein Platz im Laufzähler ist dann schon frei.
  Trennt der Client eines Laufstarts, bevor er die Lauf-ID bekommen hat, steht
  `{"action":"client_closed","backend":...,"cwd":...}` im Audit, sobald der
  Server das bemerkt; geschieht das erst, als die Lauf-ID schon vorliegt, mit
  `run_id`. Der Lauf läuft weiter.
  Prompts, Tokens und Sitzungs-IDs stehen dort nicht; Prompts stehen im
  Ledger (`task_submitted`), nicht im Audit. 401/421-Abweisungen werden auf
  höchstens 60 Zeilen je Minute gedrosselt; danach steht je Minute eine Sammelzeile
  `n weitere Abweisungen unterdrueckt` im Audit.
  `POST /api/local/servers` antwortet mit 409, wenn der Name schon vergeben ist und das Feld `replace`
  (Standard `false`) nicht `true` ist (E12); `POST /api/local/managed` verhält sich genauso (409, Feld `replace`).
  Anlegen und Entfernen lokaler Server (`POST /api/local/servers`, `POST /api/local/managed`,
  `POST /api/local/servers/{name}/remove`) schreiben je eine Zeile mit `action` (`local_add` oder
  `local_remove`), `result` und `name` (auf 64 Zeichen gekürzt): `ok`, `rejected` (ungültige Angabe,
  unbekannter Server beim Entfernen, vorhandener Name beim Anlegen ohne `replace`; mit `reason`) oder `failed` (mit `reason`, einem festen
  Kategorienamen wie `io` oder `config_invalid`, nie dem Fehlertext: der kann Pfade und Inhalte der
  Konfigurationsdatei wiedergeben). Eine Anfrage, die schon
  als Formular ungültig ist, hat keinen Namen und steht wie bisher als allgemeine Abweisung (`rejected`
  mit Pfad) im Audit. Die Adresse des Servers steht nie darin. DEL, C1 und Bidi-Zeichen aus Anfragetext
  sind in der Audit-Datei als `\uXXXX` maskiert (C0 maskiert JSON ohnehin).

## Fenstergerüst (P1c-Struktur)

Die Seite besteht aus Icon-Leiste, Liste, Verlauf, Arbeitsbereich und Details; Breiten,
Griffe, Klappen, Fokus-Ansicht, Menü „Ansicht“ und Speicher beschreibt
`docs/web-ux-spec.md`, Abschnitt „P1c-Struktur“. Sicherheitsrelevant: Breiten setzt der
Client nur per CSSOM an einer Stelle (`layoutCssSetzen`), nie über `style=` oder Attribute;
das Layout liegt nur im Browserprofil (`localStorage["kalnor.layout"]`), der Server speichert
nichts davon.

## API

- `GET /api/report?group=model&period=today|week|month|all[&origin=all|kalnor|external]` – Verbrauch je
  Backend und Modell; `group=backend` für Backend-Gruppierung. Die gemeinsame
  Berichtsfunktion verwendet UTC, Wochen beginnen Montag. Die Ansicht
  „Verbrauch“ bietet Tokens/Kosten, Zeitraum, Gruppierung und Anteilsbalken
  in 5-%-Stufen. Die Startseite zeigt die drei größten Modelle heute.
  `group` akzeptiert `model`, `backend`, `system` und `month`; die Antwort
  enthält immer alle Felder: `by_model` (je Backend und Modell), `by_backend`
  (je System, also Backend, über Kalnor, Live-Index und Archiv),
  `by_machine` (je Maschine über aktuelle Sitzung und Archiv),
  `by_month` (je UTC-Monat `YYYY-MM` und `backend`: `request_count`, `tokens`,
  `cost`; folgt `period` und `origin`) und `coverage` (je Quelle `source`
  = `ledger`, `claude_code`, `codex_cli` oder `archive`, bei Archiven
  `machine`, dazu frühester und spätester Tag `from`/`to`, unabhängig von
  `period`). Die Ansicht „Verbrauch“ (und sinngemäß „Kosten“) schaltet
  zwischen „Nach System“ (aufklappbare Modellzeilen, `aria-expanded`, Wahl im
  localStorage) und „Nach Modell“ um, zeigt unter den Kacheln „Daten seit“
  je Quelle und darunter den Monatsverlauf als gestapelte Balken (Farbe je
  System, Breiten über CSS-Klassen `vw0` bis `vw100`, Zahlen zusätzlich als
  Text unter jedem Balken).
  Bei nicht exakt auflösbarer Überlappung von Archiv und Live-Index enthält
  die Antwort `archive_overlap` mit `affected_agent_days` und
  `local_host_known`. Betroffene Archivanteile gehen aus den Summen heraus.
  Die Ansicht weist darauf hin, dass der Verbrauch unvollständig sein kann.
- `GET /api/usage/archive` – importierte Archive (`machines`: `machine`, `host`,
  `imported_at`, `rows`, `stored_rows`, `from`, `to`, `agents`).
  `POST /api/usage/archive` importiert eine Archivdatei (der Body ist die
  Datei, `Content-Type: application/json`, höchstens 64 MiB, sonst 413/415;
  Prüfung wie `kalnor usage import`, Fehler 400 mit deutscher Meldung) und
  ersetzt die Zeilen der Maschine. `POST /api/usage/archive/{machine}/remove`
  entfernt sie. Beide POST brauchen wie alle anderen `X-Kalnor: 1` und
  passenden `Origin`. Berichtszeilen aus dem Archiv tragen `source`
  `archive` und `machine`. Die Ansicht „Kosten & Verbrauch“ zeigt bei mehreren
  Maschinen bzw. Archivdaten zusätzlich die Tabelle „Nach Maschine“ sowie unter
  dem Bericht den Abschnitt „Archiv“ mit Import, „Entfernen“ (Bestätigungsdialog)
  und einem ausklappbaren Einrichtungshinweis für `usage_sync`.
- `GET /api/quotas` (`?refresh=1`) – Kontingente, Guthaben, Quelle und Alter.
  Live-Abfragen nur auf Anforderung, 60 Sekunden Cache, 10 Sekunden Frist
  je Anbieter. Die Kopfleiste und Backend-Karten verwenden den bekannten
  Zustand; ein leeres Guthaben sperrt die Auswahl mit Begründung.

- `GET /api/runs` – Liste der Läufe (Lauf-ID, Backend, Modell, Zustand,
  Start, Zeitstempel des letzten Ledger-Ereignisses (`last_event_at`, ohne Ereignis `"unknown"`),
  Dauer bei beendeten Läufen, `tokens` mit Kennzahlen, `tokens_total`,
  berechnete und gemeldete Kosten in Mikro-USD mit bekannt/unbekannt, letzte
  Antwort auf 200 Zeichen gekürzt, cwd als `cwd_display` mit `~`; Gespräche ohne Projekt: `cwd_display` „Allgemein“ und `general: true`). `title`
  ist die erste nicht-leere Zeile des Prompts aus `task_submitted`, gekürzt
  auf 120 Zeichen; ohne das Ereignis ist er `null`. Dazu je Lauf `predecessor`
  (Lauf-ID oder `null`), `resumable` (bool), `access` (aus
  `task_submitted.access`: `none`/`read`/`write`/`execute` →
  `none`/`read`/`write`/`exec`, fehlendes Feld → `null`) und
  `pending_changes` (Anzahl übernehmbarer Einträge der Unterhaltung, 0
  ohne Arbeitskopie).
  `conversation_id` ist die ID der zugehörigen Zeile in der Gesprächsliste.
  Sie adressiert auch Archiv, Papierkorb und Wiederherstellung. Bei einer
  Verzweigung setzt das erste Kind die bisherige Zeile fort. Spätere
  Geschwister erhalten eigene Zeilen mit ihren jeweiligen Folgeaufträgen.
- `GET /api/runs/{id}` – Verlauf (Übergänge), Ereignisse (wie
  `events --json`), Bericht des Laufs, `chain_check`, `task` (voller
  Prompt aus `task_submitted` oder `null`), Kennzahlen unter `tokens`,
  `predecessor`, `resumable`, `conversation` (Lauf-IDs der ganzen Unterhaltung
  in Reihenfolge über `parent_run_id`), `access`, `pending_changes` wie in der
  Laufliste sowie `worktree` (`null` ohne Git-Worktree, sonst Statusobjekt
  `{active, id, branch, base_branch, base_head, target_branch, commits_ahead,
  dirty_files, files, path_display}`).
  Die Webansicht erkennt auch frühere, als `unknown` gespeicherte
  Codex-Kollaborationsereignisse. Gültige Einträge erscheinen als
  `tool_call` oder `tool_result` mit ursprünglicher Sequenz und Zeit.
  Bei belegter Kollaboration enthält der Eintrag `codex_collaboration: true`
  und `codex_agents` mit den beobachteten Änderungen je Kind (`id`, `status`).
  Die Laufliste zählt eindeutige Kind-IDs. Aktiv sind bei laufendem Auftrag
  nur Kinder mit Status `running` oder `pending_init`. Für die Originalereignisse
  und ihre Hashkette ist weiterhin `kalnor events --json` maßgeblich.
- `GET /api/runs/{id}/live?offset=N` – laufender Antworttext aus der Live-Datei des
  Laufs (R23, `docs/provider.md`): `{"offset": M, "events": [{"t":"text","seg":0,"d":"…"}, …],
  "done": bool}`. `done` ist wahr, wenn die Datei fehlt (Lauf zu Ende oder ohne Strom). Ohne
  Anmeldung 401, ungültige Lauf-ID oder `offset` 400; höchstens 64 KiB je Antwort; Symlinks
  werden nicht gelesen. Der Text ist schon gefiltert und nie mehr als das Ledger, das
  (`GET /api/runs/{id}`) maßgeblich bleibt. Die Oberfläche fragt nur für den sichtbaren
  laufenden Lauf alle 300 ms ab.
- `GET /api/report` – Gesamtbericht plus Aufschlüsselung je Backend.
- `GET /api/settings[?refresh=1]` – Lagebild der Einstellungen (dasselbe JSON wie
  `kalnor settings --json`): `checked_at`, `summary` (`startable`, `total`, `hints`), je Backend
  `backend`, `class`, `state`, `startable`, `text`, `check` und `next_step` (Hilfeschritte,
  kopierbare Befehle mit Platzhalter), bei `claude` und `codex` `program` (`found`, `version`) und
  `activity`, bei API-Anbietern `key` (`variable`, `set`, `base_url_override` nur als Host),
  `provider` (Name, Quelle, Host) und `balance`, bei `local` `list_mode`, `servers` (`name`, `kind`,
  `port`, `origin`, `in_use`, `reachable`, `model_count`, `models` nur als Name, `owner`) und
  `installed_not_running`; dazu `hints` (feste Codes). Rein lesend: Abo- und Schlüsselzustand
  aus dem Ledger, nie über `GET /api/quotas`; keine Pfade, Schlüssel, Rohantworten oder
  Konto-Namen. `refresh=1` leert nur den Versionscache.
- `POST /api/settings/backends/{backend}/check` – Schlüsselprobe bzw. Codex-Verbindung für genau
  dieses Backend: 200 mit `category` (`ok`, `key_rejected`, `rate_limited`, `provider_error`,
  `network_error`, `invalid_response`, `connection_failed`), `http_status`, `failure_class` und
  `text`; 409 `override_active` (Basis-URL überschrieben, Abfrage gesperrt) oder `key_missing`;
  422 `check_not_supported`; 404 `backend_unknown`. Schreibt eine Beobachtung ins Ledger (darum
  POST) und eine Audit-Zeile ohne Werte. Die Ansicht „Einstellungen“ (`#/einstellungen`) hat die
  Reiter „Backends“, „Lokale Server“ und „Verlauf“; alle Texte über `textContent`.
- `POST /api/settings/plans` `{kind: "adopt"|"undo", change_id?, add?}` – rechnet einen Plan,
  legt ihn ab (`KALNOR_DATA/settings/plans/`, 60 Minuten) und antwortet 201 mit der Vorschau
  (`plan_id`, `plan_sha256`, `changes` mit `server`, `field`, `op`, `old`, `new`, `reason`, `flags`,
  `unchanged`, `warnings`; nie Pfade, Modelle nur als Dateiname). `add` trägt einen zusätzlichen
  Server ein (`name`, `kind`, `base_url` oder `managed`). Die Konfiguration ändert sich dabei nicht.
  Eingaben mit `deny_unknown_fields`. `{kind: "optimize", server, target?}` (`target`: `speed`,
  `balanced` (Standard), `context`) rechnet für einen **verwalteten** llama.cpp-Server eine
  Empfehlung (`ctx`, `cache_type_k/v`, `flash_attn`, `gpu_layers`, `cpu_moe`, je Zeile mit
  `reason`, `source: "estimate"`, Flag `estimate_only`, bei laufendem Server `restarts_needed`;
  `goal` und `server` im Plan). Ist nichts zu ändern oder der Server nicht bewertbar
  (speicherwirksame `extra_args`, andere Cache-Typen als f16 und q8_0, GPU oder Modell nicht
  lesbar, Modell zu groß), kommt 200 statt 201 mit `status` (`nothing_to_change`, `not_rated`),
  `code`, `text`, `plan_id: null` und ohne abgelegten Plan; ein nicht verwalteter Server ist 400,
  ein unbekannter 404 `server_unknown`.
- `GET /api/settings/plans/{plan_id}` – Plan lesen; 404 `plan_unknown`, 410 `plan_expired`.
- `POST /api/settings/plans/{plan_id}/apply` `{plan_sha256}` – schreibt genau den abgelegten Plan
  (Sperre, Stand-Hash, Sicherung, atomar). 200 `{change_id, followup}` (`followup: "failed"`:
  übernommen, Verlaufseintrag kommt beim nächsten Zugriff; `no_change: true` und `change_id: null`,
  wenn die Datei sich nicht geändert hätte: nichts geschrieben, kein Verlauf). Das Hinweisband
  bietet nach dem Übernehmen „Neu starten“ (`…/stop`, dann `…/start`), wenn ein betroffener
  verwalteter Server läuft; Fehler mit `category`: 409
  `plan_mismatch`, `config_changed`, `lock_busy`, `config_symlink`, `config_unsafe`,
  `config_overridden`; 400 `config_invalid`; 404 `plan_unknown`; 410 `plan_expired`,
  `backup_pruned`; 500 `backup_failed`, `write_failed`. Audit-Zeile `settings_apply` mit
  `plan_id`, `change_id`, `file` und Feldnamen, ohne Werte.
- `GET /api/settings/history`, `GET /api/settings/history/{change_id}` – Verlauf (neueste zuerst,
  je Zeile `can_view`, `can_undo`, `reason`) und Felder vorher und nachher einer Änderung aus den
  Sicherungen (410 `backup_pruned`, 404 `change_unknown`).
- `GET /api/settings/registry` – Ort der Registry (Wissens-Repo): `configured`, `source`
  (`config` = catalog.v1.json, `aios` = `~/.config/aios/repo`, `none`), `path` (Repo-Ordner mit `~`),
  bei `none` `text`. `POST /api/settings/registry` `{path}` – prüft den Pfad (absolut oder `~/`,
  kein `..`, unter HOME, Ordner vorhanden, `ai/environment.json` vorhanden und gültiges JSON),
  schreibt atomar nur den Eintrag `registry` in `catalog.v1.json` (andere Einträge bleiben; eine
  ungültige Datei wird nie überschrieben) und antwortet 200 `{ok, path}`, sonst 400 mit festem
  Text. Audit `registry_set` (`ok`, `rejected`, `failed`) mit Pfad bzw. Grund. Der Ordner gilt bei
  Läufen als geschützt (`secrets/`); die Ansicht „Einstellungen“ fragt darum vor dem Speichern in
  einer Bestätigungszeile nach. Kein Eintrag im Reiter „Verlauf“ (der gilt nur der Serverliste).
- `GET /api/settings/research` – `{enabled}`: ob Gespräche ohne Projekt den Recherche-Browser bekommen dürfen
  (Standard `false`; fehlende, ungültige oder nicht lesbare Konfiguration heißt aus). `POST /api/settings/research`
  `{enabled}` – schaltet um (wie jedes POST nur mit `X-Kalnor` und Origin; unbekannte Felder 400), schreibt
  atomar nur `recherche_ohne_projekt` in `web.v1.json` (andere Felder wie `general_dir` bleiben; eine ungültige
  Datei wird nie überschrieben) und antwortet 200 `{ok, enabled}`. Audit `research_without_project_set` (`ok`,
  `failed`) mit `enabled`. Schalter: Einstellungen, Reiter „Bedienung“. Siehe „Recherche ohne Projekt“.
- `GET /api/settings/currency` – Anzeigewaehrung: `{currency, options, source, rate_usd_eur, date, rates}`.
  `currency` ist `EUR` (Standard) oder `USD`; `rate_usd_eur` (EUR je 1 USD), `date` (Kursdatum) und
  `rates` (Einheiten je 1 EUR, alle Währungen der EZB, für Kreuzkurse wie CNY) kommen aus den
  EZB-Referenzkursen (`source: "EZB"`). Ohne Kurs sind `rate_usd_eur` und `date` `null`, `rates` leer.
  `POST /api/settings/currency` `{currency}` – setzt `EUR` oder `USD` (wie jedes POST nur mit `X-Kalnor` und
  Origin; unbekannte Felder und andere Werte 400), schreibt atomar nur `anzeige_waehrung` in `web.v1.json`
  (andere Felder bleiben) und antwortet wie `GET`. Audit `display_currency_set` (`ok`, `failed`) mit `currency`.
  Schalter: Einstellungen, Reiter „Bedienung“. **Kurs:** der Server (nie der Browser; CSP `connect-src 'self'`
  bleibt) holt `https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml` höchstens alle 12 Stunden
  (Timeout 5 s, Antwort höchstens 256 KiB, keine Weiterleitung, keine Cookies, keine Nutzerdaten) beim ersten
  `GET` danach und legt Kurs und Datum als `waehrung-ezb.v1.json` im Datenordner ab (überlebt den Neustart). Bei
  Fehler gilt der letzte Cache, ein neuer Versuch frühestens nach einer Stunde (nur im Speicher); ohne Cache gibt es
  keinen Kurs und die Oberfläche zeigt die Originalbeträge mit „Kurs nicht verfügbar“. `KALNOR_EZB_URL`
  ersetzt die Quelle (Tests, Offline-Betrieb). Gespeicherte Kosten (Ledger) bleiben USD; umgerechnet wird nur die
  Anzeige: eine zentrale Funktion (`geldFormat` in `app.js`) formatiert alle Beträge (Kosten in Details, Verlauf,
  Übersicht, Kette, Guthaben von DeepSeek und Kimi) mit genau zwei Nachkommastellen in deutscher Schreibweise,
  umgerechnet als „≈ 18,40 €“; der `title` nennt Original und Kursdatum („19,99 USD, Kurs EZB 21.11.2026“).
  Andere Originalwährungen (etwa CNY bei Kimi) laufen über den EZB-Kreuzkurs, ohne Kurs bleibt der Originalbetrag.
- `GET /api/settings/hardware[?gpu=N&refresh=1]` – Hardware-Lagebild (Paket P4): `gpu_status`,
  `gpus` (NVIDIA mit `index`, `name`, `vram_total_mib`, `vram_used_mib`, `vram_free_mib`, `driver`,
  `managed_server_running`; weitere Hersteller nur mit `vendor`), `ram`, `cpu`, `storage` (je Ablage
  `store` und `free_bytes`, nie ein Pfad) und `budget` (`vram_for_models_mib`, `buffer_mib`, `basis`,
  `notes` mit der Fremdbelegung im Klartext; `null` ohne die GPU). Rein lesend; `gpu` 0 bis 15,
  `refresh=1` umgeht den 10-Sekunden-Zwischenspeicher, sonst 400. Die Ansicht „Einstellungen“ zeigt
  das im Reiter „Hardware“. `GET /api/local/suggest` nimmt zusätzlich `ctx` (256 bis 4194304) und
  antwortet in `suggestion` mit `fit` und `ram_mib`.
- `POST /api/local/servers`, `POST /api/local/managed` und `POST /api/local/servers/{name}/remove`
  laufen über denselben Schreiber (Sicherung, Verlauf, Audit). Fehlt `local-servers.json`, antworten
  die ersten beiden mit 409 `startlist_needed`; die Oberfläche öffnet dann den Änderungsdialog mit
  dem Plan `adopt` samt dem neuen Server.
- `GET /api/providers`, `GET /api/providers/{id}`, `GET /api/providers/check` – Anbieter-Registry,
  nur lesend (dasselbe JSON wie `kalnor provider list|show|check --json`). Je Anbieter `id`,
  `origin` (`embedded`, `config`), `protocol`, `host` (nie die volle `base_url`, nie ein Pfad),
  `class`, `billing_mode`, `key` (`variable`, `set`; nie ein Wert), `models` (`id`, `family`,
  `tools`, `context_tokens`, `priced`, `in_ladders`) und `hints`; `show` ergänzt Dialekt,
  Fehlercodes, Wiederholung und Modelldetails. Die Datei wird je Anfrage frisch gelesen (ohne
  Zwischenspeicher, ohne Schreiben, ohne Netz); eine ungültige `providers.v1.json` ergibt bei
  `/api/providers` und `/api/providers/{id}` 500 mit Ort und Regel (nie ein Wert aus der Datei),
  bei `/api/providers/check` `ok: false`; eine unbekannte `id` ergibt 404. Die Ansicht
  „Kontingente“ zeigt den Abschnitt „Anbieter-Registry“ (Knöpfe „Details“ und „Registry
  prüfen“, alle Texte über `textContent`). Eigene Einträge sind seit P4 lauffähig (`kalnor run --backend ID`, in Router-Leitern nur mit `router.v1.json`).
- `GET /api/backends` – verfügbare Backends mit `provider`, `class`,
  `class_text`, `startable`, `reason`, `access` und `models`. `startable` von `claude` und `codex` folgt
  aus der PATH-Auflösung des Programms (ohne Start), `reason` nennt das fehlende Programm. Jedes Modell
  hat `id`, `name`, `description` und `default`. Claude-Modelle stehen fest
  im Code. Codex liest ausschließlich `~/.codex/models_cache.json` (nur
  `visibility == "list"`) und das Feld `model` aus `~/.codex/config.toml`;
  `auth.json` wird nie geöffnet. DeepSeek und Kimi kommen aus der
  Preistabelle, lokale Modelle mit einer Frist von 1 s aus Ollama `GET
  /api/tags`. `access` ist ein Objekt mit `levels` (immer alle vier Stufen
  `none,read,write,exec`), `default` (`read`), `tools`, `labels`, `notes`,
  `commands_network` und `working_copy` je Stufe, `blocked` (Objekt Stufe →
  Grund; leer, außer wenn `/usr/bin/bwrap` fehlt) und `direct` (bool; immer
  `false`, alle Backends schreiben in die Arbeitskopie).
- `GET /api/catalog` – MCP-Server der Registry (`name`, `transport`, `note`
  auf 200 Zeichen gekürzt, `classification` mit `provides_private`,
  `provides_untrusted`, `can_send` oder `"unknown"`) und Skills (`name`,
  `description`). Es wird kein Server gestartet.
- Verwaltete llama.cpp-Server (Kontingente, Abschnitt „Verwaltete llama.cpp-Server“):
  `GET /api/local/managed` (Server mit Konfiguration, Zustand `gestoppt|startet|bereit|verwaist`,
  `logs_hint` mit dem CLI-Befehl für Logs, installierte Ollama-Modelle, erlaubte Zusatzoptionen), `POST /api/local/managed`
  (`name`, optional `base_url`, `managed` mit denselben Feldern wie in `local-servers.json`;
  die Antwort enthält keinen Modellpfad),
  `POST /api/local/servers/{name}/start` (`replace` optional) und `/stop`,
  `POST /api/local/bench` (`model` optional, `servers` höchstens 4, `prompt_tokens`, `gen_tokens`, `runs` 1 bis 5;
  ohne `model` muss `servers` genau einen verwalteten Server nennen, dessen Modell der Server aus der
  gespeicherten Konfiguration auflöst, sonst 400; startet einen Hintergrundauftrag, 202, höchstens einer
  zugleich, Gesamtfrist 15 Minuten),
  `GET /api/local/bench` (`state`: `idle|running|done|failed|cancelled`, `result`, `error`),
  `POST /api/local/bench/cancel` und `GET /api/local/suggest?model=...&cache_type=...` (Antwort: `hardware`, `model`, `suggestion` mit `reasons`, `cache_type`; englische Felder). Ungültige
  Konfiguration ergibt 400, ein Konflikt (z. B. anderer Server auf derselben GPU) 409. Fehler
  haben die Form `{"error": <fester Kurztext>, "category": <Kategorie>}` (`model_unreadable`,
  `model_invalid`, `clone_lock_busy`, `reflink_missing`, `server_start_failed`, `timeout`,
  `aborted`, `config_invalid`, `server_unknown`, `busy`, `unknown`); der Text enthält nie
  Pfade, Dateinamen oder Ausgaben von `llama/`. Auch `GET /api/local/bench` liefert `error` und
  `category`; Messergebnisse tragen statt Freitext feste Hinweise. Server-Logs liefert das Web
  nicht aus (`kalnor local status NAME`); die volle Diagnose steht im Audit-Log (`detail`).
  **Modellpfade:** Das Web zeigt von dateibasierten Modellen nur den Dateinamen (letzte Pfadkomponente),
  `ollama:NAME:TAG` bleibt unverändert; der volle Pfad steht nur in `local-servers.json`, in der CLI und im
  Audit-Log. `config` in `GET /api/local/managed` trägt deshalb statt `model` und `draft_model` die Felder
  `model_name` und `draft_model_name` (Dateiname, `ollama:NAME:TAG` oder `null`) und dazu `model_source` und
  `draft_model_source` (`file`, `ollama` oder `null`; die Oberfläche entscheidet nach der Quelle, nie nach dem Namen,
  denn auch eine Datei kann `ollama:x.gguf` heißen); alle übrigen Felder bleiben.
  Gleiches gilt für `settings` und `model` in den Messergebnissen. In `GET /api/local/servers` und
  `GET /api/backends` steht bei einem gestoppten verwalteten Server `verwaltet, startet beim Lauf (NAME)`. Die
  Oberfläche setzt Namen nur als Text (`textContent`). Eingaben mit Pfad (Anlegen, `model` bei Messen und
  Empfehlung) bleiben möglich; die Antworten geben ihn nicht zurück (auch nicht bei einem Präfix `NAME:/pfad`).
- `POST /api/runs` nimmt zusätzlich `mcp` (Liste von Servernamen), `mcp_write`
  (Teilmenge von `mcp`), `allow_risk` (bool) und `skills` (`"all"`, `"none"`
  oder Liste) an – sowohl für Provider-Backends (`deepseek`, `kimi`,
  `anthropic-api`, eigene Registry-Anbieter, `local`) als auch über den
  MCP-Broker für `claude`, `codex` und `agy` (nur `research_browser` und
  `desktop_session` sind noch auf `claude` und `codex` begrenzt). Die Auswahl wird vor dem
  Start geprüft (Server vorhanden, Trifecta, Klasse `external`); ein Verstoß
  ergibt 400 mit der Begründung. Folgeaufträge übernehmen die Auswahl nicht.
  Der Dialog „Neuer Lauf“ zeigt je Server den `hinweis` (gekürzt) und die
  Kennzeichen „liefert Privates“, „liefert Fremdes“ und „kann senden“ (ohne
  Einstufung alle drei plus „nicht eingestuft“) und verlangt dann eine
  Bestätigung des Risikos.
- `POST /api/runs/{id}/approvals/{aid}` mit `{"decision": "allow"|"deny"}` –
  entscheidet eine offene Freigabe (Ereignis `approval_requested`, Zustand
  `waiting_input`). Antwort 200, 404 ohne offene Freigabe, 409 wenn schon
  entschieden. Die Laufansicht öffnet dazu den Dialog „Freigabe nötig“ mit
  Server, Werkzeug und vollständigen Argumenten und zeigt ein Band, solange
  der Lauf wartet. Dialog und Inline-Karte binden die Entscheidung an die
  angezeigte Lauf- und Freigabe-ID. Nur für offene Freigaben liefert das
  Laufdetail unter `open_approval_inputs` pro Freigabe-ID die JSON-Eingabe
  als Text, damit der Browser große Ziel-IDs exakt anzeigt. Bei sichtbaren
  Schwärzungen bleibt nur die Ablehnung möglich. Wechselt die Anfrage beim Polling,
  braucht die neue Anfrage eine eigene Entscheidung.
  Die Arbeitsfläche startet solche Läufe mit `--approval-external`.
- `GET /api/runs/{id}/changes` – Arbeitskopie der Unterhaltung lesen.
  Antwort `{working_copy, base_display, entries, state_hash, summary,
  truncated}`; `working_copy: false` und `base_display: null`, wenn es
  keine Arbeitskopie gibt. Jeder Eintrag hat `path`, `kind`
  (`new`/`changed`/`deleted`), `type` (`file`/`symlink`/`directory`),
  `size`, `permissions`, `ignored`, `blocked` (Text oder `null`) und `conflict`;
  `summary` zählt `new`, `changed`, `deleted`, `ignored`,
  `blocked`, `conflicts`. Jede Lauf-ID der Unterhaltung ist gültig; cwd wird
  erneut mit `pruefe_cwd` geprüft.
- `GET /api/runs/{id}/changes/diff?path=…` – Diff eines Eintrags als
  `{path, kind, binary, too_large, hunks: [{old_start, new_start, lines:
  [{kind, text}]}]}` mit Zeilenart genau einem Zeichen (` `, `+` oder `-`),
  `old_start`/`new_start` 1-basiert.
- `POST /api/runs/{id}/changes/apply` mit
  `{state_hash, force_conflicts?}` – führt `kalnor apply <id> --json`
  (mit `--state <hash>`, bei Flag zusätzlich `--force-conflicts`) als Kindprozess aus. Exit 0 →
  200 mit dem Bericht `{new, changed, deleted, bytes,
  skipped_blocked, skipped_ignored,
  conflicts_overridden, target_display}`; Exit 4 → 409 mit
  `{error, conflicts}`; Exit 5 → 409 mit „Lauf aktiv“; sonst 500
  generisch. Exit 6 → 409 mit `reason: "state_hash"`; die anderen
  409-Antworten nennen `reason: "conflicts"` bzw. `"run_active"`.
  `state_hash` ist SHA-256 über die sortierten Einträge (Pfad, Art, Typ, Größe,
  Rechte). `permissions` ist `null` oder `{old, new}` als Oktaltext; bei neuen
  ausführbaren Dateien ist `old: null`. Auch der Diff nennt `permissions`.
- `POST /api/runs/{id}/changes/discard` – führt
  `kalnor discard <id> --json` als Kindprozess aus; Exit 0 → 200 mit
  `{discarded}`, Exit 5 → 409 „Lauf aktiv“, sonst 500 generisch. Alle
  POST-Routen laufen durch die bestehenden Schutzprüfungen und schreiben
  Audit mit Zahlen, ohne Inhalte.
- **Git-Worktrees (`crates/kalnor/src/web/worktree.rs`):**
  - `POST /api/runs` nimmt optional `worktree: bool` und `worktree_branch?: string`
    an (und reicht `--worktree` bzw. `--worktree-branch` an `kalnor run` weiter;
    im Composer als Chip „Git-Branch“ / „Arbeitskopie“ für `claude`, `codex` und
    `agy` bei `write`/`exec` in Projektordnern, Standard aktiv). `POST /api/runs/{id}/follow-up`
    übernimmt einen aktiven Worktree des Vorgängers automatisch.
  - `POST /api/runs/{id}/worktree/merge` mit `{commit_dirty?: bool, keep?: bool}`
    (`deny_unknown_fields`) führt `kalnor worktree merge <id> --json` (optional
    `--commit-dirty`, `--keep`) als Kindprozess aus; Exit 0 → 200 mit dem
    Merge-Bericht, Exit 2 → 404 (kein Worktree), Exit 4 → 409 (Konflikt oder
    uncommittete Änderungen), Exit 5 → 409 (`reason: "run_active"`), sonst 500.
  - `POST /api/runs/{id}/worktree/discard` führt `kalnor worktree discard <id> --json`
    aus (Exit-Mapping wie `merge`). Beide Routen schreiben Audit (`worktree_merge`
    bzw. `worktree_discard`) und setzen den Git-Statuscache zurück; die Laufansicht
    zeigt Status und Aktionen („Mergen“, „Verwerfen“).
- `POST /logout` – beendet die eigene Sitzung und löscht das Cookie.
- `POST /api/runs` – Lauf starten mit Formular-JSON
  `{backend, cwd, prompt, model?, access?, timeout_s?, worktree?, worktree_branch?}`; Antwort 202 mit
  Lauf-ID. **Gespräche ohne Projekt („Allgemein“):** fehlt `cwd` (oder ist
  `null`), gilt nur `access: "none"`; jede andere Stufe oder keine Angabe
  ergibt 400 `Eingabe ungültig: cwd fehlt …`. Der Server legt dann je
  Gespräch einen leeren Ordner `<Wurzel>/JJJJ-MM-TT-<hex>` an (Rechte 0700,
  Markierungsdatei `.kalnor-allgemein`, Prüfung des Ergebnisses mit
  `pruefe_cwd`). Wurzel: `general_dir` in `web.v1.json` im
  Konfigurationsordner (`KALNOR_CONFIG`; absoluter Pfad, `~/…` oder relativ
  zu `$HOME`), Vorgabe `~/Kalnor/Allgemein`. Die Wurzel muss unter `$HOME`
  liegen und darf sich nicht mit den geschützten Pfaden
  (`konfig::geschuetzte_pfade_mit`: Datenordner, Konfiguration, Registry-Repo,
  Schlüssel) überschneiden, sonst 400 `… geschützte Daten`; geprüft wird vor
  dem Anlegen. Der Ordner entsteht erst nach allen anderen Prüfungen. `class` und `tools` sowie andere unbekannte Felder ergeben
  400. Die Klasse wird aus dem Backend abgeleitet. Ohne `access` gilt
  `read`; alle vier Stufen (`none`, `read`, `write`, `exec`) gelten einheitlich
  für alle Backends (mit `exec` standardmäßig ohne Befehlsnetz).
  `model` muss in der Modellliste des Backends stehen und wird für lokal
  beim Start frisch gegen Ollama geprüft. `timeout_s` ist 1–86400, der Body
  höchstens 64 KiB (zu groß ergibt einheitlich 413).
- `GET /api/folders?path=<absolut>` – listet bis zu 1000 sichtbare,
  zulässige Unterverzeichnisse mit Git-Markierung, alphabetisch sortiert.
  Ohne `path` gilt `$HOME`. Die Antwort enthält `path`, `display`, `parent`,
  `selectable`, `entries` und `truncated`. Punkt-Ordner,
  `KALNOR_DATA`, Nichtverzeichnisse und kanonisierte Ziele außerhalb von
  `$HOME` werden ausgelassen. Ungültige Pfade ergeben 400, Lesefehler 403.
- `GET /api/folders/recent` – bis zu acht verschiedene, noch gültige
  cwd aus `run_started`, neueste zuerst, mit `path`, `display`, `git` und
  `recent`; Ordner von Gesprächen ohne Projekt fehlen hier.
- `POST /api/runs/{id}/follow-up` – Folgeauftrag `{prompt, access?,
  timeout_s?}`; Antwort 202 mit neuer Lauf-ID. Der Lauf muss beendet sein und
  eine Session-ID haben; bei deepseek/kimi/local muss zusätzlich
  `KALNOR_DATA/sessions/<session>.json` existieren (sonst 409 mit
  `reason: "not_resumable"`; laufend: `reason: "run_active"`); Backend, Modell und cwd kommen aus dem
  Vorgänger (cwd erneut durch `pruefe_cwd` geprüft). Ein Gespräch ohne
  Projekt (Markierungsdatei im cwd) bleibt bei `none`: ohne `access` gilt
  `none`, jede andere Stufe ergibt 400 (`… bleibt bei Kein Zugriff`). Gestartet
  wird mit `--resume <session>` und `--follows <id>`. Unbekannte ID 404, ungültige
  ID 400. Bei Geschwisterzweigen bleibt der adressierte Zweig maßgeblich.
  Ein neuerer Geschwisterzweig übernimmt weder den Folgeauftrag noch die
  Warteschlange. Beim Wiederholen einer Folge mit anderer Modell-ID entsteht
  ein neuer Zweig. Die Ansicht zeigt die Eingabe ohne Projektanweisungen,
  alte Anhänge und Notizblöcke. Der ursprüngliche Prompt bleibt im Ereignis
  `task_submitted` erhalten.
- **Anhänge** (`POST /api/runs` und `POST /api/runs/{id}/follow-up` nehmen zusätzlich
  `attachments: [Kennung, …]` und `attachments_external_ok: bool`):
  - `POST /api/attachments` – Datei als **roher Body** (kein Multipart, kein base64; wie der
    Archiv-Import), Dateiname im Header `X-Kalnor-Name` (prozentkodiert; Pfadanteile und
    Steuerzeichen fallen weg, höchstens 120 Zeichen). Höchstens 10 MB (413). Erlaubt: PDF
    (Text über `pdftotext`, per `PATH` gesucht, ohne Shell, Frist 30 s; fehlt das Programm,
    400 mit klarer Meldung), `txt`, `md`, `markdown`, `csv`, `json`, `log` (UTF-8, sonst 400)
    sowie Bildanhänge: `anhaenge.rs` erkennt 11 Bild-Dateiendungen (`png`, `jpg`, `jpeg`, `gif`,
    `webp`, `bmp`, `tif`, `tiff`, `heic`, `heif`, `avif`) bzw. deren Magic Bytes; unterstützt
    und verarbeitet (Metadaten-Bereinigung via `bilder::bereinigen`, höchstens 5 MiB je Bild,
    Vision-Prüfung je Backend/Modell, bei `agy` ab `--access read`) werden **PNG, JPEG, WebP
    und GIF** (`image/png`, `image/jpeg`, `image/webp`, `image/gif`). Die übrigen erkannten
    Bildformate (BMP, TIFF, HEIC/HEIF, AVIF) sowie unbekannte Dateitypen ergeben 415
    (`Bildformat nicht unterstützt. Erlaubt sind PNG, JPEG, WebP und GIF.` bzw. Dateityp nicht
    unterstützt). Scans ohne Text und Texte über 200.000 Zeichen ergeben
    400. Beim XLSX-Import gilt das Limit bereits beim Auflösen der
    Zellverweise über alle Arbeitsblätter einschließlich Trennzeichen
    und Blattüberschriften. Antwort für Text
    `{id, kind: "text", name, size, chars, preview}`; für Bilder: `{id, kind: "image", name,
    size, mime, preview_url}` (Vorschau über `GET /api/attachments/{id}/file` mit `O_NOFOLLOW`
    und Sicherheitsheadern). Gespeichert wird unter `KALNOR_DATA/anhaenge/<id>.orig` (Original
    bzw. bereinigtes Bild) und `<id>.json` (Metadaten), Ordner 0700, Dateien 0600, nie im
    Arbeitsordner; nicht abgeholte Uploads verfallen nach 24 Stunden.
  - `POST /api/attachments/{id}/remove` verwirft einen Anhang vor dem Senden.
  - Beim Auftrag hängt der Server die Texte als Block ans Ende des Prompts
    (`\n\n--- KALNOR-ANHAENGE ["name", …] ---` … `--- ENDE KALNOR-ANHAENGE ---`, je Datei
    `[Anhang N: name]` … `[Ende Anhang N]`). Das Modell braucht keinen Dateizugriff; es
    funktioniert auch in Allgemein mit Zugriff „Kein Zugriff“. Der Textteil bleibt bei 1–20.000
    Zeichen. Grenzen, nie still gekürzt, sonst 400 `Eingabe ungültig: attachments – …`: höchstens
    10 Anhänge, zusammen 200.000 Zeichen; bei claude und codex zusätzlich höchstens 120.000 Bytes
    Gesamtprompt (der Prompt geht dort als ein Argument der Kommandozeile, Linux erlaubt 128 KiB je
    Argument; deepseek, kimi und local haben die Grenze nicht).
  - Mit Anhängen startet der Server `kalnor run … --prompt-stdin` und schreibt den Prompt auf
    stdin des Kindes: Der Inhalt steht weder in der Argument- noch in der Prozessliste, und die
    Grenze von 4 MiB gilt statt `ARG_MAX`. Ohne Anhänge bleibt es bei `-- <prompt>`.
  - Anhänge sind privat und gelten nur für diesen einen Auftrag: Nach dem Start des Laufs löscht
    der Server die Dateien, ein Folgeauftrag braucht neue Anhänge.
  - Datenklasse: der Server leitet die Klasse weiter aus dem Backend ab (`--class`); Anhänge
    ändern sie nicht, `vertraulichkeit.json`/`confidentiality.json` kennt nur Projekt- und
    Auftragsklassen. Bei Klasse `external` (deepseek, kimi) verlangt der Server
    `attachments_external_ok: true`, sonst 400 mit `reason: "external_confirm_required"` und
    `backend`; die Oberfläche fragt davor in einer Zeile („Die Anhänge gehen an <Anbieter>
    (externe API). Senden?“, kein Browser-Dialog).
  - `GET /api/runs/{id}` liefert `task` ohne den Anhangsblock und `attachments` (Dateinamen); die
    Oberfläche zeigt im Auftrag eine Zeile „Anhänge: …“. Der Ledger (`task_submitted`) enthält den
    vollständigen Prompt samt Anhangstext.
- `POST /api/runs/{id}/cancel` – `kalnor kill <id>`.
- `POST /api/runs/{id}/resolve` – schließt einen verwaisten Lauf im Zustand `unknown` (`kalnor resolve --reason <TEXT> <RUN> <STATE>`). Body: `{"state": "cancelled-by-operator"|"tombstoned"|"superseded", "reason": "..."}`. Antwort: `200` bei Erfolg (Audit `run_resolved`), `400` bei ungültigem Zielzustand, `409`, wenn der Lauf nicht mehr in `unknown` steht. In der Laufansicht löst der Primärknopf `#folge-aufloesen` („Verwaisten Auftrag schließen & fortsetzen“) den Lauf per 1-Klick auf, aktualisiert Hauptbereich, Header und `#folge-prompt` sofort ohne Reload (`r.fertig = false`, `baueAnsicht()`, `ladeKetteSofort()`). Hatte der verwaiste Zug keine Antwort (`Orphaned && ohne_antwort`), setzt die nächste Nachfrage automatisch über die Kontext-Brücke (`--prompt-stdin`, kein `--resume`) fort. `.folge-grundzeile` liegt über dem Saison-Overlay (`z-index: 5`), damit Klicks auf `#folge-aufloesen` nicht abgefangen werden.
- `GET /api/runs/{id}/results` – Ergebnisse der Unterhaltung wie `kalnor files
  --json` (`base`, `working_copy`, `open`, `files[]` mit `path`, `abs_path`,
  `size`, `kind`, `state`, `in_project`, `downloadable`, `source`, `run_id`).
  `GET /api/runs` liefert je Lauf `result_files` (Zahl der beruehrten Dateien
  laut Ereignissen, ohne Dateizugriff) fuer das Kennzeichen „n Dateien“.
- `GET /api/runs/{id}/results/file?path=P[&disposition=inline]` – Inhalt einer
  Ergebnisdatei (nur Dateien der Liste, fd-basiert, keine Symlinks, höchstens
  50 MiB). Standard `attachment` mit `application/octet-stream`; mit
  `disposition=inline` nur Bilder (kein SVG) als Bild und gültiger Text als
  `text/plain` (HTML wird nie als HTML ausgeliefert), sonst weiter
  `attachment`. Immer `X-Content-Type-Options: nosniff`; die Vorschau von HTML
  läuft über den Vorschau-Ursprung.
- `GET /api/runs/{id}/results/zip` – alle lesbaren Ergebnisdateien als ZIP
  (stored, höchstens 200 MiB). `POST /api/runs/{id}/results/open-folder` –
  `xdg-open` auf den validierten Projektordner des Laufs (nie aus der Anfrage);
  409 ohne `DISPLAY`/`WAYLAND_DISPLAY`.
- `GET /api/runs/{id}/answer` – Antwort des Laufs als Markdown-Download;
  `GET /api/runs/{id}/answer/blocks/{seq}/{index}` – ein Codeblock (`seq` des
  `assistant_text`, `index` im Ereignis ab 0) als Datei mit abgeleitetem Namen.
- Auftragsketten (R21c, `docs/auftragsketten-spec.md`):
  - `GET /api/chains/defaults[?cwd=DIR]` – Rollenbelegung je Klasse aus
    `chains.v1.json` (`classes.<klasse>.<rolle>` mit `backend`, `model`,
    `effort`, `null` heißt Pflichtangabe), `max_steps`, `timeout` und, mit
    `cwd` (durch `pruefe_cwd` geprüft), die Prüfbefehle aus
    `.kalnor/checks.json` unter `checks` (`source`, `error`, `commands[]` mit
    `label`, `argv`). Nur zur Anzeige im Dialog.
  - `POST /api/chains` – startet `kalnor chain run` als Kindprozess (Platz im
    Laufzähler wie bei Läufen). Body: `cwd`, `prompt` (1 bis 20000 Zeichen),
    optional `class` (`subscription`, `external`, `local`), `roles`
    (`plan`, `implement`, `review`, je `backend`, `model`, `effort`),
    `access` (`write`, `exec`), `checks` (Liste von argv-Listen),
    `max_repairs` (0 oder 1), `budget_usd` (Text oder Zahl), `max_steps`
    (1 bis 50), `timeout` (Sekunden), `route` (`auto`, Standard seit R23 P5, oder `fixed`;
    Parität zu `--route`, `docs/router-spec.md`) und, nur mit `route: "auto"`, die Router-Grenzen
    `max_tier` (Stufenname oder Nummer), `allow_escalation` (Liste von `MODELL` oder
    `BACKEND:MODELL`, ohne Effort) und `budget_equiv_usd` (Text oder Zahl; Gegenwert-Budget),
    Parität zu `--max-tier`, `--allow-escalation` und `--budget-equiv-usd`. Mit `route: "fixed"`
    sind diese drei Felder ein 400 (`Eingabe ungültig: <feld>: … gilt nur mit --route auto …`,
    wie der Bedienfehler der CLI); leere Werte (`""`, `null`, `[]`) gelten als nicht gesetzt. Der
    Befehl des Kindes trägt immer `--route auto|fixed` ausdrücklich. Die Validierung nutzt
    dieselben Funktionen wie die CLI (Rollen, Unabhängigkeit, Effort je Backend, Prüfdefinition,
    Budget; Stufenname oder -nummer und Freigaben gegen die Politik, mit derselben Meldung hinter
    dem Präfix; mit `route: "auto"` je fester Rolle nur Klasse und codex mit exec, die Paarung
    prüft der Router beim Start der Kette, ein Startfehler des Routers kommt wie jeder
    Startfehler des Kindes zurück);
    Fehler kommen als 400 mit deutscher Meldung
    `Eingabe ungültig: <feld>: …`. 202 mit `{run_id}`. 409 mit
    `reason: "chain_reserved"` (Ordner von einer Kette reserviert, mit
    `chain_run_id`, wenn lesbar) oder `reason: "folder_in_use"` (Lauf oder
    Übernahme hält den Ordner), 429 bei zu vielen Kindern. Ein Start ist
    erfolgreich, sobald das Kind die Zeile `run: <id>` ausgibt (Frist 30 s; mit
    `route: "auto"` 70 s, weil das Kind davor einmal die Kontingente abfragt,
    die Anbieter nacheinander mit je bis zu 10 s).
  - `GET /api/chains` – Liste (wie `chain status --json`, höchstens 100).
    `GET /api/chains/{run}` – Datenmodell von `chain status --json` (Schritte
    mit `started`/`finished`, `state`, Rolle und Kosten, Plan, Prüfungen mit
    `index` und `output_available`, Reviews je Kriterium, `ready`, `verdict`)
    plus `cancel_requested`, `folder_reserved` (Arbeitsordner bleibt für die
    beendete Kette reserviert, weil ihr Supervisor vor der Freigabe endete,
    `kalnor recover`; solange der Supervisor lebt, `false`),
    `folder_release_pending` (die Reservierung der Kette steht und ihr
    Supervisor lebt noch: während des Laufs immer, nach dem Ende im kurzen
    Fenster zwischen `run_finished` und seiner Freigabe; ob sie als Rest
    bleibt, steht erst danach fest, die Oberfläche fragt den Status einer
    beendeten Kette deshalb weiter ab, bis das Feld `false` ist) und `cwd_display`.
    Mit `--route auto` trägt jeder Schritt Backend, Modell und Effort aus
    `role_spec` (die tatsächliche Rolle), `roles` ist die Startbesetzung und
    `router` die Grundlage aus `chain_started.router` (sonst `null`). Eine Reparatur mit anderer
    Rolle als der Umsetzer trägt `escalation` (`state: "escalated"`, `from`, `to`,
    `reason: "quality_gate"`, `trigger: "check_failed"` oder `"review_findings"`); blieb sie
    wegen einer blockierten Eskalation auf der Rolle, `state: "blocked"` mit `reason`;
    `escalation_blocked` trägt den Grund aus `chain_ready.note` bzw. dem Detail des Endes
    (sonst `null`).
    Kosten: je Schritt `billing` (`subscription`, `local`, `api`),
    `known_micro_usd`/`unknown` (berechnet) und `reported_micro_usd` (vom
    Backend gemeldeter API-Gegenwert, sonst `null`); gesamt zusätzlich
    `subscription_steps`, `local_steps`. 404 für unbekannte oder keine Kette.
  - `GET /api/chains/{run}/report[?by=role|model|verdict]` – Kettenbericht, dasselbe
    JSON wie `kalnor chain report RUN --json` (`by`, `totals`, `groups`, `chains` mit
    Schritten: `duration_ms`, `requests` und `requests_kind` `request`|`turn`, `tokens`,
    `cache_hit_pct`, `cost_micro_usd` mit `cost_basis` `computed`|`reported`|`unknown`|`none`,
    `billing`; fehlende Werte `null`, nie 0). `GET /api/chains/report[?since=TS][&last=N][&by=…]` –
    Aggregat wie `chain report --json` ohne RUN (`since` als UTC-Datum `JJJJ-MM-TT` oder
    RFC-3339-Zeit, `last` Standard 20 und höchstens 100, neueste Ketten zuerst). Beide
    Routen rufen dieselben Funktionen wie die CLI (`kette/auswertung.rs`). 404 für unbekannte
    oder keine Kette, 400 `Eingabe ungültig: <feld>` für unbekannte oder ungültige
    Parameter (`class` gibt es wie bei der CLI nicht), 401 ohne Anmeldung; der Auftrag steht nur
    gekürzt (100 Zeichen) im Bericht, Prüfausgaben nie. `GET /api/chains` trägt je Kette
    zusätzlich `disposition`.
  - `GET /api/chains/route[?cwd=DIR][&class=subscription|external|local][&plan=ROLE]
    [&implement=ROLE][&review=ROLE][&plan_effort=L][&implement_effort=L][&review_effort=L]
    [&access=write|exec][&max_tier=TIER][&allow_escalation=A,B][&budget_usd=X]
    [&budget_equiv_usd=X]` – Router-Erklärung
    (`docs/router-spec.md`), dasselbe JSON wie `kalnor chain route --explain --json`
    (`policy`, `class`, `access`, `features`, `quota`, `measurements`, `decisions` mit
    `candidates` und `filtered`). Nur lesend: kein Ereignis, keine Änderung am Ledger, kein Lauf, keine
    Netzabfrage; das Ledger wird wie bei `chain report` lesend geöffnet (die von SQLite verwalteten,
    leeren Hilfsdateien `-wal` und `-shm` dürfen entstehen, sonst entsteht keine Datei); die Kontingente kommen lesend aus den
    jüngsten `quota_observed`-Ereignissen des Ledgers (`quota.source: ledger`, ohne Beobachtung
    `unknown`, ohne Ledger `not_queried`), ohne Netzabfrage. Politik
    (`router.v1.json`, Override in `KALNOR_CONFIG`) und Preise werden je Anfrage frisch gelesen,
    nicht beim Serverstart; dieselbe Funktion `router_kontext::erklaerung` wie die CLI.
    Erlaubt sind nur `cwd` (durch `pruefe_cwd` geprüft: absolut, unter `HOME`, nicht im
    Datenordner), `class` (Standard `subscription`) und die Parameter des Probelaufs (seit P5,
    Namen wie die Flags von `chain route --explain` mit Unterstrich: Rollen als
    `BACKEND[:MODELL][@EFFORT]`, Effort, `access`, `max_tier`, `allow_escalation` kommagetrennt,
    `budget_usd`, `budget_equiv_usd`); sie werden mit demselben Code wie die CLI geprüft
    (`probelauf_pruefen`) und erscheinen im JSON unter `pins`, `effort_overrides`, `access` und
    `limits`. Jeder Wert nicht leer, sonst 400
    `Eingabe ungültig: <feld>` (auch für `by`, `since` und andere Namen); eine ungültige
    Angabe ergibt 400 `Eingabe ungültig: <feld>: <Meldung der CLI>`. Ein Fehler des
    Ordnerlaufs ergibt 400 `Eingabe ungültig: cwd: …` ohne Pfad. 500 bei ungültigem oder
    unlesbarem Override von `router.v1.json` (deutsche Meldung mit Dateiname, ohne Pfad, mit
    Audit) und bei Lesefehlern am Ledger oder an der Preistabelle (`Serverfehler`, Einzelheiten
    nur im Audit); 401 ohne Anmeldung. Die statische Route steht vor `/api/chains/{id}`.
  - `GET /api/chains/{run}/checks/{round}/{index}/output` – Ausschnitt der
    Prüfausgabe (`text/plain`, `attachment`, höchstens 1 MiB), 404 ohne Datei.
  - `POST /api/chains/{run}/cancel` – `kalnor chain cancel <run>` (wartet bis
    zu 130 s auf das Ende der Kette).
  - Laufliste und Detail: Ketten tragen `backend: "chain"`. Schrittläufe haben
    `chain_id` (die Kette) und `predecessor: null`; sie sind keine
    Folgeaufträge, `conversation` und der Folge-Pfad ignorieren sie.
  - Oberfläche: Dialog „Neuer Lauf“ mit Umschalter „Einzellauf | Kette“. Im Modus Kette wählt
    „Rollen: Router | Fest“ (Standard Router, wie `--route`): Beim Router sind die Rollen
    optionale feste Vorgaben (leer: der Router wählt), dazu „Grenzen des Routers“ mit
    Obergrenze (`max_tier`), Freigaben für die Eskalation (`allow_escalation`, kommagetrennt)
    und Gegenwert-Budget (`budget_equiv_usd`); bei „Fest“ ist jede Rolle Pflicht, vorbelegt aus
    `chains.v1.json`, mit der Unabhängigkeitsprüfung. Dazu Prüfbefehle des Ordners, Reparatur
    0/1, Budget und Zugriff. Fehler der Server-Prüfung stehen am Feld. Die Laufansicht einer Kette
    zeigt das Urteil („Bereit zur Übernahme“, „Bereit (ungeprüft)“, „Mängel
    offen“, Fehler, Abgebrochen; nach `apply` oder `discard` nach `disposition`
    „Übernommen“ bzw. „Verworfen“, dann ohne Knopf „Änderungen ansehen“), die Schrittleiste Planen · Umsetzen · Prüfen ·
    Review (· Reparatur) mit aufklappbaren Details (Schrittlauf, Plan als
    Ticketliste, Prüfergebnisse mit Ausgabe, Review je Kriterium, Hostbefunde
    hervorgehoben), den Knopf „Abbrechen“ mit Bestätigungsdialog und darunter
    das vorhandene Band zu den Änderungen (Übernehmen und Verwerfen sind
    gesperrt, solange die Kette läuft). Eskalierte Schritte kennzeichnet die Schrittleiste:
    der Chip der Reparatur trägt „eskaliert“ (Titel mit Grund und Auslöser, im Körper des Schritts
    ausgeschrieben: „Eskaliert von A auf B. Grund: Qualitätsgate nicht bestanden. Auslöser:
    Prüfung rot.“); bei blockierter Eskalation „Eskalation blockiert“ mit dem Grund. Die Laufliste kennzeichnet Ketten mit
    „Kette“ und fasst ihre Schrittläufe unter der Kette zusammen. Die
    Aktualisierung läuft über das vorhandene Polling. Der Abschnitt „Auswertung“
    (aufklappbar, lädt erst beim Öffnen und danach nur bei Änderung von Zustand oder
    Schrittfolge; scheitert das Nachladen, bleibt die Tabelle als „veraltet“ markiert samt „Erneut versuchen“ stehen; ein Kettenwechsel während des Ladens verwirft nur die Antwort der alten Kette) zeigt je Schritt Modell, Dauer mit Zeitanteil, Anfragen (Art Anfrage oder
    Turn), Tokens, Cache-Treffer und Kosten mit Kostenbasis und Kostenanteil; Abo-Läufe mit
    API-Gegenwert, Fehlendes als „unbekannt“ oder „–“. Die Ansicht „Verbrauch“ hat die Quelle
    „Ketten“ (Aggregat je Rolle, Modell oder Urteil; der Zeitraum wird zu `since`). Der Dialog „Neuer Lauf“
    (Modus „Kette“) hat den aufklappbaren Abschnitt „Router-Vorschau“: Der Knopf „Vorschau laden“
    ruft `GET /api/chains/route` mit Ordner, Klasse und (im Router-Modus) den Angaben des
    Dialogs auf (feste Rollen, Effort, Zugriff, Obergrenze, Freigaben, Budgets; nicht
    automatisch bei jeder Eingabe; ändert sich etwas davon, verschwindet die gezeigte Vorschau)
    und zeigt die Kopfzeile wie die Textausgabe der CLI samt Zeile „Vorgaben“, je Entscheidung eine Tabellenzeile (Schritt mit
    Versuch oder Runde, Anlass, Klasse, Ergebnis, Wahl mit Stufe oder deutscher Grund, Grundlage)
    und je Entscheidung aufklappbar die Kandidaten (Stufe, Eintrag, Rang, Gegenwert in USD,
    deutscher Filtertext). Die Kontingente stehen als „Ledger (letzte Beobachtungen)“. Die Vorschau ist nur lesend und beeinflusst den Lauf nicht; Fehler der
    Route erscheinen als Meldung im Abschnitt. Alle Texte
    kommen per `textContent` in die Seite.
- Fehler kommen als JSON `{error: "…"}` mit passendem Status; Details stehen
  nur im Audit.

## Vorschau

Der Server öffnet einen zweiten Listener auf `127.0.0.1`
(Standard Hauptport plus 1; ist der Hauptport 0, wird auch hier ein freier
Port gewählt; mit `--preview-port` überschreibbar) mit eigenem Router ohne
jede API-Route. Beide Listener enden gemeinsam mit dem Server
(SIGINT/SIGTERM, bestehende Frist).

- **Ursprung:** `http://v-<32 hex>.preview.localhost:<port>`. Der
  `Host`-Header muss genau diesem Muster und Port entsprechen (sonst 421),
  das Token muss bekannt sein (sonst 404). Dadurch teilt die Vorschau weder
  Cookies noch Speicher mit der Arbeitsfläche (`kalnor.localhost`).
- **Token:** je Unterhaltung (erster Lauf der Kette) ein wiederverwendetes
  Token, höchstens 4 aktive Vorschauen, Ablauf nach 60 Minuten ohne Zugriff.
- **Routen:** `GET /api/runs/{id}/preview` → `{files: […], scripts, scripts_blocked}` (HTML-Dateien,
  Tiefe bis 3, höchstens 50, `index.html` zuerst), `POST …/preview` mit
  `{file, scripts?}` → `{url, files, scripts}` (vollständige Adresse samt Dateipfad); für `local` wird `scripts_blocked` als Text geliefert und `scripts: true` mit 409 (`reason: "scripts_blocked"`) abgewiesen,
  `POST …/preview/close` beendet die Vorschau. Alle POST laufen durch
  die bestehenden Schutzprüfungen.
- **Quelle:** der Kandidatenstand der Arbeitskopie der Unterhaltung
  (gelesen über `kalnor-worktree`: `Arbeitskopie::lies_datei` und
  `Arbeitskopie::liste_html`); ohne Arbeitskopie der echte Ordner über die
  freien Funktionen `ordner_lies_datei` und `ordner_liste_html`. Der cwd wird
  erneut mit `pruefe_cwd` geprüft. Eigene Datei-Logik mit `std::fs` unter
  dem Arbeitsordner ist aus der Vorschau entfernt; gelesen wird
  ausschließlich deskriptorbasiert ohne Symlink-Ausbrüche.
- **Dateiregeln:** nur GET und HEAD; Pfad einmal dekodiert; kein NUL, kein
  `\`, kein Segment `..`, kein Segment mit führendem Punkt; Ordner →
  `index.html`; nur reguläre Dateien innerhalb der Wurzel (kein Verlassen
  über Symlinks); feste Endungsliste mit festem Content-Type; höchstens
  32 MiB. Header `Service-Worker` → 403. HTML, HTM, SVG und XML werden nur mit
  `Sec-Fetch-Dest: iframe` und gesetztem `Sec-Fetch-Mode` ausgeliefert,
  sonst 403.
- **Header jeder Antwort:** Mit aktivierten Skripten CSP `default-src 'self' 'unsafe-inline'
  'unsafe-eval' data: blob:; connect-src 'self'; form-action 'self';
  base-uri 'self'; object-src 'none'; webrtc 'block'; frame-ancestors 'self'
  http://kalnor.localhost:<hauptport>`, `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: no-referrer`, `Cache-Control: no-store`,
  `Cross-Origin-Resource-Policy: same-origin`, `X-DNS-Prefetch-Control: off`
  und eine `Permissions-Policy`, die Kamera, Mikrofon, Standort, USB, Serial,
  Bluetooth, HID, Zahlung, Bildschirmaufnahme und Zwischenablage-Lesen
  sperrt. Ohne Skriptfreigabe: `default-src 'self' data: blob:;
  script-src 'none'; style-src 'self' 'unsafe-inline'`, die übrigen
  Direktiven bleiben gleich. Keine Cookies, keine CORS-Header.
- **Hauptserver:** CSP bekommt `frame-src
  http://*.preview.localhost:<vorschau_port>`; alle Antworten tragen
  `Cross-Origin-Resource-Policy: same-origin`. Der Rahmen steht statisch in
  `index.html` und das JS navigiert ihn nach Musterprüfung mit
  `rahmen.contentWindow.location.replace(url)`.
- **Audit:** Start und Schließen einer Vorschau mit `run_id` und gekürztem
  Dateinamen und `scripts` (ja/nein), nie mit Inhalten. Abweisungen des Vorschau-Listeners werden wie
  401/421 auf höchstens 60 Zeilen je Minute gedrosselt.

### Sicherheitsmodell und Restrisiko

Die Vorschau läuft auf einem getrennten, eingesperrten Ursprung und wird in
einem sandboxed `iframe` der Arbeitsfläche angezeigt. Abfluss über
Netzanfragen, Formulare, Navigation, Popups und Top-Navigation ist gesperrt;
Service-Worker sind ausgeschlossen. Skripte sind standardmäßig aus
(`script-src 'none'`); Inline-Styles bleiben erlaubt. Die ausdrückliche Wahl
`scripts: true` gilt je Unterhaltung und aktiviert die bisherige CSP.
Chrome 157 setzt `webrtc 'block'` nicht durch: Die Konsole meldet die
Direktive als unbekannt und ICE lieferte Kandidaten. Mit erlaubten Skripten
kann eine erzeugte Seite Projektdateien lesen und ins Netz senden. Deshalb
ist Skriptfreigabe für `local` gesperrt. Maßgeblich ist das Backend
des ersten Laufs; gespeicherte Freigaben werden ignoriert und die CSP bleibt
bei `script-src 'none'`. Bei den anderen Klassen ist
sie eine bewusste Wahl. Die Vorschau bleibt eine eingeschränkte Ansicht,
keine vollständige Isolation.


Das Kind läuft weiter, wenn die Seite geschlossen wird; der Server sammelt
den Kindprozess ein (kein Zombie).

## Browser (Composer-Chip und Reiter)

Läufe können einen Browser bedienen: die MCP-Server `playwrightIsolated` (eigener, leerer Browser;
Einstufung `provides_untrusted`, `can_send`) und `playwright` (Profil mit Anmeldungen; `provides_private`,
`provides_untrusted`, `can_send`) aus der Registry. Der Chip „Browser“ im Composer (neben „Zugriff“) ist nur
eine Sicht auf die MCP-Auswahl des Dialogs „Neuer Lauf“, keine zweite Logik: er setzt die Haken dort, den
Body baut weiter allein `werkzeugBody` (`mcp`, `mcp_write`), geprüft wird er von `POST /api/runs` wie jede
MCP-Auswahl.

- **Werte:** „aus“ (Vorgabe), „eigener Browser“ (`mcp` und `mcp_write` = `playwrightIsolated`), „mit deinen
  Anmeldungen“ (= `playwright`). `mcp_write` gehört dazu, weil die Werkzeuge zum Öffnen und Bedienen
  (`browser_navigate`, `browser_click`, `browser_type` …) `readOnlyHint: false` haben und der Katalog ohne
  `mcp_write` nur lesende anbietet (Befund am echten Server: ohne `mcp_write` blieb nur `browser_snapshot`,
  das Modell konnte keine Seite öffnen). Jeder schreibende Schritt wartet auf die Freigabe des Menschen
  (`approval_requested`, Arbeitsfläche oder `kalnor approve`).
- **Bestätigung:** Bei „mit deinen Anmeldungen“ erscheint vor dem Senden eine Zeile im Composer (kein
  Browser-Dialog): „Der Lauf kann deine angemeldeten Konten im Browser benutzen und Daten senden. Nur für
  diesen Auftrag?“ mit „Ja, nur dieses Mal“ und „Abbrechen“. Nach dem Senden springt der Chip auf „aus“
  zurück. Die Bestätigung ersetzt die Trifecta-Regel nicht: die Oberfläche sperrt die Option vorab mit
  dem Grund, wenn die Einstufungen der gewählten Server zusammen private Daten, fremden Inhalt und einen
  Abflussweg ergeben, und der Kern lehnt es ohnehin ab (auch mit `allow_risk`, das gilt nur für nicht
  eingestufte Server). **Mit der heutigen Einstufung von `playwright` ist „mit deinen Anmeldungen“ damit immer
  gesperrt**; die Bestätigungszeile greift erst, wenn der Server anders eingestuft wird.
- **Sperren mit Grund** (Chip abgedimmt, Popover nennt den Satz, jede Option außer „aus“ gesperrt): Backend
  ohne MCP; Zugriff „Kein Zugriff“ (heißt keine Werkzeuge, CLI und Server lehnen `mcp` dort ab) und „Lesen“
  (`mcp_write` braucht `write` oder `exec`); Katalog nicht erreichbar oder noch nicht geladen; Server fehlt in der
  Registry; Server nicht eingestuft (nur über „Weitere Optionen“ mit Bestätigung); Klasse `external` mit
  privatem Server; Trifecta. Ein Wechsel von Zugriff oder Backend setzt einen dort gesperrten Browser zurück.
  Gespräche ohne Projekt („Allgemein“, fest „Kein Zugriff“) bekommen keinen dieser Browser; die einzige Ausnahme ist
  die Recherche (nächster Abschnitt, Einstellung, Standard aus). „none heißt keine Werkzeuge“ gilt für alle anderen
  Server und Fälle unverändert (`docs/arbeitskopie-spec.md`, Zugriffsstufen).
### Recherche ohne Projekt

Auf Wunsch vom Nutzer darf ein Gespräch ohne Projekt („Allgemein“, Zugriff fest „Kein Zugriff“) den eigenen, leeren
Browser (`playwrightIsolated`) zum Lesen und Navigieren benutzen, ohne Freigabe je Schritt. **Standard aus.**

- **Einstellung** `recherche_ohne_projekt` (Boolean) in `web.v1.json`, umschaltbar unter Einstellungen, „Bedienung“:
  „Recherche im Browser in Gesprächen ohne Projekt erlauben. Erlaubt in Gesprächen ohne Projekt den eigenen, leeren
  Browser zum Lesen und Navigieren, ohne Freigabe je Schritt. Keine Anmeldungen, keine Eingaben in Formulare.“
- **Chip:** Im Allgemein-Gespräch bietet „Browser“ nur „Aus“ und „Recherche im eigenen Browser“ (Anzeige „Browser:
  Recherche“). Ist die Einstellung aus (oder das Backend nicht claude/codex), ist der Chip gesperrt, mit Grund und
  Verweis auf „Einstellungen, Bedienung“. Anhänge im Composer sperren die Option („Mit Anhängen nicht möglich“) und
  blockieren das Senden mit klarer Meldung. Nach dem Senden springt der Chip auf „Aus“; Folgeaufträge erbt der Server.
- **Body:** `POST /api/runs` mit `research_browser: true` (ohne `cwd`, `access: "none"`). Abgelehnt: Einstellung aus
  (403 „… ausgeschaltet“, nichts gestartet, kein Gesprächsordner), mit `cwd` (400), Backend ohne Gateway (nur claude und
  codex), zusammen mit `mcp`/`mcp_write`/`skills` (400), mit `attachments` (400 „Anhänge und Recherche …“). Der Server
  startet `kalnor run --access none --research-browser`; der Lauf-Kopf (`run_started`) trägt `mcp:
  ["playwrightIsolated"]` bei Zugriff none (nur so entsteht diese Kombination). Audit-Zugriff `none+research`.
- **Folgeaufträge** (`POST /api/runs/{id}/follow-up`, Feld `research_browser` optional): Die Recherche wird vom Vorlauf
  geerbt, solange die Einstellung an ist (sonst kein Browser). `false` schaltet sie ab. `true` geht nur, wenn der Vorlauf
  sie hatte; mitten in einem Gespräch lässt sie sich nie einschalten (400), weil der Verlauf Anhänge oder anderes
  Privates enthalten könnte. Anhänge im Folgeauftrag einer Recherche: 400.
- **Kern** (`crates/kalnor/src/recherche.rs`, `werkzeugsatz.rs`): `--research-browser` gilt nur mit `--access none`, nur
  claude und codex, nicht mit `--mcp`, `--mcp-write`, `--mcp-allow-risk`, `--skills`. Der Server muss in
  `catalog.v1.json` eingestuft sein und darf kein `provides_private` haben. Der Broker bietet nur
  `browser_navigate`, `_navigate_back`, `_snapshot`, `_take_screenshot`, `_wait_for`, `_tabs`, `_close` an, ohne Freigabe je
  Schritt; jeder Aufruf wird zusätzlich hart geprüft: nur diese Werkzeuge, nur die gelisteten Argumente (kein `filename`
  bei Snapshot und Bildschirmfoto), `browser_tabs` nur `list` und `select`, `browser_wait_for` höchstens 30 s,
  `browser_navigate` nur `http://` und `https://` ohne Zugangsdaten, nicht auf Loopback-, private, Link-Local- oder
  einteilige und lokale Namen (Namen werden aufgelöst und geprüft). Kein click, type, fill, press_key, evaluate, run_code,
  file_upload, drag, select_option, handle_dialog. Kein Dateizugriff, keine Skills, kein anderer Server.
- **Abfluss (Bewertung):** `browser_navigate` ist ein GET auf eine vom Modell gewählte Adresse; Pfad und Query sind ein
  Sendeweg. Im Modus kennt das Modell nur den Auftrag (und frühere Beiträge desselben Gesprächs) sowie Seiteninhalte, nie
  private Dateien oder Anhänge; darum sind Anhänge gesperrt und ein Einschalten mitten im Gespräch nicht möglich. Rest:
  Eine Webseite könnte das Modell anweisen, Teile des Auftrags in eine Adresse zu packen (Prompt Injection); begrenzt auf
  das, was der Nutzer im Gespräch selbst geschrieben hat. Die Adressprüfung ist Best-Effort: Umleitungen einer öffentlichen
  Seite auf interne Adressen und DNS-Rebinding fängt sie nicht ab (der Browser läuft ohne eigene Netzsperre).

- **Verlauf:** Werkzeugaufrufe der beiden Server stehen als lesbare Zeilen in der Faltzeile („Öffnet
  example.com“, „Klickt „Anmelden“ “, „Tippt in „Suchfeld“ “ ohne den getippten Text, „Liest die Seite“, „Macht
  ein Bildschirmfoto“); die Zusammenfassung nennt „n Werkzeugaufrufe (m im Browser)“. Rohdaten bleiben aufklappbar.
- **Reiter „Browser“** im Arbeitsbereich (Adresse `#/lauf/<id>/browser`, nur sichtbar, wenn es Schritte gibt):
  Liste der Browser-Schritte aller Läufe des Gesprächs mit Zeit, Schritt, Adresse, Ausgang und dem Hinweis
  „mit Anmeldungen“. **Bildschirmfotos** (nur Läufe mit claude oder codex; der Gateway reicht Bilder aus
  MCP-Ergebnissen an das Modell durch und legt sie ab, `docs/werkzeugkatalog-spec.md`, „Bilder in
  Werkzeugergebnissen“): oben das letzte Bild des Gesprächs, je Schritt mit Bild ein Vorschaubild (Link auf
  das Bild in neuem Tab). Die Verweise stehen im Ledger (`tool_result.images`, contract 0.23.0), die Seite baut
  daraus `<img src="/api/runs/<id>/bilder/<n>">` per DOM; `img-src 'self'` reicht, `data:`-URLs gibt es nicht,
  die CSP ist unverändert. Läufe mit deepseek, kimi oder local zeigen keine Bilder (Platzhaltertext im
  Ergebnis).
- **`GET /api/runs/{id}/bilder/{n}`:** nur angemeldet (Middleware wie alle Routen). `id` muss eine gültige Lauf-ID
  sein (sonst 400), `n` nur Ziffern ohne führende Null von 1 bis 20 (sonst 404); der Pfad entsteht allein
  daraus (`<Datenordner>/bilder/<id>/<n>.<png|jpg|webp>`), nie aus einem Pfadstück der Anfrage. Die Datei wird mit
  `O_NOFOLLOW` geöffnet (Symlink = 404), muss eine reguläre Datei bis 5 MiB sein, und ihr Inhalt (nicht der Name)
  muss PNG, JPEG oder WebP sein; der `Content-Type` folgt dem Inhalt. Antwort mit `X-Content-Type-Options:
  nosniff`, der CSP der Seite und `Cache-Control: no-store`; fehlendes oder unbrauchbares Bild: 404.
- **Desktop-Sitzung (Reiter „Desktop“):** `POST /api/runs` nimmt `desktop_session {app_id, minutes}` an (Dauer 1 bis
  60, App-ID `[A-Za-z0-9._-]`; nur claude/codex, nur mit `mcp` und `mcp_write` je mit `desktop`; sonst 400, unbekannte
  Unterfelder ebenfalls) und reicht sie als `--desktop-session`/`--desktop-minutes` an `kalnor run`; Folgeaufträge
  erben sie nie. `GET /api/runs/{id}/desktop` liefert `{active, app, remaining_s, stopped}` aus der Sitzungsdatei im
  Lauf-Ordner des Brokers (ohne Sitzung `{active: false}`); `POST /api/runs/{id}/desktop/stop` legt die Stopp-Datei an
  (0600, `O_NOFOLLOW`) und bricht den Lauf ab (ohne Sitzung 404). `GET /api/settings/desktop` nennt zusätzlich
  `minutes` (aus `zeitlimit_s`). Frontend: Reiter mit Schrittliste aus dem Ledger (nur Text), Restzeit, Knopf „Stopp“;
  Tests `desktop_reiter_*`, `desktop_stand_*`, `tests/js/desktop_chip.js`. Siehe `docs/desktop-bedienen.md`.
- **Protokoll:** Der Playwright-MCP antwortet auf `initialize` mit `2025-11-25`; der MCP-Client nimmt diese Version
  seit dieser Änderung an (vorher „Protokollversion nicht unterstützt“, der Server war nicht startbar).
- Tests: `tests/js/browser_chip.js` (Logik in Node), `browser_chip_*`,
  `browser_ueber_den_web_body_folgt_den_regeln_des_kerns` und `bildroute_liefert_nur_angemeldet_und_nur_gueltige_nummern`
  in `tests/web.rs`.

## Wissen lesen (Stufe A)

Nur lesend; es wird nichts geschrieben und nichts an ein Backend geschickt. Wurzel ist das
Registry-Repo (`KatalogPfade`, Eintrag `registry` in `catalog.v1.json`). Ohne Registry liefert
`GET /api/knowledge` `{configured: false, message: "Registry nicht eingerichtet"}`, Notiz und
Suche antworten 409 mit derselben Meldung.

- `GET /api/knowledge` – `{configured, notes[], denied[], denied_text}`. Je Notiz: `id`
  (`<scope>/<pfad>.md`, nur intern, die Oberfläche zeigt sie nie), `name` (Dateiname ohne
  `.md`, für `[[Wiki-Links]]`), `title`, `state` (`entwurf` | `bestaetigt`), `visibility`
  (`privat` | `firma` | `oeffentlich`, aus dem Scope-Ordner), `project` und `project_set`,
  `updated`, `outdated` (`stale_after` überschritten), `conflict` (Block `> KONFLIKT`), `kind`
  (`aktuell` | `archiv` | `tagesnotiz`), `readonly` (alles außer `aktuell`), `too_large`.
- `GET /api/knowledge/note?id=…` – wie oben plus `text` (ohne Kopfdaten), `tags`, `sha256`
  (der ganzen Datei, Grundlage für Stufe B). 400 bei ungültiger Kennung, 403 ohne Freigabe des
  Scopes, 404 bei fehlender Datei oder Symlink, 413 über 1 MiB.
- `GET /api/knowledge/search?q=…` – Teilstring ohne Index über Titel, Schlagworte und Text; alle
  Wörter (höchstens 8) müssen vorkommen, Treffer der ganzen Wortfolge stehen zuerst.
  `in_title[]` (Titel oder Schlagwort trifft), `in_text[]` (nur der Text trifft), je höchstens
  50, mit `snippet` (Zeile des ersten Treffers, höchstens 180 Zeichen, `[[`/`]]` entfernt,
  durch `kalnor_geheimnis::filtern` geschickt) und `terms` zum Markieren. Anfrage 1 bis 200
  Zeichen ohne Steuerzeichen, sonst 400.

Grenzen: nur `.md` unter `public/`, `work/`, `private/`; keine Symlinks (weder Datei noch
Ordner, sie werden übersprungen bzw. abgelehnt), keine Punktdateien, nie `secrets/`, `_meta/`,
`ai/`, keine Verwaltungsdateien auf Scope-Ebene (`INDEX.md`, `README.md`, `CLAUDE.md`,
`log.md`, `pflege-log.md`). Kennung: höchstens 512 Zeichen und 11 Teile, kein leerer Teil, kein
`.`/`..`, kein `\\`, `:` oder Steuerzeichen; jeder Pfadteil wird einzeln mit `lstat` geprüft, die
Datei mit `O_NOFOLLOW` gelesen. Höchstens 5000 Notizen, 1 MiB je Notiz (größere werden gelistet,
aber nicht gelesen), 32 MiB Text je Suche. `archiv/` und `daily/` sind „nur lesbar, nicht
aktuell“. Freigabe je Scope aus `~/.config/aios/sources.json` (`read: true` und `root`); fehlt
die Datei, gilt die Registry-Wurzel für alle drei Scopes, ist sie ungültig, ist nichts frei.

Ableitungen: Zustand = `verified` (fehlt es: `status: draft` ist Entwurf, sonst bestätigt =
handkuratiert). Projekt: gesetztes Feld `projekt` (`project_set: true`), sonst das erste
Schlagwort, das ein bekanntes Projekt ist (Feld `projekt`, erstes Schlagwort einer Notiz vom
Typ `projekt`, Ordner unter `projekte/<x>/` und `claude-memory/projects/<x>`), sonst diese
Ablage, sonst „Allgemein“.

Client: Icon „Wissen“ in der Icon-Leiste (ohne Zähler, `#/wissen` bzw. Reiter `…/wissen` im
Lauf) und Reiter „Wissen“ im Arbeitsbereich mit Zurück, Vor und Brotkrume. Übersicht nach
Projekt (einklappbar, „Allgemein“ zuletzt, „Tagesnotizen und Archiv“ als eigene nur lesbare
Gruppe), Filterfeld „Titel und Text“ (250 ms entprellt, Gruppen „Im Titel“ und „Im Text“ mit
markiertem Fundsatz). Notizansicht mit Metazeile, Markdown über `mdBauen`, `[[Wiki-Links]]`
als Schaltflächen auf die Notiz, KONFLIKT-Blöcke als Widerspruch-Block. Es gibt keine
Strg+K-Palette; die Notizsuche läuft nur über das Filterfeld. Schreiben: siehe Stufe B.
Tests: `wissen_*` in `tests/web.rs`.

## Wissen schreiben (Stufe B)

Handlungen vom Nutzer am Wissen: Korrigieren, Festhalten, Bestätigen, Widerspruch klären,
Zuordnung („gehört zu“), Verwerfen, Rückgängig, Durchsicht. Alle POST-Routen laufen durch den
üblichen Schutz (Cookie, `X-Kalnor`, Origin), haben `deny_unknown_fields` und nehmen genau
**eine** Notiz je Aufruf (nie Listen); der Körper darf bis 1,5 MiB groß sein. Die Audit-Zeile
nennt nur Aktion, Ergebnis und Fehlercode, nie Pfade oder Texte.

**Schreibweg** (`web/wissen/pflege.rs`, ein Prozess-Mutex): Vorprüfung, Pruefsumme, Geheimnisprüfung,
atomares Schreiben, `<scope>/pflege-log.md`, INDEX, Commit. Nichts wird gepusht; Veröffentlichen
bleibt wie bisher `git push` durch Nutzer (README des Wissens-Repos, „Sync zwischen Maschinen“);
ein Server-Push ist nicht vorgesehen.

- Vorprüfung: Der Scope muss in `~/.config/aios/sources.json` `write: true` haben (ohne Datei
  gilt die Registry-Wurzel); die Wurzel muss ein eigenes Git-Repo sein, auf **`main`** stehen,
  keinen Merge/Rebase/Cherry-pick/Revert und kein `index.lock` haben, und die betroffenen Dateien
  (Notiz, `pflege-log.md`, bei Neuanlage/Verwerfen die INDEX-Dateien) dürfen keine offenen
  Änderungen haben. Sonst `423` mit Code `repo_branch`, `repo_dirty`, `repo_busy` oder
  `repo_missing` und Text wie „Das Wissens-Repo ist gerade auf Zweig „X“ … Bitte später erneut.“
  Fremde offene Änderungen an anderen Dateien stören nicht und werden nie mitcommittet
  (`git commit -- <Pfade>`).
- Pruefsumme: jede Änderung trägt das `sha256` der gelesenen Fassung; passt es nicht mehr, `409`
  mit `code: "changed"` und `current {sha256, text, updated}`; nichts wird überschrieben.
- Geheimnisse: Text, Titel und Herkunft laufen durch `kalnor_geheimnis::filtern`; ändert der
  Filter etwas, `422` (`code: "secret"`) ohne den Wert zu nennen.
- Kopfdaten: zeilentreu (`web/wissen/kopf.rs`); unbekannte Felder, Listen, BOM und Zeilenende bleiben
  byteidentisch, nur `updated`, `verified`, `status`, `projekt` werden gesetzt. Die Schemaregeln aus
  `fmlib.py` (Pflichtfelder, type, status, Datum) sind nachgebildet, weil `fmlib.parse` verlustbehaftet
  ist; geprüft wird beim Anlegen. INDEX erzeugt weiter `generate_index.py` (`python3 -I -X utf8`, leere
  Umgebung); fehlt das Skript oder scheitert es, kommt eine Warnung in `warnings`, kein Abbruch.
- Protokoll: eine Zeile `Datum | Pfad im Scope | Was | Warum` (append-only, `|` und Zeilenumbrüche
  ersetzt). Das Root-`log.md` bleibt unberührt.
- Commit je Handlung: `docs(wissen): <verb> <dateiname-ascii>` mit Trailer
  `Kalnor-Werkbuch: Handlung durch Nutzer`; `git add` und `git commit` einzeln, ohne Shell. Schlägt
  ein Schritt fehl, werden Notiz, Protokoll und INDEX aus dem Schnappschuss wiederhergestellt.
- Bestätigen setzt `verified: true` (und `status: draft` → `active`) und trägt die Prüfsumme der
  bestätigten Fassung samt Datum in `<Datenordner>/wissen/bestaetigt.v1.json` ein (0600). Das GET der
  Notiz liefert `confirmed_on`, `confirmed_known`, `changed_since_confirmation`. Eigene Korrekturen einer
  Fassung ohne fremde Änderung bleiben bestätigt (Vermerk wird mitgeführt); sonst entfällt `verified`.
  Bei offenem Widerspruch lehnt der Server das Bestätigen ab (400).
- Verwerfen archiviert nach `<scope>/archiv/<datei>.md` (`status: deprecated`), nichts wird gelöscht.

Routen: `POST /api/knowledge/save {id, sha256, text}`, `/confirm {id, sha256, review?}`,
`/discard {id, sha256, review?}`, `/resolve {id, sha256, block, choice: "a"|"b"|"neu", text?}`,
`/project {id, sha256, project}` (setzt oder entfernt das Feld `projekt`),
`/create {title, text, visibility: "privat"|"firma"|"oeffentlich", project?, confirm?, expanded?, origin?}`
(Ablage `<scope>/inbox/<slug>.md`, `type: inbox`, `status: draft`/`active`; breitere Sichtbarkeit als
privat braucht `expanded: true`) und `/undo {commit}`. Antworten: `{ok, id, sha256, commit, warnings}`.
`GET /api/knowledge/note` liefert zusätzlich `writable` und `conflicts[] {date, a, b, lines}`.

**Rückgängig** (`/undo`): nur für Commits mit dem Trailer, nur wenn sie Vorfahr von `HEAD` sind, die
Vorprüfung besteht und seither kein Commit die Notizdatei angefasst hat (sonst `409`, „Rückgängig nicht
möglich …“). Technik: `git revert --no-commit`, dann Protokoll auf den Stand von `HEAD` plus eine neue
Zeile (append-only), INDEX neu, eigener Commit; Kollisionen sind nur in Protokoll/INDEX erlaubt. Der
Bestätigungsvermerk wird aus einem Speicher der letzten 20 Handlungen im Prozess wiederhergestellt (nach
Neustart entfällt ein Vermerk, dessen Prüfsumme nicht passt).

**Durchsicht** (`web/wissen/durchsicht.rs`): `GET /api/knowledge/review?project=` liefert die
Warteschlange (`items[] {id, why, reasons, hints}`, `counts`, `portion`, `done_today`, `line`).
Reihenfolge: Widerspruch, seit Bestätigung geändert, Prüfdatum überschritten, Entwurf; darin älteste
zuerst. Prüfhinweise bilden `wartung.py` nach (`stale_after`, tote `[[Verweise]]` mit demselben Muster und
Stammvergleich, offene KONFLIKT-Blöcke, Schemaverstöße). Dringendes (Widerspruch, geändert) kommt immer,
der Bestand begrenzt die Portion (10, 25 oder alle; Vorgabe 10). `POST /review/settings {portion}`
speichert sie, `POST /later {id, undo?, review?}` stellt 30 Tage zurück. Stand in
`<Datenordner>/wissen/durchsicht.v1.json` (Portion, „Später bis“, heute Durchgesehenes). `line` speist die
Zeile „Wissen“ im Arbeitsstand (entfällt bei 0; Bestand = Portion minus heute Erledigtes).

Client: Notizkopf mit Bestätigen / Bearbeiten / Verwerfen / „…“ › Gehört zu ändern (erste Schaltfläche =
nächster Schritt, „Zum Widerspruch“ bei Widerspruch). Editor: Markdown ohne Kopfdaten, Strg+S speichert,
Esc verwirft nie (erstes Esc meldet „liegt bereit“, Text in `localStorage`, Reiter „Wissen · ungespeichert“),
Konfliktleiste mit „Vergleichen“ (LCS-Zeilenvergleich) und „Meine Änderung verwerfen“. Widerspruch: A gilt,
B gilt, Neu formulieren. Festhalten: Formular mit „Festhalten“ und „Festhalten und bestätigen“ (aus
Markierleiste, Knopf an der letzten Antwort oder frei); breitere Sichtbarkeit zeigt die Zweitzeile
„Erweitern · Abbrechen“. Durchsicht: Ansicht `#/durchsicht[/<projekt>]` mit Protokoll, „Warum jetzt“,
Bestätigen / Bearbeiten / Später / Verwerfen, Portion 10/25/alle. Rückgängig: Hinweiszeile 10 s, danach
Strg+Z über die letzten fünf Handlungen. Nicht umgesetzt: Mehrfachauswahl für Später/Verwerfen,
„Im Gespräch Bescheid geben“, „Prüfen lassen“, „Meine Änderung darauf anwenden“, Ähnlich-Hinweis.
Tests: `wissen_*` in `tests/web.rs` (Fake-Repos mit `git init` im Test-HOME).

## Terminal (Reiter „Terminal“)

Eine interaktive Shell für dich selbst im Arbeitsbereich (neben Änderungen, Vorschau, Ergebnisse), wie das
eingebaute Terminal der Codex- und Claude-Apps. **Das ist Codeausführung als du: die Shell läuft nicht in der
Sandbox und nicht in der bwrap-Hülle der Läufe, sondern mit deinen Rechten.** Deshalb gilt:

- **Standard aus.** Schalter „Terminal in der App erlauben“ in Einstellungen, Bedienung. Er steht serverseitig
  in `web.v1.json` im `KALNOR_CONFIG` (`"terminal_enabled": true`; dieselbe Datei wie `general_dir`, andere
  Felder bleiben beim Schreiben erhalten; Datei 0600, atomar über eine Nachbardatei). Ändern geht nur per
  `POST /api/terminal/settings` (`{"enabled": bool}`, X-Kalnor und Origin wie jeder POST), Audit
  `terminal_setting`; `GET /api/terminal/settings` liefert `{"enabled": bool}`. Fehlt die Datei oder ist sie
  unlesbar oder ungültig, gilt „aus“.
- **Der Server erzwingt den Schalter.** Ist er aus, antwortet `GET /api/terminal` mit 403 (Audit `rejected`);
  der Reiter wird dann auch im Client nicht gezeigt. Der Schalter wird bei jeder Verbindung und jede Sekunde in
  laufenden Verbindungen neu gelesen: Ausschalten beendet offene Terminals.
- **WebSocket `GET /api/terminal[?run=<id>&cols=&rows=]`:** zusätzlich zu Host (421) und Sitzungscookie (401,
  beides in der Middleware wie bei allen Routen) muss der `Origin` exakt `http://kalnor.localhost:<port>` sein
  (sonst 403; ein Handshake ohne Origin ebenfalls). Kein Token in der URL. Nachrichten höchstens 64 KiB,
  aufgestaute Eingabe höchstens 1 MiB.
- **Grenzen:** höchstens 4 Terminals gleichzeitig (429 darüber). Eine Verbindung endet bei Abmelden, Ablauf der
  Sitzung, Ausschalten des Schalters, Ende der Shell (nach 0,3 s Nachlauf für Restausgabe), Schließen der Seite
  und beim Ende des Servers; dann bekommt die ganze Prozessgruppe TERM, nach 0,3 s KILL, dazu fallen
  Nachkommen, die mit `setsid` ausgetreten sind, über die Marke `KALNOR_HILFSPROZESS` (wie bei den
  Hilfsprozessen, `hilfsprozess.rs`). Die Ausgabe wird in Stücken zu höchstens 16 KiB mit mindestens 4 ms
  Abstand gesendet (Drossel, rund 250 Stück je Sekunde); der Client gibt Backpressure über den Socket.
- **Kein Inhalt im Protokoll.** Das Audit hält nur `terminal_open` (Ordner), `terminal_close` und abgewiesene
  Verbindungen fest, nie Eingabe oder Ausgabe.
- **Shell und Umgebung:** `$SHELL` (wenn absoluter Pfad auf eine Datei), sonst `/bin/sh`; Start im Arbeitsordner
  des Gesprächs (`run` aus dem Ledger), bei „Allgemein“, unbekanntem oder fehlendem Ordner `$HOME`. Die
  Umgebung ist die des Dienstes **ohne** alle Variablen, die der Geheimnisfilter als Schlüssel kennt
  (`DEEPSEEK_API_KEY`, `KIMI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, alles auf `_API_KEY`, `_TOKEN`,
  `_SECRET`, `_PASSWORD`, `_PASSWD`; `kalnor_geheimnis::geheimer_name`), dazu `TERM=xterm-256color` und
  `COLORTERM=truecolor`. Grenze: Schlüssel, die du in der Shell selbst setzt oder aus Dateien liest, bleiben
  dir; das ist deine Shell.
- **PTY ohne `unsafe`:** `rustix::pty` (openpt, grantpt, unlockpt, ptsname) und `rustix::termios`
  (Fenstergröße), Start über `setsid -c <shell>` (util-linux, muss im `PATH` des Dienstes liegen), das den
  Slave zum Steuerterminal einer neuen Sitzung macht; `Command::pre_exec` wäre `unsafe` und das Workspace-Lint
  verbietet das. `portable-pty` wurde nicht genommen: es bringt mehrere Zusatzpakete und `unsafe`-Code mit
  für etwas, das `rustix` (schon Abhängigkeit) und `setsid` abdecken.
- **Protokoll:** Binärrahmen des Clients sind Eingabe, des Servers Ausgabe; Textrahmen des Clients sind
  `{"resize":[spalten,zeilen]}` (1 bis 500 mal 1 bis 300).
- **Client:** `terminal.js` (eigener Modul, erst beim ersten Öffnen per `import()` geladen) und xterm.js 6.0.0
  mit `addon-fit`, eingebettet per `include_bytes!` und ausgeliefert unter `GET /terminal/<name>`
  (`terminal.js`, `xterm.mjs`, `addon-fit.mjs`, `xterm.css`, `LICENSE`; nur mit Sitzung, andere Namen 404, kein
  Dateisystemzugriff). Quelle, Prüfsumme und Patch: `crates/kalnor/src/web/vendor/xterm/README.md`,
  Lizenz MIT (`docs/lizenzen.md`). **Die CSP bleibt unverändert** (`connect-src 'self'` genügt für `ws://` auf
  demselben Host in Chromium; `style-src 'self'`, kein `unsafe-inline`): xterm.js setzt `<style>`-Elemente und
  ein `style`-Attribut, beides blockiert die CSP; ein lokaler Patch ersetzt sie durch Constructable
  Stylesheets und CSSOM. Ein Strukturtest hält fest, dass kein `<style>`-Element und kein
  `setAttribute("style"` im Bundle verbleibt und die CSP-Zeichenkette gleich ist. `terminal.js` folgt den
  Strukturregeln des Client-Codes (kein `innerHTML` usw.); xterm.mjs ist als Fremdcode ausgenommen.
- **Oberfläche:** Reiter nur in der Laufansicht (`#/lauf/<id>/terminal`), ein Terminal je Gespräch; ein
  Wechsel des Gesprächs oder das Verlassen der Ansicht beendet es. „Neu starten“ erscheint nach dem Ende.
- **Kopieren & Tastenkürzel:** `Strg+Umschalt+C` (behält die Markierung), smartes `Strg+C`/`Cmd+C` (kopiert
  bei aktiver Markierung und hebt sie auf; ohne Markierung wird weiterhin `SIGINT`/`\x03` an die Shell
  gesendet), `Strg+Einfg` sowie das native `copy`-Event (Clipboard-API mit CSP-konformem Fallback ohne
  `createElement`/`setAttribute`). `#t-status` bleibt einzeilig (`white-space: nowrap`) und meldet kurz
  „Kopiert“ bzw. „Copied“.

## Verwaltung: Gespräche und Projekte (P2a)

Der Mensch verwaltet **Gespräche in Projekten**. Ein Gespräch ist der Eintrag der Liste: der
Wurzellauf einer Folgekette (Schlüssel = dessen `run_id`) samt Schrittläufen von Ketten. Zwei kleine
JSON-Dateien tragen die Verwaltung; **das Ledger bleibt unberührt** (append-only, Hash-Kette, kein
neues Ereignis, kein Contract-Wechsel; die Metadaten sind weder Fakten über einen Lauf noch Teil seines
Beweiswerts, und ein neues Ereignis je Umbenennen würde den Strom mit Bedienvorgängen füllen).

| Datei | Ort | Inhalt |
|---|---|---|
| `gespraeche.v1.json` | Datenordner (`KALNOR_DATA`) | Metadaten je Gespräch: `title`, `pinned`, `unread`, `read_at`, `archived_at` (`archived_by: "auto"`), `trashed_at`, `purged_at`, `project`; dazu `baseline` und `settings` (`auto_archive_days`, `trash_days`) |
| `projects.v1.json` | Konfigurationsordner (`KALNOR_CONFIG`, ohne ihn der Datenordner) | Projekte in Anzeigereihenfolge: `id` (`p_` + 10 Hex), `name`, `icon`, `folder` (optional) |

Begründung der Orte: Metadaten sind Zustand und Verlauf (ändern sich bei jedem Klick, gehören zum
Datenordner und zur Maschine); Projekte sind bewusst gepflegte Angaben wie die übrigen `*.v1.json`
im Konfigurationsordner. Beide Dateien schreibt nur der Server: atomar (Tempdatei, fsync, `rename`),
0600, unter einer Sperre je Prozess. Eine vorhandene, aber ungültige Datei wird **nie überschrieben**:
Lesen liefert 500 mit festem Text, Schreiben bricht ab. Fehlt `gespraeche.v1.json`, entsteht sie beim
ersten Abruf mit `baseline = jetzt`.

**Zuordnung zu Projekten.** Automatisch über den Ordner: der Client vergleicht `cwd_display` des
Wurzellaufs mit `folder_display` der Projekte (längster Präfix an Ordnergrenzen gewinnt); es verlässt
nie ein absoluter Pfad die Server-Antwort außer `folder` der Projekte. Manuell überschreibt
`project` (Projekt-ID; `none` = ausdrücklich ohne Projekt; `null` nimmt zurück). Ordner ohne
Projekt erscheinen weiter als Gruppe (letzter Ordnerteil) mit der Aktion „Als Projekt anlegen“.
„Allgemein“-Gespräche (Ordner mit Markierung) haben nie eine Automatik, lassen sich aber zuordnen.
Ein Projekt löschen entfernt nur den Registry-Eintrag und die manuellen Zuordnungen auf ihn; die
Gespräche fallen auf die Ordner-Ableitung zurück (Rückgängig stellt ID, Position und Zuordnungen
wieder her).

Beim Verschieben in den Papierkorb hält `members` die zugehörigen Lauf-IDs in
`gespraeche.v1.json` fest. Für bestehende Einträge ohne dieses Feld gilt die
Gruppierung zum Zeitpunkt ihrer Ablage. Spätere Folgeaufträge bleiben erhalten.

**Ablage.** `liste` → Archiv (`archived_at`, nur Markierung) → Papierkorb (`trashed_at`) →
endgültig (`purged_at`, Grabstein). Wiederherstellen geht an den früheren Platz (aus dem Papierkorb
zurück ins Archiv bzw. die Liste) und setzt `kept_at`, damit das Auto-Archiv das Gespräch für die
Frist in Ruhe lässt. Laufende Gespräche (ein Lauf nicht terminal) lassen sich weder archivieren noch
löschen (409). Auto-Archiv (Vorgabe 30 Tage ohne Aktivität, `0` = aus, nie angeheftete, nie laufende,
nie vor der Baseline plus Frist) und Papierkorb-Frist (Vorgabe 30 Tage, mindestens 1) laufen beim
ersten Abruf von `GET /api/verwaltung` und danach höchstens stündlich. Auto-Archiv setzt `notice`;
der Client zeigt beim nächsten Laden einmal „n Gespräche automatisch archiviert“ mit „Rückgängig“
und quittiert per `auto-notice/ack`.

**Ungelesen.** Ausdrücklich markiert (`unread`) oder ein Lauf des Gesprächs endete nach `read_at`
und nach `baseline` (ältere Gespräche sind nie ungelesen). Öffnen sowie neue Antworten in einem
geöffneten Gespräch setzen `read_at` (`meta {read: true}`). Laufende Gespräche sind nie ungelesen.

**Endgültig löschen** entfernt ein Gespräch aus dem Papierkorb nach Rückfrage oder automatisch
nach Ablauf der Frist (Vorgabe 30 Tage). Der Vorgang ist nicht umkehrbar. Pro Lauf löscht die
Verwaltung die Rohablage `roh/<run_id>.*`, den ungefilterten Antworttext `roh-text/<run_id>.jsonl`
und die Bilder `bilder/<run_id>/`. Die Antwort zählt Dateien aus beiden Rohablagen in
`removed.raw_files`. Wenn kein Lauf außerhalb des Gesprächs denselben Schlüssel nutzt, entfernt
die Verwaltung auch die Sitzungsdatei `sessions/<session>.json` und die **Arbeitskopie**
`worktrees/<schlüssel>`. Arbeitskopien mit offenen oder ungeklärten Änderungen bleiben erhalten
(`workcopies_kept`). **Nicht entfernt**
werden die Ledger-Ereignisse (Trigger `BEFORE DELETE`, Hash-Kette: Auftragstext, Antworten im Strom,
Kosten bleiben), Anhänge in `anhaenge/` (nicht je Lauf geführt), Ketten-Zustand in `chains/`, die
Sitzungen der Anbieter-CLIs (`claude-sessions`, `codex-sessions`), Projektordner und der
Gesprächsordner unter „Allgemein“ (Dateien des Menschen). Das Gespräch ist danach aus allen Listen
ausgeblendet. Direktaufrufe (`/api/runs/<id>`) und Berichte berücksichtigen es weiter.
Codeblock-Downloads können weiterhin den geschwärzten Text aus dem Ledger liefern.

Bei Fehlern beim Entfernen von Rohdaten, Bildern oder Sitzungsdateien meldet die API HTTP 500.
Das betroffene Gespräch bleibt für einen erneuten Versuch im Papierkorb. Bereits entfernte Dateien
bleiben gelöscht. Fehlende Dateien gelten als bereits entfernt.

**Altbestand.** Ältere Versionen ließen bei der endgültigen Löschung ungefilterte Antworttexte
zurück. Schon der gespeicherte Löschvermerk sperrt den Zugriff auf diese Rohkopien im Web,
auch für Folgeaufträge, Kettenschritte und direkte Downloads. Bei unlesbaren Verwaltungsdaten
bleiben die Rohkopien ebenfalls gesperrt. Der Frist-Durchgang bei `GET /api/verwaltung` entfernt
die Dateien nachträglich. Die Bereinigung erfasst nur
abgeschlossene Läufe, deren letzter bekannter Ereigniszeitpunkt spätestens auf den gespeicherten
Löschzeitpunkt (`purged_at`) fällt. Läufe ohne Zeitangabe bleiben unangetastet.

API (alle POST mit `X-Kalnor`, `Origin` und Cookie wie die übrigen Routen; Fehler mit festem Text):

| Route | Wirkung |
|---|---|
| `GET /api/verwaltung` | `projects` (`id`, `name`, `icon`, `folder`, `folder_display`), `conversations` (Metadaten), `settings`, `baseline`, `now`, `symbols`; stößt den Frist-Durchgang an |
| `POST /api/conversations/{id}/meta` | Felder `title` (1 bis 120 Zeichen, `null` setzt zurück), `pinned`, `unread`, `read`, `project` |
| `POST /api/conversations/{id}/archive` · `restore` · `trash` | Ablage; 409 bei laufenden Läufen bzw. im Papierkorb |
| `POST /api/conversations/{id}/purge` | endgültig; nur aus dem Papierkorb; Antwort `removed` (Zahlen: `raw_files`, `image_dirs`, `session_files`, `workcopies`, `workcopies_kept`) |
| `POST /api/conversations/settings` | `auto_archive_days` (0 bis 3650), `trash_days` (1 bis 3650) |
| `POST /api/conversations/auto-notice/ack` | Hinweis auf Auto-Archiv quittiert |
| `POST /api/projects` | `{name, icon, folder?}`: Symbol nur aus dem Satz (`folder git file message chart terminal wissen shield gauge route flag gear list eye lock clock`), Ordner absolut oder `~/…`, nicht im Daten- oder Konfigurationsordner |
| `POST /api/projects/{id}` | `name`, `icon`, `folder` (`null` entfernt), `move` (`up`, `down`, `first`) |
| `POST /api/projects/{id}/delete` · `restore` | löschen (Antwort mit `project`, `index`, `assigned`) und wiederherstellen |

**Oberfläche.** Kontextmenü je Gespräch („…“-Knopf bei Hover und Fokus, Rechtsklick, Menü-Taste,
`F2` = Umbenennen; auf Touch immer sichtbar): Umbenennen (Eingabe in der Zeile, Enter speichert, Esc
verwirft), Anheften, Als gelesen/ungelesen, Projekt zuordnen (Untermenü mit „Automatisch“, Projekten,
„Allgemein“, „Neues Projekt …“), Archivieren, Löschen (Papierkorb). Dasselbe Menü steht im
Gesprächskopf. Angeheftete stehen oben in einem eigenen Abschnitt. Projektköpfe zeigen Symbol und Namen
und haben ein Menü (Umbenennen, Symbol, Ordner, Neues Gespräch in diesem Projekt, Archiv dieses
Projekts, Nach oben/unten, Löschen). Unter der Liste: „Archiv“, „Papierkorb“, „Neues Projekt“;
Archiv und Papierkorb sind flache Listen mit Kopfzeile (Papierkorb: Frist und was endgültig
entfernt wird; Archiv: Schalter für das Auto-Archiv). Aktionen wirken sofort und zeigen die
Hinweiszeile mit „Rückgängig“ (10 s); nur „Endgültig löschen“ fragt. Das Menü ist ein Popover
(Pfeiltasten, Pos1/Ende, Esc); seine Position setzt `menuePlatzieren` über `--menue-x/-y` (zweite
sanktionierte `.style`-Stelle neben `layoutCssSetzen`, `tests/web.rs`).

Tests: Einheiten in `web/verwaltung.rs` (Fristen mit fester Zeit, Wiederherstellen, defekte Datei),
`tests/verwaltung/mod.rs` (Neustart, Regeln, endgültiges Löschen, Struktur),
`tests/js/liste_projekte.js` (Zuordnung, Pins, Ablage, Ungelesen).

## Grenzen

- Nur Loopback. Zugriff vom Handy über VPN folgt erst nach einem eigenen
  Sicherheitstest (G5.2) und ist hier ausgeschlossen.
- deepseek/kimi sind nur startbar, wenn der Server die Schlüssel
  (`DEEPSEEK_API_KEY` bzw. `KIMI_API_KEY`) in seiner Umgebung hat. Der
  Broker folgt in Phase 1c.
- lokale Modelle (Ollama) sind nur startbar, wenn der Dienst erreichbar ist.
- `axum` und `tokio` stecken ausschließlich im Modul `web` des Binarys; der
  Kern bleibt synchron.

## Arbeitsbereich: Änderungen prüfen (P1d)

Der Reiter „Änderungen“ zeigt Dateiliste mit Zählern (+/−, Plus grün, Minus
blau, immer mit Vorzeichen), Diff je Datei, „Ganze Datei“ (lesend über
`results/file`), für HTML „Vorschau“, Zielordner und Git-Stand. „Übernehmen“
und „Verwerfen“ wirken **sofort**; danach steht die Hinweiszeile (10 s,
Strg+Z) mit „Rückgängig“ (`…/apply/undo`, `…/discard/undo`, Regeln in
`docs/arbeitskopie-spec.md`). Nur bei Konflikten fragt der Dialog vor dem
Überschreiben. Dieselben Knöpfe trägt die Ergebniskarte im Verlauf.
Der Bestätigungsdialog für Verwerfen entfällt. Offen: Teil-Übernahme je Datei.

## Erweiterungen 2026-11-23 (Anhänge, Wissen Stufe C, Agy, Quick-Wins und Gesprächsfluss)

- **MCP-Kontingente (`a088be3`)**: `GET /api/quotas` liefert auch abrufbare Guthaben/Stände für fal und Tripo3D.
- **Bildanhänge & Vision-Prüfung (`3342db7`)**: `POST /api/attachments` und `GET /api/attachments/{id}/file` unterstützen neben Texten/PDFs auch Bilder (PNG, JPEG, WebP, GIF) inkl. Screenshot-Paste im Composer; der Sanitizer re-enkodiert Bilder vor dem Versand und prüft die Modellfähigkeit (`vision: false` sperrt z. B. Modelle ohne Bildunterstützung im UI und Backend).
- **Wissen Stufe C (`a674618`)**: Im Composer und Folge-Composer lassen sich Notizen über `@` anhängen (`notes`, `withheld_notes`). Server-seitige `body_sha256`-Prüfung und `prompt_fuer_modell` stellen sicher, dass zurückgehaltene Notizen (`withheld_notes`) und interne `BlockMeta`-Blöcke bei externen Backends sowie im `research_browser` niemals ans Modell gelangen; ergänzt durch Batch-Pflege in der Ansicht „Wissen“.
- **Backend `agy` (`093619f`) & Parität Stufe 1:** Integration von `Backend::Agy` (`crates/kalnor/src/agy.rs`, Runner mit isoliertem `zbus`-D-Bus-Secret-Proxy in `geheimnis_proxy.rs` und `bwrap`-Sandbox); `--agent` in `POST /api/runs`, `POST /api/runs/{id}/follow-up` und Composer (mit `agy agents`-Vorschlägen), read-only Bildanhänge ab `read` (`vision: Some(true)` für Gemini-/Claude-Modelle), sowie strukturiertes `AgyMapper`- und Verlauf-Rendering für `tool_info`, `subagent_info`, `exit_plan_mode`, `update_steps` und `run_command`.
- **Inline Video/Audio & Feedback-Schleife:** `CSP` erlaubt zusätzlich `media-src 'self'`; `GET /api/runs/{id}/results/file` liefert `.mp4`/`.webm`/`.ogv`/`.mp3`/`.wav`/`.ogg`/`.m4a` inline mit `Accept-Ranges: bytes` (`206 Partial Content` / `416`); UI bietet Klick-Koordinaten auf Ergebnisbildern, Zeitstempel-Übernahme aus Video/Audio sowie Kommentar-Übergabe aus Ergebnissen und App-Vorschau direkt in `#folge-prompt`.
- **Quick-Wins (`aea2f97`)**:
  - `GET /api/runs/{id}/export`: vollständiger Gesprächsexport als Markdown-Datei (`.md`).
  - Light-/Dark-Theme-Umschalter, lokales CSP-konformes Syntax-Highlighting ohne Inline-Styles, „Antwort neu erzeugen“ je Assistenten-Nachricht, Hintergrund-Polling-Hinweise für aktive/abgeschlossene Läufe (`#rail-gespraeche`) sowie SVGs unter `/favicon*.svg`.
- **Gesprächsfluss (`e5652ad`)**:
  - **Inline-Freigabe**: Offene MCP-Freigaben erscheinen direkt über dem Folge-Composer (`#d-freigabe-karte`) ohne automatisches `showModal()`, sodass `#folge-prompt` den Fokus beim Tippen behält; das Detailmodal öffnet nur auf expliziten Klick („Details“).
  - **Sofort senden**: Bei einem laufenden Auftrag hängt Kalnor die neue Eingabe als Ergänzung an den ursprünglichen Auftragstext an. Nach der Prüfung der kombinierten Eingabe beendet Kalnor den laufenden Versuch und startet den ergänzten Auftrag im selben Zweig.
  - **Warteschlange**: `POST /api/runs/{id}/follow-up` akzeptiert `enqueue: true` (höchstens 10 Einträge je Kette, `429` bei voller Schlange; `403 note_class_denied` / Validierung sofort beim Einreihen). Die Warteschlange bleibt an den aktiven Zweig gebunden. Ein Auftrag für einen Geschwisterzweig erhält `409 queue_other_branch`. Relative Felder werden beim Einreihen materialisiert. `GET /api/runs/{id}` liefert `queued` und optional `queue_notice`. `DELETE /api/chains/{chain_id}/queue` und `DELETE /api/chains/{chain_id}/queue/{entry_id}` stehen hinter der CSRF-Prüfung (`X-Kalnor: 1` + `Origin`). Auto-Dispatch in `betreue_lauf_kind` startet den nächsten Auftrag ausschließlich bei `exit_status.success() && zustand == "succeeded"`; bei Fehler oder Abbruch wird die Warteschlange geleert und `queue_notice` gesetzt.
    Eingereihte Auftragstexte lassen sich über „Bearbeiten“ ändern, die Pfeile verschieben einen Eintrag nach oben oder unten.
    `GET /api/chains/{chain_id}/queue/{entry_id}` liefert den vollständigen, geheimnisgefilterten Text und seine `revision`.
    `POST` auf denselben Pfad speichert `{prompt, revision}`. Veraltete Bearbeitungen werden mit `409` abgewiesen.
    `POST /api/chains/{chain_id}/queue/{entry_id}/move` verschiebt den Eintrag vor beziehungsweise hinter `anchor_id` (`after: false/true`).
    Bearbeiten, Verschieben und automatischer Start verwenden dieselbe Kettensperre. Bereits gestartete oder entfernte Aufträge ergeben `404`, ein inzwischen verschwundenes Verschiebeziel ergibt `409`.
  - **Backend-/Modell-/Effort-Wechsel**: `POST /api/runs/{id}/follow-up` nimmt optional `backend`, `model`, `effort` sowie `reasoning` (nur für `local`, sonst 400). Wechsel innerhalb desselben CLI-Backends (`claude`, `codex`, `agy`) bzw. desselben Provider-/Lokal-Modells nutzen `--resume`; Backend-Wechsel oder Modellwechsel bei Provider/Lokal starten einen neuen Abschnitt (`resume = None`, `--follows`) mit Gesprächskontext aus `baue_gespraechskontext` (lädt über `ledger.ereignisse_gefiltert`, trennt mit `verlaufsauftrag` Projektanweisungen, Anhänge und Notizblöcke ab, filtert per `kalnor_geheimnis::filtern` und kappt auf 24.000 Zeichen).
    Für externe Ziele entfallen zudem Assistentenantworten ab einer internen
    oder beschädigten Notiz bis zum nächsten externen Abschnitt. Dadurch
    bleiben auch Zitate aus einer später fortgesetzten Sitzung lokal.
    Bei beschädigten Markierungen wird der fragliche Teil verworfen.
- **Gemeinsames Farbschema:** Standard ist **Kalnor Lime** im dunklen Modus; die Auswahl besteht aus einer Farbfamilie und einem Symbolknopf für **System → Hell → Dunkel**. Die zehn Familien haben je eine helle und dunkle Variante. Das Lime-Logo behält seine feste Markenfarbe unabhängig von der Palette. `GET /api/settings/appearance` liefert `theme`, `palette_light`, `palette_dark` und `configured`; `POST` nimmt dieselben drei Auswahlfelder an, lehnt unbekannte Modi/Paletten ab und speichert atomar in `KALNOR_DATA/appearance.json`. Die erste Web-Sitzung übernimmt vorhandene Browserwerte; explizit gespeicherte Auswahlen bleiben erhalten. Frühere Paletten-IDs bleiben für gespeicherte Einstellungen kompatibel, werden aber nicht mehr als Farbfamilien angeboten. Eigene JSON-Theme-Pakete lassen sich importieren, exportieren und verwalten nach [Theme-Paket-Vertrag](themes-spec.md). VS-Code-Theme-Dateien lassen sich nicht direkt importieren. Der CLI-Chat nutzt den Palettenakzent und respektiert `NO_COLOR`.
- **Erweiterungen 2026-12 (UI-Check-Compliance, Target-Session, Egress-Proxy, Agy Stufe 2, 3-Tier-MoE & Arbeitsfläche):**
  - **UI-Audit (`ui-check`):** `.ein-gruppe-text` ist auf `62ch` begrenzt, Radien nutzen Design-Tokens und Kompaktschaltflächen/Tabs halten konsistente Höhen-Buckets. `cdp_audit.mjs` prüft zusätzlich `text_overlap` (inkl. horizontal überlaufender Grid-Tracks via `scrollWidth`) sowie `toolbar_orphan_wrap` (einzeln umgebrochene Toolbar-Elemente), wartet beim Light-/Dark-Wechsel `250 ms` gegen laufende CSS-Übergänge und prüft über `cargo test -p kalnor --test ui_check` alle 7 Live-Routen inkl. `detail` (mit Laufdaten) und `kontingente` auf `0` Fehler und `0` Warnungen.
  - **Farbschemata & Ansicht:** 4 helle (Werkbuch, GitHub Light, Solarized Light, Catppuccin Latte) und 4 dunkle (Slate, Monokai, Catppuccin Mocha, Dracula) Farbschemata synchron in Ansicht-Menü und Einstellungen → Bedienung. Die Designauswahl wird mit Desktop-Chrome und CLI geteilt; übrige Ansichtseinstellungen und HiDPI-taugliche `rem`-Schriftgrößen bleiben lokal im Browserprofil (`localStorage`).
  - **Arbeitsfläche & Navigation:** Sprungknopf „Letzte Antwort“ neben „Zum Ende“, Detailspalte bis `640 px` (analog zur linken Laufliste) verbreiterbar, ziehbarer Griff zur Höhenverstellung des Eingabebereichs im Start- und Folge-Composer sowie verschlankter einzeiliger Folge-Composer (Warnhinweis nur noch bei vollem Zugriff).
  - Links im Gespräch führt die **Kalnor-Stationen-Spur** (`#d-schrittnav`) durch den Verlauf: eine vertikale Verbindungslinie mit Raute für Aufträge, Kalnor-Ring für Antworten und standardmäßig zusammengeklappten Zähler-Kapseln für aufeinanderfolgende Werkzeugschritte, die per Klick individuell auf- und zugeklappt werden können. Beim Scrollen hebt die Spur die Leseposition hervor; Mauszeiger oder Tastaturfokus zeigen eine Textvorschau (bei Aufträgen mit Antwort einen Ausschnitt daraus, bei Werkzeug-Kapseln die ersten Werkzeuge). Klick oder Eingabetaste springen zum Schritt und öffnen seine Werkzeuggruppe; ↑/↓ blättern, Pos1/Ende springen zum ersten/letzten Schritt, „Zum Ende“ nimmt die automatische Nachführung wieder auf.
  - Das Auftragssymbol in der Gesprächsliste zeigt bei Mauszeigerkontakt, Tastaturfokus oder Antippen den Gesprächstitel, das Projekt und den Zeitpunkt der letzten protokollierten Aktivität. Die Statuszeile lässt sich zu einer Liste der offenen Aufträge aufklappen. Bei Auftragsketten zählt jeder offene Schrittlauf einzeln.
  - **Mehrfachauswahl & Sammel-Papierkorb:** Auswahlmodus („Auswählen“, `Strg+Klick`, `Umschalt+Klick` für Bereiche) zum gesammelten Verschieben in den Papierkorb (laufende Gespräche geschützt), Sammel-Wiederherstellen inkl. gemeinsamem Rückgängig sowie im Papierkorb Sammel-Endgültig-Löschen und „Leeren“ nach Rückfrage. Die Auswahlleiste bleibt oberhalb der scrollbaren Liste erreichbar.
  - **Glossar & Begriffserklärung:** Durchsuchbarer Glossar-Dialog mit Themenfiltern (inkl. eigenem Git-Einsteigerbereich und „Git-Hilfe“ im Arbeitsraum; Taste `?`, Menü oder `/glossar` / `/erklaere <wort>`) sowie direkte Erklärung markierter Wörter über eine schwebende Leiste inklusive Übergabe unbekannter Begriffe an den Composer.
  - **Lokale Slash-Befehle, Befehlsliste & Projekt-UI-Profil:** Nicht-unterbrechende lokale Slash-Befehle (`/usage`, `/cost`, `/status`, `/diff`, `/model`, `/mcp`, `/clear`, `/help`, `/terminal`, `/wissen`, `/glossar`, `/erklaere`) sowie Slash-Befehlsliste mit Autovervollständigung bei `/` im Start- und Folge-Composer (lokale Kalnor-Befehle, backend-spezifische Befehle für `claude`/`codex`/`agy` sowie Skills aus `/api/catalog`), ergänzt um den Generator für `.kalnor/ui-profile.json` unter Einstellungen → Standards.
  - **Kontingente & Backend-Prüfungen:** Live-Kontingentabfrage für Antigravity (`agy_usage`), farbcodierte Balkenstufen (`>= 70 %` / `>= 85 %`), genaue Reset-Dauer (`in X Tagen, Y Std.` / `in X Std., Y Min.`), überlappungsfreie Karten sowie einheitliche Prüfknöpfe für alle 6 Backends inkl. Claude-Auth-Probe und Chain-Resume-Fallback.
  - **Zielgebundene Sitzungsfreigabe:** `POST /api/runs` unterstützt `target_session` (`SERVER:TARGET`, gekoppelt an `--target-minutes`, fail-closed im Broker); `POST /api/runs/{id}/target-stop` (CSRF-geschützt) legt sofort die Not-Aus-Stopp-Datei an.
  - **3-Tier-MoE & `strata`:** Der Einstellungs-Assistent plant bei großen MoE-Modellen zusätzlich das Aufteilen verbliebener Schichten zwischen GPU und RAM (`--n-cpu-moe` + `gpu_layers`) und erkennt `strata` passiv als nicht laufenden Server im PATH.
  - **Working-/Task-Status, Schwarm-Detailreiter & Verlaufssuche:** `GET /api/runs` liefert das additive Feld `activity` (`tasks_done`, `tasks_total`, `active_task`, `subagents_total`, `subagents_active`, `swarm_messages`, `working_label`) für kompakte Status-Chips in der Laufliste; im Gesprächskopf zeigt eine Live-Arbeitsleiste (`#d-arbeit-leiste`) die aktuelle Arbeit, Aufgabenfortschritt und Schwarm-Zähler; der Bereich „Details → Aktivität“ bündelt Task-Icons, Fortschrittsbalken, Aktiv/Erledigt-Subagenten und die letzten Agenten-Nachrichten; der Arbeitsbereichs-Reiter „Schwarm“ (`#panel-swarm`) zeigt Beteiligten-Roster (mit Klickfilter) sowie den chronologischen, filterbaren Nachrichtenfluss („wer wann wem was schickt“); über den Suchknopf oder `Strg+F` steht eine lokale Verlaufssuche (`#d-suche-leiste`) bereit.
  - **Docking, Filter & Anmelde-Karte:** Visual-Studio-artiges Andocken für Terminal und Detailbereiche (`kontext`, `aktivitaet`, `terminal`, `kosten`) in die untere Dock-Zone (`#z-unten` mit ziehbarem Griff `#griff-unten`), Startansicht mit Terminal-Reiter (`#/terminal`), eindeutiger Backend-Filter „Alle“ neben den Status-Zählern sowie interaktive Anmelde-Karte (`#abgemeldet`) mit Kopieren-Knopf, Link-/Token-Eingabefeld zur direkten Wiederanmeldung im selben Fenster und Neuladen-Aktion.
