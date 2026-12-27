# Arbeitskopie, Befehlsausführung und Vorschau

Spezifikation für schreibende Arbeitskopien, Befehlsausführung und Vorschau,
ergänzend zu `docs/architektur.md`.

## Ziel

- **Arbeitskopie:** Schreiben und Ausführen der Provider-Backends (deepseek,
  kimi, lokal) ändern nie direkt den Arbeitsordner. Sie laufen in einer
  Overlay-Projektion. Der echte Ordner ändert sich erst durch „Übernehmen“
  (Mensch über CLI oder Arbeitsfläche). Das ist die Mount-Projektion aus dem
  Gesamtplan 4.4 und die Grundlage der Abnahmekette (Candidate vom Host
  gebaut).
- **Befehle ausführen:** dritte Zugriffsstufe `exec` für die
  Provider-Backends, in derselben Sandbox ohne Netz.
- **Vorschau:** erzeugte Webseiten in der Arbeitsfläche ansehen, auf einem
  getrennten, eingesperrten Ursprung.
- **Abgrenzung (überholt durch R20, siehe „Einheitliche Zugriffsstufen“):**
  claude und codex schrieben bis R19 direkt in den Ordner. Seit R20 laufen
  beide in einer bwrap-Hülle mit derselben Projektion; alle Backends kennen
  dieselben vier Stufen.

Live belegt am 2026-11-12 auf dem Tower (bwrap 0.13.1, Kernel 7.3, Btrfs):
`--overlay-src <basis> --overlay <oben> <arbeit> <target>` funktioniert ohne
Root; der echte Ordner bleibt unverändert; in `oben` liegen geänderte und
neue Dateien, Löschungen als Zeichengerät 0:0, ersetzte Ordner mit xattr
`user.overlay.opaque=y`. `cargo build --offline`, `node`, `python3`, `git`
laufen ohne Netz mit `/usr`, ausgewählten `/etc`-Dateien und den
Toolchain-Ordnern nur lesend.

## Verfügbarkeit unter Windows

Der native Windows-Build meldet für `changes`, `apply` und `discard` mit Exit 2,
dass die geschützte Overlay-Arbeitskopie den Linux-Build erfordert. Die Befehle
öffnen keine Arbeitskopie und verändern weder Daten- noch Arbeitsordner.
Für einen nativen Port fehlen die isolierte beschreibbare Projektion mit
Löschmarken und eine handle-relative, Reparse-Point-sichere Implementierung
für Kandidatenlesen, Änderungsanalyse, Übernahme, Verwerfen und Rückgängig.
Die Regeln zur gleichzeitigen Nutzung, Konflikterkennung und Wiederherstellung
gelten auch für einen späteren Windows-Port.

Das Crate stellt plattformübergreifend das Änderungsmodell, seinen
deterministischen Stand-Hash, das Metadatenformat und Textdifferenzen bereit.

## Arbeitskopie

- **Ort:** `KALNOR_DATA/worktrees/<session_id>/` mit `oben/`
  (upperdir), `arbeit/` (workdir), `meta.json`, `sperre`. Rechte 0700/0600.
  Eine Arbeitskopie je Unterhaltung (Session-ID des Provider-Adapters).
- **`meta.json`:** `{version: 1, session_id, basis, erstellt,
  letzte_uebernahme}`; `basis` ist der kanonische Arbeitsordner. Atomar
  geschrieben. Passt `basis` beim Wiederverwenden nicht zum Arbeitsordner
  des Laufs, bricht der Start mit klarem Fehler ab.
- **Anlegen:** beim ersten Lauf der Unterhaltung mit `--access
  write|exec`.
- **Mount im Werkzeug-Kind:**
  - `write`, `exec`: Overlay mit `basis` als unterer Schicht,
    `oben` und `arbeit` beschreibbar, eingehängt am Pfad von `basis`.
  - `read` bei vorhandener Arbeitskopie: derselbe Stand nur lesend
    (`--ro-overlay` mit `basis` unten und `oben` darüber; Reihenfolge laut
    `man bwrap` prüfen und testen).
  - `read` ohne Arbeitskopie: wie bisher nur lesend gebunden.
- **Sperre:** Je Arbeitskopie läuft höchstens ein Lauf (flock auf `sperre`
  für die Lebensdauer des Laufs). Übernehmen und Verwerfen nehmen dieselbe
  Sperre und scheitern mit klarer Meldung, solange ein Lauf läuft.
- **Aufräumen:** overlayfs legt `arbeit/work` mit Modus 000 an; vor dem
  Löschen Rechte setzen.

## Änderungen ermitteln (Host, ohne Mount)

Durchlauf über `oben/`, verglichen mit `basis`:

| Fund in `oben` | Bedeutung |
|---|---|
| reguläre Datei, in `basis` nicht vorhanden | `new` |
| reguläre Datei, in `basis` vorhanden, Inhalt oder Ausführbit anders | `changed` |
| reguläre Datei, identisch | keine Änderung (reines Copy-up) |
| Zeichengerät 0:0 | `deleted`, falls der Pfad in `basis` existiert |
| Ordner mit `user.overlay.opaque=y` | alles in `basis` darunter, das in `oben` fehlt, ist `deleted` |
| Symlink | `new`/`changed` mit Typ `symlink`; nur übernehmbar, wenn relativ und innerhalb von `basis` aufgelöst |
| anderes (FIFO, Socket, Gerät) | `blocked` |

Zusätze je Eintrag:

- **`blocked`** (wird nie übernommen): jeder Pfad mit einem Bestandteil
  `.git`; Symlinks nach außen; Sonderdateien. Grund als Text.
- **`ignored`** (wird nicht übernommen, bleibt in der Arbeitskopie): von
  Git ignorierte Pfade, falls `basis` in einem Git-Arbeitsbaum liegt.
  Ermittelt mit `git -C <basis> -c core.fsmonitor=false check-ignore
  --stdin -z` auf dem Host; fehlt `git` oder scheitert der Aufruf, gilt
  nichts als ignoriert. So bleiben Build-Ausgaben (`target/`,
  `node_modules/`) als Cache in der Arbeitskopie.
- **`conflict`**: die Datei in `basis` wurde nach `erstellt` bzw. nach
  `letzte_uebernahme` geändert (mtime), also vermutlich vom Menschen
  parallel bearbeitet.
- Grenzen: höchstens 5000 Einträge, danach `truncated`.

**Zeilen-Diff:** eigenes Modul (Myers oder LCS, ohne neue Abhängigkeit) für
Textdateien bis 4 MiB und 262.144 Zeilen je Seite und gültiges UTF-8; liefert Hunks mit drei
Zeilen Kontext. Eigenschaftstest: Hunks auf die alte Fassung angewendet
ergeben die neue. Binär oder zu groß wird als solches gemeldet.

