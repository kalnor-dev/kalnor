# Werkzeugkatalog: MCP-Server und Skills im Harness

## Ziel

Kalnor verwaltet selbst, welche MCP-Server und Skills es gibt und welcher
Lauf was davon bekommt – für alle Backends. Claude, Codex und der eigene
Provider-Pfad (deepseek, kimi, lokal) bekommen denselben Katalog; die
Freigabe erfolgt je Lauf. Es gibt keine zweite Konfiguration neben der
bestehenden Quelle.

## Quelle

- **Einzige Quelle** ist die Registry des Wissens-Repos:
  `<kalnor-repo>/ai/environment.json` (Abschnitt `mcp`, Einträge mit
  `name`, `profile`, `agents`, `transport`, `command`/`args` bzw. `url`,
  `repo_path`, `hinweis`, `tool_approvals`). Der Pfad wird in dieser
  Reihenfolge bestimmt: (a) Eintrag `registry` in
  `~/.config/kalnor/catalog.v1.json` (`{"registry": "<pfad>",
  "skills": ["<ordner>", …], "profil": "desktop"}`); (b) sonst die Datei
  `~/.config/aios/repo` (eine Zeile, Pfad des Wissens-Repos; der Bootstrap
  des Repos schreibt sie) plus `ai/environment.json`; (c) sonst Fehler
  „Registry nicht eingerichtet“ (kein geratener Standardpfad). Beispiel:
  `~/repos/wissen/ai/environment.json`. Ohne `skills` gelten die Ordner
  `ai/skills`, `ai/skills-extern`, `ai/skills-claude` daneben. Die
  Weboberfläche setzt Quelle (a) (`POST /api/settings/registry`).
- Für Kalnor gelten Einträge, deren `agents` den Wert `native` enthält und
  deren `profile` das eingestellte Profil enthält. Platzhalter wie bei
  `sync_env.py`: `{repo}` aus `repo_basis` plus `repo_path`, `~` aus HOME,
  `${NAME}` aus `secrets/mcp.env` des Wissens-Repos (nur zur Laufzeit im
  Prozess des Servers, nie in Ledger, Log oder Antwort).
  `${env:NAME}` liest aus der Prozessumgebung von `kalnor`, aber nur die feste
  Liste `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY`
  (`ENV_DURCHREICHEN` in `katalog.rs`; für den Desktop-Server); jeder andere
  Name ist ein Fehler. Die Werte gehen nur an den Serverprozess, nie in die
  Hülle des Laufs oder an das Modell.
- `kalnor catalog` zeigt den Katalog (Server, Transport, erreichbar ja/nein
  nach `initialize`, Anzahl Werkzeuge, davon lesend; Skills mit Name und
  Beschreibung). `kalnor catalog --check` startet jeden Server einmal
  (Frist 20 s) und meldet Fehler je Server. Kein Server wird ohne
  ausdrücklichen Befehl gestartet.

## Skills

- Format: Agent-Skills-Standard (`<ordner>/<name>/SKILL.md` mit YAML-Kopf
  `name`, `description`; weitere Dateien im Ordner).
- **Provider-Pfad:** Der Systemprompt enthält nur den Index (Name und
  Beschreibung, höchstens 200 Zeichen je Skill). Das Werkzeug
  `load_skill {name}` liefert den Inhalt von SKILL.md; `read_skill_file
  {name, path}` eine Datei des Skill-Ordners (nur innerhalb, keine
  Symlinks, höchstens 256 KiB). Skills sind Text, nie ausführbar;
  Skripte darin laufen nur über `execute_command` in der Sandbox, wenn
  der Lauf `exec` hat. Die Skill-Ordner werden dafür nur lesend in
  die Sandbox gebunden.
- **claude:** bekommt die freigegebenen Skills über ein eigenes,
  lauf-lokales Plugin- bzw. Skills-Verzeichnis (je nach CLI-Fähigkeit;
  prüfen und dokumentieren), nicht über `~/.claude/skills`.
- **codex:** entsprechend über dessen Skill-Mechanismus, sonst als Index im
  Prompt plus Lesezugriff auf die Ordner.
- Auswahl je Lauf: `--skills all` (Standard), `none` oder eine Liste.

## MCP-Server

- **Freigabe je Lauf**, nie implizit: `--mcp <name>[,<name>…]`; in der
  Arbeitsfläche als Auswahl im Dialog „Neuer Lauf“ mit Beschreibung
  (`hinweis`, gekürzt) und Kennzeichnung, ob der Server private Daten
  liefert oder ins Netz schreibt.
