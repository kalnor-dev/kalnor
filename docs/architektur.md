# Architektur kalnor-core (Rust)

Neubau in Rust (ab 2026-11-10). Dieses Dokument legt fest, wie der Kern
gebaut wird. Bei einer Änderung wird es angepasst, nicht umgangen.

## Leitlinien

- Dünner, deterministischer Kern. Ein Binary `kalnor`, Linux zuerst.
  Windows unterstützt CLI-Teilfunktionen (`wissen`, `backup`, `usage`, `setup`, `uninstall`) sowie den Desktop-Client.
- Der Kern arbeitet synchron mit Threads. Nur `crates/kalnor/src/web/`
  verwendet Axum. Dort liegt auch die Tokio-Runtime für die gemeinsame
  Modellliste. Der Terminal-Chat ruft sie über `backend_liste_sync` auf.
  Zwei Plattformadapter dürfen Tokio für I/O nutzen.
  - Im eigenständigen Desktop-MCP sind das Stdio, Signale, Sitzungsfristen
    und die asynchronen Plattformprotokolle AT-SPI, KWin und Portal
    (`desktop/src/{mcp,sitzung,atspi,kwin,portal}.rs` und
    `desktop/src/bin/kalnor-desktop-mcp.rs`).
  - Der isolierte Secret-Service-Proxy in `kalnor/src/geheimnis_proxy.rs`
    benötigt Tokio für den privaten zbus-Dienst und dessen Abschaltung.
    Die synchrone Schnittstelle kapselt den Dienstthread.
  - `cargo test -p kalnor --test architektur` prüft die erlaubten Dateien
    aller Crates im Quelltext, auch für nicht mitgebaute Plattformen.
- Schemas in `schemas/` sind der Vertrag nach außen (Importer, andere
  Werkzeuge). Rust-Typen mit serde sind die Umsetzung. Conformance-Tests
  prüfen beide Richtungen: Rust-Ausgabe validiert gegen das Schema, und
  jeder Testfall wird gleich beurteilt. Passt ein Schema nicht, wird es
  geändert und die Version erhöht. Bis 1.0 gilt MAJOR 0.
- Unbekannt bleibt unbekannt. `Wert<T>` ist entweder `Bekannt(T)` oder
  `Unbekannt`, serialisiert als Zahl bzw. Text oder als das Literal
  `"unknown"`. Nie `0`, nie `null`.
- Keine Gleitkommazahlen in eigenen Zahlenfeldern. Geldbeträge sind
  ganzzahlige Mikro-USD (`u64`, Kosten sind nie negativ), Tokens und
  Einheiten `u64`, Anteile in Promille, Dauern in Millisekunden. Freie
  Fremddaten (etwa `tool_call.input` oder Rohzeilen) dürfen Gleitkommazahlen
  enthalten. Der Hash bleibt trotzdem stabil, weil er über den gespeicherten
  kanonischen Text läuft.
- Fehler als eigenes `enum` je Crate mit `Display` von Hand. Kein `unwrap`
  oder `expect` außerhalb von Tests, kein `unsafe` außer an einer
  begründeten, getesteten Stelle (`unsafe_code = "deny"` im Workspace).
  **Dokumentierte `unsafe`-Ausnahme (Plattform-FFI in `kalnor-desktop`):**
  Ausschließlich in `crates/desktop/src/windows.rs` (unter `#[cfg(windows)]`:
  Win32-Fenster-/Prozess-API `EnumWindows`/`DwmGetWindowAttribute`/`OpenProcess`/
  `GetApplicationUserModelId` sowie COM/UI Automation `IUIAutomation`) und
  `crates/desktop/src/macos.rs` (unter `#[cfg(target_os = "macos")]`:
  Objective-C `NSWorkspace` via `msg_send!` und `ApplicationServices`-Accessibility
  `AXUIElement`/CoreFoundation-RAII-Hüllen) ist `#![allow(unsafe_code,
  non_upper_case_globals)]` zulässig, da es für diese System-Accessibility-APIs
  keine sichere Stdlib- oder Safe-Rust-Alternative gibt. Der Scope ist streng auf
  diese beiden plattformspezifischen Backend-Module begrenzt (Passwortfelder und
  Systemmenüs bleiben fail-closed gesperrt); alle übrigen Crates sowie das
  Linux-Desktop-Backend sind vollständig `unsafe`-frei.
- Abhängigkeiten nur, wenn die Stdlib nicht reicht. Jede Abhängigkeit
  steht mit Grund unten in der Tabelle.

## Crates und Schichten

Ein Crate darf nur sich selbst und Crates weiter oben in der Liste nutzen.
Das setzt `Cargo.toml` durch.

| Crate | Verantwortung | Phase |
|---|---|---|
| `kalnor-security` | Zentraler Geheimnisfilter (Umgebungswerte, Muster), Schwärzung, atomares Schreiben (`fs_atomic`), CSPRNG/SHA-256 (`crypto`), `.env`-Codec (`env_codec`) und SSRF-/Loopback-Netzwerkprüfung (`net`); genutzt von `workcopy`, `mcp`, `ledger`, `runner`, `provider` und `kalnor` | 1c |
| `kalnor-protocol` | Ereignis-Umschlag und Payload-Typen, `Wert<T>`, kanonische Form, Hash-Kette, Vertragsprüfung gegen `schemas/`, Lebenszyklus-Tabelle als Daten | 1a |
| `kalnor-sandbox` | Vertraulichkeitsklassen, Trifecta-Prüfung, plattformunabhängiger `SandboxPlan` (`plattform`), `bwrap`-Projektion (`LeseSandbox`), macOS-Seatbelt-SBPL (`seatbelt`), Windows-AppContainer-/Job-Plan (`appcontainer`), klassischer Seccomp-BPF-Filter (`SeccompDatei`) und Loopback-Egress-Proxy (`egress_proxy`) | 1a, 1c |
| `kalnor-workcopy` | Host-Seite der Overlay-Arbeitskopien (`oben`/`arbeit`), Änderungsliste, Zeilendiffs, `StandHash`, atomares Übernehmen, Verwerfen und Rückgängig (nutzt `kalnor-security`) | 1b |
| `kalnor-mcp` | Synchroner, größenbegrenzter MCP-Client für explizit freigegebene Server (Stdio/HTTP; nutzt `kalnor-security`) | 1c |
| `kalnor-desktop` | Stdio-MCP-Server (`kalnor-desktop-mcp`) für Desktop-Bedienung über Barrierefreiheits-APIs (Linux AT-SPI/KWin/Portal, Windows UI Automation, macOS AXUIElement; enthält die dokumentierte FFI-`unsafe`-Ausnahme) | 1c |
| `kalnor-ledger` | Speicher-Traits und SQLite, Projektion `request`/`billing`, Preistabellen, Berichte (nutzt `kalnor-security`, `kalnor-protocol`) | 1a |
| `kalnor-lifecycle` | Zustandsmaschine, Lease mit Epoche, CAS, Abbildung Endstatus auf Zustand (nutzt `kalnor-protocol`, `kalnor-ledger`) | 1a |
| `kalnor-runner` | Supervisor (cgroup v2 je Lauf, pidfd), PID-Datei, Waisen-Recovery, Rohstrom, Backend-Adapter `claude`, `codex` und `agy` (`docs/runner-claude.md`, `docs/runner-codex.md`; nutzt `kalnor-security`, `kalnor-protocol`, `kalnor-ledger`, `kalnor-lifecycle`, `kalnor-sandbox`) | 1a, 1b |
| `kalnor-provider` | Eigener Adapter für OpenAI-Chat- und Anthropic-Messages-APIs (`deepseek`, `kimi`, `anthropic-api`, eigene Registry-Anbieter, `local`) mit eigener Werkzeugschleife, Kontext-Hygiene und Sandbox-Werkzeugkind (`docs/provider.md`; nutzt `kalnor-security`, `kalnor-protocol`, `kalnor-sandbox`, `kalnor-workcopy`, `kalnor-ledger`, `kalnor-lifecycle`, `kalnor-runner`) | 1b |
| `kalnor` | Haupt-Binary: CLI, Chat, Auftragsketten, Router, MCP-Broker, Git-Worktrees, lokale Server, Wissen, Hooks, UI-Check, Standards und lokale Web-Arbeitsfläche (Axum im Modul `web`, Tokio zusätzlich im D-Bus-Proxy) | 1a |

Später kommen `medien`, `router`, `wissen`, `abnahme`,
`orchestrator` und `evals` dazu, eingeordnet nach Gesamtplan 4.1.

## Ereignisprotokoll

- Umschlag: `schema_version`, `run_id`, `seq` (lückenlos ab 0), `ts`
  (RFC 3339 UTC mit `Z`), `type`, `actor_id`, `payload`, `prev_hash`.
  In Rust ist das ein `struct` mit typisiertem Payload als `enum` (serde
  `tag = "type"`, `content = "payload"`).
- Typ und Payload sind fest aneinander gebunden: Ein Ereignis mit
  unpassendem Payload ist nicht darstellbar. Alle Typen lehnen unbekannte
  Felder ab.