**Kandidatenstand lesen:** Funktion, die einen relativen Pfad im Stand der
Arbeitskopie auflöst (`oben` vor `basis`, Löschmarken und opaque beachtet,
kein Verlassen von `basis` über Symlinks). Vorschau und Diff benutzen sie.

## Übernehmen und Verwerfen

- **Übernehmen** wendet alle Einträge an, die weder `blocked` noch
  `ignored` sind. Bei Konflikten bricht es vor der ersten Änderung ab und
  nennt sie; mit ausdrücklicher Bestätigung (`--force-conflicts`) wird
  überschrieben.
- Reihenfolge: Löschungen, Ordner, Dateien. Dateien werden über eine
  temporäre Datei im Zielordner und `rename` ersetzt. Übernommen werden nur
  Inhalt und die Rechtebits rwx (kein setuid/setgid/sticky). Vor jedem
  Schreiben wird der kanonische Elternordner gegen `basis` geprüft; im
  echten Baum wird keinem Symlink gefolgt.
- Danach: übernommene Einträge aus `oben` entfernen; bei vollständig
  übernommenen opaque-Ordnern die Marke entfernen, damit die Sicht stimmt;
  `letzte_uebernahme` setzen. Ignorierte und gesperrte Einträge bleiben.
- **Verwerfen** löscht `oben` und `arbeit` und legt beide leer neu an.
- **Ereignisse** (contract MINOR), angehängt an den letzten Lauf der
  Unterhaltung: `changes_applied {session_id, files_new, files_changed,
  files_deleted, bytes, conflicts_overridden}` und `changes_discarded
  {session_id, files}`. Sie sind später das Abnahmesignal für den Router.

## Rückgängig für Übernehmen und Verwerfen (P1d)

- **Verwerfen** löscht `oben` nicht mehr: `oben` wird nach
  `verworfen/oben` umbenannt (gleiches Dateisystem, Whiteouts und xattrs
  bleiben), `oben` neu angelegt (0700), `arbeit` geleert. Das *nächste*
  Verwerfen löscht die alte Aufbewahrung endgültig; bis dahin liegt sie auf
  der Platte (kein Zeitgeber).
  `discard --undo` schiebt sie zurück, **nur wenn `oben` leer ist**; sonst
  Exit 7 und die verworfenen Änderungen bleiben aufbewahrt.
- **Übernehmen** sichert vor der ersten Änderung den Vorzustand der
  betroffenen Dateien (`rueckgaengig/vorher/`) und schreibt danach
  `rueckgaengig/journal.json` (Pfad, Art, Pruefsumme der übernommenen
  Fassung, Rechte, mtime, angelegte Ordner). Eine neue Übernahme ersetzt die
  Aufbewahrung. `apply --undo` prüft unter der Sperre: keine neuen
  (nicht ignorierten) Änderungen in `oben`, jede Datei im echten Ordner trägt
  noch genau die übernommene Fassung (SHA-256; gelöschte Pfade fehlen noch).
  Sonst **Exit 4 mit `{conflicts}` ohne jede Änderung**. Vor dem ersten
  Schreibzugriff prüft Undo alle Sicherungen gegen Größe und SHA-256 im
  Journal und hält die geprüften Inhalte im Speicher. Eine beschädigte
  Sicherung lässt Basis und Arbeitskopie unverändert. Beim Zurückschreiben
  muss die Prüfsumme der kopierten Bytes vor jedem `renameat` stimmen.
  Danach kommt die übernommene Fassung zurück nach `oben` (aus dem echten Ordner, Whiteout für
  Löschungen), Vorzustand zurück in den echten Ordner (Rechte, mtime), leere
  für neue Dateien angelegte Ordner entfernt, Stempel entfernt,
  `letzte_uebernahme` auf jetzt.
- **Grenzen:** nur reine Dateiänderungen (kein gelöschter oder ersetzter
  Ordner), höchstens 2000 Dateien und 64 MiB Vorzustand. Sonst meldet `apply`
  `undo_available: false` mit `undo_reason`; der Ablauf bleibt wie vorher.
- Exit-Codes `--undo`: 0, 4 (Dateien seit Übernahme verändert), 5 (gesperrt),
  7 (nicht möglich, `{error: "undo_unavailable", message}`).
- Ledger: Rückgängig schreibt **kein** Ereignis (kein neuer Payload-Typ,
  contract unverändert); `changes_applied`/`changes_discarded` bleiben im
  Verlauf stehen, der Ist-Stand kommt aus `GET …/changes`.
- **Teilübernahme** mit `--file <Pfad>` oder `--hunk <Pfad>:<Index>`.
  Indizes beginnen bei 0 und beziehen sich auf den angezeigten Diff.
  Für eine an die Auswahl gebundene Freigabe übergibt die CLI zusätzlich
  `--state <Hash>`. Ohne Auswahl gilt der gesamte übernehmbare Stand.

## Härtung der Bibliothek (nach dem Sicherheitsreview vom 2026-11-12)

Das Modell kontrolliert den Inhalt von `oben` vollständig und gilt als
bösartig. Das erste Review fand vier kritische Lücken (Ausbruch über
verkettete Symlinks, Löschen über Symlinks im echten Baum, Wettlauf beim
Lesen, Speicherverbrauch im Diff). Deshalb gelten diese Regeln, sie gehen
den Abschnitten oben vor:

1. **Nur über Verzeichnis-Deskriptoren:** `basis` und `oben` werden je
   einmal geöffnet. Jeder Zugriff darunter läuft relativ zu diesem
   Deskriptor mit `openat2` und `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
   RESOLVE_NO_MAGICLINKS` (rustix). Kein `canonicalize`, kein
   `fs::read`/`File::open`/`remove_dir_all`/`read_dir` mit zusammengesetzten
   Pfaden auf diesen Bäumen. Dateien werden mit `O_NOFOLLOW | O_NONBLOCK`
   geöffnet und per `fstat` als regulär bestätigt, bevor gelesen wird.
2. **Symlinks:** werden nie übernommen (immer `blocked`, Grund „Symlinks
   werden nicht übernommen“) und beim Lesen des Kandidatenstands nie
   verfolgt (Vorschau und Diff: nicht gefunden). Liegt im echten Baum ein
   Symlink auf dem Weg zu einem Ziel, ist der Eintrag `blocked`.
3. **Erst prüfen, dann ändern:** Übernehmen prüft alle Einträge vollständig
   (Typen, Symlinks im Weg, Konflikte, Übergänge Datei↔Ordner, Grenzen),
   bevor die erste Änderung geschieht. Datei ersetzt Ordner und Ordner
   ersetzt Datei sind ausdrücklich modelliert (löschen, dann anlegen).
4. **Gelöschte oder durch Dateien ersetzte Ordner** werden vollständig
   durchlaufen (mit Grenze). Der Eintrag enthält die Anzahl der Dateien.
   Ein ignorierter oder gesperrter Nachfahre sperrt den ganzen Eingriff
   auch mit `--force-conflicts`. Das gilt für Whiteouts und Löschungen
   in opaken Ordnern gleichermaßen. Für Nachfahren zählen die
   Ignorierregeln der Basis. Konflikte berücksichtigen den gesamten Baum.