- **Werkzeuge:** Standard nur Werkzeuge mit `readOnlyHint: true`
  (Annotationen sind nicht vertrauenswürdig und dienen nur als Filter).
  Schreibende Werkzeuge nur mit `--mcp-write <server>` und dann mit
  Freigabe je Aufruf: Der Lauf geht in `waiting_input`, die Arbeitsfläche
  zeigt Werkzeug, Server und Argumente, der Mensch erlaubt oder lehnt ab
  (Ereignis `approval_requested`/`approval_decided`, contract MINOR).
- **Trifecta-Regel** (Grundsatz 5): Ein Lauf bekommt nie zugleich private
  Daten, nicht vertrauenswürdigen Inhalt und einen Abflussweg. Jeder
  Registry-Eintrag erhält dafür in `katalog.v1.json` eine Einstufung
  (`provides_private`, `provides_untrusted`, `can_send`); fehlt sie, gilt
  der Server als alles drei und ist nur mit ausdrücklicher Bestätigung
  (`--mcp-allow-risk`) freigebbar. Klasse `external` (deepseek, kimi) bekommt
  keine Server mit `provides_private`; ohne Einstufung gilt der Server auch
  dort als privat.
- **Provider-Pfad:** Kalnor ist MCP-Client (neues Crate `crates/mcp`):
  stdio und Streamable HTTP, Protokollversion 2026-07-28 mit Rückfall auf
  2025-11-25 (Antwort des Playwright-MCP) und 2025-06-18, `initialize`, `tools/list` (mit Paginierung), `tools/call`,
  Fristen je Aufruf (Standard 60 s), Antwortgrenze 8 MiB (Anfragen 1 MiB; 8 MiB, damit ein Bild
  von 5 MiB roh als base64 in eine Antwort passt), Abbruch über das
  Abbruch-Handle. Der Server-Prozess läuft außerhalb der Werkzeug-Sandbox
  im Kontext von `kalnor run` (er braucht seine eigenen Zugänge), in der
  Lauf-cgroup, mit bereinigter Umgebung plus genau seinen Variablen.
  Werkzeugnamen an das Modell: `mcp__<server>__<werkzeug>`.
- **claude:** `--mcp-config <lauf-lokale Datei>` mit genau den
  freigegebenen Servern statt der globalen Konfiguration, weiter mit
  `--strict-mcp-config`; die erlaubten Werkzeuge über `--allowedTools`
  (`mcp__<server>__<werkzeug>`).
- **codex:** `-c mcp_servers.<name>…` je freigegebenem Server; andere
  bleiben aus.
- Jeder Aufruf steht im Ledger als `tool_call`/`tool_result` mit Server
  und Werkzeug; Argumente und Ergebnisse wie bei anderen Werkzeugen.

### Zielbindung bei `--target-session`

Die Sitzungsfreigabe ersetzt eine Einzelfreigabe nur für Werkzeuge, deren Ziel
im lokalen `catalog.v1.json` ausdrücklich festgelegt ist. Dafür enthält
`target_bindings` je Server und Originalwerkzeug den Namen des einzigen
Zielarguments. Beispiel für ein synthetisches Werkzeug, das genau einen Host startet

```json
{"target_bindings": {"demo": {"start": "host"}}}
```

Mit `--target-session demo:Node1` gilt die Zustimmung für `start` mit
`{"host":"Node1"}`. Der Vergleich unterscheidet Groß- und Kleinschreibung.
Ganze nichtnegative IDs dürfen auch als JSON-Zahl übergeben werden, sofern ihre
Dezimalschreibweise exakt dem Ziel entspricht. URLs werden nicht zerlegt.
Bei weiteren Argumenten, einem abweichenden Ziel oder fehlender bzw. ungültiger
Bindung fragt der Broker einzeln nach. Das gilt auch für bestehende Kataloge
ohne `target_bindings`. Die Zeitgrenze, der Not-Aus und die Freigabepflicht
nach fremden Inhalten bleiben wirksam.

Trage nur geprüfte Werkzeuge ein, bei denen dieses Argument allein den Empfänger
bestimmt. Das vom Server gelieferte Schema gibt keine Rechte. Für Werkzeuge mit
mehreren Zielen, verschachtelten Parametern oder weiteren Pflichtfeldern bleibt
die Einzelfreigabe erforderlich.

## Browser (Playwright-MCP)