- Kanonische Form: `serde_json::Value` ohne `preserve_order` (Schlüssel
  sortiert), kompakt serialisiert. `prev_hash` ist sha256 (hex) über die
  kanonische Form des Vorgängers. Gehasht wird der gegen das Schema
  validierte Rohwert, nie eine Neuserialisierung, sonst fallen unbekannte
  Felder still weg. Genesis sind 64 Nullen.
- `ts` wird als RFC 3339 geparst, nicht nur per Muster geprüft.
- Ein `usage`-Ereignis steht für genau eine physische Anfrage an den
  Anbieter und trägt deren Verbrauch als Delta. Dazu kommen der Anbieter
  (`provider`), dessen Anfrage-ID, falls bekannt, und das Usage-Rohobjekt
  unverändert. Ein Backend, das Zählerstände je Thread meldet (Codex),
  rechnet im Adapter in Deltas um. Bei einem Resume holt sich der Adapter
  den letzten Stand der Session aus dem Ledger. Springt ein Zähler zurück,
  wird das Delta `unknown`. So muss die Projektion nichts raten.
- Lebenszyklus-Entscheidungen werden als `run_resolved` protokolliert
  (`state` plus nicht-leerer `reason`), nie als `unknown`. `unknown` bleibt
  für nicht erkannte Rohzeilen eines Backends reserviert.
- Der Auftrag selbst steht im Ledger: `kalnor run` schreibt `task_submitted`
  mit `{prompt: string, access?: "none"|"read"|"write"|"execute"}` (woertlich,
  inklusive Sonderzeichen) als erstes Ereignis nach `routing_decision` und vor
  `run_started`. `access` fehlt bei importierten Altereignissen. Der Speicher
  erlaubt `anhaengen` unabhaengig vom Lauf-Zustand; so bleibt der Prompt auch
  erhalten, wenn der Backend-Start fehlschlaegt. Die Arbeitsflaeche bezieht
  daraus Titel und Auftrag; der Audit-Log bleibt ohne Prompts.
- Uebernehmen und Verwerfen der Arbeitskopie werden als `changes_applied`
  (`session_id`, `files_new`, `files_changed`, `files_deleted`, `bytes`,
  `conflicts_overridden`) bzw. `changes_discarded` (`session_id`, `files`)
  protokolliert; sie haengen am letzten Lauf der Unterhaltung. Ab contract
  0.17.0 tragen beide optional `entries` (`path`, `kind`, `size`) mit der
  Dateiliste; daraus und aus Werkzeugaufrufen und der Arbeitskopie baut
  `ergebnisse` (Kernfunktion, CLI `files`/`export`/`open`, Web `/results`) die
  Ergebnisliste.
- Schreibende MCP-Werkzeuge brauchen eine Freigabe je Aufruf:
  `approval_requested` (`approval_id`, `call_id`, `server`, `tool`, `input`)
  und `approval_decided` (`approval_id`, `decision`, `decided_by`), contract 0.16.0.
- `seq` und `prev_hash` vergibt ausschließlich der Speicher.
- Lauf-IDs sind `run_` gefolgt von 32 Hex-Zeichen aus kryptografischem Betriebssystem-Zufall (`getrandom`). Das
  Schema erzwingt dieses Format.

## Vertraulichkeit

Die Klasse (`local`, `subscription`, `external`) gehört zum Projekt oder
Auftrag und legt fest, wohin dessen Daten dürfen. `confidentiality.json`
kennt neben `projects` (auch `<parent>/<name>` und Vererbung auf
Unterordner) und `tasks` optional `default_class`; ergänzend liefern die
Wissens-Scopes aus `sources.json` (`private`/`work` -> `subscription`,
`public` -> `external`) eine Untergrenze. Diese Projekt-/Scope-Klasse wirkt
als verbindlicher Floor (Exit 3) sowohl in `kalnor run` (einschließlich
Provider-Läufen mit `--class external`) als auch in `kalnor chain run` und
lässt sich per `--class` nur verschärfen, nie herabstufen. Anbieter-Schlüssel
(`DEEPSEEK_API_KEY`, `KIMI_API_KEY` usw.) liest ausschließlich der
Supervisor-Elternprozess aus Prozess-Umgebung oder `~/.config/kalnor/secrets/keys.env`
(keine Symlinks); Kindprozesse und Sandboxen erben sie nie.

Die drei Trifecta-Faktoren (private Daten, nicht vertrauenswürdiger Inhalt,
Exfiltrationsweg) werden statisch vor Laufstart über `catalog.v1.json` und
zur Laufzeit zustandsbehaftet im Broker/`Werkzeugsatz` (Contextual Policy)
geprüft: Sobald in einer Sitzung unvertrauter Inhalt (`provides_untrusted`,
Recherche, Laufnetz) gelesen wurde, verlangt jeder Aufruf auf einem Server
mit `can_send` ausdrückliche Einzelfreigabe (`ASK`), selbst für als lesend
deklarierte Werkzeuge oder aktive Desktop-Sitzungsfreigaben.

## Speicher

- Traits `EventStore` und `StateStore`, synchron. SQLite (rusqlite,
  bundled) ist die erste Umsetzung, Postgres später hinter denselben
  Traits. Nur das SQLite-Modul kennt rusqlite.
- WAL, `synchronous=FULL`, `busy_timeout` 10 s, `BEGIN IMMEDIATE` beim
  Schreiben. Trigger erzwingen append-only.
- Schema-Version über `PRAGMA user_version`, beginnend bei 1. Eine neuere
  Datenbank wird abgelehnt.
- Kopf je Lauf (`last_seq`, `head_hash`, `count`), damit auch das
  Abschneiden am Ende auffällt.

## Lebenszyklus

Die Zustände und erlaubten Übergänge stehen in `schemas/lifecycle.json`
und werden zur Übersetzungszeit eingebettet. Der Zustandsspeicher im
`ledger` setzt die Invarianten selbst durch. Ein Zustand ändert sich nur
über einen Übergang, und der prüft die Tabelle, schreibt per CAS auf
Revision und Epoche und protokolliert, alles in einer Transaktion. Einen
Schreibweg daran vorbei gibt es nicht. Wo zu einem Übergang ein Ereignis gehört
(Abschluss, Recovery, Auflösen), schreibt der Speicher beides in derselben
Transaktion. Dazwischen gibt es keinen Absturzzustand, und eine Wiederholung
erzeugt kein zweites Ereignis. Eine abgelaufene Lease gilt als
frei. Das Crate `lebenszyklus` baut darauf die Abläufe: Lauf starten und
abschließen, `run_finished`-Status auf genau einen Lauf-Zustand abbilden,
`unknown` auflösen. Ein nie gestarteter Lauf (`queued`) wird bei `recover`
direkt nach `cancelled` überführt; dafür gibt es kein Orphaned-Ereignis,
sondern ein `run_resolved`-Ereignis. Auch `aufloesen` schreibt ein
`run_resolved`-Ereignis mit Zielzustand und Grund. `recover` kann die Lease
nur brechen, wenn der Aufrufer den nachweislich toten Owner mitliefert; die
Epoche steigt dabei um eins, und ein späterer Schreibversuch mit der alten
Epoche wird abgelehnt.

## Runner und Supervisor

- Jeder Lauf bekommt eine eigene cgroup v2 unter der cgroup des
  Supervisors (`<eigene cgroup>/kalnor/<run_id>`). Der Kernel führt die
  Mitgliedschaft vollständig, auch für Enkel mit `setsid` und für Prozesse,
  die umgehängt wurden. Eine Baumsuche über `/proc` und einen Subreaper gibt
  es nicht. Voraussetzung ist cgroup v2 mit `cgroup.kill` und einer
  beschreibbaren eigenen cgroup, also eine systemd-Nutzersitzung oder ein
  Dienst mit `Delegate=yes`. Fehlt das, bricht der Start mit klarer Meldung
  ab, ohne Rückfall.
- Das Kind startet über das eigene Binary als Trampolin: Es trägt sich in
  `cgroup.procs` der Lauf-cgroup ein und führt dann per `exec` das Programm
  aus. Nach dem Eintrag schreibt das Trampolin eine feste Markerzeile auf
  stdout und flusht sie; der Supervisor liest diese Zeile vor dem Start der
  Pumpen als Beitrittsbestätigung. Der Marker erreicht weder das Ziel noch
  den Rohstrom. So ist kein Prozess des Laufs je außerhalb der cgroup. Die
  Umgebung ist bereinigt (Allowlist), dazu kommt eine eigene Prozessgruppe
  (`process_group(0)`).
- Beenden: Endet die Kindwurzel, wird sie sofort eingesammelt und ihr
  Exitstatus festgehalten; die Identität aller Mitglieder kommt aus der
  cgroup. Ist die Lauf-cgroup danach leer, wird sie sofort per `rmdir`
  entfernt. Bleiben Mitglieder, folgt der geordnete Pfad: Nachlauffrist für
  die Ausgabe, SIGTERM an alle Mitglieder (über pidfd, mit Prüfung, dass der
  Prozess noch in der Lauf-cgroup ist), Frist, dann `cgroup.kill`, Warten
  auf `populated 0` mit Frist, `rmdir`. Bleibt etwas übrig, wird es
  gemeldet. Ein Wächter-Thread setzt Timeout und ein Abbruch-Handle durch,
  auch wenn der Leser blockiert. Er wirkt schon während des Beitritts: Endet
  das Kind nach seinem SIGTERM vor dem Handschlag, schließt der Lauf über
  den normalen Beendenpfad als Abbruch bzw. Zeitlimit ab, nicht als
  Beitrittsfehler.