5. **Nichts Ungesehenes übernehmen:** Ist die Liste `truncated`,
   verweigert Übernehmen. Die Zusammenfassung zählt alle Einträge.
6. **Grenzen gegen Überlast:** höchstens 200 000 besuchte Einträge und 64
   Ebenen Tiefe beim Ermitteln (darüber Fehler statt Teilbild); Vergleich
   und Kopie gestreamt; Dateien über 1 GiB sind `blocked`; Diff nur, wenn
   beide Seiten laut `fstat` höchstens 4 MiB haben und jeweils höchstens 262.144 Zeilen enthalten; Diff-Speicher
   beschränkt (je Schritt nur der benötigte Ausschnitt, Rückfall auf
   vollständige Ersetzung vor großen Allokationen). `liste_html` verfolgt
   keine Symlinks und bricht nach einer festen Zahl besuchter Einträge ab.
   Verwerfen und Aufräumen funktionieren auch bei 5000 Ebenen Tiefe
   (deskriptorbasiert, nicht rekursiv über Pfade).
7. **Git-Ignorierprüfung:** Ausgabe wird parallel zum Schreiben gelesen,
   `GIT_LITERAL_PATHSPECS=1`. Liegt `basis` in einem Git-Arbeitsbaum und
   scheitert die Prüfung, ist das ein Fehler (Übernehmen verweigert), kein
   „nichts ignoriert“. Ohne Git oder außerhalb eines Arbeitsbaums gilt
   nichts als ignoriert.
8. **Namen:** Einträge mit Nicht-UTF-8-Namen sind `blocked`. Der
   Kandidatenstand liefert nie Pfade mit einem Bestandteil `.git`.
9. **Fehlende Gegenstücke** (opaker Ordner über einer Datei oder ohne
   Ordner in `basis`) sind normale Fälle, kein Fehler.
10. **Konflikterkennung:** zusätzlich zur mtime merkt sich die
    Arbeitskopie beim Übernehmen Größe und Inhalts-Hash der geschriebenen
    Dateien; weicht der echte Stand davon ab, ist es ein Konflikt.

## Befehle ausführen

- `--access exec` schließt `write` ein und gibt dem Modell das
  Werkzeug `execute_command {befehl, timeout_s?}` (Standard 120 s,
  höchstens 900 s).
- Der Befehl läuft im Werkzeug-Kind (also in der bwrap-Sandbox) über
  `/usr/bin/sh -c`, im Arbeitsordner, mit eigener Prozessgruppe, stdin leer,
  stdout und stderr zusammen. Bei Fristablauf wird die Gruppe beendet. Das
  Ergebnis nennt Exit-Code, Dauer und die Ausgabe; die Ausgabe an das Modell
  ist auf 64 KiB begrenzt (Anfang und Ende, Mitte als gekürzt markiert).
- **Sichtbar in der Sandbox** (alles nur lesend außer Arbeitsordner, `/tmp`
  und einem leeren Home als tmpfs):
  - `/usr` und die üblichen Symlinks, `/proc`, `/dev` (minimal).
  - aus `/etc` nur eine feste Liste (`passwd`, `group`, `ld.so.cache`,
    `ld.so.conf`, `ld.so.conf.d`, `ssl`, `ca-certificates`, `localtime`,
    `nsswitch.conf`, `os-release`, `gitconfig`), jeweils nur falls
    vorhanden. Kein `/etc/hosts`, kein `/etc/resolv.conf`.
  - Toolchain-Pfade aus `sandbox.v1.json` (neue Konfigurationsdatei mit
    eingebettetem Standard: `~/.rustup`, `~/.cargo/bin`,
    `~/.cargo/registry`, `~/.cargo/git`), jeweils nur falls vorhanden.
    Jeder Pfad wird kanonisiert und abgelehnt, wenn er Home selbst, ein
    Vorfahr von Home oder ein Geheimnis-Ort ist (`.ssh`, `.gnupg`,
    `.config`, `.claude`, `.codex`, `.aws`, `.kube`, `.docker`,
    `.password-store`, `.mozilla`, `keyrings`, `secrets`, `KALNOR_DATA`).
- **Umgebung:** leer bis auf `PATH`, `HOME`, `LANG=C.UTF-8`, `TERM=dumb`,
  `CARGO_HOME`, `RUSTUP_HOME`, `CARGO_NET_OFFLINE=true`, `NO_COLOR=1`,
  `npm_config_offline=true`, `PIP_NO_INDEX=1`, `GIT_OPTIONAL_LOCKS=0`.
- Kein Netz, eigene Namespaces, `--die-with-parent` wie bisher. Der
  Werkzeugtext sagt dem Modell: kein Netz, nur der Arbeitsordner ist
  beschreibbar, Git-Commits werden nicht übernommen.
- Die Stufen `read` und `write` behalten ihre bisherige, engere Sicht
  (ohne `/etc`-Liste und Toolchains).

## CLI

- `kalnor changes <run_id> [--json] [--diff <path>]`
- `kalnor apply <run_id> [--force-conflicts]`
- `kalnor discard <run_id>`

Die Lauf-ID bezeichnet die Unterhaltung des Laufs. Ohne Arbeitskopie:
klare Meldung, Exit 1.

Maschinenlesbar (die Arbeitsfläche ruft `apply` und `discard` als
Kindprozess auf, damit Übernahme und Ledger-Ereignis an einer Stelle
bleiben):

- `apply --json`: Exit 0 mit dem Bericht `{new, changed, deleted,
  bytes, skipped_blocked, skipped_ignored,
  conflicts_overridden, target}` auf stdout. Exit 4 bei unbestätigten
  Konflikten mit `{conflicts: [<path>, …]}`. Exit 5, wenn ein Lauf der
  Unterhaltung läuft (Sperre). Exit 1 sonst.
- `discard --json`: Exit 0 mit `{discarded}`; Exit 5 bei Sperre.
- `changes --json`: dieselbe Form wie die Web-Route.

## Web-API (Hauptserver)

- `access` je Backend (ab R20 für alle gleich): `levels` nennt immer
  `none`, `read`, `write`, `exec`; `blocked` ist ein Objekt Stufe → Grund
  (leer, solange die Stufe verfügbar ist; `/usr/bin/bwrap` fehlt → alle
  Stufen außer `none`). `access.direct` ist immer `false` (alle Backends
  schreiben in die Arbeitskopie). Dazu `tools`, `labels`, `notes`,
  `commands_network` und `working_copy` je Stufe.