`playwrightIsolated` und `playwright` sind gewöhnliche Registry-Einträge. Ihre Werkzeuge zum Öffnen und
Bedienen (`browser_navigate`, `_click`, `_type` …) haben `readOnlyHint: false` und gibt es deshalb nur mit
`--mcp-write` und Freigabe je Aufruf (damit erst ab Zugriff `write`); live belegt am 2026-11-22: ohne
`--mcp-write` bot der Gateway nur `browser_snapshot` und Co. an. Der Server antwortet mit Protokollversion
2025-11-25, die der Client annimmt. Bedienung im Web: `docs/web.md`, Abschnitt „Browser“. Offen:
die Frage, ob die Navigation eines eigenen, leeren Browsers ohne Freigabe je Schritt laufen darf
(Entscheidung Maintainer: nur im Recherche-Modus, siehe unten; sonst nein). Bildschirmfotos: siehe „Bilder in Werkzeugergebnissen“.

### Recherche-Modus (Gespräche ohne Projekt)

`kalnor run --access none --research-browser` (claude, codex; die Arbeitsfläche setzt es nur bei eingeschalteter
Einstellung, `docs/web.md`, „Recherche ohne Projekt“) ist die einzige Ausnahme von „none heißt keine Werkzeuge“.
Kein neuer Zugriffsgrad, sondern ein Modus des Werkzeugsatzes (`Auswahl.recherche`): genau der Server
`playwrightIsolated` (eingestuft, nie `provides_private`), feste Werkzeugliste ohne Freigabe je Schritt
(`browser_navigate`, `_navigate_back`, `_snapshot`, `_take_screenshot`, `_wait_for`, `_tabs` nur list/select,
`_close`), alle anderen Werkzeuge nicht angeboten und beim Aufruf hart abgelehnt (`recherche.rs`: Namen, erlaubte
Argumente, keine `filename`, nur öffentliche http(s)-Adressen). Die Trifecta-Regel bleibt erfüllt, weil der Lauf nie
private Daten bekommt (Anhänge gesperrt, Einschalten nur beim Start des Gesprächs). Andere Server bei none, `--mcp` bei
none und die Klasse `external` ohne private Server bleiben wie zuvor.

## Bilder in Werkzeugergebnissen

MCP-Werkzeuge liefern Bilder als `{"type": "image", "data": <base64>, "mimeType": ...}`. Wer sie
bekommt (belegt am Code, `werkzeugsatz.rs`, `broker.rs`, `provider/src/schleife.rs`):

| Backend | Weg | Bild an das Modell |
| --- | --- | --- |
| claude, codex (Klasse `abo-cli`) | Gateway: der Broker antwortet dem Client mit demselben MCP-Ergebnis (`content`: Text, danach je Bild ein `image`-Block). Der Client reicht Bildinhalt aus MCP-Ergebnissen selbst an das Modell. | ja |
| deepseek, kimi (Klasse `external`) | Provider-Schleife, `role:"tool"` mit Textinhalt | nie: Platzhalter `[image (<mime>) nicht angezeigt: Bild nicht an <backend> uebergeben]` |
| local (OpenAI-kompatibel), anthropic-api | Provider-Schleife (`role:"tool"` bzw. `tool_result` mit Text) | nein, Platzhalter wie oben. Das Chat-Completions-Format kennt in `tool`-Nachrichten nur Text (kein Beleg für ein Bildformat der lokalen Server); `anthropic_messages` könnte Bildblöcke in `tool_result`, das setzt `anthropic.rs` heute nicht um (offen). |

Für die Klasse `external` gilt es zusätzlich im Gateway-Code (`fuer_gateway` schaltet bei `ApiExtern`
nie auf Durchreichen), auch wenn dort heute nur claude und codex laufen.

**Grenzen** (alles andere wird abgelehnt, nichts still verkleinert oder abgeschnitten; an die Stelle
des Bildes tritt `[image (<mime>) nicht angezeigt: <Grund>]`):

- Medientyp nur `image/png`, `image/jpeg`, `image/webp`; die ersten Bytes (Magic) müssen dazu passen
  („Inhalt passt nicht zum Medientyp“).
- Höchstens 5 MiB roh je Bild (Prüfung vor und nach dem Dekodieren), höchstens 20 durchgereichte Bilder
  je Lauf (abgelehnte zählen nicht).
- Ein Fehlerergebnis (`isError`) reicht kein Bild weiter.

**Ablage.** Jedes durchgereichte Bild liegt als `<Datenordner>/bilder/<run_id>/<n>.<png|jpg|webp>`
(Ordner 0700, Datei 0600, `create_new`; `bilder` steht in der Rechte-Reparatur `rechte.rs`). Kann ein
Bild nicht abgelegt werden, geht es nicht an das Modell (nichts ohne Beleg); der Text sagt es.