- Die PID-Datei wird vor dem Start des Kindes geschrieben (Pfad der
  cgroup, Supervisor-PID und Starttime) und danach um das Kind ergänzt:
  atomar, mit fsync von Datei und Verzeichnis. `recover` prüft, ob der
  Supervisor lebt, mit drei Werten: tot, lebt, unbekannt. Ist er tot,
  beendet `recover` die Lauf-cgroup über `cgroup.kill` und meldet die
  Aktion; ist die cgroup bereits verschwunden, gilt das als sicherer
  Recovery-Fall. Der Aufrufer setzt den Lauf auf `unknown` mit einem
  `run_finished`-Ereignis vom Status `orphaned` und loescht die PID-Datei
  erst nach diesem Ledger-Schritt. Ein zweiter Aufruf ändert nichts.
- Bleiben nach einem Lauf Prozesse übrig, schlägt das Aufräumen fehl oder
  wird die cgroup nicht entfernt, endet der Lauf als `error` mit einem
  bekannten `detail`; `succeeded` ist in diesen Faellen ausgeschlossen.
- Jeder Fehlerpfad und jede Panik beendet die Lauf-cgroup (Guard).
- Ausgabe: Gelesen wird zeilenweise mit Gegendruck, das Kind blockiert und
  es geht nichts verloren. Die Zeilenlänge ist begrenzt; längere Zeilen
  werden als gekennzeichnete Teile weitergereicht; jedes Teil trägt
  `zeile_endet`, damit der Adapter Teile je Kanal wieder zusammensetzen kann.
  Ein Lesefehler ist kein
  EOF. Der Rohstrom liegt zstd-komprimiert in einem eigenen Verzeichnis,
  und das Aufräumen löscht dort nur eigene Rohstromdateien.
