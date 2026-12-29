# Kalnor – Benutzerhandbuch

Dieses Handbuch beschreibt Einrichtung, Konfiguration und Bedienung von Kalnor für Endanwender – sowohl für die **Web-/Desktop-Oberfläche** als auch für die **Kommandozeile (`kalnor`)**.

---

## 1. Überblick & Erste Schritte

Kalnor ist eine lokale Arbeitsfläche für KI-gestützte Arbeit mit Projekten, Dateien, Terminal, Wissen und Kostenübersicht. Alle Daten bleiben lokal auf deinem Rechner; `kalnor web` lauscht standardmäßig auf `127.0.0.1` (Loopback), während optionales `--bind` / `--allow-host` unverschlüsseltes HTTP für verschlüsselte Overlay-Netze wie Tailscale oder SSH-Portweiterleitungen bereitstellt.

### Startarten
- **Desktop-App (`desktop-shell`)**: Startet das eigene Fenster inklusive eingebetteter Weboberfläche.
- **Weboberfläche im Browser**:
  ```sh
  kalnor web          # startet den lokalen Server
  kalnor web open     # öffnet die Oberfläche im Browser (oder --app)
  ```
- **Anmeldung**: Bei der ersten Nutzung oder abgelaufener Sitzung im Terminal einmalig ausführen:
  ```sh
  kalnor web login
  ```
  Die Sitzung gilt gleitend 14 Tage (maximal 30 Tage).
- **Interaktiver CLI-Chat**:
  ```sh
  kalnor              # oder: kalnor chat --cwd /pfad/zum/projekt
  ```

---

## 2. Pflicht vs. Optional – Was muss eingerichtet werden?

| Bereich | Pflicht? | Zweck | Wo konfigurieren? |
|---|---|---|---|
| **Mindestens ein Backend** | **Ja (Pflicht)** | Führt Anfragen aus (Abo-CLI, API-Schlüssel oder lokales Modell) | **Einstellungen → Backends** oder **Einstellungen → Konfiguration → Schlüssel & API-Keys** |
| **Lokale Server** | Nein (Optional) | Ollama, `llama.cpp` oder LM Studio nutzen bzw. verwalten | **Einstellungen → Lokale Server** / `local-servers.json` |
| **Wissensordner & Schutzstufen** | Nein (Optional) | Markdown-Notizen durchsuchen, mit `@` anhängen, Schutzstufen (`public`/`work`/`private`) | **Einstellungen → Konfiguration** / `sources.json` |
| **Profil-Ordner** | Nein (Optional) | Eigenes Git-Repo für gemeinsame Regeln, Skills und `environment.json` | **Einstellungen → Konfiguration** |
| **MCP-Server, Skills & Schlüssel** | Nein (Optional) | Externe Werkzeuge (`environment.json`), Skills (`SKILL.md`) und API-/MCP-Zugangsdaten (`0600`) | **Einstellungen → Konfiguration** |
| **Multi-Machine-Sync (`usage_sync`)** | Nein (Optional) | Verbrauch mehrerer Rechner konfliktfrei abgleichen und gesamt auswerten | **Einstellungen → Konfiguration** / `sources.json` |
| **Erweiterter Zugriff** | Nein (Optional) | Terminal, projektloser Recherche-Browser, Desktop-Bedienung (alle standardmäßig **aus**) | **Einstellungen → Bedienung** |
| **Entwicklungsstandards** | Nein (Optional) | Globale oder projektbezogene Regeln & UI-Profil | **Einstellungen → Standards** / `standards.v1.json` |
| **Eigene Provider/Router/Preise** | Nein (Optional) | Zusätzliche OpenAI-/Anthropic-Endpunkte oder eigene Routing-Regeln | `~/.config/kalnor/` (`providers.v1.json`, `router.v1.json`, …) |

---

## 3. Backends & Geheimnisse (`Einstellungen → Backends`)

Kalnor unterstützt drei Arten von Backends:

1. **Abo-/CLI-Backends**
   - **Claude Code (`claude`)**: Nutzt deine lokale Claude-Anmeldung.
   - **Codex (`codex`)**: Nutzt deine lokale Codex-CLI-Anmeldung.
   - **Antigravity (`agy`)**: Nutzt das lokale `agy`-CLI (inkl. Live-Kontingentabfrage).
2. **API-Anbieter** *(optional — nur nötig, wenn du API-Keys statt Abo-CLIs nutzt)*
   - **DeepSeek (`deepseek`)**, **Kimi (`kimi`)**, **Anthropic API (`anthropic-api`)**, **OpenRouter (`openrouter`)** sowie eigene Anbieter aus `providers.v1.json`.
3. **Lokale Modelle (`local`)**
   - Ollama, `llama.cpp` oder LM Studio auf Loopback (`127.0.0.1` / `localhost`).