- `GET /api/runs/{id}/changes` → `{working_copy, base_display,
  entries: [{path, kind, type, size, ignored, blocked, conflict}],
  summary: {new, changed, deleted, ignored, blocked,
  conflicts}, truncated}`; `working_copy: false` ohne Arbeitskopie.
- `GET /api/runs/{id}/changes/diff?path=…` → `{path, kind, binary,
  too_large, hunks: [{old_start, new_start, lines: [{kind, text}]}]}` mit
  Zeilenart ` `, `+`, `-`.
- `POST /api/runs/{id}/changes/apply` mit
  `{force_conflicts?}` → Bericht; 409 bei laufendem Lauf oder
  unbestätigten Konflikten (mit Liste).
- `POST /api/runs/{id}/changes/discard`.
- `POST …/changes/apply/undo` und `…/discard/undo` (Kindprozess `--undo`):
  200 mit `{new, changed, deleted, files}` bzw. `{files}`; 409 mit
  `reason: "undo_conflicts"` (+ `conflicts`), `"undo_unavailable"` oder
  `"run_active"`. `apply` liefert zusätzlich `undo_available`/`undo_reason`.
- `GET …/changes` zusätzlich: je Eintrag `lines_added`/`lines_removed` (Text,
  bis 200 Dateien, sonst `null`), `git` (`{repo, branch, detached, upstream,
  ahead, behind, changed, clean}`; nur lesend über `git status --porcelain=v2`,
  leere Umgebung, 3 s Frist) und `undo: {apply, discard}`.
- Laufliste und Detail: `pending_changes` (Anzahl übernehmbarer Einträge
  der Unterhaltung, 0 ohne Arbeitskopie).
- Alle POST mit den bestehenden Schutzprüfungen; Audit mit Zahlen, ohne
  Inhalte.

Festlegungen zu den Formen (die Oberfläche liest genau diese Felder):

- Jede Lauf-ID der Unterhaltung ist für diese Routen gültig; der Server
  löst auf die Unterhaltung auf.
- Eintrag: `blocked` ist `null` oder der Grund als Text; `ignored` und
  `conflict` sind bool; `kind` ist `new`, `changed` oder `deleted`;
  `type` ist `file`, `symlink` oder `directory`.
- `summary.new/changed/deleted` zählen nur übernehmbare
  Einträge; `ignored`, `blocked` und `conflicts` zählen getrennt.
  `pending_changes` ist die Summe der übernehmbaren Einträge.
- Diff: Zeilenart ist genau ein Zeichen (Leerzeichen, `+`, `-`);
  `old_start` und `new_start` sind 1-basiert.
- Bericht von `apply`: `{new, changed, deleted, bytes,
  skipped_blocked, skipped_ignored,
  conflicts_overridden, target_display}`.
- 409 bei Konflikten: `{error, conflicts: [<path>, …]}`.
- `GET …/preview` → `{files: [<relativer Pfad>, …]}`; `POST …/preview`
  → `{url, files}`, wobei `url` die vollständige Adresse samt Dateipfad
  ist (`http://v-<token>.preview.localhost:<port>/<file>`).

## Vorschau

- **Eigener Listener** auf `127.0.0.1:<vorschau_port>` (Standard Hauptport
  plus 1, `--preview-port`, 0 = frei wählen), eigener Router ohne jede
  API-Route.
- **Ursprung je Vorschau:** `http://v-<32 hex>.preview.localhost:<port>`.
  Der Host-Header muss genau diesem Muster und Port entsprechen (sonst 421),
  das Token muss bekannt sein (sonst 404). Dadurch teilt die Vorschau weder
  Cookies noch Speicher mit der Arbeitsfläche (`127.0.0.1`) oder anderen
  lokalen Diensten.
- **Start:** `POST /api/runs/{id}/preview` mit `{file}` am Hauptserver
  (alle Schutzprüfungen) → `{url, files}`. Je Unterhaltung ein Token, das
  wiederverwendet wird; höchstens 4 aktive Vorschauen, Ablauf nach 60
  Minuten ohne Zugriff, Ende mit dem Server. `GET
  /api/runs/{id}/preview` listet die HTML-Dateien (Tiefe bis 3,
  höchstens 50, `index.html` zuerst). `POST …/preview/close` beendet.
- **Quelle:** der Stand der Arbeitskopie der Unterhaltung (Funktion
  „Kandidatenstand lesen“), ohne Arbeitskopie der echte Ordner. Der Ordner
  wird erneut mit `pruefe_cwd` geprüft.
- **Regeln je Anfrage:** nur GET und HEAD; Pfad einmal dekodiert; kein NUL,
  kein `\`, kein Segment `..`, kein Segment mit führendem Punkt; Ordner →
  `index.html`; nur reguläre Dateien innerhalb der Wurzel (kein Verlassen
  über Symlinks); nur Endungen aus einer festen Liste (html, htm, css, js,
  mjs, json, map, svg, png, jpg, jpeg, gif, webp, avif, ico, bmp, woff,
  woff2, ttf, otf, txt, md, csv, xml, wasm, mp3, wav, ogg, mp4, webm) mit
  festem Content-Type; höchstens 32 MiB. Anfragen mit Header
  `Service-Worker` → 403.
- **Nur im Rahmen:** HTML wird bei einer Navigation nur ausgeliefert, wenn
  `Sec-Fetch-Dest: iframe` gesetzt ist; ohne `Sec-Fetch-Mode` gibt es kein
  HTML (403). So lässt sich die Vorschau nicht als eigene Seite öffnen, wo
  Navigationen nicht eingesperrt wären.
- **Header jeder Antwort:** CSP `default-src 'self' 'unsafe-inline'
  'unsafe-eval' data: blob:; connect-src 'self'; form-action 'self';
  base-uri 'self'; object-src 'none'; frame-ancestors
  http://127.0.0.1:<hauptport>`, dazu `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: no-referrer`, `Cache-Control: no-store`,
  `Cross-Origin-Resource-Policy: same-origin`, `X-DNS-Prefetch-Control:
  off` und eine `Permissions-Policy`, die Kamera, Mikrofon, Standort, USB,
  Serial, Bluetooth, HID, Zahlung, Bildschirmaufnahme und
  Zwischenablage-Lesen sperrt. Keine Cookies, keine CORS-Header.
- **Hauptseite:** CSP bekommt `frame-src
  http://*.preview.localhost:<vorschau_port>`; alle Antworten des
  Hauptservers bekommen `Cross-Origin-Resource-Policy: same-origin`. Der
  Rahmen steht statisch in `index.html`: `<iframe name="kalnor-preview"
  sandbox="allow-scripts allow-same-origin allow-forms allow-modals"
  referrerpolicy="no-referrer">`, ohne `src`. Das JS navigiert ihn mit
  `window.open(url, "kalnor-preview")`, nachdem die Adresse gegen das
  Muster `^http://v-[0-9a-f]{32}\.preview\.localhost:\d+/` geprüft ist.
  Der Strukturtest erlaubt genau diesen einen Rahmen und genau einen
  `window.open`-Aufruf.