- Ein Backend-Adapter übersetzt den Strom einer CLI in typisierte
  Ereignisse. Jede Zeile ist entweder als Ereignis oder als gezaehlte
  redundante Teilzeile zugeordnet; verlustfrei ist der Rohstrom. Die
  Abo-Policy wird hart geprüft: bei `claude` keine `ANTHROPIC_*`, kein
  `CLAUDECODE`, keine `CLAUDE_CODE_*` ausser
  `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, kein `--bare`; bei `codex` kein
  `OPENAI_*`, kein `CODEX_API_KEY`, kein
  `--dangerously-bypass-approvals-and-sandbox`, kein `-c model_provider=`.
  Beide Adapter laufen über denselben Lauf-Kern (`crates/runner/src/gemeinsam.rs`).

### Windows-Grenze des Runners

Unter Windows baut das Runner-Crate die Offline-Mapper für agy, Claude und
Codex sowie die Rohstromverarbeitung. Der Windows-Build exportiert keine
Start- oder Recovery-API und die Windows-CLI bietet dafür keine Befehle.

Der bereits für vertrauenswürdige Hilfsprozesse eingesetzte
`win-custody`-Launcher kann das Ziel mit `PROC_THREAD_ATTRIBUTE_JOB_LIST`
direkt im Job und zunächst suspendiert erzeugen. Ein synthetischer
Windows-Test bestätigt, dass die Job-Grenze schon beim ersten direkten
Kindstart greift. Ein expliziter Abbruch nach Timeout und ein Ende des
Supervisors ohne Rust-Destruktoren terminieren im Test jeweils die
Prozesswurzel und deren direkt erzeugtes Kind. Die Prüfung wartet auf
offene Handles. PID und Erstellungszeit sind nur Metadaten.
[Microsoft Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)

Der Job verwaltet seine Mitglieder. Von anderen Diensten oder Brokern
erzeugte Prozesse sind durch diesen Test nicht erfasst. Ein vollständiger
Runner braucht zusätzlich einen Nachweis der Datei-, Netzwerk- und
Prozessgrenzen. AppContainer kann ohne separates Benutzerkonto einen
isolierten Prozess starten. Die für Kalnor nötigen ACLs, Fähigkeiten und
die Verträglichkeit mit den Backends sind separat abzunehmen.
[Microsoft AppContainer isolation](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)

Ein nativer Windows-Test startet eine Kopie des eigenen Testprogramms
in einem neuen AppContainer ohne optionale Fähigkeiten und innerhalb des
Jobs. Der Parent prüft den AppContainer-Token vor dem Fortsetzen. Das
Programm liest eine ausdrücklich freigegebene Fixture, erhält bei einer
zweiten Datei Zugriff verweigert und kann die Lesefreigabe nicht für einen
Schreibzugriff verwenden. Eine Verbindung zu einem zuvor vom Parent
erreichbar geprüften Loopback-Listener kommt innerhalb der Frist nicht
zustande. Der Test nutzt keine externe Netzwerkadresse und löscht sein
AppContainer-Profil und die Fixture-Dateien.

`win-custody` 0.1.6 startet einen gewöhnlichen AppContainer. ACLs für
`ALL APPLICATION PACKAGES` bleiben wirksam. Der Test weist daher keine
vollständige Pfad-Allowlist nach. Pfadfreigaben ändern die ACL der Datei
dauerhaft, auch nach Profilende. Ein möglicher Port nutzt pro Lauf ein
frisches Profil und gewährt Zugriff ausschließlich in einem eigenen
Staging-Baum. Hostpfade und bestehende ACLs dürfen dabei unverändert
bleiben. Der Mindestnachweis für eine striktere Allowlist ist LPAC mit
`PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY` und
`PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT`. Der hier eingesetzte
Launcher bietet diesen Modus noch nicht. Zusätzlich offen sind
schreibbare Arbeitskopien, IPC/Broker-Zugriffe, Netzwerk über IPv4/IPv6
außerhalb von Loopback, kontrollierter Backend-Zugriff und Cleanup nach
einem Abbruch zwischen Profilanlage und regulärem Aufräumen.
[Microsoft Launch an AppContainer](https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer)

Der LPAC-Aufruf muss das Opt-out zusammen mit
`SECURITY_CAPABILITIES`, der Handle-Liste und der Job-Liste beim selben
suspendierten Prozessstart setzen. Die in Kalnor verwendete
`win-custody`-Version besitzt dafür weder einen LPAC-Schalter noch
eine öffentliche Schnittstelle für dieses Attribut. Die Konstanten
in `windows-sys` liefern keine sichere Aufrufschicht. Die
Raw-Attribute der Rust-Standardbibliothek sind instabil und verlangen
für den fremden Attributwert einen `unsafe`-Aufruf.
[Rust Windows process attributes](https://doc.rust-lang.org/src/std/os/windows/process.rs.html)

Microsoft MXC ist ebenfalls kein freigegebener LPAC-Ersatz. Sein
stabiler Policy-Vertrag 1.0 nutzt für Windows ProcessContainer nur PSEC.
Diese API bietet laut Microsoft keinen LPAC-Token-Schalter. Frühere
MXC-AppContainer-Backends sind separat zu bewerten und dürfen nicht als
Fallback für diesen Vertrag gelten.
[MXC Policy 1.0](https://github.com/microsoft/mxc/blob/main/docs/containment-policy/1.0.0/policy.md)
[MXC native PSEC capability limits](https://github.com/microsoft/mxc/blob/main/docs/learning-mode/capabilities.md)

Die kleinste geeignete Bibliothekserweiterung ist ein typisierter LPAC-Modus
im bestehenden Launcher. Sie muss das DWORD bis zur Prozesserzeugung
besitzen und bei einem Attribut- oder Startfehler geschlossen abbrechen.
Sobald der Modus verfügbar ist, braucht der Nachweis zwei frische
Testprofile und einen expliziten `ALL APPLICATION PACKAGES`-Lese-ACE
auf einer synthetischen Datei. Der gewöhnliche AppContainer muss sie
lesen können, LPAC muss dort Zugriff verweigert erhalten. Eine
profilgebundene zweite Testdatei bleibt für beide als Positivkontrolle
lesbar. Profile und Fixture-ACLs gehören ausschließlich dem Test.

Vor einer Runner-API fehlen außerdem der begrenzte, verlustfreie
Ausgabenachlauf mit Gegendruck, der Nachweis eines leeren Jobs nach
Cleanup und die persistente Recovery. Ein späterer Lauf muss
Supervisor-Identität und Job-Zugehörigkeit nachweisen und darf aus einer
PID-Datei allein keine Prozesse beenden. Der Adapter-Laufkern braucht
weiterhin einen Windows-Ledger-Schreibpfad mit nachgewiesener Sperre,
Schutz und Dauerhaftigkeit.

## Lese-Sandbox

`LeseSandbox` (Crate `sandbox`) baut aus einer Beschreibung die
`bwrap`-Argumentliste: `--unshare-all` (Netz nur mit `netz`), `/usr`
schreibgeschützt, `/bin`, `/lib`, `/lib64`, `/sbin` als Symlink nach `usr/…`
oder schreibgeschützt, `/etc` (bei der Ausfuehren-Stufe nur eine feste
Auswahlliste, sonst ganz), `/proc`, `/dev`, leere tmpfs für `/tmp` und
`home`, danach die freigegebenen Pfade, optional Toolchain-Pfade und das
Arbeitsverzeichnis. Fuer die Provider-Arbeitskopie wird das
Arbeitsverzeichnis per `bwrap --overlay-src`/`--overlay` bzw.
`--ro-overlay` ueberlagert. Der
Supervisor bleibt unverändert: Ein Runner setzt `programm = /usr/bin/bwrap`
und `argumente = <bwrap-args> -- <Ziel> <args>`; das Trampolin ruft `exec`
auf bwrap auf.

Geprüft wird vor dem Bau: alle Pfade absolut und ohne `..`; das
Arbeitsverzeichnis ist weder `/` noch `home`; keine eingeblendete Quelle
enthält `home`; keine liegt in einem verbotenen Pfad oder ist gleich einem
(Komponentenvergleich, auf kanonischen Pfaden, sodass Symlinks auf `~/.ssh`
scheitern). `~/.ssh` und `~/.gnupg` sind immer verboten. Enthält eine Quelle
(Arbeitsverzeichnis, Binds, Toolchain, `/usr`, `/etc`) dagegen einen
verbotenen oder in `ausblenden` genannten Pfad, bleibt sie erlaubt: nach allen
Binds und Overlays überdeckt die Sandbox den vorhandenen Pfad (kanonisch,
unter der Quelle, wie er im gebundenen Baum erscheint) mit einem leeren,
nur lesenden `tmpfs` (Verzeichnis) bzw. `/dev/null` per `--ro-bind` (Datei,
Lesen scheitert mit EACCES, da die Bindung `nodev` ist). Die Maske ist
absichtlich nicht beschreibbar und liegt über dem Overlay, nie in dessen
oberer Schicht.

Härtung (Sicherheitsreview 2026-11-12, `docs/arbeitskopie-spec.md`): jedes
tmpfs hat eine Obergrenze (`/tmp` 1 GiB, `home` 2 GiB, `/dev/shm` 256 MiB,
`/etc` der schmalen Sicht 1 MiB), `/dev` ist nach dem Anlegen nur lesbar.
`bwrap_argumente_mit(Haertung, ...)` ergänzt `--unshare-user
--disable-userns` und `--new-session`; `bwrap_argumente` ohne Härtung bleibt
für Backends mit eigener Sandbox (Codex). Die Provider-Stufen `read` und
`write` laufen mit beidem, `exec` nur mit `--new-session`, weil das
Kind dort User-Namespaces für die innere Sandbox braucht.

Grenzen: bwrap braucht unprivilegierte User-Namespaces (unter Ubuntu 24.04+ muss AppArmor unprivilegierte User-Namespaces fuer `/usr/bin/bwrap` erlauben oder `kernel.apparmor_restrict_unprivileged_userns=0` gesetzt sein); Overlays verlangen
mindestens `bubblewrap >= 0.9.0`. Die Sandbox ist für die Klasse `external` vorgesehen. Der
Runner von claude und codex nutzen sie seit R20 immer (kein eigener Schalter,
`kalnor run --access none|read|write|exec` leitet alles ab, siehe
`docs/runner-codex.md`, `docs/runner-claude.md`). Bei claude liegt die
Sitzungsablage unter `KALNOR_DATA/claude-sessions/<kodierter Pfad>` und
erscheint in der Hülle als `~/.claude/projects`. Beide schreiben in die
Overlay-Arbeitskopie, nie direkt ins Projekt (`docs/arbeitskopie-spec.md`,
Abschnitt R20).

### Plattformgrenze der Sandbox

Die Vertraulichkeitsklassen und die Trifecta-Prüfung sind auch auf Windows
verfügbar. Der Startpfad bleibt an Linux gebunden: Auf anderen Plattformen
brechen die bwrap-Aufrufplanung und die Anlage des seccomp-Filters vor
Dateizugriff und Prozessstart mit einem Plattformfehler ab.

Für native Windows-Läufe fehlen eine nur auf freigegebene Pfade begrenzte
Dateisicht mit getrennten Änderungen, die Isolation von Netzwerk und
Zugangsdaten sowie ein Supervisor, der den gesamten Kindprozessbaum bei
Abbruch beendet. Die innere Isolation muss zusätzlich den
Werkzeugprotokoll-Kanal vor ausgeführten Befehlen schützen. Ein Windows-Start
setzt den Nachweis all dieser Grenzen voraus.

## Provider-Pfad

Bei DeepSeek, Kimi und lokalen Modellen führt Kalnor die
Werkzeugschleife selbst. Codex und Claude stehen dabei nicht dazwischen.
Grundlage sind die jeweiligen offiziellen Provider-API-Dokumentationen.

- **Trennung von Schlüssel und Werkzeugen:**
  - Der Kalnor-Prozess hält den API-Schlüssel und spricht HTTPS
    (`ureq`, synchron).
  - Die Werkzeuge laufen in einem eigenen Kind: `kalnor` im versteckten
    Werkzeug-Modus, in der Lese-Sandbox ohne Netz, in einer eigenen
    Lauf-cgroup, über den vorhandenen Supervisor gestartet.
  - Eltern und Kind sprechen JSON-Zeilen über stdin und stdout.
  - Das Kind sieht weder den Schlüssel noch das Netz. Es sieht nur, was
    die Sandbox einblendet.
- **Protokoll Kind–Eltern:** Der Eltern-Prozess liest Antwortzeilen mit
  fester Obergrenze (300 KiB), ordnet jede Antwort über eine laufende
  Nummer der Anfrage zu und beendet das Kind bei jeder Abweichung (zu lange
  Zeile, ungültiges JSON oder UTF-8, falsche Nummer, Zeile ohne Anfrage); der
  Lauf endet mit klarem Fehler. Das Kind setzt sich auf nicht dumpbar und
  senkt `RLIMIT_NPROC` (512), `RLIMIT_FSIZE` (2 GiB), `RLIMIT_NOFILE` (1024).
  Die Wartefrist auf eine Antwort ist 30 s, bei `execute_command`
  `timeout_s` plus 15 s; das Warten bricht beim Abbruch-Handle sofort ab.
- **Innere Sandbox je Befehl:** `execute_command` startet den Befehl in
  einem zweiten bwrap im Kind (eigener User- und PID-Namespace, frisches
  `/proc`, `--die-with-parent`, `--new-session`, `--disable-userns`, Sicht
  `--dev-bind / /`, also dieselbe wie im Kind). Der Befehl sieht das Kind
  nicht und kann keine Protokollzeilen fälschen; mit dem Namespace enden
  auch abgekoppelte Enkel. Ausgabe: ein Strom, während der Laufzeit gelesen,
  je 32 KiB Anfang und Ende. Nach jedem Befehl und Schreibwerkzeug (bei
  Befehlen auch alle 5 s) prüft der Eltern-Prozess die Größe von `oben`
  (10 GiB); eine Überschreitung beendet den Lauf mit Fehler.
- **Sitzung:** Der Verlauf wird nach jeder Modellrunde und bei jedem Ende
  gespeichert, auch nach Fehler oder Abbruch; offene Werkzeugaufrufe werden
  mit "abgebrochen" abgeschlossen. Ein Folgeauftrag mit `--resume` geht damit
  auch nach einem gescheiterten Lauf.
- **Restrisiko & Seccomp-Status:** Ohne cgroup-Grenzen für Speicher und CPU (R17) kann ein
  Befehl bis zum Fristablauf Rechenzeit verbrauchen und im Rahmen der
  tmpfs-Grenzen (zusammen gut 3 GiB) Arbeitsspeicher belegen; `oben` kann
  zwischen zwei Größenprüfungen (5 s) anwachsen (höchstens 2 GiB je Datei,
  Schreibgeschwindigkeit der Platte). Der klassische Seccomp-BPF-Filter
  (`kalnor_sandbox::seccomp`, `--seccomp 3`, Sperrliste für `x86_64` und
  `aarch64`) ist im Provider-Werkzeugkind (`crates/provider/src/werkzeug_kind.rs`,
  in jeder Zugriffsstufe) und in der Prüf-Sandbox der Auftragsketten
  (`crates/kalnor/src/kette/pruefung.rs`) aktiv; in den CLI-Hüllen
  (`claude`, `codex`, `agy`) ist ein Seccomp-Filter dagegen noch offen.
  `RLIMIT_NPROC` zählt je Namespace und deckt keine Speicherlast durch viele
  Prozesse ab.
- **Sandbox:** Ein Backend der Klasse `external` läuft immer in der
  Lese-Sandbox, abschalten lässt sich das nicht. Ein Auftrag mit
  strengerer Klasse (`subscription`, `local`) wird für ein solches Backend
  abgelehnt (Exit 3). Lokale Modelle haben die Klasse `local`.
- **Werkzeuge:** lesen (`read_file`, `list_directory`, `find_files`, `search`,
  dazu elternseitig `update_plan`) ist immer da; `write` ergänzt `write_file`/`replace_file`,
  `exec` zusaetzlich `execute_command` (Exit-Code `!= 0` wird ehrlich als
  `is_error` mit realem `exit_code` gemeldet). Schreiben und Ausfuehren
  laufen ueber die Overlay-Arbeitskopie, nie direkt im Arbeitsordner.
- **Kontext-Hygiene und Führung:** Optionales `AGENTS.md` (max. 8 KiB, kein
  Symlink, gefiltert) ergänzt den System-Prompt; Tier-1-Pruning (>55%) und
  Tier-2-Kompaktierung (`[KONTEXT-HANDOFF ...]`, proaktiv >=75% / reaktiv bei
  `ContextLength`), `FestfahrWaechter` sowie gestaffelte Rundenbudgets (20/30/40)
  sichern lange Läufe (`crates/provider/src/kontext.rs`).
- **Arbeitskopie:** Beim ersten Lauf mit `--access write|exec`
  legt der Provider eine Arbeitskopie unter
  `KALNOR_DATA/worktrees/<session_id>/` an; `oben`/`arbeit` werden per
  bwrap-Overlay eingeblendet, der echte Ordner bleibt unveraendert. `read`
  nutzt bei vorhandener Arbeitskopie dieselbe Projektion nur lesend. Ein
  zweiter gleichzeitiger Lauf derselben Unterhaltung scheitert an der
  `flock`-Sperre.
- **Schleife:**
  - Die Grenzen je Lauf sind Runden, Tokens, Zeit und das Abbruch-Handle.
  - Jede API-Antwort ergibt genau ein `usage`-Ereignis. Darin stehen der
    Anbieter, die Antwort-`id` als `provider_request_id`, die Zähler und
    das Usage-Rohobjekt.
  - Das Reasoning wird je Anbieter so zurückgegeben, wie die Doku es
    verlangt: bei DeepSeek `reasoning_content` in jeder Folgeanfrage mit
    Tools, bei Kimi K3 die Assistant-Nachricht unverändert.
  - Den Text des Reasoning speichert das Ledger nicht als eigenes
    Ereignis. Er liegt im Rohstrom der Anfragen und Antworten.
- **Fehler:**
  - 429 wegen Rate-Limit und 5xx werden mit begrenzter Pause wiederholt.
  - Leeres Guthaben (DeepSeek 402, Kimi 429 `exceeded_current_quota_error`)
    und 4xx brechen sofort mit `error` ab. Das wird nie wiederholt.
- **Abbruch:** Jede HTTP-Anfrage laeuft in einem Arbeitsfaden; die
  Hauptschleife wartet mit 20-ms-Frist am Kanal und bricht bei gesetztem
  Abbruch-Handle sofort als `killed` ab. Die verwaiste Anfrage darf mit dem
  Prozess enden und schreibt danach nichts mehr ins Ledger.
- **Kosten:** Die Preistabelle kennt Zeitfenster (DeepSeek Peak und
  Off-Peak) und Fenster nach Promptlänge (Haiku 5.5, Schwelle 100.000 Tokens).
  Den Preis bestimmt der Zeitpunkt der Antwort bzw. die Promptlänge des
  Requests. Ohne belegten Preis oder bei unbekannter Promptlänge bleibt der
  Wert `unknown`.
- **Rohstrom:** Jede Anfrage und jede Antwort wird als eine JSON-Zeile
  zstd-komprimiert unter `roh/` abgelegt, ohne Schlüssel und ohne
  Authorization-Header.

## Arbeitskopie

Alle Backends (deepseek, kimi, lokal sowie seit R20 claude und codex in der
bwrap-Hülle mit Projektion) schreiben nie direkt in den echten Arbeitsordner. Beim ersten Lauf mit `--access write|exec`
entsteht `KALNOR_DATA/worktrees/<session_id>/` mit `oben/` (upperdir),
`arbeit/` (workdir), `meta.json` und `sperre` (Rechte 0700/0600). Im
Werkzeug-Kind wird der echte Ordner per bwrap-Overlay projiziert: die Basis
liegt unten, `oben` darueber; `write`/`exec` haengen `oben` als
beschreibbare obere Schicht ein, `read` nutzt bei vorhandener Arbeitskopie
dieselbe Sicht nur lesend. Die Sperre wird waehrend des Laufs gehalten;
Uebernehmen, Verwerfen und ein zweiter Lauf scheitern solange klar.

Der Host ermittelt die Aenderungen aus `oben` gegenueber der Basis (neu,
geaendert, geloescht, ignoriert, gesperrt, Konflikt) und liefert Diff und
Kandidatenstand. `kalnor apply <run_id>` wendet die uebernehmbaren
Eintraege an und schreibt `changes_applied`; `kalnor discard <run_id>`
legt die Schichten leer neu an und schreibt `changes_discarded`.
`kalnor changes <run_id>` zeigt den Stand. Details und Härtung stehen
in `docs/arbeitskopie-spec.md`.

Ignoriert bleiben in einem Git-Arbeitsbaum genau die Pfade, die
`git check-ignore` meldet. Ohne Git-Arbeitsbaum gilt stattdessen eine feste
Liste bekannter Cache-Ordner: `target` nur, wenn im selben Ordner eine
`Cargo.toml` liegt (Kandidatenstand; bei gelöschten Pfaden die Basis), sowie `node_modules`, `__pycache__`,
`.pytest_cache`, `.mypy_cache` und `.venv`. Diese Einträge bleiben in der
Arbeitskopie und werden beim Übernehmen übersprungen.

## Auftragsketten (R21)

Spezifikation und Entscheidungen: `auftragsketten-spec.md`. Eine Kette ist ein eigener Lauf mit
Backend `chain` (der Ketten-Supervisor in `kalnor chain run`) und steuert Planen, Umsetzen, Prüfen,
Review und höchstens eine Reparatur. Jeder Modellschritt ist ein `kalnor run`-Kindprozess mit
Schrittfreigabe (Nonce über stdin, Datei unter `chains/<id>/steps/`), frischer Session und
`parent_run_id` = Ketten-ID; alle Schritte teilen die Ketten-Arbeitskopie (`wc_`-ID, nie
umbenannt). Der Host prüft, nicht das Modell: Pfadregel je Schritt, Prüfbefehle in einer eigenen
Sandbox, Basis-Baum- und Kandidaten-Hash an festen Stellen, Plan- und Review-Verträge. Hostbefunde
gewinnen immer über ein Modell-`pass`.

Persistente Zustände: `chains/locks/<hash>.json` (Reservierung je Arbeitsordner, flock-geschützt,
fällt nur nach bestätigtem Aufräumen), `chains/<id>/owner` (PID, Startzeit, Lease-Epoche),
`cancel_requested`, `steps/` (Freigaben, `.child`), `checks-pid/` und `checks/`. `kalnor recover`
räumt Ketten mit totem Owner auf (Überlebende beenden, `orphaned`, Reservierung freigeben) und
setzt nie fort. Der Aufbau im Code: `kette/supervisor.rs` (Ablauf), `schritt.rs` (Kindprozess,
Budget, Aufräumen), `prompts.rs`, `anzeige.rs` (`chain status`), `auswertung.rs` (`chain report`), `wiederherstellung.rs`,
`befehl.rs`; die Bausteine aus R21a daneben (`freigabe`, `reservierung`, `pruefung`, `stand`,
`pfadregel`, `plan`, `review`, `rollen`).

Router (R23, `router-spec.md`): `kette/router.rs` ist rein (Politik, `waehle`, `erklaeren`),
`kette/router_kontext.rs` die Ein- und Ausgabe darum (Politik laden, Ordnermerkmale, Messwerte,
Kontingentstatus, `KettenKontext`). Mit `chain run --route auto` (Standard seit P5; `--route fixed` ist das R21-Verhalten) holt
der Supervisor Politik, Messwerte und einen Kontingent-Snapshot einmal vor dem Start, prüft die
Besetzung (Startfehler) und entscheidet je Schrittlauf unmittelbar vor der Schrittfreigabe;
`routing_decision` steht im Ketten-Strom vor `chain_step_started`, die Schritt-Ereignisse tragen
`role_spec`, `chain_started.router` die Grundlage (Vertrag 0.19.0, additiv). Die Kosten zählen
neben echtem Geld den API-Gegenwert (Abo-Läufe zum Listenpreis, `schritt::laufkosten`).
`chain route --explain` liest die Kontingente nur lesend aus den jüngsten `quota_observed` des Ledgers
(`kontingent_aus_ledger`, kein Netz, kein Schreiben); `--max-tier`, `--allow-escalation` und
`--budget-equiv-usd` gelten nur im Modus auto.

## Arbeitsfläche (Web)

`kalnor web` liefert eine schlichte Arbeitsfläche aus: Laufliste, Lauf
starten, abbrechen, Ereignisse und Bericht ansehen. Sie ist vorgezogen aus
Phase 5 (Maintainer, 2026-11-11: "wenn es sicher ist"). Die folgenden Punkte sind
Pflicht, und ein eigener Sicherheitstest prüft jeden einzelnen.

- **Erreichbarkeit:** Der Server bindet standardmäßig an `127.0.0.1`; als Host gilt
  dann nur `kalnor.localhost:<port>`. Optional erlaubt `--bind <IP>` private RFC1918-LAN-
  oder Tailscale-CGNAT-Adressen (`100.64.0.0/10`; öffentliche IPs werden abgewiesen)
  zusammen mit `--allow-host <host>` über unverschlüsseltes HTTP für verschlüsselte
  Overlay-Netze wie Tailscale oder SSH-Portweiterleitung.
- **Anmeldung:**
  - Beim Start entsteht ein zufälliges Token mit 32 Byte aus
    `/dev/urandom`. Es liegt als JSON mit 2 Minuten Ablaufzeit in
    `KALNOR_DATA/web/token` (Rechte 0600) und gilt nur für eine einzige
    erfolgreiche Anmeldung: Danach (sowie bei Ablauf) wird die Datei gelöscht.
    Der Server hält kein Token im Speicher, sondern vergleicht bei
    `GET /login` in konstanter Zeit gegen die Datei; eine neue Anmeldung
    ohne Neustart erzeugt `kalnor web login` (oder direkt im Browser via
    `kalnor web open [--app]`) über die Port-Datei
    `KALNOR_DATA/web/port` (Rechte 0600, beim Beenden gelöscht). Die
    Token-Datei wird vor dem Anlegen entfernt und mit `create_new` (folgt
    keinem Symlink) neu geschrieben; `KALNOR_DATA` und
    `KALNOR_DATA/web` erhalten 0700.
  - Ausgegeben wird eine einmalige Anmelde-Adresse. Sie setzt ein Cookie
    `HttpOnly`, `SameSite=Strict`, `Path=/` mit einer zufälligen
    Sitzungs-ID, `Max-Age=1209600` und leitet ohne Token in der URL weiter.
    Sitzungen gelten 14 Tage ab letzter Aktivität (gleitende Verlängerung bei
    weniger als 7 Tagen Restlaufzeit), höchstens jedoch 30 Tage absolut ab
    Anmeldung; höchstens 4 Sitzungen bleiben aktiv, die älteste fällt weg.
    `POST /logout` beendet die eigene Sitzung.
  - Ohne gültige Sitzung antwortet jede Route außer der Anmeldung mit 401.
  - Tokens und Sitzungs-IDs werden in konstanter Zeit verglichen.
- **Schutz vor fremden Seiten:**
  - Der Host-Header muss genau `kalnor.localhost:<port>` sein, sonst gibt
    es 421 (Schutz gegen DNS-Rebinding).
  - Jede Aktion ist POST und verlangt einen passenden `Origin` sowie den
    Header `X-Kalnor: 1`, sonst gibt es 403.
  - Keine CORS-Header. GET ändert nie etwas.
- **Unterhaltung:** Laufdetail, Änderungen, Vorschau und Folgeaufträge nutzen
  dieselbe Auflösung vom ersten bis zum letzten Lauf; bei Verzweigungen
  folgt sie dem jüngsten direkten Zweig (bei gleichem Startzeitpunkt
  entscheidet die Lauf-ID). Folgeaufträge setzen den letzten Lauf fort.
- **Vorschau:** Ein eigener Listener bindet an `127.0.0.1`; Vorschau-Hosts
  verwenden `v-<32 hex>.preview.localhost:<port>`. Die Klasse der
  Unterhaltung stammt vom Backend des ersten Laufs. Für `local` sind
  Skripte gesperrt, ein gespeicherter Wunsch wird ignoriert und die CSP
  bleibt bei `script-src 'none'`; ein POST mit `scripts: true` ergibt 409.
  Für andere Klassen ist die Skriptfreigabe eine bewusste Wahl. Chrome 157
  setzt `webrtc 'block'` nicht durch: Die Konsole meldet die Direktive als
  unbekannt und ICE lieferte Kandidaten. Mit erlaubten Skripten kann eine
  erzeugte Seite Projektdateien ins Netz senden.
- **Ausgabe:**
  - Die API liefert nur JSON.
  - Die Seite setzt Texte ausschließlich über `textContent` ein. Ein
    Strukturtest verbietet `innerHTML`, `outerHTML`, `insertAdjacentHTML`,
    `eval`, `new Function`, `document.write`, `setAttribute`, Zuweisungen an
    `.href`/`.src`, `srcdoc`, `javascript:` und `DOMParser` in den
    eingebetteten Dateien.
  - Header auf jeder Antwort: `Content-Security-Policy: default-src
    'none'; script-src 'self'; style-src 'self'; connect-src 'self';
    img-src 'self'; base-uri 'none'; form-action 'self';
    frame-ancestors 'none'`, außerdem `X-Content-Type-Options: nosniff`,
    `Referrer-Policy: no-referrer` und `Cache-Control: no-store`.
- **Aktionen ohne eigene Laufmechanik:**
  - "Starten" führt `kalnor run` als Kindprozess aus, mit festen,
    geprüften Argumenten aus einem Formular.
  - "Abbrechen" führt `kalnor kill <run>` aus.
  - Damit gelten alle Prüfungen der CLI unverändert: Vertraulichkeit,
    Abo-Policy, Sandbox-Pflicht und Schlüssel.
  - Prompt und Pfade gehen als einzelne Argumente ohne Shell an den
    Prozess. Das Arbeitsverzeichnis muss ein existierendes Verzeichnis
    unter dem kanonisierten `$HOME` sein, aber nicht `$HOME` selbst, darf
    keinen relativ zu `$HOME` mit `.` beginnenden Pfadbestandteil enthalten
    und darf weder `KALNOR_DATA` sein noch es enthalten.
  - Die Zugriffsstufe `access` (`none`, `read`, `write`, `exec`) gilt für alle
    Backends; `kalnor run --access` leitet Werkzeuge, Regeln und Sandbox ab.
    Die cwd-Prüfung ist keine Sandbox: `claude` und `codex` laufen immer in der
    bwrap-Hülle mit Overlay-Arbeitskopie, `deepseek`, `kimi` und `local` mit
    Lese-Sandbox und Arbeitskopie. `timeout_s` muss 1–86400 sein, `model` höchstens
    128 Zeichen, `tools` höchstens 8 Einträge, der Request-Body höchstens
    64 KiB (zu groß ergibt einheitlich 413). NUL-Zeichen in `prompt`, `cwd`,
    `model` oder `tools` werden mit 400 abgelehnt. Höchstens 4
    gleichzeitig gestartete, noch laufende Kinder; danach 429.
- **Audit:** Jede Anmeldung und jede Aktion (Zeit, Aktion, Lauf-ID, Ergebnis)
  wird als JSON-Zeile in `KALNOR_DATA/web/audit.jsonl` angehängt (Rechte
  0600). Abgewiesene Anfragen stehen mit Grund und Pfad dort, Start mit
  Backend, Klasse, cwd und Lauf-ID, Fehler mit Detail. Pfade in
  Abweisungs-Audits und die stderr-Ausgabe von `kalnor kill` werden auf 200
  Zeichen gekürzt; die erste stderr-Zeile des Kindes steht nur als
  `run: <RunId>` im Audit, sonst als `unerwartete Ausgabe, <n> Zeichen`.
  401/421-Abweisungen werden auf höchstens 60 Zeilen je Minute gedrosselt.
  Prompts, Tokens und Sitzungs-IDs stehen dort nicht; Prompts stehen im
  Ledger.
- **Vertrag & UI-Quality-Gate:** `.kalnor/ui-profile.json` (`schemas/ui_profile.schema.json`) steuert im Provider-Loop (`lade_ui_profil_guide`), in der Auftragskette (`plan`/`implement`/`review`) und im Sensor `kalnor ui-check` (Web, Flutter, C#/WPF samt `--native-test`) Token-Disziplin, seitenübergreifendes Layout-Alignment (über Loopback-CDP) sowie den Schutz vor KI-Floskeln und Entwickler-Jargon (`docs/ui-check.md`).
- **Egress-Proxy (`crates/sandbox/src/egress_proxy.rs`, `crates/kalnor/src/egress.rs`):** Synchroner Loopback-HTTP/CONNECT-Proxy mit expliziter Host-/Port-Allowlist, DNS-SSRF-Sperre und Credential-Injection auf `/upstream/<route>/...`; Kindprozesse erhalten Proxy-URLs ausschließlich über `--egress-proxy`/`--egress-allow`, geprüft in den Abo-Policies (`claude`, `codex`, `agy`).
- **Zielgebundene Sitzungsfreigaben (`werkzeugsatz.rs`, `broker.rs`):** Fail-closed Argumentabgleich auf `SERVER:TARGET` samt Stopp-Datei (`POST /api/runs/{id}/target-stop`).
- **Technik:**
  - Das Modul `web` kapselt Axum und die HTTP-Runtime. Für die zwei
    Plattformadapter gelten die oben beschriebenen Tokio-Ausnahmen.
  - HTML, CSS und JS sind per `include_str!` eingebettet, ohne
    Build-Kette und ohne fremde Quellen.
  - Die Seite ist mobil zuerst gebaut: Umbruch bei 320 px, Kontrast
    mindestens 4,5:1, Bedienflächen mindestens 44 px.
  - Den Stand fragt die Seite alle 2 s über die API ab.

## CLI (1a)

`kalnor run | status | events | kill | recover | resolve | report |
changes | apply | discard`. In 1a ist der CLI-Prozess selbst der
Supervisor, einen Daemon gibt es noch nicht. Der Signal-Handler wird nur fuer `run` installiert; alle anderen
Befehle behalten das Standardverhalten. Das erste SIGINT/SIGTERM loest das
Abbruch-Handle aus, das zweite SIGINT einen harten Abbruch: der Supervisor
ueberspringt den SIGTERM-Vorlauf und sendet sofort `cgroup.kill`, danach
schliesst der Lauf regulaer ab. Die Bibliothek hat keinen globalen Zustand.
Die Exitcodes sind in `kalnor --help` dokumentiert.

## Ledger

Details zu Projektion, Deduplikation, Kostenspalten und der Abbildung
`run_finished -> Lauf-Zustand` stehen in `docs/ledger.md`.

- Die Projektion `request`/`billing` ist eine reine Funktion über
  Ereignisse. Ein Neuaufbau ergibt immer dasselbe.
- `dedupe_key` ist ein Hash über die kanonische Form von Anbieter und
  Anfrage-ID. Ohne ID wird ersatzweise über Anbieter, Session (sonst
  `run_id`), die laufende Nummer im Lauf und die Zähler gehasht. Über den
  Schlüssel wird wirklich dedupliziert, und Berichte weisen die verworfenen
  Duplikate aus.
- `actual_bill` setzt nur eine Rechnung, also ein Import. Von einer CLI
  gemeldete Kosten sind `estimate`. Das API-Listenpreis-Äquivalent
  berechnet sich aus der Preistabelle und greift nur bei genau einem
  bekannten Modell und passendem Anbieter. Ein Überlauf oder ein
  fehlender Preis ergibt `unknown`.
- Unbekanntes fließt nie in Summen ein. Berichte zählen es je Feld getrennt.

## Kontingent-Beobachtungen (R18)

Kontingent-Abfragen sind Messungen ausserhalb eines Nutzerlaufs. Sie werden
als `quota_observed` in einem eigenen, zustandslosen Systemlauf gespeichert;
dieser Lauf enthaelt ausschliesslich Messereignisse und wird weder als Auftrag
noch in Verbrauchs-/Kostenberichten projiziert. Eine eigene Tabelle wuerde
eine zweite append-only Historie und eigene Integritaetsregeln einfuehren,
waehrend der vorhandene Ereignisvertrag dieselbe Hash-Kette und Conformance
liefert. Der CLI-/Web-Kern haelt Snapshots 60 Sekunden im Speicher. Live-Abfragen
haben je Quelle ein Zeitlimit von 10 Sekunden und laufen nur bei explizitem
Abruf; `GET /api/quotas` ist die dokumentierte Ausnahme von der GET-ohne-Mutation-
Regel: Es liest Anbieterzustand und protokolliert genau diese Messung, ohne
Auftrag oder Anbieteraktion auszufuehren. `GET /api/backends` liest nur den
In-Memory-Cache.

## Geheimnisse und Datenschutz

**Was gespeichert wird und wo.** Alles liegt unter `KALNOR_DATA` (Standard
`~/.local/state/kalnor`), Konfiguration unter `KALNOR_CONFIG` (Standard
`~/.config/kalnor`). Der Hauptprozess setzt `umask 077`; Ordner sind 0700,
Dateien 0600 (Ledger, Rohstrom unter `roh/`, Session-Dateien unter
`sessions/`, Web-Token, Web-Sitzungen, `web/audit.jsonl`). Die Arbeitsfläche
bindet nur `127.0.0.1`. Kalnor speichert keine API-Schlüssel, nur die Namen
der Umgebungsvariablen. Die Schlüssel liegen in der Umgebung des Nutzers; das
Werkzeug-Kind sieht weder sie noch Geheimnis-Orte (`.ssh`, `.gnupg`,
Keyrings, `secrets/`). Secrets der MCP-Server werden in Ausgaben geschwärzt.

**Geheimnisfilter (`kalnor-security`).** Vor jedem dauerhaften Schreiben
und vor der Anzeige im Web läuft Freitext durch einen Filter:

- Werte der Variablen `DEEPSEEK_API_KEY`, `KIMI_API_KEY`,
  `KALNOR_ANTHROPIC_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` und aller
  Variablen mit Endung `_API_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`,
  `_PASSWD` sowie `AWS_SECRET_ACCESS_KEY` (ab 12 Zeichen, ohne
  Leerraum, kein absoluter Pfad) werden wortgenau durch
  `[geschwärzt:NAME]` ersetzt;
- Muster (Ersatz `[geschwärzt:<art>]`): `sk-ant-...` und `sk-...` (mit
  mindestens einer Ziffer), `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_`,
  `github_pat_`, `glpat-`, `AKIA`/`ASIA`, `xox[bpars]-`, PEM-Blöcke
  `PRIVATE KEY` (ohne `END`-Zeile nur Kopf und die folgenden Basis64-Zeilen),
  `Bearer <Token>`, `Authorization: Basic <Token>` und Zuweisungen
  (`NAME=wert`, `name: wert`, `--api-key=wert`, `"password": "wert"`, auch
  kleingeschrieben) mit `KEY`, `TOKEN`, `SECRET`, `PASSWORD`, `PASSWD` oder
  `CREDENTIAL` als letztem Namensteil (ein alleinstehendes `key` zählt nicht;
  `PRIMARY_`, `SORT_`, `CACHE_`, `PUBLIC_`, `FOREIGN_`, `PARTITION_KEY`
  ausgenommen). Der Wert braucht Ziffer und Buchstabe oder mindestens 16
  Zeichen und darf kein Platzhalter (`your-...`, `changeme`, `xxxx`), Pfad
  (`/...`) oder Funktionsaufruf sein; hinter `:` zählen nur Werte mit Ziffer
  oder in Anführungszeichen (`token: CancellationToken` ist ein Typ). In
  strukturiertem JSON (`tool_call`-Eingaben, MCP-Argumente) schwärzt ein
  Geheimnisname als Objektschlüssel den plausiblen String-Wert
  (`{"password": "..."}`, `{"env": {"DB_PASSWORD": "..."}}`). PEM-Blöcke
  gelten nur mit zusammenhängenden Base64-Zeilen bis zum passenden `END`. Escapte Zeilenenden (`\n`, `\t`, `\"`) in JSON-Text
  gelten als Wortgrenze. Zahlen werden nie ersetzt.