### API-Schlüssel sicher ablegen & ehrliche Schutzgrenzen
Geheimnisse gehören **niemals** in ein Projekt-Repository, sondern ausschließlich in deinen Benutzer-Konfigurationsordner:
- **Direkt in der App**: Unter **Einstellungen → Konfiguration → Schlüssel & API-Keys** findest du die eingebauten API-Provider-Keys (`DEEPSEEK_API_KEY`, `KIMI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`) sowie `GITHUB_TOKEN` für MCP-Tools. Über **Eigenen Schlüssel hinzufügen** kannst du beliebige weitere API-Keys oder MCP-Tokens manuell eintragen, überschreiben oder löschen.
- **Ehrlicher Speicher- und Zugriffsschutz**:
  - Werte werden lokal in `~/.config/kalnor/secrets/keys.env` (API-Schlüssel) und `~/.config/kalnor/secrets/mcp.env` (MCP-Zugangsdaten) mit **Dateischutz `0600`** (Verzeichnis `0700`, nur für dein eigenes Benutzerkonto lesbar) gespeichert — **nicht zusätzlich verschlüsselt**.
  - Einmal gespeicherte Werte werden in der Oberfläche **nie wieder im Klartext angezeigt** (nur Status *Gesetzt* / *Nicht gesetzt*).
  - **Modell-Werkzeugaufrufe** laufen unter Linux in der `bwrap`-Sandbox (`bubblewrap >= 0.9.0`; unter Ubuntu 24.04+ muss AppArmor unprivilegierte User-Namespaces für `/usr/bin/bwrap` zulassen oder `kernel.apparmor_restrict_unprivileged_userns=0` gesetzt sein), in der `secrets/*`, `~/.ssh` und `~/.gnupg` ausgeblendet sind und keine Anbieter-Schlüssel vererbt werden. Direkte API-/Lokalanbieter-Werkzeugkinder laufen immer ohne Netzwerk, während CLI-Agentenläufe standardmäßig das Host-Netz teilen, sofern nicht die strikte ausgehende Filterung (`--egress-proxy`) aktiviert ist. Das optionale **In-App-Terminal** (**standardmäßig aus**) öffnet hingegen eine echte, nicht-gesandboxte Benutzer-Shell mit den vollen Rechten deines Betriebssystem-Kontos (Anbieter-Schlüssel werden dort nicht als Umgebungsvariablen injiziert, als dein Benutzerkonto kann die Shell jedoch eigene Dateien auf der Festplatte lesen).
  - Erkannte Geheimnisse werden **in Ledger-Ereignissen, Logs sowie Web-/CLI-Ausgaben automatisch geschwärzt**. Aus Benutzereingaben (Prompts) werden sie vor dem Versand an das gewählte Modell **nicht** entfernt (füge keine Klartext-Geheimnisse in Prompts ein; Notizen unter `private/` werden gegenüber externen Backends automatisch zurückgehalten).
  - Grenze: Lokale Prozesse desselben Betriebssystem-Benutzers außerhalb der Sandbox können die `0600`-Dateien lesen; sichere dein Benutzerkonto entsprechend (z. B. Festplattenverschlüsselung).

### Einrichtung prüfen
- **Weboberfläche**: **Einstellungen → Backends** → bei jedem Backend steht ein Prüfknopf (*Anmeldung prüfen*, *Schlüssel prüfen* oder *Verbindung prüfen*) sowie *So richtest du es ein* mit kopierbaren Schritten.
- **CLI**:
  ```sh
  kalnor settings
  kalnor settings help deepseek
  kalnor settings check claude
  ```

---

## 4. Lokale Server & Hardware (`Einstellungen → Lokale Server`, `Hardware`, `Verlauf`)

- **Automatische Erkennung**: Kalnor erkennt laufende lokale OpenAI-kompatible Server (Ollama, `llama.cpp`, LM Studio) auf Loopback. Über **Übernehmen** (oder `kalnor settings adopt`) werden sie in `~/.config/kalnor/local-servers.json` eingetragen.
- **Verwaltete `llama.cpp`-Server**: Unter **Einstellungen → Lokale Server** kannst du eigene Server mit Modell, `--ctx`, `--gpu-layers`, `--flash-attn`, `--cache-type-k/v` und Auto-Stopp anlegen, starten und stoppen (`kalnor local add|start|stop|status`).
- **Hardware & Optimierung**: Unter **Hardware** (`kalnor settings hardware`) siehst du erkannte GPUs, VRAM-Budget, RAM und freien Speicher. Mit **Optimieren** (`kalnor settings optimize --server NAME`) berechnet Kalnor passende Parameter, und mit **Messen** (`kalnor local bench`) misst du den Durchsatz.
- **Verlauf & Rückgängig**: Jede Änderung an `local-servers.json` wird gesichert. Unter **Verlauf** (`kalnor settings history` / `kalnor settings undo`) kannst du Änderungen jederzeit mit Vorschau zurücknehmen.

---

## 5. Wissens-Repo, Profil-Ordner, MCP-Server & Skills (`Einstellungen → Konfiguration`)

Unter **Einstellungen → Konfiguration** verwaltest du deinen gesamten lokalen Benutzerstand direkt in der App – ohne manuell JSON-Dateien bearbeiten zu müssen:

1. **Wissensordner & Schutzstufen (`sources.json`, optional)**:
   - **Bestehenden Ordner verbinden**: Pfad zu einem vorhandenen Markdown-Wissensordner (mit `public/`, `work/`, `private/`) eintragen und **Verbinden / Speichern** wählen.
   - **Bei Null starten**: Über **Neuen Wissensordner anlegen** richtet Kalnor am gewünschten Pfad direkt eine frische Wissensstruktur (`INDEX.md`, `log.md`, `public/`, `work/`, `private/`) ein und verbindet sie automatisch.
   - **Schutzstufen (Scopes)**:
     - `public`: frei teilbare Notizen und Referenzen.
     - `work`: Projekt- und Arbeitsnotizen.
     - `private`: persönliche Informationen, Konten oder lokale Infrastruktur. **Datenschutzregel**: Notizen aus `private/` werden bei externen API-Backends automatisch zurückgehalten und niemals ungefragt nach außen gesendet.
2. **Optionaler Profil-Ordner**:
   - Falls du deine `environment.json`, Regeln (`AGENTS.md`) oder `skills/` in einem eigenen privaten Git-Repository über mehrere Rechner pflegst, kannst du dessen Pfad unter **Optionaler Profil-Ordner** hinterlegen. Leer lassen, um direkt `~/.config/kalnor/` zu nutzen.