- **Restrisiko (dokumentieren):** Skripte in der Vorschau laufen im Browser
  des Nutzers. Abfluss über Netzanfragen, Formulare, Navigation, Popups und
  Top-Navigation ist gesperrt; schmale Seitenkanäle (DNS-Prefetch, WebRTC)
  sind nicht ausgeschlossen. Die Vorschau ist damit enger als das Öffnen
  der Datei von Hand, aber keine vollständige Isolation.

## Oberfläche

- **Zugriff:** vier Stufen für alle Backends, gesperrte Stufen sichtbar
  deaktiviert mit Grund. Beschriftung und Hinweis je Backend kommen vom
  Server (`access.labels`, `access.notes`), z. B. bei codex „Schreiben (Codex
  schreibt über Befehle)“. Immer der Hinweis „Änderungen landen in einer
  Arbeitskopie; du übernimmst sie“.
- **Detail mit Reitern** „Verlauf“, „Änderungen (n)“, „Vorschau“; Reiter
  nur, wenn es etwas gibt.
- **Änderungen:** Dateiliste mit Art (Text plus Symbol, nicht nur Farbe),
  Klick zeigt den Diff (Zeilennummern, +/−, lange Diffs eingeklappt).
  Knöpfe „Übernehmen“ (primär) und „Verwerfen“ (mit Bestätigungsdialog).
  Konflikte als eigener Block mit ausdrücklicher Bestätigung. Ignorierte
  Einträge eingeklappt („bleiben in der Arbeitskopie“), gesperrte mit
  Grund. Nach dem Übernehmen eine klare Rückmeldung mit Zielordner.
- **Hinweisband** in der Unterhaltung, solange `pending_changes > 0`:
  „n Änderungen warten in der Arbeitskopie“ mit „Ansehen“ und „Übernehmen“.
- **Vorschau:** Rahmen füllt den Bereich; Dateiauswahl, „Neu laden“,
  Breite umschaltbar (voll, 390 px), „Schließen“. Nach Ende eines
  Folgeauftrags lädt die Vorschau neu.
- **Zeitleiste:** `execute_command` als eigene Zeile mit Befehl in
  Monospace, Exit-Code-Abzeichen, Dauer und aufklappbarer Ausgabe.

## Tests (Pflicht)

- **Arbeitskopie:** echter Ordner bleibt nach Schreib- und
  Ausführungsläufen byte-gleich; neu, geändert, gelöscht, opaque-Ordner,
  reines Copy-up, Symlink innen und außen, `.git`-Pfade gesperrt,
  ignorierte Pfade; Übernehmen stellt genau den Stand her (Vergleich
  Verzeichnisbaum), Konflikt bricht ab und überschreibt nur mit
  Bestätigung; nach teilweisem Übernehmen stimmt die Sicht des nächsten
  Laufs; Verwerfen; zweiter Lauf auf derselben Arbeitskopie scheitert an
  der Sperre; Übernehmen folgt keinem Symlink im echten Baum.
- **Ausführen:** kein Netz (TCP-Verbindung und Namensauflösung scheitern),
  `~/.ssh` und Home-Inhalt unsichtbar, Schreiben außerhalb scheitert,
  Fristablauf beendet auch Enkelprozesse, Ausgabekürzung, Exit-Code;
  Toolchain-Konfiguration lehnt Geheimnis-Orte ab.
- **Vorschau:** falscher Host 421, unbekanntes Token 404, Navigation ohne
  `Sec-Fetch-Dest: iframe` 403, Pfad mit `..`, Punkt-Segment, Symlink nach
  außen, nicht erlaubte Endung, zu groß, POST → abgelehnt; Header exakt;
  kein Cookie; Hauptserver liefert auf dem Vorschau-Port keine API und
  umgekehrt; Ablauf und Obergrenze; Kandidatenstand hat Vorrang vor dem
  echten Ordner.

## Nachträge nach dem zweiten Sicherheitsreview (2026-11-12)

Das Review von Sandbox, Vorschau und Web-Routen fand einen kritischen
Fehler (Arbeitskopie vom leeren Home verdeckt; behoben in `6fad6b4`) und
mehrere hohe und mittlere Befunde. Daraus folgen diese Regeln; sie gehen
älteren Abschnitten vor.

### Sandbox und Werkzeug-Kind

1. **Befehle laufen in einer inneren Sandbox:** `execute_command` startet
   den Befehl in einem zweiten bwrap innerhalb des Werkzeug-Kinds, mit
   eigenem PID-Namespace und frischem `/proc`, `--die-with-parent`,
   `--new-session` und `--disable-userns`. Der Befehl sieht damit weder
   das Werkzeug-Kind noch dessen Deskriptoren (kein Schreiben in den
   Protokollkanal über `/proc/<pid>/fd`). Bei Fristablauf wird der innere
   Namespace beendet; damit enden auch abgekoppelte Enkel (`setsid`).
2. **Protokoll Kind–Eltern:** Der Elternprozess liest Antwortzeilen mit
   fester Obergrenze (300 KiB); längere Zeilen, ungültiges JSON oder eine
   Antwort ohne passende Anfrage beenden das Kind und den Lauf mit klarem
   Fehler. Das Werkzeug-Kind setzt sich auf „nicht dumpbar“.
3. **Ausgabe von Befehlen:** stdout und stderr als ein Strom, während der
   Laufzeit gelesen (kein Blockieren ab 64 KiB), begrenzt auf Anfang und
   Ende (je 32 KiB), ungültiges UTF-8 wird ersetzt.
4. **Fristen:** Die Wartefrist des Elternprozesses auf eine Werkzeugantwort
   ist bei `execute_command` `timeout_s` plus 15 s Reserve.
5. **Grenzen:** `--size` für jedes tmpfs (`/tmp` 1 GiB, Home 2 GiB,
   `/dev/shm` über das Home-Limit hinaus nicht beschreibbar); im inneren
   Befehl `RLIMIT_NPROC` 512, `RLIMIT_FSIZE` 2 GiB, `RLIMIT_NOFILE` 1024;
   nach jedem Befehl wird die Größe von `oben` geprüft (Grenze 10 GiB, mit
   Besuchsgrenze); darüber endet der Lauf mit Fehler. Speicher- und
   CPU-Grenzen über cgroups folgen mit R17 und stehen bis dahin als
   Restrisiko in der Doku.
6. **Stufen `read` und `write`:** äußeres bwrap zusätzlich mit
   `--disable-userns` und `--new-session`. Kein seccomp-Filter
   (Restrisiko, dokumentiert).
7. **Toolchain-Pfade:** abgelehnt wird auch ein Pfad, unter dem ein
   Geheimnis-Ort liegt (z. B. `~/.local` wegen `~/.local/share/keyrings`).