Angewandt wird er an diesen Stellen: Payload jedes Ledger-Ereignisses (vor
Hash-Kette und Vertragsprüfung, damit auch Claude-/Codex-Ereignisse und
Werkzeugausgaben erfasst sind), Provider-Rohstrom und Runner-Rohstrom
(zeilenweise mit Zustand für offene Schlüsselblöcke, gültige UTF-8-Abschnitte
einzeln, ungültige Bytes bleiben), Audit-Zeilen der Arbeitsfläche, die
Prüfausgabe-Datei einer Kette sowie die Antworten der Arbeitsfläche für die
Laufliste, Antworten (`/api/runs`, `/api/runs/{id}/answer`) und Ketten
(`/api/chains`), stringweise, damit Schlüsselreihenfolge und Zahlen
unverändert bleiben (auch für Altbestand im Ledger). Die Lauf-Details
(`/api/runs/{id}`) schwärzen alles außer offenen `approval_requested`-Ereignissen
(Lauf in `waiting_input`, ohne `approval_decided`): eine Freigabe darf man nur
erteilen, wenn man den Befehl vollständig sieht.
Antworten über 32 MiB werden nicht ungefiltert durchgereicht, sondern mit 413
beantwortet. Die MCP-Schwärzung nutzt dieselben Grundfunktionen.