3. **MCP-Server (`environment.json`, optional)**:
   - Unter **MCP-Server** siehst du die aktive Quelle (`environment.json`) und kannst Server direkt anlegen, **bearbeiten**, pausieren/aktivieren oder entfernen.
   - **Transporte**: Unterstützt werden **`stdio`** (lokaler Befehl + Argumente), **`http`** (Streamable HTTP) und **`sse`** (Server-Sent Events) mit URL und optionalem Bearer-Auth-Schlüssel.
   - **Vertrauensgrenze bei `stdio`**: Konfigurierte `stdio`-MCP-Server starten als **lokale Host-Prozesse außerhalb von `bwrap`** (mit bereinigter Basisumgebung plus den ausdrücklich verknüpften Variablen aus `secrets/mcp.env`). Aktiviere daher nur vertrauenswürdige, versionsgepinnte MCP-Pakete und Programme.
   - **Env-/Schlüssel-Verknüpfung ohne Klartext**: Umgebungsvariablen (`VAR=SCHLUESSEL`) und Auth-Header werden immer als Platzhalter (`${SCHLUESSEL}`) gespeichert und zur Laufzeit aus `~/.config/kalnor/secrets/mcp.env` (`0600`) aufgelöst – Klartext-Tokens werden nie in `environment.json` geschrieben. Fehlende Schlüssel erscheinen als klickbares Warn-Badge und springen direkt ins Feld unter **Schlüssel & API-Keys**.
   - **Neutrale Vorlagen**: Mit einem Klick lädst du fertige Vorlagen (`filesystem`, `github`, `fetch`, `postgres`, `remote-http`, `remote-sse`) ins Formular, passt Pfade/URLs an und speicherst. Schreibende Werkzeugaufrufe erfordern immer deine ausdrückliche Freigabe.
4. **Skills (`SKILL.md`, optional)**:
   - Unter **Skills (SKILL.md)** listet Kalnor alle gefundenen Skills aus dem aktiven Skill-Ordner (sowie schreibgeschützte Quellordner wie `skills-extern/`).
   - **Anlegen & Bearbeiten**: Über **Neuer Skill** oder **Bearbeiten** pflegst du Skills wahlweise im Modus **Strukturiert** (Slug, Name, Beschreibung, Anleitung) oder als **Roh-Markdown (`SKILL.md`)** mit YAML-Frontmatter.
   - **Importieren**: Über **SKILL.md importieren** lädst du bestehende Markdown-Skill-Dateien (bis 256 KiB) direkt in den aktiven Skill-Ordner. Existiert ein Slug bereits, schützt Kalnor vor versehentlichem Überschreiben und verlangt die ausdrückliche Option **Vorhandenen überschreiben**.
5. **Verwendung im Alltag**:
   - Im Composer mit `@` gezielt Notizen und mit `/` Befehle oder Skills an ein Gespräch anhängen.
   - Im Reiter **Wissen** Notizen durchsuchen, pflegen und prüfen.
   - CLI-Werkzeuge: `kalnor wissen index`, `kalnor wissen check`, `kalnor wissen search <begriff>`.

---

## 6. Verbrauchsabgleich über mehrere Rechner (`usage_sync`, optional)

Ohne weitere Konfiguration arbeitet Kalnor rein lokal und speichert den Verbrauch in `ledger.sqlite` sowie `extern-usage.sqlite`.

Wenn du Kalnor auf **mehreren Systemen** nutzt (z. B. Dual-Boot Linux + Windows oder Desktop + Laptop) und unter **Kosten & Verbrauch** sowohl jeden Rechner einzeln als auch die Gesamtsumme sehen möchtest, kannst du `usage_sync` direkt unter **Einstellungen → Konfiguration → Wissensdatenbank & Sync** aktivieren (Sync aktivieren, Zielpfad, `machine_id` und optional `Git-Sync`) oder in `~/.config/kalnor/sources.json` eintragen:

```json
{
  "version": 1,
  "sources": {
    "public": {
      "root": "/pfad/zum/wissens-repo/public",
      "read": true,
      "write": false
    },
    "work": {
      "root": "/pfad/zum/wissens-repo/work",
      "read": true,
      "write": true
    },
    "private": {
      "root": "/pfad/zum/wissens-repo/private",
      "read": true,
      "write": true
    }
  },
  "usage_sync": {
    "path": "/pfad/zum/sync-ordner",
    "machine_id": "host-linux",
    "git_sync": true
  }
}
```

### Felder von `usage_sync`
- **`path`** *(Pflicht, sobald `usage_sync` gesetzt ist)*: Frei wählbarer Zielordner – z. B. ein Unterordner in deinem Wissens-Repo (`.../private/usage`), ein eigenes Git-Repo oder ein lokal synchronisierter Cloud-Ordner. Kalnor schreibt pro Maschine und Monat eine eigene Datei `<path>/<machine_id>/<YYYY-MM>.jsonl`. Dadurch entstehen **keine Merge-Konflikte** zwischen verschiedenen Rechnern.
- **`machine_id`** *(optional)*: Eindeutiger Name dieses Rechners (erlaubt: `a-z`, `0-9`, `.`, `_`, `-`, max. 64 Zeichen). Fehlt das Feld, verwendet Kalnor automatisch den System-Hostnamen.
- **`git_sync`** *(optional, Standard `false`)*: Wenn `true` und `path` in einem Git-Repository liegt, führt `kalnor usage sync` vor dem Einlesen `git pull --rebase` aus und committet/pusht geänderte Monatsdateien der eigenen Maschine danach automatisch.