**Ledger** (contract 0.23.0, `docs/ledger.md`): `tool_result.images[]` mit `n`, `path` (relativ zum
Datenordner), `sha256`, `size`, `mime`; nie die Bilddaten. Im `output` steht
`[Bild <n> (<mime>, <Bytes> Bytes) an das Modell uebergeben]`.

**Web.** `GET /api/runs/{id}/bilder/{n}` liefert die Datei (`docs/web.md`, „Browser“).

**Offen / nicht belegt:** codex mit Bildern (der Broker-Pfad ist derselbe wie bei claude und per Fake-Client
getestet; ob die codex-CLI Bildblöcke von MCP-Werkzeugen an das Modell reicht, ist ungeprüft). Bildmengen
zählen im Kontingent als Eingabe-Token des Clients, nicht in Kalnor.

## Desktop bedienen

Eigener Server `kalnor-desktop-mcp` (Portal RemoteDesktop + ScreenCast, ein freigegebenes Fenster, alles standardmäßig aus): `docs/desktop-bedienen.md`. **Ohne Eintrag in `catalog.v1.json`** (nicht eingestuft): nur mit `--mcp-allow-risk` wählbar, nie für `external`.
Ein Eintrag mit allen drei Eigenschaften wäre falsch: der Kern gibt voll eingestufte Server auch mit
`--mcp-allow-risk` nie frei (nur nicht eingestufte). Composer-Chip „Desktop“ (Allowlist über
`GET /api/settings/desktop`), Registry-Eintrag (`agents: ["native"]`, `${env:…}`) und Installation des Binärs:
`docs/desktop-bedienen.md`.

**Zustimmung je Auftrag statt je Aufruf (`--desktop-session`).** Eng begrenzte Laufoption, kein
„alles erlauben“: `kalnor run --backend claude|codex --mcp desktop --mcp-write desktop --mcp-allow-risk
--approval-external --desktop-session <app_id> --desktop-minutes <1..60>` (Web-Body-Feld
`desktop_session {app_id, minutes}`). Der Broker (`broker.rs`, `sitzungsfreigabe_gilt`) lässt dann die
Freigabe je Aufruf **nur** für den Server `desktop` (Name exakt), **nur** bis zum Ende (ab Start des Brokers)
und **nur** für die gewählte App entfallen; der Ledger bekommt je Aufruf `approval_requested` und
`approval_decided` mit `decided_by: policy` (Allow). `desktop_start` mit einer anderen App lehnt der Broker ohne
jede Freigabe ab. Alle anderen Server bleiben bei der Freigabe je Aufruf; nach dem Ende gilt sie auch für
`desktop` wieder. Der Server `desktop` bekommt App, Ende (Epoche) und Not-Aus-Datei von Kalnor über seine
Umgebung (`KALNOR_DESKTOP_SESSION_APP`, `_ENDE`, `KALNOR_DESKTOP_STOPP_DATEI`), nie vom Modell, und prüft sie
unabhängig noch einmal. Nur claude und codex (Gateway), nie Klasse `external`; Trifecta und `--mcp-allow-risk`
unverändert. Im Lauf-Ordner des Brokers liegen `desktop-sitzung.json` (App, Ende; für die Arbeitsfläche) und bei Stopp
`desktop-stopp`; beides verschwindet mit dem Lauf. Ein Folgeauftrag erbt die Zustimmung nie.

## Lücken in der Quelle

Codex kennt `cloudflare` und `node_repl`, Claude hat 30 Einträge, die
Registry 29. `kalnor catalog --compare` listet die Unterschiede zwischen
Registry, `~/.claude.json` und `~/.codex/config.toml` (nur Namen, nie
Werte); fehlende Einträge werden in der Registry nachgetragen, nicht in
Kalnor.

## Grundsatz: Kalnor steuert alles

Kalnor ist die Steuerzentrale (Entscheidung Maintainer, 2026-11-12). Jeder Lauf
bekommt genau die Werkzeuge, Server, Skills, Rechte und Modelle, die
Kalnor ihm zuteilt – unabhängig von den globalen Konfigurationen der CLIs
(`~/.claude.json`, `~/.codex/config.toml`, `~/.claude/skills`). Diese
werden für Kalnor-Läufe nie gelesen und nie verwendet (claude:
`--strict-mcp-config`, `--setting-sources ""`, lauf-lokale Dateien; codex:
lauf-lokales `CODEX_HOME`-Overlay bzw. `-c`-Overrides). Später übernimmt
`kalnor katalog sync` auch das Schreiben der globalen Client-Konfiguration
(heute `ai/bootstrap/sync_env.py`), damit es nur noch eine Stelle gibt.

## Entscheidung: Kalnor ist immer der MCP-Client (Gateway), auch für claude und codex