**Rohtext für funktionale Leser.** Das Ledger ist geschwärzte Ablage und
Anzeige. Gefiltert sind alle Anzeigen: `kalnor events`, `chain status`,
`chain report`, `status` und die Arbeitsfläche. Roh bleiben nur funktionale
Pfade: die Ergebnisausgabe von `kalnor run` (für Skripte), ausgeführte
Befehle und geparste Schritttexte (Plan- und Review-Parser der Ketten),
offene Freigabeanfragen (Chat und Arbeitsfläche; entschiedene oder beendete
sind geschwärzt) und Codeblock-Downloads. Hat die Schwärzung in einem Ereignis
etwas geändert, liegt dessen Roh-Payload in `roh-text/<run_id>.jsonl` (0600,
Ordner 0700) neben dem Ledger. Jede Zeile trägt den Hash des gespeicherten
Ereignisses; `EventStore::ereignisse` setzt sie nur ein, wenn der Hash passt,
die Ablage mindestens eine Schwärzungsmarke enthält und Rohtext und Ablage bis
auf die geschwärzten Stellen gleich sind (die Stücke außerhalb der Marker
müssen in derselben Reihenfolge im Rohtext stehen). Abweichende, kaputte oder
typfremde Zeilen werden verworfen (Warnung), nie ein Lesefehler.
`ereignisse_gefiltert` filtert beim Lesen erneut (auch Altbestand). Fehlt die
Kopie, bleibt der geschwärzte Text; Schritttexte mit Marke werden nicht
verwendet, der Schritt meldet das als Detail. Ein Schreibfehler der Kopie
wird gewarnt. Die Roh-Kopien gehören in dieselbe Schutzklasse wie `sessions/`
(Modell-Historie) und werden nicht gefiltert. Rest: wer die 0600-Datei
schreiben kann, kann innerhalb der geschwärzten Stellen Text einsetzen; er
hat dann ohnehin Zugriff auf das Konto.