### Wichtige Befehle für Abgleich & Altwerte
- **Abgleichen**:
  ```sh
  kalnor usage sync
  ```
  Exportiert den eigenen lokalen Verbrauch (Ledger + erkannte externe CLI-Sitzungen) nach `<path>/<machine_id>/<YYYY-MM>.jsonl` und importiert alle fremden `machine_id`-Ordner in `extern-usage.sqlite`.
  Optional zum Testen oder Überschreiben: `--path <ORDNER>`, `--machine <NAME>`, `--no-git`.
- **Bestehendes `ledger.sqlite` (Altwerte) übernehmen**:
  ```sh
  kalnor usage import-ledger /pfad/zu/ledger.sqlite --machine alter-stand
  ```
  Aggregiert alle Anfragen aus einer vorhandenen `ledger.sqlite` (z. B. vor einem Reset) in das dauerhafte Verbrauchsarchiv unter der gewählten Maschinenkennung.
- **Archiv-Dateien aus früheren Tools verwalten**:
  ```sh
  kalnor usage archive                      # zeigt alle importierten Maschinen
  kalnor usage import DATEI.json            # importiert eine Archivdatei (Format v2)
  kalnor usage forget MASCHINE --yes        # entfernt eine Maschine wieder
  ```
- **In der Oberfläche**: Unter **Kosten & Verbrauch** erscheint bei mehr als einer Maschine bzw. im Archiv automatisch die Tabelle **Nach Maschine**, und im Abschnitt **Archiv** kannst du Archivdateien direkt hochladen oder entfernen.

---

## 7. Bedienung, Darstellung & Erweiterter Zugriff (`Einstellungen → Bedienung`)

### Eingabe & Anzeige
- **Senden mit Strg+Enter**: Schaltet zwischen „Enter sendet / Umschalt+Enter = neue Zeile“ und der alten Belegung um.
- **Anzeigewährung**: `EUR` (Standard, Umrechnung über EZB-Referenzkurs höchstens alle 12 Stunden, Anzeige mit `≈`) oder `USD`. Gespeichert wird intern immer exakt.
- **Design & Farbpaletten**: `System`, `Hell` oder `Dunkel` mit je 4 hellen (`Kalnor Werkbuch`, `GitHub Light`, `Solarized Light`, `Catppuccin Latte`) und 4 dunklen Paletten (`Kalnor Slate`, `Monokai`, `Catppuccin Mocha`, `Dracula`). Gilt pro Browserprofil.
- **Desktop-Benachrichtigungen**: Informiert bei abgeschlossenen Läufen oder wartenden Freigaben im Hintergrund.

### Funktionen mit erweitertem Zugriff (alle standardmäßig AUS)
1. **Terminal in der App erlauben**: Zeigt im Arbeitsbereich einen Reiter *Terminal* mit einer echten Shell (als dein Benutzer, ohne Sandbox, maximal 4 Terminals gleichzeitig, ohne Anbieter-Schlüssel). Server-seitig erzwungen: bei *Aus* lehnt der Server jede Terminal-Verbindung ab. Kopieren funktioniert mit `Strg+Umschalt+C`, smartem `Strg+C` bei aktiver Markierung (ohne Markierung sendet `Strg+C` weiterhin `SIGINT` an die Shell) sowie `Strg+Einfg`.
2. **Recherche im Browser ohne Projekt**: Erlaubt Gesprächen ohne Projekt einen eigenen, leeren Browser nur zum Lesen und Navigieren (keine Anmeldungen, keine Formulareingaben, nicht mit Anhängen).
3. **Desktop-Bedienung**: Erlaubt Kalnor das Bedienen von Desktop-Apps (`--mcp desktop --desktop-session ...`). Wählbar zwischen *Alles erlaubt, außer gesperrt* (Sperrliste) und *Alles gesperrt, außer erlaubt* (Allowlist). Passwortfelder bleiben immer gesperrt.

---

## 8. Entwicklungsstandards & UI-Profil (`Einstellungen → Standards`)

- **Globale Standards**: Werden in `~/.config/kalnor/standards.v1.json` gespeichert und im Reiter **Einstellungen → Standards** gepflegt. Jede Option besitzt eine ausklappbare Erklärung sowie eine Live-Vorschau der aktiven Regeln.
- **Projekt-Überschreibungen**: Eine Datei `.kalnor/standards.json` im Projektordner überschreibt gezielt einzelne globale Vorgaben.
- **UI-Profil-Generator**: Erstellt `.kalnor/ui-profile.json` für automatische UI-Prüfungen (`kalnor ui-check`).
- **CLI**: `kalnor standards show`, `kalnor standards help`, `kalnor standards check`.

---

## 9. Arbeiten im Alltag

- **Zugriffsstufen je Lauf**:
  - `Keine`: Nur Textantwort ohne Dateizugriff.
  - `Lesen`: Dateien lesen und durchsuchen, keine Änderungen.
  - `Schreiben`: Änderungen landen zuerst sicher in einer **Arbeitskopie** (oder im **Git-Worktree**). Erst nach **Übernehmen** (`kalnor apply`) stehen sie im echten Projektordner; **Verwerfen** (`kalnor discard`) macht alles ungeschehen.
  - `Ausführen`: Darf zusätzlich Befehle in der Sandbox ausführen (`--allow-command-net` optional bei `codex`).