Maintainer fragte, ob Kalnor nicht für alle Backends der MCP-Client sein kann.
Ja, und das wird der Standard (ersetzt die Abschnitte oben zu `--mcp-config`
mit echten Servern bzw. `-c mcp_servers.<name>`):

- Claude und Codex bekommen je Lauf genau **einen** MCP-Server: `kalnor`
  (stdio, `kalnor mcp-proxy --socket <pfad>`, von claude bzw. codex gestartet; die Logik liegt im Broker im Prozess von `kalnor run`).
  Er bietet die für diesen Lauf freigegebenen Werkzeuge an
  (`<server>__<werkzeug>`, beim Modell also `mcp__kalnor__<server>__<werkzeug>`)
  und leitet Aufrufe über den Kalnor-MCP-Client an die echten Server
  weiter.
- Damit gilt für alle Backends dieselbe Logik an derselben Stelle:
  Freigabe je Lauf, Filter auf Lesewerkzeuge, Freigabe je Aufruf für
  schreibende Werkzeuge, Trifecta-Regel, Fristen und Größengrenzen,
  Eintrag jedes Aufrufs im Ledger (auch bei claude und codex, die das
  heute nur in ihrem eigenen Strom melden), Geheimnisse nur im
  Gateway-Prozess, nie in einer CLI-Konfiguration.
- Der Gateway spricht MCP auch nach oben (Server-Rolle): `initialize`,
  `tools/list`, `tools/call`, `notifications/tools/list_changed`. Weitere
  Fähigkeiten (resources, prompts, elicitation) werden durchgereicht,
  sobald ein freigegebener Server sie anbietet und die Regel für sie
  geklärt ist; bis dahin nicht angeboten.
- OAuth-Server (z. B. `fal`, `cloudflare`): Anmeldung einmal über
  `kalnor katalog anmelden <server>` bzw. die Arbeitsfläche; Tokens
  liegen im Datenordner (0600), nie in den CLIs.
- Rückfall: Lässt sich ein Server nicht über den Gateway betreiben, kann
  er für claude/codex ausdrücklich direkt freigegeben werden
  (`--mcp-direct <server>`); das wird im Ledger als Ausnahme vermerkt.
  **Offen, nicht gebaut** (R19b): es gibt bisher keinen Server, der den
  Gateway braucht; erst bei einem konkreten Fall entscheiden.

## Umsetzung R19b (Broker und Proxy für claude und codex)

Stand: 2026-11-12, nach Sicherheitsreview umgebaut (die erste Fassung, ein Gateway-Prozess
mit eigener Auswahl, ist entfernt). Live geprüft mit claude 2.1.322 und codex 0.166.0.

**Architektur.**
- **Broker** (`crates/kalnor/src/broker.rs`) im Prozess von `kalnor run`, der claude bzw.
  codex beaufsichtigt und außerhalb jeder Modell-Sandbox läuft. Er hält den `Werkzeugsatz`
  (Server-Start mit Geheimnissen, Schwärzen, readOnly-Filter, Trifecta, Klassenregel,
  Fristen, Grenzen) und den Freigabezustand. Er startet die echten Server vor dem Lauf als
  Kinder des Prozesses (eigene Prozessgruppen, bereinigte Umgebung plus genau ihre
  Variablen); sie treten keiner Lauf-cgroup bei und enden mit dem Broker (ein Server, der
  sich aus seiner Prozessgruppe löst, bleibt unbehandelt: offen).
- **Proxy** `kalnor mcp-proxy --socket <pfad>`: reines Byte-Relay stdio <-> Unix-Socket, ohne
  Konfiguration, Auswahl, Lauf-ID oder Geheimnisse (nur die Option `--socket`). claude und
  codex bekommen genau diesen einen MCP-Server `kalnor`.
- **Socket** `<KALNOR_RUNTIME_DIR | $XDG_RUNTIME_DIR/kalnor | ~/.cache/kalnor/run>/<run_id>/b.sock`,
  außerhalb des Datenordners und von `/tmp`. Die Basis muss der eigenen UID gehören, 0700 haben
  und darf nicht hinter einem Symlink liegen; der Lauf-Ordner (0700) wird über einen gehaltenen
  Verzeichnis-fd per `mkdirat` angelegt, der Socket über `/proc/self/fd/N/b.sock` gebunden und
  nach dem Lauf relativ zu den fds entfernt. Der Broker prüft beim `accept` `SO_PEERCRED`
  (gleiche UID); der Proxy verbindet nur, wenn der Socket-Ordner der eigenen UID gehört, 0700
  hat und kein Symlink ist. Ressourcen: höchstens 4 gleichzeitige Verbindungen, Zeilen bis
  1 MiB (länger: Verbindung zu), Leerlauf-Timeout 30 min (Testhaken
  `KALNOR_TEST_BROKER_IDLE_MS`), beendete Verbindungen werden entfernt. Lesende Aufrufe
  warten nicht auf offene Freigaben, schreibende laufen nacheinander.