**Was bewusst nicht gefiltert wird.** Was an das Modell geht, bleibt
unverändert (Modell-Historie in `sessions/`, Werkzeugergebnisse an die
Schleife, `roh-text/`), sonst bricht die Arbeit. Ebenso unverändert:
Projektdateien, Arbeitskopien, Diffs, Hashes und `apply` sowie
Ergebnis-Downloads und Codeblöcke. Die `.stdout`/`.stderr`-Dateien der
Kettenschritte (Kindausgabe direkt in Dateien) sind nicht gefiltert.

**Rechte bestehender Ordner.** Beim Start prüft Kalnor Daten- und
Konfigurationsordner, sofern sie existieren: gehören sie dem Benutzer und
tragen Gruppen- oder Fremdrechte, werden sie auf 0700 gesetzt, mit einer
einmaligen Hinweiszeile. Angefasst werden nur die Wurzel und bekannte
Kalnor-Einträge im Datenordner (`ledger.sqlite*`, `extern-usage.sqlite*`,
`statusline.stamp`, `pid/`, `roh/`, `roh-text/`, `sessions/`, `web/`,
`chains/`, `approvals/`, `local-managed/`; darin alles Eigene) und die Dateien
direkt im Konfigurationsordner; nie ein fremder Baum und nie der Inhalt von
`worktrees`. Zugriff per `openat` mit `O_NOFOLLOW` und `fchmod`, Fehler
innen sind nur Warnungen. Wirkt das `chmod` der Wurzel nicht (z. B. CIFS mit
`noperm`), wird nicht abgestiegen und nichts gemeldet. Nur fremder Besitz der
Wurzel (oder ein Symlink auf fremden Besitz) bricht mit Exit 2 ab. Tests setzen
`KALNOR_CONFIG` über den Testhelfer auf einen nicht existierenden Pfad.