- **Auftragsketten (`Kette`)**: Mehrstufiger Ablauf **Planen → Umsetzen → Prüfen → Review**. Im Modus **Router** (`auto`) wählt Kalnor je Schritt das passende Modell anhand Aufgabe, Budget und Kontingent und eskaliert bei Fehlern automatisch; im Modus **Fest** gelten deine festen Vorgaben.
- **Warteschlange & Andockbares Layout**: Während ein Lauf arbeitet, kannst du Folgeaufträge mit **Einreihen** in die Warteschlange legen oder mit **Sofort** unterbrechen. Im Arbeitsbereich lassen sich Terminal und Detailbereiche auch in die untere Dock-Zone ziehen.
- **Diktieren.** Im Terminal startet F4 die Aufnahme, ein zweites F4 beendet sie. Esc verwirft sie. Im Desktop oder Browser verwendest du die Mikrofontaste am Eingabefeld. Kalnor fügt das Transkript am Cursor ein, auch während ein Auftrag läuft. Du kannst es vor dem Senden korrigieren. Eine Aufnahme dauert bis zu 60 Sekunden. Das Sprachmodell läuft auf dem Linux-Rechner, auf dem der Harness arbeitet.
- **Werkzeugaufrufe nachvollziehen.** Öffne im Bereich *Aktivität* die Anzahl der Werkzeuge. Die Liste zeigt die Aufrufe des gewählten Auftrags in zeitlicher Reihenfolge. Öffne einen Eintrag für die aufgezeichnete Eingabe, Ausgabe und den Status. Die Zeile mit dem letzten Aufruf führt direkt zu dessen Details.
- **Anhänge & Ergebnisse**: Bilder (PNG, JPEG, WebP, GIF bis 5 MiB) per Einfügen oder Dateiauswahl anhängen; erzeugte Dateien im Reiter *Ergebnisse* ansehen, kommentieren oder als ZIP/Markdown exportieren (`kalnor files`, `kalnor export`).

### Datenschutz-Badge, „Strikt lokal“-Schloss & Schutz beim Wechsel `Lokal → Online`
Im Gesprächskopf zeigt ein farbiges **Datenschutz-Badge** jederzeit den aktuellen Stand:
- **`Strikt lokal`** *(grün, gerahmt)*: Serverseitig gesperrtes lokales Gespräch — jeder Wechsel auf ein Online-Backend wird dauerhaft und hart abgelehnt.
- **`Lokal`** *(grün)*: Rein lokales Gespräch — alle Aufträge liefen bisher ausschließlich über lokale Modelle auf deinem Rechner.
- **`Lokal · vorher online`** *(gelb/amber)*: Aktuell wieder lokal, aber frühere Aufträge in diesem Gespräch liefen bereits über ein Online-Backend.
- **`Online · Abo`** *(blau)*: Läuft über dein Abo-CLI (`claude`, `codex`, `agy`) — Eingaben gehen an den jeweiligen Anbieter.
- **`Online · API`** *(amber)*: Läuft über eine externe API (`deepseek`, `kimi`, `anthropic-api`, `openrouter`, eigene Provider).

**Serverseitiges „Strikt lokal“-Schloss (optional)**:
- Beim Start eines neuen lokalen Gesprächs kannst du im Composer über den Chip **Nur lokal** (oder im Dialog *Gespräch einrichten* über **Nur lokal sperren (Strikt lokal)**) das serverseitige Schloss aktivieren.
- Ein laufendes oder bestehendes **rein lokales** Gespräch lässt sich jederzeit nachträglich über den Knopf **Nur lokal sperren** neben dem Datenschutz-Badge sperren (mit Bestätigungsdialog).
- **Durchsetzung**: Sobald ein Gespräch als `local_only` gesperrt ist, deaktiviert die Oberfläche alle Online-Backends und der Server lehnt jeden Folgeauftrag, jede Warteschlangen-Aktion und jeden Fork auf ein Abo- oder API-Backend hart mit HTTP `409` (`local_only_locked`) ab – auch mit `skip_context`. Die Sperre lässt sich für dieses Gespräch nicht wieder aufheben; bei Bedarf startest du einfach ein neues Gespräch.

Wenn du in einem **nicht gesperrten, bisher rein lokalen Gespräch** auf ein Online-Backend wechselst und sendest, öffnet Kalnor vorab einen **Bestätigungs-Dialog mit 3 Optionen**:
1. **Abbrechen**: Nichts wird gesendet; das Gespräch bleibt lokal.
2. **Ohne Verlauf online senden**: Startet beim Online-Backend eine frische Sitzung **ohne** den bisherigen lokalen Gesprächsverlauf als Kontext (`skip_context: true`).
3. **Mit Verlauf online senden**: Bewusste Freigabe — sendet die Kontext-Brücke des bisherigen Verlaufs an das Online-Backend.

### Komprimieren (`/compact`) & Kontext-Brücke
Bei sehr langen Gesprächen kannst du über den Knopf **Komprimieren** im Gesprächskopf oder den Slash-Befehl `/compact [Fokus]` einen kompakten Checkpoint erzeugen:
- Kalnor startet eine frische Sitzung, fasst Ziel, Entscheidungen, geänderte Dateien und nächste Schritte kompakt zusammen und stellt den Punkt im Verlauf als **Trenner** (*„Kontext komprimiert · frische Sitzung ab hier“*) mit **einklappbarer Zusammenfassung** dar.
- Bei späteren Backend-/Modellwechseln oder einem weiteren `/compact` startet die Kontext-Brücke automatisch ab dem **letzten abgeschlossenen Compact-Checkpoint** (Zusammenfassung + alle Aufträge danach) statt die alten Runden davor erneut mitzuschicken.