8. **Sitzung:** Der Verlauf wird nach jeder Modellrunde gespeichert, auch
   wenn der Lauf danach scheitert oder abgebrochen wird. Ein Lauf ist
   `resumable`, wenn er beendet ist und seine Sitzungsdatei existiert.

### Vorschau

1. **Token:** 16 zufällige Bytes, also genau 32 Hex-Zeichen, wie in der
   Adresse `v-<32 hex>` festgelegt.
2. **Skripte nur auf Wunsch:** Standard ist eine Vorschau ohne Skripte
   (CSP `script-src 'none'`). „Skripte erlauben“ ist eine bewusste Wahl je
   Unterhaltung (`POST …/preview` mit `scripts: true`), mit dem Hinweis,
   dass Skripte der erzeugten Seite Projektdateien lesen und über WebRTC
   ins Netz senden könnten. Die CSP enthält immer `webrtc 'block'`; ob der
   Browser das durchsetzt, wird im Test mit Chromium belegt und in der
   Doku genannt.
3. **Navigation des Rahmens** nur über die Elementreferenz
   (`rahmen.contentWindow.location.replace(url)`), nie über den
   Fensternamen. `window.open` kommt im JS nicht mehr vor (Strukturtest).
4. **Nur im Rahmen** gilt für alles, was der Browser als Dokument rendern
   kann: html, htm, svg, xml. `frame-ancestors` nennt zusätzlich `'self'`,
   damit eigene Rahmen der Seite funktionieren.

### Arbeitsfläche

1. **Eigener Hostname:** Die Arbeitsfläche ist unter
   `http://kalnor.localhost:<port>` erreichbar und nur dort (Host-Prüfung;
   `127.0.0.1:<port>` als Host ergibt 421). Das Cookie ist damit an diesen
   Namen gebunden und geht nicht an andere lokale Dienste auf `127.0.0.1`
   oder `localhost`. Gebunden wird weiter nur an `127.0.0.1`.
2. **Übernehmen nur das Angesehene:** `GET …/changes` liefert `state_hash`
   (SHA-256 über die sortierten Einträge mit Pfad, Art, Typ, Größe).
   `POST …/apply` verlangt `state_hash`; weicht er ab, 409 mit Meldung
   „Änderungen haben sich geändert“. CLI: `kalnor apply --state
   <hash>` (optional, Exit 6 bei Abweichung).
3. **Rechteänderungen** erscheinen in Liste und Diff („Rechte 644 → 755“).
   `type` kann `sonderdatei` sein.
4. **Folgeauftrag:** Scheitert der Start, weil der Lauf nicht fortsetzbar
   ist, antwortet der Server mit 409 und Grund.
5. Teure Arbeit (Änderungen ermitteln, Diff, Git-Prüfung) läuft nicht im
   asynchronen Handler, sondern in `spawn_blocking`.

### Formen zu den Nachträgen (Server und Oberfläche)

- `GET …/changes`: zusätzlich `state_hash` (Hex). Eintrag zusätzlich
  `permissions`: `null` oder `{old, new}` mit Oktaltext (`"644"`), wenn sich die
  Rechtebits unterscheiden; bei neuen Dateien nur, wenn sie ausführbar
  sind (`old: null`). Dieselbe Angabe steht in der Diff-Antwort.
- `POST …/changes/apply`: Body `{state_hash, files?, hunks?,
  force_conflicts?}`. `files` enthält vollständige Pfade relativ zur Basis,
  `hunks` ordnet anderen Pfaden Listen von Hunk-Indizes zu.
  409 hat immer `reason`: `state_hash` (Liste hat
  sich geändert), `conflicts` (mit `conflicts: […]`) oder `run_active`.
- `GET …/preview` → `{files, scripts}` (`scripts`: aktuelle Wahl der
  Unterhaltung, Standard false). `POST …/preview` mit `{file, scripts?}`
  → `{url, files, scripts}`.
- `POST …/follow-up`: 409 mit `reason: "not_resumable"` und Text, wenn der
  Lauf keine fortsetzbare Sitzung hat; `run_active`, solange er läuft.
- Die Ereignisse `changes_applied` und `changes_discarded` stehen in den
  Ereignissen des letzten Laufs der Unterhaltung.

## Abschlussreview (2026-11-12, Stand f715841) und letzte Auflagen

Alle früheren Befunde sind geschlossen (je mit Experiment belegt). Neu und
vor der Auslieferung zu erledigen:

1. **WebRTC wird vom Browser nicht blockiert** (Chrome 157 meldet
   „Unrecognized Content-Security-Policy directive 'webrtc'“; ICE lief).
   Mit erlaubten Skripten kann eine erzeugte Seite Projektdateien ins Netz
   senden. Deshalb:
   - Für Unterhaltungen der Klasse `local` sind Skripte in der
     Vorschau gesperrt (Grundsatz: nie private Daten, nicht
     vertrauenswürdiger Inhalt und Abflussweg zugleich). `GET …/preview`
     liefert `scripts_blocked` (`null` oder Grund als Text); `POST
     …/preview` mit `scripts: true` ergibt dann 409 mit `reason:
     "scripts_blocked"`.
   - Für die anderen Klassen bleibt „Skripte erlauben“ eine bewusste Wahl;
     Hinweis und Doku sagen ausdrücklich, dass der Browser WebRTC nicht
     blockiert.
2. **Schlüsselbund der Sitzung:** Befehle erreichten den Session-Keyring
   des Hosts. Die äußere Sandbox bekommt einen seccomp-Filter (bwrap
   `--seccomp`), der mindestens `add_key`, `request_key`, `keyctl`,
   `kexec_load`, `kexec_file_load`, `init_module`, `finit_module`,
   `delete_module`, `bpf`, `perf_event_open` und `userfaultfd` mit EPERM
   abweist und alles andere erlaubt. Das Programm wird in sicherem Rust als
   klassisches BPF erzeugt (x86_64 und aarch64; andere Architekturen:
   Stufe `exec` nicht verfügbar, klare Meldung). `RLIMIT_CORE` ist 0.
3. **Stand-Hash mit Inhalt:** In den Stand gehen je Eintrag zusätzlich
   Inode, mtime und ctime (Nanosekunden) der Datei in `oben` ein, dazu
   `blocked`, `ignored` und `files`. Bei geänderten Dateien innerhalb der
   Diff-Grenzen bindet der Stand auch den SHA-256 des Basisinhalts.
   `--force-conflicts` hebt diese Bindung nicht auf. Verschieben sich Hunks
   durch eine parallele Bearbeitung, ist eine neue Auswahl erforderlich.
4. **Größenprüfung von `oben`** läuft über die Deskriptor-Schicht der
   Bibliothek (neue Funktion dort), nicht über Pfade.
5. **Ordner ohne Rechte in `oben`** (`chmod 000`) dürfen das Ermitteln
   nicht scheitern lassen (Rechte am Deskriptor setzen wie beim Verwerfen
   oder Eintrag sperren).