**Geheimnisdateien im Projekt.** `read_file`, `search` und `list_directory`
der eigenen Schleife liefern `.env`, `.env.*` (außer `.env.example` und
`.env.sample`, ebenso `.env-*`, `.env_*`, `*.env`, `.envrc`), `*.pem`, `*.key`,
`*.p12`, `*.pfx`, `*.jks`, `*.keystore`, `*.tfvars`, `*.tfstate`, `id_rsa*`,
`id_ed25519*`, `id_ecdsa*`, `id_dsa*` (nicht `.pub`), `.npmrc`, `.pypirc`,
`.netrc`, `.git-credentials`, `.docker/config.json`, `credentials.json` und
`credentials*.json` unter `.aws`, `gcloud` oder `.config` nicht, sondern
`gesperrt (Geheimnisdatei), Freigabe mit --allow-secret-files`; Suche und
Listing blenden sie mit Hinweis aus, auch über Symlinks; `replace_file` und
das Überschreiben bestehender Geheimnisdateien mit `write_file` sind ebenfalls
gesperrt (kein Inhalts-Orakel). Das Flag gilt je
Lauf (`kalnor run --allow-secret-files`, nur Provider-Adapter), es gibt
keine Dauerkonfiguration. `execute_command` kann weiter alles im Projekt
lesen; dort schützt nur der Persistenzfilter das Ledger.

**Restrisiken.** Alles, was an Cloud-Modelle geht (Prompts, gelesene Dateien,
Befehlsausgaben), verlässt den Rechner; die Filter wirken erst danach auf die
lokale Ablage. Welche Daten an welchen Anbieter dürfen, regeln die
Vertraulichkeitsklassen in `config/confidentiality.json` (`local`,
`subscription`, `external`, siehe Abschnitt Vertraulichkeit). Die Muster
erkennen keine unbekannten Schlüsselformate und keine Passwörter in
Fließtext; das Lesen über
`execute_command` ist nicht gesperrt. Sessions enthalten die Modell-Historie
ungefiltert (0600), ebenso `roh-text/`.

## Anbieter-Registry (`providers.v1.json`)

`crates/kalnor/src/anbieter.rs` lädt `config/providers.v1.json` (eingebettet, Schema
`schemas/providers.schema.json`; eingebettet sind `deepseek`, `kimi` und `anthropic-api`)
und ergänzt je `id` um `~/.config/kalnor/providers.v1.json` (`KALNOR_CONFIG`; gleiche
`id` ersetzt den eingebetteten Eintrag vollständig). Die Datei wird ausschließlich lesend
verarbeitet (keine Schreib-UI): `provider list|show|check` und die drei
`GET /api/providers…`-Routen nutzen dieselbe `Ansicht` (Parität zwischen CLI und Web),
und `run`, `chat`, `chain` (Router-Politik `router.v1.json`), `settings` sowie die
Kosten-/Berichtspfade binden sowohl die eingebetteten als auch eigene OpenAI-kompatible
Einträge aus `providers.v1.json` direkt im Laufpfad ein (mit Inline-Preisen oder
`prices.v3.json`). Eine Schlüsselvariable ist an genau einen Origin (Schema, Host, Port)
gebunden, der Schlüssel selbst steht nie in der Datei und wird nur auf Vorhandensein
geprüft. Der HTTP-Client folgt keiner Weiterleitung, auch nicht bei externen Anbietern
(`crates/provider/src/client.rs`).

## MCP-Transport unter Windows

Die Bibliothek `kalnor-mcp` unterstützt unter Windows STDIO zu einem vom
Aufrufer konfigurierten Prozess und Streamable HTTP. Die Transporttests
verwenden einen synthetischen Server, für HTTP ausschließlich auf Loopback.
Sie prüfen unter anderem Handshake, Aushandlung der Protokollversion,
Pagination, Größenlimits, Timeout, Abbruch und Schwärzung.

Die Windows-CLI bietet damit noch keinen nativen MCP-Broker. Für dessen
Freigabe sind der authentisierte Gateway-Kanal, die Berechtigungsprüfung
pro Aufruf sowie ein Startpfad mit bereinigter Umgebung und abgesichertem
Prozessbaum nachzuweisen. Der STDIO-Client beendet sein direktes Kind.
Einschluss und Aufräumen des gesamten Prozessbaums bleiben Aufgabe des
Aufrufers.

## Abhängigkeiten

| Crate | Grund |
|---|---|
| `serde`, `serde_json` | Ereignisse, Schemas, Ströme der CLIs |
| `sha2` | Hash-Kette |
| `jsonschema` (ohne Default-Features) | Vertragsprüfung an der Grenze |
| `rusqlite` (bundled) | Speicher, gleiche SQLite-Version auf allen Knoten |
| `rustix` | pidfd, Signale an Mitglieder |
| `zstd` | Rohstrom |
| `time` | RFC 3339 formatieren und parsen |
| `clap` (derive) | CLI |
| `ureq` | HTTPS zu den Anbietern im Provider-Pfad, synchron, rustls |
| `axum`, `tokio` | Arbeitsfläche im Modul `web`. Tokio zusätzlich für Desktop-MCP und D-Bus-Proxy |
| `tempfile` | Private temporäre Dateien für Zwischenablagebilder im Terminal-Chat und Tests |
| `base64` | Base64-Kodierung für Bildanhänge und Provider-Payloads |
| `getrandom` | Betriebssystem-CSPRNG für IDs, Nonces und temporäre Dateinamen (`kalnor-security::crypto`) |
| `memchr`, `regex` | Schnelle Byte-Suche und Mustererkennung für Geheimnisfilter und Log-Parsing |
| `signal-hook` | Saubere Signalbehandlung (`SIGINT`/`SIGTERM`/`SIGWINCH`) in synchroner CLI/TUI |
| `rustyline` | Dateigebundene Eingabe-Historie im Terminal-Chat |
| `zbus` | D-Bus-Secret-Proxy (`org.freedesktop.secrets`) und Linux-Desktop-AT-SPI/KWin/Portal-Adapter |
| `crossterm` | Liest Tastatur und Bracketed Paste während laufender Terminalaufträge und beim Diktieren ohne blockierendes Readline im synchronen Ereignistakt. |
| `unicode-segmentation`, `unicode-width` | Der Terminal-Chat bricht Text an Graphemgrenzen um und misst die belegten Terminalspalten. |
| Plattformspezifische Crate-Gruppen (`desktop`, `kalnor`) | Linux: `png`, `ashpd`, `pipewire`; Windows: `windows`, `windows-sys`, `winx`, `win-custody`, `winsafe`, `junction`, `cap-primitives`, `tarseer-nt`, `gix-index`; macOS: `objc2*`, `plist` |

## Prüfung

Vor jedem Merge: `cargo fmt --check`, `cargo clippy --all-targets -- -D
warnings`, `cargo test`. Tests mit Kindprozessen laufen außerhalb der
Sandbox.