### Konflikte beim Übernehmen von Arbeitskopie-Änderungen
Wurden Dateien im echten Projektordner verändert, seit die Arbeitskopie entstand, überschreibt Kalnor nichts stillschweigend. Der Dialog **Änderungen übernehmen?** bietet bei Konflikten **3 sichere Wege**:
1. **In neuen Git-Branch sichern** *(empfohlen in Git-Repos)*: Legt über einen isolierten temporären `git worktree` ab `HEAD` einen eindeutigen Branch `kalnor/apply-<id>` an, übernimmt alle übernehmbaren Änderungen (ohne gesperrte/ignorierte Pfade), committet sauber und räumt den temporären Worktree wieder auf — **dein aktueller Arbeitsordner bleibt völlig unverändert**. Im Anschluss zeigt Kalnor den Branch-Namen und den kopierbaren Befehl `git merge kalnor/apply-<id>`.
2. **Nur konfliktfreie Dateien übernehmen**: Übernimmt selektiv nur alle Dateien ohne Konflikt; die Konfliktdateien bleiben sicher in der Arbeitskopie liegen.
3. **Alle überschreiben**: Erst nach ausdrücklicher Bestätigungs-Checkbox aktiv.

### Arbeitskopie (Overlay) vs. Git-Branch (Worktree) & Aufräumen

Den Modus wählst du **vor dem Start** auf der Startansicht über den Chip **`Git-Branch (Worktree)` / `Arbeitskopie (Overlay)`** (erscheint bei gewähltem Projektordner, CLI-Backend `claude`/`codex`/`agy` und Zugriff `Schreiben` oder `Ausführen`). Standard ist `Git-Branch (Worktree)`; nach dem Start bleibt der Modus für dieses Gespräch fest.

| Aspekt | Arbeitskopie (Overlay) | Git-Branch (Worktree) |
|---|---|---|
| **Speicherort** | `~/.local/state/kalnor/worktrees/<session_id>/` (historischer Ordnername `worktrees/`; enthält in `oben/` **nur geänderte/neue Dateien**, keine Vollkopie des Repos) | `~/.local/state/kalnor/git-worktrees/<id>/baum/` + echter Git-Branch `kalnor/<id>` |
| **Während des Laufs** | Echter Projektordner und aktiver Branch (z. B. `main`) bleiben unberührt. | Echter Projektordner und aktiver Branch bleiben unberührt. |
| **Übernehmen / Mergen** | **`Übernehmen`** (`kalnor apply`) schreibt Änderungen atomar in den Projektordner und **löscht sie sofort aus `oben/`** (bei Teil-Übernahme bleiben nur nicht gewählte Dateien in `oben/`). Die leere Ordnerhülle, `meta.json` und die letzte Undo-Sicherung (`rueckgaengig/vorher/`, max. 64 MiB) bleiben für **Rückgängig** und Folgeaufträge im Gespräch erhalten. | **`Branch übernehmen`** committet offene Änderungen im Worktree bei Bedarf und übernimmt per `--ff-only` oder Merge in den Ziel-Branch (bei Konflikt sauberer Abbruch, Branch bleibt erhalten). Nach erfolgreichem Merge werden Worktree, Branch `kalnor/<id>` und `git-worktrees/<id>/` **sofort vollständig gelöscht**. |
| **Verwerfen** | **`Verwerfen`** (`kalnor discard`) leert `oben/` und `arbeit/` sofort; der verworfene Stand wird einmalig (bis zum nächsten Verwerfen) für **Verwerfen rückgängig** beiseite gelegt. | **`Branch verwerfen`** löscht Worktree, Branch `kalnor/<id>` und `git-worktrees/<id>/` **sofort restlos**. |
| **Endgültiges Löschen von der Platte** | Beim endgültigen Löschen des Gesprächs aus dem **Papierkorb** (manuell oder automatisch nach Ablauf der Frist `trash_days`) entfernt Kalnor `worktrees/<session_id>/` inkl. Undo-Sicherung vollständig — **nur, wenn 0 offene Änderungen darin liegen** (Sicherheitsnetz: unübernommene Änderungen werden bewusst bewahrt). | Bereits direkt nach Merge oder Verwerfen entfernt. |

> **Praxis-Hinweis vor Bauen & Installieren:** Bevor du im Terminal lokal baust oder installierst (z. B. `fish scripts/install.fish`), prüfe in der oberen Arbeitsraum-Leiste, ob noch **`Arbeitskopie: n Änderungen`** bzw. ein aktiver **`Aufgaben-Branch`** offen ist, und klicke zuerst **`Übernehmen`** bzw. **`Branch übernehmen`**. Sonst baut das Terminal noch den alten Stand von der Festplatte.

---

## 10. Tastenkürzel & Lokale Slash-Befehle

### Tastenkürzel (Weboberfläche)
| Taste | Aktion |
|---|---|
| `N` | Neues Gespräch |
| `/` | Suche |
| `,` | Einstellungen öffnen |
| `?` | Hilfe & Glossar öffnen |
| `↑` / `↓` | Gespräch in der Liste wählen |
| `Enter` | Gewähltes Gespräch öffnen (Liste) bzw. Auftrag senden (Eingabe) |
| `Umschalt`+`Enter` | Neue Zeile im Eingabefeld |
| `Esc` | Dialog/Ansicht schließen, zurück |

### Lokale Slash-Befehle (unterbrechen keinen laufenden Auftrag)
Tippe `/` im Eingabefeld für die Autovervollständigung:
- `/compact [Fokus]` – Gespräch in frischer Sitzung mit Checkpoint-Zusammenfassung komprimieren
- `/usage`, `/cost` – Verbrauch und Kosten anzeigen
- `/status` – Laufstatus und Kontingente
- `/diff` – Änderungen der Arbeitskopie öffnen
- `/model`, `/mcp` – Einstellungen / Modellauswahl öffnen
- `/terminal` – Terminal-Reiter im Arbeitsbereich öffnen
- `/wissen` – Wissensbereich öffnen
- `/glossar [begriff]` / `/erklaere [begriff]` – Hilfe & Glossar öffnen
- `/clear` – Neues Gespräch starten
- `/help` – Übersicht der lokalen Befehle anzeigen