6. **Toolchain-Pfade:** zusätzlich abgelehnt werden alles unter `/run`,
   `/proc`, `/sys`, `/dev`, `/etc`, `/var`, `/root` sowie `~/.cargo` selbst
   (nur dessen Unterordner `bin`, `registry`, `git` sind zulässig).
7. **Fristablauf eines Befehls** ist ein Fehler-Ergebnis (`is_error`,
   Exit-Code 124, erste Zeile `exit=timeout …`); endet der Befehl genau an
   der Grenze erfolgreich, zählt der Erfolg.
8. **`conversation`** im Laufdetail nennt alle Läufe der Unterhaltung, auch
   die Nachfolger des angefragten Laufs (bei Verzweigung der jüngste Zweig).
9. Der Rahmen braucht kein `name`-Attribut mehr.

## Einheitliche Zugriffsstufen und Projektion für claude und codex (R20)

Entscheidung Maintainer, 2026-11-12. Gilt vor allen älteren Abschnitten, soweit
sie claude und codex als „direkt schreibend“ beschreiben.

### Ziel

Alle Backends haben dieselben vier Stufen `none`, `read`, `write`, `exec`
mit derselben Bedeutung. Claude und codex schreiben wie die Provider-Backends
in die Arbeitskopie (`changes`/`apply`/`discard`, Reiter Ergebnisse), nie
direkt ins Projekt.

| Stufe | Bedeutung |
|---|---|
| `none` | keine Werkzeuge, reines Gespräch (auch kein MCP, keine Skills); einzige Ausnahme: Recherche-Modus ohne Projekt (`--research-browser`, `docs/werkzeugkatalog-spec.md`) |
| `read` | Dateien lesen; Projektion (Arbeitskopie, falls vorhanden) nur lesend |
| `write` | zusätzlich Dateien ändern, nur in der Arbeitskopie |
| `exec` | zusätzlich Befehle in einer Sandbox; Befehle ohne Netz (Ausnahme codex) |

### Tabelle Stufe × Backend

Netz meint das Netz der **Befehle**. Die CLI selbst braucht Netz für die API
des Anbieters (claude, codex); das ist bekannt und gewollt. Schreibziel ist
bei `write` und `exec` immer die Arbeitskopie.

| Backend | Stufe | Werkzeuge | Netz der Befehle | Schreibziel |
|---|---|---|---|---|
| deepseek, kimi, local | `none` | keine | n/a | n/a |
| | `read` | read_file, list_directory, search | n/a | n/a |
| | `write` | + write_file, replace_file | n/a | Arbeitskopie |
| | `exec` | + execute_command | nein | Arbeitskopie |
| claude | `none` | keine (`--tools ""`) | n/a | n/a |
| | `read` | Read, Grep, Glob, LS (`Read(./**)`) | n/a | n/a |
| | `write` | + Edit, Write (`Edit(./**)`) | n/a | Arbeitskopie |
| | `exec` | + Bash (nur in claudes Befehls-Sandbox) | nein | Arbeitskopie |
| codex | `none` | keine (Shell-Werkzeuge aus) | n/a | n/a |
| | `read` | Shell, Sandbox `read-only` | nein | n/a |
| | `write` | Shell, Sandbox `workspace-write` („Codex schreibt über Befehle“) | nein (`network_access=false`) | Arbeitskopie |
| | `exec` | wie `write` | ja (`network_access=true`) | Arbeitskopie |

Codex schreibt nur über Befehle; deshalb sind Befehle schon auf `write`
erlaubt. Die Websuche von codex ist auf allen Stufen aus
(`web_search="disabled"`), damit „Netz“ überall dasselbe heißt.

### Hülle und Projektion (claude und codex)

- Beide laufen in `/usr/bin/bwrap` (`--unshare-all --share-net`). Home ist
  ein tmpfs, `/usr` und `/etc` lesend. Das Projekt ist dort an seinem echten
  Pfad als Overlay-Arbeitskopie eingehängt (Mount-Reihenfolge wie im Abschnitt
  „Mount im Werkzeug-Kind“): `write`/`exec` `--overlay-src <basis> --overlay
  <oben> <arbeit>`, `none`/`read` mit Arbeitskopie `--ro-overlay`, ohne
  Arbeitskopie `--ro-bind`.
- **claude:** nur die kanonische Binary (lesend), `~/.claude/.credentials.json`
  (schreibbar durchgereicht, nie gelesen) und die Sitzungsablage
  `KALNOR_DATA/claude-sessions/<kodierter-Pfad>` als `~/.claude/projects`.
  Der echte `~/.claude/projects` und `~/.claude.json` sind nie sichtbar
  (Eintrag in `geschuetzte_pfade`); `claude --resume` findet seine
  Sitzungen in der eigenen Ablage. Hinweis: Sitzungen aus der Zeit vor R20
  liegen im echten `~/.claude/projects` und sind nicht fortsetzbar.
- **codex:** wie die Lese-Hülle aus R19b (`CODEX_HOME/auth.json` und
  `sessions/` schreibbar, Binary-Ordner lesend).
- Datenordner, Konfiguration, Registry/secrets, `~/.ssh`, `~/.gnupg` sind nie
  sichtbar: `huelle_quellen_pruefen` prüft alle Bindquellen und die
  Systembinds gegen `geschuetzte_pfade`. Liegt eine Quelle in einem geschützten
  Pfad (oder ist gleich), ist das ein Fehler; enthält sie einen, wird er über
  `LeseSandbox::ausblenden` mit einer leeren, nur lesenden Fläche überdeckt
  (nach dem Overlay, nie in der oberen Schicht: die Arbeitskopie bleibt
  unverändert). Der Wirkungsbereich ist Lesen und Schreiben, claude, codex
  und der Werkzeug-Kind der API-Backends. Overlay-Quellen (Arbeitskopie) und
  die Sitzungsablage liegen im Datenordner, sind in der Hülle aber nie als
  Pfad sichtbar. Die Arbeitskopie-Ziele bleiben unter den Regeln der
  Sandbox (`LeseSandbox`, neues Feld `abbildungen` für Binds mit anderem Ziel).
- `KALNOR_HULL_RO` (absolute Pfade, durch `:` getrennt) blendet zusätzliche
  Pfade lesend ein; sie durchlaufen dieselbe Prüfung. Gedacht für Tests.

### claude: Befehle ohne Netz

Geprüft am 2026-11-12 (claude 2.1.322 in der Hülle): claudes eigene
Befehls-Sandbox (`--settings` mit `sandbox`) läuft in der Hülle (verschachteltes
bwrap, Netz-Namespace, Proxy mit leerer Erlaubnisliste). Befehle erreichen das
Netz nicht: `curl` → `HTTP 403 blocked-by-allowlist`, `curl --noproxy '*'` →
`Could not resolve host`, `getent hosts` scheitert. Deshalb gilt für claude
`exec`: Befehle ohne Netz, nur die CLI selbst hat Netz.