- **Auswahl** (`--mcp`, `--mcp-write`, `--mcp-allow-risk`, `--skills`) kommt nur aus den
  Laufoptionen von `run`; sie steht zur Nachvollziehbarkeit in `run_started` (Folgeaufträge in
  Arbeitsfläche und Chat lesen sie von dort). Das Modell bekommt sie nie in einem Argument.
- **Ledger und Audit.** Der Broker ist der Lauf und bringt `tool_call`, `tool_result`
  (Server, Werkzeug `mcp__<server>__<tool>`, Eingabe und Ergebnis mit den Geheimnissen aller
  Server geschwärzt) sowie `approval_requested`/`approval_decided` über einen
  In-Prozess-Kanal an den Lauf-Kern, der sie ins Ledger schreibt (Übergänge `running` <->
  `waiting_input` in einer Transaktion). Ein direkter Socket-Aufruf steht damit ebenfalls im
  Ledger (`call_id` `gw_…`). Die Mapper von claude und codex schreiben für `mcp__kalnor__…`
  bzw. `mcp_tool_call` mit `server: kalnor` kein eigenes `tool_call`/`tool_result` (zählt als
  redundant), nichts steht doppelt; die `call_id` ist bei claude die `tool_use`-ID aus
  `_meta["claudecode/toolUseId"]`, bei codex `gw_<n>_<rpc-id>`. Es gibt keinen Seitenkanal und
  keine Datei, die ein Modell fälschen könnte.
- **Quittung vor Ausführung.** Jedes Ereignis wird vom Lauf-Kern erst quittiert, wenn die
  Ledger-Transaktion erfolgreich war (Frist 30 s). Der Broker führt erst danach aus:
  Aufruf-Ereignis (Audit zuerst), bei Schreibwerkzeugen `approval_requested`, erst dann die
  Anfragedatei (entscheidbar), nach der Entscheidung `approval_decided`. Schlägt eines
  fehl, wird abgelehnt bzw. nichts ausgeführt, und der Lauf endet als Fehler. Testhaken
  `KALNOR_TEST_PERSIST_FAIL`.
- **Namen.** `<server>__<werkzeug>` (höchstens 50 Zeichen), dazu `load_skill` und
  `read_skill_file`; Skill-Index und der Hinweis, dass Ausgaben von Servern Daten sind, gehen
  als `instructions` in `initialize`. Kein `tools/list_changed` (`listChanged: false`), keine
  Resources, Prompts, Elicitation.
- **Freigabe.** Der Zustand liegt im Broker; Anfrage und Entscheidung laufen über
  `<Datenordner>/approvals/<run_id>/` (wie im Provider-Pfad) und werden von `kalnor approve`,
  Arbeitsfläche und Chat geschrieben. Das Modell kann diese Dateien nicht schreiben, weil der
  Datenordner für es nicht schreibbar oder gar nicht sichtbar ist (Gegenmaßnahmen unten).
  Aufrufe werden nacheinander bedient (höchstens eine offene Freigabe). Frist 10 min
  (`timeout`); ohne `--approval-external` gilt jede Freigabe als abgelehnt (`policy`); weil
  der Lauf kein Terminal an claude/codex weiterreicht, verlangt `run` bei `--mcp-write`
  ausdrücklich `--approval-external` (die TTY-Abfrage des Provider-Pfads gibt es hier nicht:
  offen). codex fragt bei Werkzeugen ohne `readOnlyHint` selbst und lehnt in `exec` ab;
  mit `--mcp-write` setzt `run` deshalb `default_tools_approval_mode="approve"` und
  `tool_timeout_sec=720`.
- **Fremde Verbindung.** Verbindet sich das Modell selbst mit dem Socket (es sieht den Ordner
  nur, wenn es nicht in der Hülle läuft), bekommt es genau die Rechte des Laufs: Lesewerkzeuge
  plus freigabepflichtige Schreibwerkzeuge. Das ist gewollt und getestet. Ein selbst
  gestarteter `mcp-proxy` hat keine eigenen Rechte; der alte Befehl `mcp-gateway` mit eigener
  Auswahl existiert nicht mehr.