---

## 11. Kosten, Verbrauch & Kontingente

- **Ansicht „Kosten & Verbrauch“**: Filterbar nach Zeitraum (`Heute`, `Woche`, `Monat`, `Alle`), Herkunft (`Alle`, `Kalnor`, `Extern`) sowie Gruppierung **Nach System**, **Nach Maschine**, **Nach Monat** und **Ketten**.
- **Kontingente**: Die Ringe unten links (und `kalnor quota [--refresh]`) zeigen freie Stunden-/Wochenkontingente sowie API-Guthaben mit farbcodierten Stufen (`>= 70 %` Warnung, `>= 85 %` kritisch) und genauer Restzeit bis zum Reset.
- **Claude-Statuszeile**: `kalnor statusline` liest das JSON der Claude-Code-Statuszeile von `stdin` und aktualisiert die Kontingente.

---

## 12. Sicherung, Isolation & Konfigurationsdateien

### Wartung & isoliertes Testen
- `kalnor backup` – Erstellt konsistente Sicherungen von `ledger.sqlite` und `extern-usage.sqlite`.
- **Schreibgrenzen auf dem Host:** Kalnor verändert niemals `~/.ssh/config`, `~/.gitconfig`, `~/.claude/`, `~/.codex/` oder andere Host-Tool-Konfigurationen. Eigene Zustandsdaten liegen in `KALNOR_CONFIG` (`~/.config/kalnor`), `KALNOR_DATA` (`~/.local/state/kalnor`) sowie den XDG-Laufzeit-/Cache-Ordnern (`$XDG_RUNTIME_DIR/kalnor`, `$XDG_CACHE_HOME/kalnor`), ergänzt um `~/Kalnor/Allgemein` nur beim Start eines projektlosen Gesprächs mit Standardeinstellungen. Explizite Git-Worktree-Läufe (`--worktree`, Auftragsketten oder Modus Git-Branch) legen reguläre `.git/worktrees/*`-Metadaten und `kalnor/*`-Branches im gewählten Projekt-Repository an.
- **Isolierter Testmodus:** Setze `KALNOR_CONFIG` und `KALNOR_DATA` auf isolierte Verzeichnisse unter `~/.cache/kalnor-try` (`mkdir -p -m 0700 ~/.cache/kalnor-try/config ~/.cache/kalnor-try/data`) oder nutze einen Container, um Kalnor sauber ohne Berührung deiner regulären Umgebung auszuprobieren.

### Alle Konfigurationsdateien im Überblick
Standard-Konfigurationsordner: `~/.config/kalnor/` (überschreibbar über Umgebungsvariable `KALNOR_CONFIG`).
Standard-Datenordner (Datenbanken, Sitzungen, Arbeitskopien, Worktrees): `~/.local/state/kalnor/` bzw. XDG-Datenordner (überschreibbar über `KALNOR_DATA`).

| Datei | Zweck |
|---|---|
| `secrets/keys.env` | API-Schlüssel der Anbieter (`0600`) |
| `secrets/mcp.env` | Zugangsdaten/Tokens für MCP-Server (`0600`) |
| `sources.json` | Wissens-Repo-Pfade, `run`-Optionen und optional `usage_sync` |
| `local-servers.json` | Registrierte und verwaltete lokale Modellserver |
| `standards.v1.json` | Globale Entwicklungsstandards (auch über UI pflegbar) |
| `providers.v1.json` | Zusätzliche/eigene Anbieter-Definitionen |
| `chains.v1.json` | Standardrollen für Auftragsketten |
| `router.v1.json` | Regeln für den automatischen Modell-Router |
| `prices.v3.json` | Preis-Tabelle für Gegenwert- und Kostenberechnung |
| `sandbox.v1.json` | Sandbox-Regeln und erlaubte/gesperrte Pfade |
| `confidentiality.json` | Vertraulichkeits- und Scope-Schutzregeln |

---

## 13. Häufige Probleme & schnelle Hilfe

- **„Sitzung abgelaufen“**: Im Terminal `kalnor web login` ausführen und Seite neu laden.
- **„Schlüssel fehlt“ bei API-Backend**: Schlüssel in `~/.config/kalnor/secrets/keys.env` eintragen und in **Einstellungen → Backends** auf *Schlüssel prüfen* klicken.
- **Kontingent erreicht**: In **Kosten & Kontingente** Restzeit bis zum Reset prüfen oder im selben Gespräch auf ein anderes Backend wechseln.
- **Änderungen nicht übernommen / Konflikt**: Im Dialog **Änderungen übernehmen?** kannst du Konflikte sicher über **In neuen Git-Branch sichern** (`git merge kalnor/apply-…`) oder **Nur konfliktfreie Dateien übernehmen** auflösen, ohne lokale Änderungen im Arbeitsordner zu verlieren.
- **Verwaister Auftrag („Unklar (verwaist)“)**: Wurde ein Lauf unerwartet unterbrochen (z. B. nach Neustart oder Prozessabbruch), klicke direkt in der Laufansicht auf **Verwaisten Auftrag schließen & fortsetzen** (alternativ in der CLI: `kalnor resolve --reason "..." <RUN_ID> cancelled-by-operator`). Der bisherige Gesprächsverlauf bleibt vollständig erhalten; die nächste Nachfrage setzt automatisch über die Kontext-Brücke fort.