- Die Einstellungen sind fest (`BEFEHLS_SANDBOX_EINSTELLUNGEN`):
  `sandbox.enabled`, `failIfUnavailable` (ohne Sandbox startet kein Befehl),
  `allowUnsandboxedCommands: false`, `autoAllowBashIfSandboxed`.
- Die Abo-Policy erlaubt `--settings` nur mit genau diesem Wert, einmal.
- Die Dateiregeln (`Read(./**)`, `Edit(./**)`) erzeugt weiter Kalnor; `Bash`
  steht nur auf `exec` in `--allowedTools`.
- Trifecta-Regel: `lauf_hat_netz` ist nur bei codex auf `exec` wahr. Die
  Befehle von claude und der Provider-Backends haben kein Netz, codex auf
  `write` auch nicht.

### Arbeitskopie von claude und codex

- Die Session-ID (UUID) kennt die CLI erst nach dem Start. `session_id_gueltig`
  akzeptiert deshalb neben `sess_<32 hex>` auch UUIDs. Ein neuer Lauf mit
  `write`/`exec` legt die Arbeitskopie unter dem vorläufigen Namen
  `sess_<hex der Lauf-ID>` an und benennt sie nach dem Lauf auf die
  Session-ID um (`Arbeitskopie::umbenennen`, die Sperre bleibt gültig). Eine
  Wiederaufnahme (`--resume`) öffnet die Arbeitskopie der Sitzung (oder legt
  sie unter der Session-ID an). Meldet der Lauf keine Session: leere Arbeitskopie
  wird entfernt, eine mit Änderungen bleibt unter dem vorläufigen Namen
  (Hinweis auf stderr).
- Folgeaufträge von claude und codex arbeiten auf derselben Arbeitskopie
  weiter wie im Provider-Pfad; die Sperre gilt je Arbeitskopie.
- `none` und `read` sehen eine vorhandene Arbeitskopie nur lesend.
- Die Ergebnisse (`ergebnisse.rs`) zeigen die Dateien als offen (in der
  Arbeitskopie) bzw. übernommen.

### CLI, Chat, Web

- `kalnor run --access none|read|write|exec` für alle Backends (Standard
  `read`). `--tools`, `--allow`, `--sandbox`, `--read-sandbox` gibt es nicht
  mehr; die Zuordnung zu Werkzeugen, Regeln und Sandbox macht `run`.
  `--access none` mit `--mcp` oder `--skills` ist ein Bedienfehler.
- `kalnor chat --access none|…`, `/access none|read|write|exec` (ohne
  Argument die Stufentabelle des Backends).
- Web: `access.levels` immer alle vier Stufen; nicht verfügbare bleiben
  sichtbar, deaktiviert, mit Grund (`access.blocked`). `access.direct` ist
  immer `false`.

### Restrisiko

- Kein seccomp-Filter in der Hülle von claude und codex (der Filter des
  Werkzeug-Kinds wird noch nicht durchgereicht).
- claude und codex haben in der Hülle Netz (API der CLI); ein Modell mit
  `exec` könnte über die CLI selbst nichts ausleiten, was nicht ohnehin an den
  Anbieter geht, aber codex-`exec`-Befehle haben Netz (Trifecta-Regel gilt).
- Das Werkzeug `LS` kennt claude 2.1.322 nicht mehr; der Name steht weiter in
  der Liste, die CLI ignoriert ihn.

### R20, Runde 2: Befunde des Sicherheitsreviews (zu da77b60)

1. **Abo-Token für Befehle unlesbar.**
   - claude: `--settings` enthält `sandbox.filesystem.denyRead: ["~/.claude"]`
     (`BEFEHLS_SANDBOX_EINSTELLUNGEN`, Policy weiter exakt). Live: Bash
     `test -r ~/.claude/.credentials.json` → GESPERRT (ohne denyRead LESBAR).
   - codex: Befehle laufen unter einem Rechteprofil statt unter `-s`/`sandbox_mode`:
     `-c default_permissions="kalnor"`, `-c permissions.kalnor.filesystem={":minimal"="read",
     ":project_roots"={"."="read|write"}, "<Programmordner>"="read", "<CODEX_HOME>/auth.json"="none"}`,
     `-c permissions.kalnor.network.enabled=<true|false>`. Das Netz der Befehle hängt allein an
     `network.enabled` (`exec` true). `-s`, `--sandbox`, `sandbox_mode` und
     `sandbox_workspace_write.*` sind per Policy verboten, weil sie das Profil überstimmen
     (live: mit `-s workspace-write` wäre das Token lesbar). Codex `exec` bleibt deshalb
     verfügbar (nicht gesperrt). Live: `test -r auth.json` → GESPERRT auf read, write, exec.
2. **Codex-Sitzungen je Unterhaltung:** `KALNOR_DATA/codex-sessions/<Thread-ID>` ist in der Hülle
   `CODEX_HOME/sessions`; ein neuer Lauf nutzt `sess_<Lauf-ID>` und wird nach dem Lauf auf die
   Thread-ID umbenannt (ohne Thread-ID entfernt). Das echte `sessions/` ist nie eingebunden;
   `--resume` findet nur die eigene Ablage. Sitzungen aus der Zeit vor R20 sind nicht fortsetzbar.
3. **Claude-Ablage:** Schlüssel ist der SHA-256 des kanonischen Projektpfads (64 Hex-Zeichen).
4. **`none`:** Das Projekt wird nicht eingehängt (leeres, schreibgeschütztes Arbeitsverzeichnis,
   keine Arbeitskopie, keine Projektdoku: weder `AGENTS.md` noch `CLAUDE.md`). Codex schaltet alle
   Werkzeug-Features ab (`NONE_FEATURES_AUS`, Stand 0.166: shell_tool, unified_exec, view_image,
   image_generation, multi_agent, browser_use, browser_use_external, computer_use, in_app_browser,
   sleep_tool, skill_search, goals, hooks, worktrees, code_mode_host) und `project_doc_max_bytes=0`.
   Bei einem Versionswechsel von codex ist die Liste neu gegen `codex features list` zu prüfen.
5. **Sperren:** Leser (`read`/`none`, Provider eingeschlossen) nehmen die gemeinsame Sperre der
   Arbeitskopie, Schreiber, `apply` und `discard` die exklusive; sie schließen sich gegenseitig aus
   (`Arbeitskopie::sperren_gemeinsam`).
6. **`KALNOR_HULL_RO`** wirkt nur in Debug-Builds; im Release-Build wird er ignoriert.
7. **`read`/`none` + `--mcp-write`:** Der Start lehnt ab (CLI Exit 2, Web 400, Chat-Einstellung und
   `/access`, `/mcp`); auch ein Folgeauftrag auf `read` mit schreibenden Servern des Vorlaufs.