**Befunde des Sicherheitsreviews und Gegenmaßnahmen.**
1. *Selbstfreigabe über Dateien.* Der JSONL-Seitenkanal entfällt. Die Entscheidungsdateien
   liegen im Datenordner; `run` (und die Arbeitsfläche vorab) lehnt jeden Start mit Broker ab,
   wenn das Arbeitsverzeichnis in Datenordner, Konfigurationsordner oder dem Repo der Registry
   (secrets/) liegt oder gleich einem davon ist, oder wenn sich diese mit `/tmp`, `/var/tmp`,
   `/dev/shm`, `$TMPDIR` überschneiden (`konfig::schreibwurzeln_pruefen`, Exit 2). Ein
   Arbeitsverzeichnis, das Geschütztes nur *enthält* (etwa `~/dev` mit dem Registry-Repo),
   ist erlaubt: die Hülle blendet es aus (siehe Befund 3). Codex-`writable_roots`
   aus Konfigurationsdateien gibt es nicht, `--ignore-user-config` verwirft sie. Seit R20
   entfällt bei claude die frühere Einschränkung auf Datei-/Web-Werkzeuge mit Broker (kein
   Bash, keine Grep/Glob/LS, WebFetch/WebSearch nur mit eigener Regel): die Hülle verdeckt den
   Datenordner, und `run` erzeugt Werkzeuge und Dateiregeln (`Read(./**)`, `Edit(./**)`) aus
   `--access`; WebFetch/WebSearch gibt es nicht mehr. Tests:
   `datenordner_darf_sich_nicht_mit_schreibbaren_wurzeln_ueberschneiden` (CLI),
   `start_mit_mcp_wird_geprueft...` (Arbeitsfläche), `claude_mit_shell_werkzeugen...`,
   `codex_laeuft_mit_mcp_immer_in_der_huelle...` (Decision-Datei schreiben und
   `kalnor approve` aus der Hülle scheitern).
2. *Eigenes Gateway mit selbst gewählten Rechten.* Es gibt keinen Prozess mehr, der eine
   Auswahl aus Argumenten liest. Der Proxy bekommt keine; die Rechte hat allein der Broker im
   Lauf. Tests: `selbst_gestarteter_proxy_oder_gateway_hat_keine_eigenen_rechte`,
   `fremde_verbindung_zum_socket_hat_nur_dieselben_rechte`. Die Policy erlaubt für claude
   nur `--mcp-config` mit genau `mcp-proxy --socket <abs. Pfad>` (ohne `env`) und für codex
   nur `mcp_servers.kalnor.{command,args,tool_timeout_sec,startup_timeout_sec,
   default_tools_approval_mode}`.