---

## 14. Installation, Versionskompatibilität & Saubere Deinstallation

Dein **Wissens-Repo** (z. B. `kalnor-wissen`) und ein optionaler externer **Profil-Ordner (`env_dir`)** werden weder bei einem Reset noch bei der Deinstallation angerührt.

- **Bestandsdaten & Versionsprüfung bei Installation (`kalnor setup`):**
  ```sh
  kalnor setup                  # prüft vorhandene Daten & Schema/Version (Übernehmen oder Backup + Frischstart)
  kalnor setup --check-only     # prüft nur Kompatibilität (Exit 3 = Downgrade/neuerer Datenstand, Exit 4 = unversioniert)
  kalnor setup --keep           # übernimmt Bestandsdaten und aktualisiert install-state.json
  kalnor setup --reset          # verschiebt alte Daten/Konfig als Backup (kalnor-backup-...) und startet frisch
  ```
- **Windows:** Der NSIS-Installer prüft bei der Installation automatisch auf vorhandene Daten und deren Version (`version.txt`), fragt nach Übernahme oder Backup-Neustart und warnt bei der Deinstallation (*Einstellungen → Apps → Kalnor → Deinstallieren*) ausdrücklich bei Versionsabweichung, bevor lokale Daten (`%APPDATA%\kalnor`, `%LOCALAPPDATA%\kalnor`, `%USERPROFILE%\.config\kalnor`) gelöscht werden.
- **Linux (Arch / Debian / lokal):**
  ```sh
  kalnor uninstall                # prüft Datenstand-Version vs. Uninstaller; interaktiv mit Rückfrage
  kalnor uninstall --keep-config --yes
  kalnor uninstall --purge-all --yes
  ```
  Unter Arch/Debian räumt `fish scripts/uninstall.fish` Benutzerdienste/Reste auf und entfernt anschließend das Systempaket (`sudo pacman -Rns kalnor` bzw. `sudo apt purge kalnor`).
- **macOS:** `/Applications/Kalnor.app` in den Papierkorb verschieben und optional `~/.config/kalnor`, `~/Library/Application Support/Kalnor`, `~/Library/Application Support/kalnor` und `~/Library/Caches/Kalnor` löschen (oder `kalnor uninstall`).

---

## 15. Connectoren, Neben-Modi, Kontext-Doktor & Mobile PWA

- **Plugin- & Connector-Pakete** (*Einstellungen → Konfiguration*): Fertige Pakete (GitHub, Cloudflare, Spotify, PostgreSQL Read-Only, Local Filesystem) per 1-Klick installieren oder eigene JSON-Manifeste (max. 64 KiB) importieren. Pakete bündeln MCP-Server-Vorlagen (`${KEY}`-Platzhalterpflicht & atomares Staging), Skills, aktive Laufzeitregeln (`rules/*.md`) und `https://`-geprüfte Secret-/OAuth-Vorlagen.
- **MCP Elicitation:** Fordert ein MCP-Server mitten im Tool-Call strukturierte Eingaben an, pausiert Kalnor das Tool-Call-Timeout, blendet ein Inline-Formular (`Absenden` / `Ablehnen` / `Abbrechen`) ein und zeigt die offene Anfrage unter **Braucht dich**.
- **Diff-Zeilen-Klick in den Composer:** Klick (Einzelzeile), `Umschalt+Klick` (Bereich, auch über nachgeladene Zeilen) oder Doppelklick im Diff-Viewer zitiert `pfad:L12-L18` bzw. den Codeausschnitt direkt ins Eingabefeld.
- **Paralleler `/btw`-Seiten-Chat & Drag & Drop-Kontext:** Mit `/btw` stellst du isolierte Nebenfragen, ohne den Hauptlauf zu blockieren oder die Inbox zu füllen. Gespräche lassen sich per Drag & Drop aus der Seitenleiste als Referenzkontext an den Composer anhängen (max. 5, `local_only`-Schutz).
- **`/rubber-duck`- & `/grill-me`-Modi:** `/rubber-duck` holt eine unabhängige Zweitmeinung zu Plan und geheimnisgefiltertem Arbeitskopie-Diff ein; `/grill-me <Thema>` klärt offene Design-Entscheidungen im kurzen Rückfrage-Interview vor Änderungen.
- **Kontext- & Cache-Doktor:** Zeigt im Bereich **Details** die Prompt-Cache-Trefferquote aus dem Ledger sowie die Token-Anteile für Regeln, Skills, MCP-Schemas und Gesprächsverlauf samt konkreten Hinweisen.
- **Mobile PWA über LAN / Tailscale:** Mit `kalnor web --bind <LAN-oder-Tailscale-IP> --allow-host <host>` starten (öffentliche IPs werden abgewiesen; liefert unverschlüsseltes HTTP für verschlüsselte Overlay-Netze wie Tailscale oder SSH-Portweiterleitungen; `/manifest.webmanifest` bleibt auth-geschützt), Einmal-Login-Link erzeugen und über die konsolidierte Mobile-Fußleiste bedienen.
- **Push-to-Talk-Spracheingabe:** Mikrofon-Button klicken/halten oder `Alt+Leertaste` im Composer nutzen — lokal mit `whisper.cpp` (offline) oder per Browser Web Speech API als Fallback.
- **Saison-Effekt am Composer** (*Einstellungen → Oberfläche → Saison-Effekt*): Optionales CSP-konformes `<canvas>`-Overlay über dem Composer (`Automatisch`, `Aus`, `Winter`, `Silvester`). Respektiert `prefers-reduced-motion` und pausiert in Hintergrund-Tabs.