3. *Geheimnisse im Lesebereich.* claude und codex laufen (seit R20 auch ohne `--mcp`/`--skills`) immer in der Hülle
   (bwrap, `--unshare-all` samt PID-Namespace, Home als tmpfs, Datenordner verboten); hinein
   kommen nur der Lauf-Ordner mit dem Socket (schreibbar) und das kalnor-Binary (lesend).
   Konfiguration, Registry, `secrets/` und Datenordner bleiben unsichtbar, Prozesse
   außerhalb (die Server) auch. Von `CODEX_HOME` kommen nur `auth.json` (durchgereicht, nie
   gelesen) und `sessions/` hinein, dazu der `bin/`-Ordner des codex-Programms (lesend; codex
   startet Helfer daraus). `config.toml` (globale MCP-Server samt Zugängen), `hooks.json`,
   `AGENTS.md`, Verlauf und Plugins bleiben unsichtbar; codex legt Datenbanken und Logs im
   tmpfs flüchtig neu an. Ein eigener Ordner je Lauf mit Kopien wäre schlechter: `sessions/`
   muss über Läufe hinweg dieselbe sein (`exec resume`, live geprüft), und `auth.json` ersetzt
   codex beim Erneuern (Bind einer Datei kann daran scheitern). Zusätzlich werden alle
   Bindquellen der Hülle (cwd, Binds, Programm, Socket-Ordner, `/usr`, `/etc`) kanonisch
   gegen Datenordner, Konfiguration, Registry-Repo mit `secrets/`, `~/.ssh`, `~/.gnupg` und
   die übrigen geschützten Pfade geprüft; `CODEX_HOME` selbst bleibt in beide Richtungen
   verboten. **Ausblenden statt Ablehnen:** Liegt eine Quelle *in* einem geschützten Pfad
   oder ist gleich einem (`--cwd` im Registry-Repo, `--cwd` = Datenordner) oder enthält sie
   `$HOME`, bricht der Start ab, bevor etwas angelegt wird. *Enthält* eine Quelle dagegen
   einen geschützten Pfad (`--cwd ~/dev`, darunter das Registry-Repo mit `secrets/`), bindet
   die Hülle sie wie gewohnt und legt nach allen Binds und Overlays eine leere, nur lesende
   Fläche über den Pfad (`LeseSandbox::ausblenden`: Verzeichnis = leeres `tmpfs` mit
   `--remount-ro`, Datei = `/dev/null` per `--ro-bind`). Das gilt für Lese- und Schreibstufen;
   die Maske ist bewusst nicht beschreibbar (auch kein flüchtiges `tmpfs`): ein Schreibversuch
   scheitert sichtbar, statt dass das Modell in eine Attrappe schreibt, die es für echt hält.
   Das Ziel der Maske ist der kanonische Pfad unter der (ggf. symlinkten) Bindquelle, so liegt
   sie dort, wo der Pfad im gebundenen Baum erscheint; Symlinks im Baum auf das Geschützte
   laufen in der Hülle auf die Maske. Ein nicht vorhandener Pfad bekommt keine Maske. Gilt
   auch für den Werkzeug-Kind der API-Backends (`ProviderLaufSpez::ausblenden`).
   Tests: `elternordner_blendet_registry_und_datenordner_in_der_huelle_aus`,
   `registry_repo_selbst_oder_darin_als_arbeitsordner_bleibt_abgelehnt` (CLI, echte Hülle),
   `crates/sandbox/tests/bwrap.rs` (`elternordner_*`, `masken_sind_schreibgeschuetzt`). Live: codex sah `secrets/mcp.env`, den Datenordner und
   `~/.config/kalnor` nicht. claude: `Read` außerhalb des Arbeitsverzeichnisses ist mit
   `--allow 'Read(./**)'` unter `dontAsk` verweigert (live am 2026-11-12: „Permission to use
   Read has been denied“, Datei im cwd ging); live am 2026-11-12 außerdem Grep, Glob und Write
   außerhalb von cwd verweigert (Write im cwd ging über `Edit(./**)`; ein Edit außerhalb
   scheiterte an „nicht gelesen“, nicht an der Regel). Überholt durch R20: claude läuft jetzt
   immer in einer Hülle mit Projektion (`docs/arbeitskopie-spec.md`, Abschnitt R20).
4. *`${NAME}` in `args`.* Erlaubt nur in `env`. Enthält `command` oder `args` eines
   stdio-Servers `${…}`, ist der Server fehlerhaft: `run` bricht ab, `catalog --check` meldet
   `failed` mit der Meldung (ohne Werte). Geprüft am 2026-11-12: kein Eintrag der Registry
   (`ai/environment.json`) nutzt das heute. Test: `geheimnis_in_args_macht_den_server_fehlerhaft`.

**Aufruf.** `kalnor run --backend claude|codex --mcp A,B [--mcp-write C --approval-external]
[--skills LIST|all|none]`. Ohne `--mcp` und ohne ausdrücklich gewählte Skills bekommt claude
keinen Server (`--strict-mcp-config`) und codex keinen (`--ignore-user-config` verwirft die
globalen `mcp_servers`; `-c features.apps=false` und `-c features.plugins=false` schalten
Connector-Apps und Plugins ab, die eigene MCP-Server mitbringen). Live belegt: eine
`config.toml` mit Köder-Server in einem `CODEX_HOME` mit verlinkter `auth.json` wurde von
`codex mcp list` erkannt, vom Kalnor-Lauf aber nie gestartet. `lauf_hat_netz` (Netz der
Befehle, seit R20): nur bei codex mit `--access exec` wahr; claude, codex auf `write`/`read`
und die Provider-Backends haben keins.

**Chat und Arbeitsfläche.** `/mcp [NAMEN|none|write NAMEN|write none]` und
`/skills [all|none|NAMEN]` setzen und zeigen die Auswahl; Freigaben fragt der Chat inline
(`[j/N]`, ohne Terminal abgelehnt), Entscheider `terminal`. Das Dialogfeld „Neuer Lauf“ zeigt
MCP und Skills auch bei claude und codex (`skills` wird für sie immer ausdrücklich gesendet).

**Offen.** `--mcp-direct` (nicht gebaut); `list_changed`; TTY-Freigabe bei claude/codex;
Server, die ihre Prozessgruppe verlassen; codex-Skills (`~/.codex/skills`) und eingebaute
Werkzeuge von codex (`web`, `image_gen`, `clock`); codex liefert keine Tool-Use-ID, die
`call_id` der Freigabe ist dort `gw_<n>_<rpc-id>`; Hülle für claude mit Shell.
