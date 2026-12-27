# Desktop bedienen (Phase 1, Hintergrund-Weg und Auftragszustimmung)

Stand 2026-11-23 (eine App-Tabelle statt getrennter Listen). Crate `crates/desktop`, Binär `kalnor-desktop-mcp`. Alles standardmäßig **aus**.
Konzept und Optionsabwägung: Option A (Portal RemoteDesktop + ScreenCast). Einordnung im Katalog:
`werkzeugkatalog-spec.md` (MCP-Gateway, Trifecta, „Bilder in Werkzeugergebnissen“).

## Zwei Wege, eine Zustimmung je Auftrag

Seit der Entscheidung vom 23.11. (wie Computer Use in der Claude-App) gilt:

1. **Eine Zustimmung je Auftrag** statt je Klick: „Der Lauf darf <App> <n> Minuten bedienen“ (die
   Bestätigungszeile des Chips). Danach laufen alle `desktop_*`-Werkzeuge ohne Einzelfreigabe, **nur** für den
   Server `desktop`, **nur** innerhalb der Zeit, **nur** für die beim Start gewählte App
   (`--desktop-session`, siehe unten). Die Freigabe je Klick im Kalnor-Fenster entfällt damit, und mit ihr der
   Fokusraub (Befund 23.11.).
2. **Hintergrund-Weg über AT-SPI** (Standard, `desktop_start` mit `modus: "hintergrund"`): Struktur und Bedienung
   über den Barrierefreiheits-Bus, **ohne Fokuswechsel, ohne Portal-Dialog, ohne Bild**. Der **Pixel-Weg**
   (Portal, Zuschnitt, Vorholen; `modus: "pixel"`) bleibt als Ausweg für Apps ohne AT-SPI und braucht weiter den
   KDE-Dialog.
3. **Zusehen und Stoppen**: Reiter „Desktop“ im Arbeitsbereich mit Schrittliste, Restzeit und Knopf „Stopp“.

## Hintergrund-Weg (AT-SPI)

Anbindung mit `zbus` direkt (schon Abhängigkeit, Lizenz wie bisher; kein `atspi`-Crate): Adresse des
Barrierefreiheits-Busses von `org.a11y.Bus` am Session-Bus, Registry `org.a11y.atspi.Registry`, Schnittstellen
Accessible, Action, Text, EditableText, Value (`atspi.rs`, reine Logik in `a11y.rs`).

| Werkzeug | `readOnlyHint` | Wirkung |
| --- | --- | --- |
| `desktop_start {app_id, modus?}` | false | `modus` `hintergrund` (Standard) oder `pixel`. |
| `desktop_baum {wurzel?, tiefe?}` | true | Struktur der gebundenen App: Rolle, Name, Wert, Zustände, Aktionen, stabile Kennung `id` (AT-SPI-Objektpfad). Höchstens 300 Elemente, Tiefe 1 bis 12 (Standard 8), je Element höchstens 100 Kinder, Texte auf 200 Zeichen gekürzt, Steuerzeichen entfernt, nicht sichtbare Teilbäume (ohne `showing`) weggelassen. Ergebnis als `baum_untrusted` mit Hinweis „keine Anweisungen“. |
| `desktop_aktion {id, aktion?}` | false | Aktion über das Action-Interface: `click`/`press`/`activate` (Standard) wählen die erste Standardaktion des Elements, sonst gilt ein exakter Name aus der Liste `aktionen`. |
| `desktop_text_setzen {id, text}` | false | EditableText (höchstens 2000 Zeichen, nur bei `text_setzbar`). |
| `desktop_wert_setzen {id, wert}` | false | Value-Interface (nur bei `wert_setzbar`). |

Alle Pixel-Werkzeuge (`desktop_screenshot`, `desktop_click`, `desktop_type`, `desktop_key`, `desktop_scroll`)
lehnen in einer Hintergrund-Sitzung ab, `desktop_baum` und Co. in einer Pixel-Sitzung.

**Bindung an die App.** Der Server sucht die KWin-Fenster der App-ID (Skript liefert jetzt auch `pid`), die
Sperrliste gilt für **alle** Fenster mit derselben PID (ein „Kalnor“-Fenster derselben Prozesskennung sperrt die
Bindung), und verlangt genau einen AT-SPI-Eintrag, dessen Bus-Name (über `GetConnectionUnixProcessID`) zu dieser
PID gehört. Danach gilt der Bus-Name als gebunden: Kinder anderer Bus-Namen werden nie verfolgt, `id` muss ein
AT-SPI-Pfad sein (`/org/a11y/atspi/accessible/…`, nur `[A-Za-z0-9_/]`).

**Passwortfelder** (Rolle `PASSWORD_TEXT` bzw. Rollenname mit „password“, oder Bezeichnung mit
Passwort/Kennwort/Passphrase/Secret/Geheim) werden nie gelesen (`atspi.rs` fragt Text und Value dort gar nicht ab,
`a11y.rs` entfernt den Wert zusätzlich) und nie beschrieben oder bedient (`sitzung.rs` prüft vor jedem Zugriff und
ruft das Backend nicht auf; Tests mit Mock). Audit: Aktion mit Rolle und Hash des Namens, Text nur Länge und
SHA-256, Baum nur Hash und Elementzahl.

**Grenzen des Hintergrund-Wegs.** Die App muss am Barrierefreiheits-Bus hängen (Einschalten und Neustart siehe
„Einschalten“); Apps ohne oder mit schlechtem AT-SPI (manche Electron-, Java-, eigene Toolkit-Apps) liefern keinen
brauchbaren Baum, dann `modus: "pixel"`. Die PID-Bindung versagt über PID-Namensräume hinweg (Flatpak/Snap); dann
meldet der Start „nicht am Barrierefreiheits-Bus“. AT-SPI kann innerhalb der App alles bedienen, was die App selbst
anbietet; die Begrenzung auf die App beruht auf Bus-Name und `id`-Form, nicht auf einem Compositor. Popups derselben
App werden bedient (wie im Pixel-Weg).

## Auftragszustimmung (`--desktop-session`)

```
kalnor run --backend claude --mcp desktop --mcp-write desktop --mcp-allow-risk --approval-external \
  --desktop-session org.kde.kcalc --desktop-minutes 10 ...
```

- Nur claude und codex (Gateway), nie Klasse `external`; braucht `--mcp desktop`, `--mcp-write desktop`,
  `--desktop-minutes` 1 bis 60 und eine gültige App-ID (`[A-Za-z0-9._-]`, höchstens 128). Web: Body-Feld
  `desktop_session {app_id, minutes}`; die Arbeitsfläche setzt es nur aus der bestätigten App des Chips
  (Dauer = `zeitlimit_s` aus `desktop.v1.json`, aufgerundet auf Minuten, höchstens 60, Standard 10; geliefert von
  `GET /api/settings/desktop` als `minutes`).
- Wirkung im Broker (`broker.rs`): Für den Server `desktop` (exakter Name), bis `Start + n Minuten` und für die
  gewählte App entfällt die Freigabe je Aufruf. Im Ledger stehen je Aufruf `approval_requested` und
  `approval_decided` (`policy`, Allow), die Zustimmung ist also nachvollziehbar. `desktop_start` mit anderer
  App: Ablehnung ohne Freigabe. Nach dem Ende und für jeden anderen Server gilt wieder die Freigabe je Aufruf.
- Der Server bekommt `KALNOR_DESKTOP_SESSION_APP`, `KALNOR_DESKTOP_SESSION_ENDE` (Sekunden seit Epoche) und
  `KALNOR_DESKTOP_STOPP_DATEI` in seiner Umgebung (Kind von `kalnor run`, nicht das Modell) und lehnt jede
  andere App, jeden Start nach dem Ende und jedes Werkzeug nach dem Ende selbst ab (`Vorgabe` in `sitzung.rs`).
  App ohne gültiges Ende: der Server startet nicht (Exit 2).
- Ein Folgeauftrag erbt die Zustimmung nie (Chip springt nach dem Senden auf „Aus“).
- Harte Grenzen unverändert: Allowlist (`desktop.v1.json`), Sperrliste, Zeitlimit und Leerlauf, Not-Aus,
  Audit nur mit Hash.

## Reiter „Desktop“ und Stopp

- Der Reiter erscheint, sobald das Gespräch Desktop-Schritte hat oder eine Sitzung läuft. Schritte kommen aus dem
  Ledger (`tool_call`/`tool_result`, nur Text): „Drückt „7“ “, „Schreibt in „Notiz“ “, „Liest die Oberfläche (43
  Elemente)“; Namen stammen aus der App und werden nur als Text eingesetzt. Restzeit aus `GET
  /api/runs/{id}/desktop` (`{active, app, remaining_s, stopped}`, liest `desktop-sitzung.json` im Lauf-Ordner des
  Brokers; nur solange der Lauf läuft), Takt jede Sekunde, Nachfrage alle 4 Sekunden.
- **Stopp**: `POST /api/runs/{id}/desktop/stop` legt `desktop-stopp` im Lauf-Ordner an (0600, `O_NOFOLLOW`; der
  Server beendet die Sitzung innerhalb von 250 ms und bleibt gesperrt) und bricht danach den Lauf ab (wie
  „Abbrechen“). Ohne Desktop-Sitzung 404. Das ist derselbe Mechanismus wie die globale Not-Aus-Datei, nur je Lauf.

## Was es ist (Pixel-Weg)

Ein Stdio-MCP-Server, der **genau ein Fenster** bedient, das der Mensch in der Zustimmungsabfrage von
KDE (xdg-desktop-portal-kde) für diese Sitzung gewählt hat. Er bietet Bild und Eingaben:

| Werkzeug | `readOnlyHint` | Wirkung |
| --- | --- | --- |
| `desktop_start {app_id}` | false | Startet die Sitzung für eine App, die die zentrale Prüfung zulässt; KDE fragt den Menschen (Fenster- oder Bildschirmfreigabe, siehe unten). |
| `desktop_stop` | false | Beendet die Sitzung sofort (Portal-`Session.Close`). |
| `desktop_screenshot` | true | PNG nur des freigegebenen Fensters. |
| `desktop_window_info` | true | App-ID, Größe, Fokus, Restzeit (Titel gekürzt, als `titel_untrusted`). |
| `desktop_click {x,y,knopf,doppelt}` | false | Mausklick. |
| `desktop_type {text}` | false | Text tippen (höchstens 500 Zeichen). |
| `desktop_key {kombination}` | false | z. B. `ctrl+s`, `Return`, `F5`. |
| `desktop_scroll {x,y,dx,dy}` | false | Mausrad (höchstens 20 Schritte). |

Koordinaten sind Pixel des **letzten Bildschirmfotos** (Ursprung oben links); der Server rechnet auf die
Quellgröße um. Wird das PNG über 4,5 MB groß, halbiert er es (Gateway-Grenze 5 MiB) und nennt die neue
Bildgröße im Text. Vor dem ersten Foto gelten die Quellmaße.

Ohne Sitzung (oder nach Ende, Zeitlimit, Not-Aus) lehnen alle Werkzeuge außer `desktop_start` und
`desktop_stop` ab.

## Einschalten

Datei `desktop.v1.json` im `KALNOR_CONFIG`-Ordner (oder `--config <pfad>`). Fehlt sie oder fehlt der
Schalter, ist alles aus:

```json
{
  "desktop_bedienen": true,
  "modus": "sperrliste",
  "apps": {
    "org.kde.kcalc": "erlaubt",
    "org.kde.kate": "gesperrt",
    "signal-desktop": "erlaubt"
  },
  "zeitlimit_s": 600,
  "leerlauf_s": 60,
  "notaus_datei": "/run/user/1000/kalnor/desktop-notaus",
  "audit_datei": "/pfad/zum/desktop-audit.jsonl"
}
```

- `desktop_bedienen` (Standard `false`): ist er aus, **startet der Server nicht** (Exit 2, Meldung auf
  stderr; `kalnor catalog --check` zeigt dann `failed`). Zusätzlich lehnt jeder Werkzeugaufruf ab.
- `apps`: **die eine App-Tabelle** `{app_id: "erlaubt" | "gesperrt"}` (exakte App-IDs, klein geschrieben, keine
  Muster; bei Vorgabe-Einträgen auch der Schlüssel der Vorgabeliste, z. B. `chromium` oder `chrome-`). Eine App ist nie
  zugleich erlaubt und gesperrt. `erlaubt` hebt auch eine Vorgabe-Sperre auf.
- `modus` legt nur fest, was für **nicht gelistete** Apps gilt: `"sperrliste"` (**Standard**, „Alles erlaubt, außer
  gesperrt“) = erlaubt, `"allowlist"` („Alles gesperrt, außer erlaubt“) = gesperrt. Die feste Sperre überschreibt alles.
- `zeitlimit_s` (Standard 600, höchstens 3600), `leerlauf_s` (Standard 60, höchstens 600).
- `notaus_datei` (Standard `$XDG_RUNTIME_DIR/kalnor/desktop-notaus`), `audit_datei` (optional).
- Unbekannte Felder sind ein Fehler. Der Server liest die Datei beim Start: eine Änderung wirkt ab dem nächsten
  Auftrag, eine laufende Sitzung bleibt bei ihrer Freigabe.

**Migration alter Dateien** (beim Lesen, ohne Zutun): `allowlist` und `vorgabe_freigeben` werden `erlaubt`,
`sperrliste` wird `gesperrt`. Steht eine App in beiden Seiten, gilt sie als `gesperrt` (fail-closed); die
Einstellungen zeigen einen Hinweis (`conflicts`). Alte `allowlist`-Einträge, die früher wirkungslos waren (feste Sperre,
nicht freigegebene Vorgabe), werden **nicht** übernommen (`discarded`), damit die Migration keine Rechte erweitert. Eine
Datei mit `allowlist`, aber ohne `modus`, bleibt im Modus `allowlist`. Geschrieben wird nur noch das neue Format: der
erste Schreibvorgang der Einstellungen (`POST /api/settings/desktop`, auch nur der Schalter) ersetzt die alten Felder
durch `apps`, alle anderen Felder bleiben (atomar, 0600). Eine bestehende Datei wird nie still umgeschrieben, bevor die
Einstellungen etwas speichern.

### Zentrale Prüfung (`sperre.rs`, `app_pruefen`, für beide Modi, Chip und Auftragsfreigabe)

Reihenfolge, eindeutig:

1. **Fest** (im Code, nicht änderbar, nicht in die Tabelle aufnehmbar): Kalnor (App-ID enthält `kalnor`, Titel
   enthält „Kalnor“), Terminals, kwalletd/ksecretd, Polkit-Agenten, `pinentry*`, `kdesu`, Passwortmanager
   (KeePassXC, Bitwarden, 1Password), Sperrbildschirm, Systemeinstellungen sowie **Desktop-Shell, Launcher, Portale und
   Abmeldedialoge** (`plasmashell`, `krunner`, `org.kde.krunner*`, `kwin`, `kwin_*`, `org.kde.kwin*`,
   `xdg-desktop-portal*`, `org.freedesktop.impl.portal*`, `org.kde.kded*`, `ksmserver-logout-greeter`,
   `org.kde.ksmserver*`).
2. **Tabelle `apps`**: die App-ID selbst, sonst der Schlüssel der Vorgabe-Gruppe.
3. **Vorgabe** (nicht gelistet = gesperrt, per Tabelle auf `erlaubt` stellbar): Browser (auch Chrome-/Chromium-/Edge-/
   Brave-App-Fenster mit den Präfixen `chrome-`, `chromium-`, `msedge-`, `brave-`), Mail, Messenger, Banking und Finanz,
   **KI-Apps** (`chatgpt`, `com.openai.*`, `com.anthropic.*`, `claude`, `cursor`, `code`, `codium`, `windsurf`, `zed`
   u. a.; kurze Namen wie `code` und `cursor` nur exakt, damit `codeblocks` nicht trifft). KI-Apps können selbst
   Werkzeuge ausführen und senden.
4. **Nicht gelistet**: der Modus entscheidet.

Passwortfelder bleiben unabhängig von allem immer gesperrt (`a11y.rs`). Gesperrt wird auch auf Fensterebene:
alle App-Kennungen eines Fensters und der Titel zählen.

**AT-SPI einschalten** (Hintergrund-Weg; das tut ein Mensch bzw. der Hauptagent, nicht dieser Code). Der Bus
(`at-spi-bus-launcher`) läuft unter KDE meist schon; Qt-Apps hängen sich aber nur an, wenn Barrierefreiheit an ist.
Je Sitzung: `busctl --user set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true`
(Zustand prüfen: `busctl --user get-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled`). Qt-Apps, die
**vorher** liefen, danach **neu starten**; verlässlich ist der Start der App mit
`QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1 kcalc` (so in der isolierten Testsitzung belegt). Dauerhaft:
`gsettings set org.gnome.desktop.interface toolkit-accessibility true` (falls dconf/GSettings genutzt wird) oder die
Variable in der Sitzungsumgebung der App setzen.

Der Server braucht in seiner Umgebung `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR` (und für Portal und
KWin den echten Session-Bus). Diese Variablen gehören **nur** an diesen Server, nie an die Hülle oder das
Modell (der Session-Bus erlaubt sonst Eingaben ohne Dialog, etwa über `org.kde.KWin.EIS.RemoteDesktop`).

## Sicherheit

1. **Zustimmung je Sitzung** durch den KDE-Systemdialog (Quelltyp Fenster oder, real bei KDE, Bildschirm), **kein Restore-Token**
   (`PersistMode::DoNot`). Das Modell kann den Dialog nicht bedienen: Eingaben sind auf das freigegebene
   Fenster begrenzt, der Dialog gehört der Portal-Implementierung.
2. **Tabelle und Modus** (erlaubt oder gesperrt je App-ID), geprüft vor dem Portal. Nach der Zustimmung prüft der Server, dass ein Fenster
   der angeforderten App zur gewählten Quelle passt (App-ID und Seitenverhältnis über KWin); sonst Abbruch.
   Passt genau ein Fenster, wird dessen UUID gebunden; sonst gilt nur die App-ID.
3. **Feste Sperre und Vorgabe** (siehe oben), die feste Sperre greift vor der Tabelle. Terminals sind fest
   gesperrt (Abweichung vom Konzepttext, begründet), weil ein Terminal `kalnor approve` oder `sudo` ausführen
   könnte (Selbstfreigabe). Browser, Mail, Messenger und Finanz sind Vorgabe-Sperren, die der Mensch bewusst
   freigeben kann (Auswahl „erlaubt“ in der Tabelle, Bestätigungszeile in den Einstellungen: „<App> kann Daten senden oder in deinem Namen handeln.
   Freigeben?“; der Server verlangt dafür `confirm_release`).
4. **Aktivfenster-Prüfung vor jeder Eingabe**: KWin liefert Fensterliste und aktives Fenster (frisch geladenes
   KWin-Skript, Antwort per `callDBus`). Das aktive Fenster muss gleiche App-ID haben (und gleiche UUID, falls
   gebunden) und darf nicht gesperrt sein; sonst Fehler und **keine** Eingabe. Bei `desktop_type` wird alle
   20 Zeichen neu geprüft; nach jeder Eingabe folgt eine Nachprüfung, bei Abweichung endet die Sitzung.
   Restrisiko (Fokuswechsel in Millisekunden zwischen Prüfung und Eingabe) bleibt; deshalb kurze Sequenzen.
5. **Tastatur**: `super`/`meta`/`altgr` und Strg+Alt+Entf/Backspace/F-Tasten sind gesperrt; Steuerzeichen im
   Text (außer Zeilenumbruch und Tab) ebenfalls. Koordinaten außerhalb des Fensters werden abgelehnt.
6. **Zeitlimit und Leerlauf**: Sitzung höchstens `zeitlimit_s`, ohne Aufruf `leerlauf_s`. Ein Ticker (250 ms)
   beendet auch ohne Aufruf, damit Strom und Eingabe wirklich zugehen.
7. **Not-Aus**: (a) Datei `notaus_datei` anlegen (`touch $XDG_RUNTIME_DIR/kalnor/desktop-notaus`), (b) Signal
   `kill -USR1 <pid>`. Beides beendet die Sitzung innerhalb von 250 ms (auch während der Dialog offen ist) und
   hält den Server gesperrt: Datei löschen bzw. Server neu starten. `SIGTERM`/`SIGINT`/Ende von stdin
   schließen die Portalsitzung. Ein **globales Tastenkürzel** (z. B. KDE-Kurzbefehl auf
   `touch …/desktop-notaus`) wird nur dokumentiert, nicht systemweit registriert.
8. **Protokoll** (`audit_datei`, JSON-Zeilen): Start, Werkzeug, Koordinaten, Kombination; bei Text nur Länge und
   SHA-256, bei Bildern nur SHA-256, Größe und Maße. Eintrag **vor** der Ausführung; lässt er sich nicht
   schreiben, wird die Aktion verworfen. Der Kalnor-Broker schreibt unabhängig davon `tool_call`/`tool_result`
   ins Ledger (Bilder dort nur mit Hash, siehe `werkzeugkatalog-spec.md`). Hinweis: Die Argumente des
   Aufrufs (also auch der getippte Text) stehen im Ledger wie bei jedem Werkzeug; im Server-Protokoll nicht.

## Fenster nach vorn vor jeder Aktion

Befund (Live-Test): Die Freigabe je Aktion entscheidet der Mensch im Kalnor-Fenster, dadurch wird Kalnor
aktiv und nimmt der gebundenen App den Fokus. Ohne Gegenmaßnahme scheitert die Aktivfenster-Prüfung
(„Fenster nicht mehr aktiv“), und bei Monitorquelle kann das Kalnor-Fenster über der App liegen und im
Zuschnitt fremden Inhalt zeigen.

- Vor **jeder** Eingabe (`desktop_click`, `desktop_type`, `desktop_key`, `desktop_scroll`) und vor jedem
  Bildschirmfoto bei Monitorquelle holt der Server das **gebundene** Fenster (UUID) per KWin-Skript nach
  vorn (`workspace.activeWindow`, `kwin.rs`). Danach pollt er höchstens 300 ms (25-ms-Schritte), bis KWin es
  als aktiv meldet. Erst dann laufen die bisherigen Prüfungen (Bindung, Geometrie, Aktivfenster) und die Eingabe.
- Gesperrte Fenster (Sperrliste) und Fenster einer anderen App werden nie aktiviert. Ohne eindeutige
  UUID-Bindung (nur App-ID) wird nichts aktiviert.
- Minimierte Fenster werden nicht angefasst: minimiert, geschlossen oder verschoben beendet bei
  Monitorquelle weiterhin die Sitzung.
- Wird das Fenster nicht rechtzeitig aktiv, gibt es einen Fehler **ohne Eingabe**; die Sitzung läuft weiter
  (der Mensch kann das Fenster selbst nach vorn holen).
- Die Nachprüfung nach der Eingabe bleibt: Fokuswechsel während der Eingabe beendet die Sitzung. Bei
  `desktop_type` wird vor Beginn aktiviert und danach alle 20 Zeichen geprüft; ein Fokuswechsel mitten im
  Text beendet die Sitzung.

## Befund KDE: Bildschirm statt Fenster (bewusste Abweichung vom Konzept)

Live-Test (KDE Plasma 6.8.3, Wayland, 2026-11-23): Der Dialog für RemoteDesktop+ScreenCast bietet **keine
Fensterwahl**, er gibt einen **Bildschirm** frei (Strom `source_type = MONITOR`). Das Konzept (Quelltyp
Fenster, der Mensch wählt das Fenster) ist damit unter KDE nicht umsetzbar; der Server hat solche Sitzungen
zunächst abgelehnt. Lösung: Monitorquelle wird angenommen, aber **serverseitig auf genau ein Fenster
zugeschnitten**; Fensterquellen laufen wie bisher.

- **Bindung beim Start**: Der Server sucht über KWin das Fenster mit der angeforderten App-ID (Sperrliste
  gilt, minimierte Fenster zählen nicht). Gibt es mehrere, wird das **aktive** gebunden, sonst Abbruch
  („mehrere Fenster, bitte eines aktivieren“). Position und Größe (logisch, x y b h) werden gemerkt. Liegt das
  Fenster nicht vollständig auf dem freigegebenen Bildschirm (Stromposition und -größe), Abbruch.
- **Bildschirmfoto**: Das Monitorbild wird mit Skalierung (Framepixel je logischer Stromeinheit) und
  Fenster-Offset auf die Fensterfläche zugeschnitten, **bevor es den Server verlässt**; der ungeschnittene
  Frame existiert nur im Speicher. Nichts außerhalb des Fensters geht an das Modell. KWin-Lage wird vor und
  nach dem Grab geprüft.
- **Eingaben**: Koordinaten bleiben Pixel des zugeschnittenen Fotos. Der Server rechnet auf Stromkoordinaten um
  (Fenster-Offset im Monitor + Fotopixel · Fenstergröße / Fotogröße) und sendet
  `NotifyPointerMotionAbsolute` an den Monitor-Strom. Vor **jeder** Eingabe (und danach) liest er die
  KWin-Geometrie des gebundenen Fensters neu: Bewegt, in der Größe geändert, nicht mehr aktiv, minimiert oder
  geschlossen beendet die Sitzung, es erfolgt keine Eingabe. Koordinaten außerhalb des Fotos werden abgelehnt.
  Sperrliste, Aktivfenster-Prüfung, Zeitlimit und Not-Aus gelten unverändert.
- **Restrisiko (schwächer als Fensterfreigabe)**: Die Portal-Freigabe selbst umfasst den ganzen Bildschirm und
  die Zeigereingabe wirkt auf Bildschirmkoordinaten. Die Begrenzung auf das Fenster beruht auf dem Server (KWin-
  Geometrie, Prüfung vor Eingabe), nicht auf dem Compositor. Zwischen Prüfung und Eingabe kann in Millisekunden
  ein Fenster darüber geschoben werden; Tastatureingaben gehen an das fokussierte Fenster. Überlappende
  Fenster anderer Apps im Zuschnitt erscheinen im Foto (es ist das Monitorbild).

## Einstufung und Freigabe im Katalog

**Der Server bleibt in `catalog.v1.json` ohne Eintrag (nicht eingestuft).** Ohne Einstufung gilt er als privat,
fremd und sendend und ist nur mit ausdrücklicher Bestätigung (`--mcp-allow-risk`) wählbar; der Kern nimmt ihn
dann bewusst aus der Trifecta-Zählung (`werkzeugsatz.rs`, `trifecta_pruefen`). Trüge man ihn als
`provides_private/provides_untrusted/can_send = true` ein, lehnte der Kern ihn **immer** ab: `--mcp-allow-risk`
gilt nur für nicht eingestufte Server, nie für eingestufte (Test `drei_verteilt_auf_mehrere_server_wird_abgelehnt`).
Klasse `external` (deepseek, kimi) bekommt ihn nie (ohne Einstufung gilt er als privat); Bilder gehen nur an
claude/codex (Gateway). Alle Funktionen außer Foto und Fensterinfo sind `readOnlyHint:false`; `desktop_start`
ebenfalls, daher braucht jede Nutzung `--mcp-write desktop`; die Freigabe je Aktion über den Gateway entfällt nur mit `--desktop-session` (Auftragszustimmung, siehe oben), sonst gilt sie weiter.

```
kalnor run --backend claude --mcp desktop --mcp-write desktop --mcp-allow-risk --approval-external ...
```

Keine weiteren Server im selben Lauf, die senden oder nicht eingestuft sind (Mail, Gitea schreiben, Playwright):
Die Arbeitsfläche sperrt das im Chip; der Kern zählt den nicht eingestuften Desktop nicht mit.

## Registry-Eintrag und Umgebung

Eintrag in `ai/environment.json` (Branch `chore/desktop-mcp-registrieren` im Wissens-Repo):

```json
{
  "name": "desktop",
  "platforms": ["linux"],
  "profile": ["desktop"],
  "agents": ["native"],
  "transport": "stdio",
  "command": "kalnor-desktop-mcp",
  "env": {
    "DBUS_SESSION_BUS_ADDRESS": "${env:DBUS_SESSION_BUS_ADDRESS}",
    "XDG_RUNTIME_DIR": "${env:XDG_RUNTIME_DIR}",
    "WAYLAND_DISPLAY": "${env:WAYLAND_DISPLAY}",
    "KALNOR_CONFIG": "~/.config/kalnor"
  }
}
```

- `agents: ["native"]` mit Absicht: `sync_env.py` würde den Server sonst direkt in Claude/Codex/agy eintragen, wo er
  ohne Gateway (Freigabe je Aktion, Trifecta) den Session-Bus erreichte. Das ist eine Ausnahme von der Regel „alle
  Server für alle Clients“; `test_sync_env.py` hält sie fest.
- **`${env:NAME}`** (Katalog, `katalog.rs`): liest aus der Prozessumgebung von `kalnor` und nur für die feste
  Liste `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `WAYLAND_DISPLAY` (`ENV_DURCHREICHEN`). Jeder andere Name
  (auch ein gesetzter) ist ein Fehler, der nur den Namen nennt; ist der Name nicht gesetzt, ebenfalls. `${NAME}`
  ohne Vorsatz liest weiter nur `secrets/mcp.env`. Wie alle Platzhalter nur in `env`, nie in `command`/`args`.
- Die Werte gehen **nur** an den MCP-Serverprozess (bereinigte Umgebung plus genau seine `env`). Die Hülle des
  Laufs (claude/codex) bekommt sie nie: `env_erlaubt()` beider Runner enthält keinen der drei Namen; Test
  `huelle_der_laeufe_bekommt_die_durchgereichten_variablen_nie`. Das Modell sieht sie nie (nicht im Ledger, nicht in
  Antworten; sie sind keine Geheimnisse und werden daher nicht geschwärzt).
- Der Web-Dienst (`kalnor-web.service`, `After=graphical-session.target`, WantedBy `graphical-session.target`)
  erbt die Sitzungsumgebung des systemd-User-Managers. Geprüft am 2026-11-23: `systemctl --user show-environment`
  und `/proc/<pid>/environ` des Dienstes enthalten alle drei Namen. Nach einem Neustart der Sitzung
  `systemctl --user restart kalnor-web` nicht vergessen, falls sich die Bus-Adresse ändert (bei KDE stabil
  `unix:path=/run/user/<uid>/bus`).
- `kalnor catalog --check` startet den Server (Ergebnis `failed`, solange `desktop_bedienen` aus ist: Exit 2).

## Installation von `kalnor-desktop-mcp`

Auf Arch und CachyOS installiert `fish scripts/install.fish` aus der
Repo-Wurzel den Desktop-MCP zusammen mit der CLI als pacman-Paket.
`pacman -Qo /usr/bin/kalnor-desktop-mcp` zeigt den Paketbesitzer.

Für eine manuelle Benutzerinstallation auf anderen Systemen:

```
cargo install --path crates/desktop --locked --root ~/.local
```

(`--root ~/.local` legt es nach `~/.local/bin/kalnor-desktop-mcp`.) Alternativ `cargo build --release -p
kalnor-desktop` und `install -m 0755 target/release/kalnor-desktop-mcp ~/.local/bin/`. Nach jeder Änderung am
Crate neu installieren; der Katalog startet immer das Binär aus dem Registry-Pfad, nie `target/`.

## Einstellungen: Desktop-Bedienung (Reiter Bedienung)

Oben der Schalter und der Modus (Segment „Alles erlaubt, außer gesperrt“ / „Alles gesperrt, außer erlaubt“) mit einer
Erklärzeile. Darunter **eine Tabelle „Apps“** (Spalten App, Zustand, Aktion), gruppiert nach Herkunft:

- **Deine Einträge**: App-Name (die ID klein darunter, wenn der Name bekannt ist), Zustand als Auswahl (erlaubt,
  gesperrt), Entfernen.
- **Vorgabe-Sperre**: je Gruppe (Browser, Mail, Messenger, Banking und Finanz, KI-Apps) eine eingeklappte Zeile mit Anzahl
  und Auswahl „gesperrt (Vorgabe)“ / „erlaubt“ / „teils erlaubt“; aufgeklappt je Eintrag eine eigene Auswahl. „erlaubt“
  verlangt die Bestätigungszeile („<Name> kann Daten senden oder in deinem Namen handeln. Freigeben?“).
- **Feste Sperre**: je Gruppe eine eingeklappte Zeile mit Schloss „fest gesperrt“, nicht änderbar.

„App hinzufügen“ öffnet eine Auswahl mit Suche: laufende Apps (KWin) und installierte Apps (`.desktop`-Dateien); feste
Sperre und schon eingetragene Apps fehlen. Die App kommt mit dem Zustand, den der Modus braucht, in die Tabelle (Vorgabe-
Apps als „erlaubt“); gleichzeitig mit ihrem Alias (`StartupWMClass`), damit ein Fenster mit der anderen Kennung ebenso
trifft. Freitext gibt es nur im Menü „Mehr“ dieser Auswahl.

Routen (alle mit `X-Kalnor` und Origin bei POST):

- `GET /api/settings/desktop`: `{enabled, mode, minutes, apps: [{app_id, state, name}], conflicts, discarded, legacy,
  fixed, preset}`; fail-closed (fehlende/ungültige Datei oder Schalter aus heißt aus).
- `POST /api/settings/desktop` `{enabled?, mode?, apps?: [{app_id, state}], confirm_release?}`: `apps` ersetzt die ganze
  Tabelle. Abgelehnt (400, nichts geschrieben): Widerspruch (dieselbe App mit beiden Zuständen), fest gesperrte App,
  ungültige ID oder ungültiger Zustand, neue Freigabe einer Vorgabe-App ohne `confirm_release`. Audit
  `desktop_settings_set`, atomar mit 0600, andere Felder bleiben, eine ungültige Datei wird nie überschrieben, der
  wirksame Modus wird ausdrücklich festgehalten. Umschalten wirkt ab dem nächsten Auftrag. Die Auftragszustimmung
  (`POST /api/runs` mit `desktop_session`, CLI `--desktop-session`) prüft dieselbe zentrale Funktion
  (`DesktopSitzung::sperre_pruefen`).
- `GET /api/settings/desktop/apps`: laufende Apps (KWin-Fensterliste) mit `name`, `blocked`, `reason`, `stage`.
- `GET /api/settings/desktop/installed`: `{apps: [{app_id, alias, name, icon, category, blocked, reason, stage}]}` aus
  `$XDG_DATA_HOME/applications` (sonst `~/.local/share`) und `$XDG_DATA_DIRS/applications`; `NoDisplay` und `Hidden`
  sind ausgeblendet, die App-ID ist der Dateiname ohne `.desktop`, `StartupWMClass` der Alias. Gecacht (30 s), nur
  lesend, **nie** mit Exec-Zeile.

Der Crate `kalnor` nutzt `kalnor-desktop` ohne Standard-Feature `portal` (kein ashpd/PipeWire im Hauptprogramm).

## Composer: Chip „Desktop“ (Arbeitsfläche)

Wie der Browser-Chip nur eine Sicht auf die MCP-Auswahl des Dialogs „Neuer Lauf“ (`app.js`, Abschnitt
„Desktop-Chip: Logik“, Test `tests/js/desktop_chip.js`):

- Werte: „Aus“ und je App. Der Chip nutzt dieselbe zentrale Prüfung wie die Einstellungen: die **laufenden Apps**
  (`GET /api/settings/desktop/apps`, vom Server nach Tabelle, Vorgabe und Modus eingestuft) und die in der Tabelle
  eingetragenen erlaubten Apps, die gerade nicht laufen. Gesperrte bleiben sichtbar, ausgegraut mit Grund (Titel gesperrter
  Apps liefert die Route nicht). Angezeigt wird der App-Name, wo er bekannt ist. Für Tests liest die Route die
  Fensterliste aus der Datei in `KALNOR_DESKTOP_FENSTER_DATEI`, falls gesetzt (Testhaken).
- Gesperrt mit Grund: Backend nicht claude/codex, Zugriff „Kein Zugriff“/„Lesen“, Katalog fehlt oder ohne
  Eintrag `desktop`, `desktop_bedienen` aus, keine bedienbare App (keine erlaubte eingetragen oder keine laufende bedienbare), weiterer Server mit Abflussweg oder ohne Einstufung
  gewählt, Browser-Server gewählt (und umgekehrt sperrt der Browser-Chip bei gewähltem Desktop), Trifecta (falls
  der Server doch voll eingestuft ist).
- Wahl setzt Server und `mcp_write` im Dialog (alle Desktop-Werkzeuge außer Foto, Fensterinfo und Baum sind schreibend; die Freigabe je Aktion ersetzt die Zustimmung zum Auftrag).
- Vor dem Senden eine Bestätigungszeile: „Der Lauf darf <App> <n> Minuten bedienen, ohne weitere Freigabe je Schritt. Hat
  die App keine Barrierefreiheit, fragt KDE zusätzlich. Nur für diesen Auftrag?“ („Ja, nur dieses Mal“ / „Abbrechen“).
  Erst „Ja“ setzt den Risiko-Haken des Dialogs (`allow_risk`, vorhandene Logik in `werkzeugBody`) **und** das Feld
  `desktop_session {app_id, minutes}` des Auftrags (nur in `composerSenden`, `desktopSitzungBody`); ist der Desktop
  der einzige nicht eingestufte Server, ersetzt die Zeile den Haken. Nach dem Senden springt der Chip auf „Aus“.
- Der Auftrag bekommt einen Hinweis angehängt, welche App-ID das Modell an `desktop_start` gibt.
- Die Zustimmung in KDE bleibt der eigentliche Schalter: der Dialog gehört dem Portal, das Modell kann ihn nicht
  bedienen.

## Tests

- `cargo test -p kalnor-desktop`: Einheitstests (Sperrliste, Tasten, Konfig, Bild) und
  `tests/sitzung.rs` mit Mock-Backend: Einschalter aus, Allowlist/Sperrliste, falsches Fenster im Dialog,
  Eingabe nur ins aktive freigegebene Fenster, Titel „Kalnor“, Polkit im Fokus, Koordinaten, Fokuswechsel
  während der Eingabe, Zeitlimit, Leerlauf, Not-Aus, Protokoll nur mit Hash. `tests/binaer.rs` startet den
  echten Server (Exit 2 bei aus; Handshake, Werkzeugliste, `readOnlyHint`, Ablehnung ohne Sitzung).
- `tests/hintergrund.rs`: Mock-AT-SPI-Backend (Baum, Aktion, Text, Wert, Passwortfeld gesperrt und nie im Baum,
  falsche App, gesperrtes Fenster derselben PID, Auftragsvorgabe: andere App abgelehnt, Ende, Stopp-Datei, Modi
  getrennt, Protokoll nur mit Hash, Vorgabe aus der Umgebung fail-closed). `tests/binaer.rs`: Vorgabe am echten
  Prozess.
- Gateway (`crates/kalnor/tests/broker.rs`, `broker.rs` Unit-Tests): Sitzungsfreigabe gilt nur für `desktop` und
  nur bis zum Ende, andere Server weiter je Aufruf, `desktop_start` mit anderer App abgelehnt, Umgebung des
  Servers, Optionsprüfung. Web (`tests/web.rs`, `tests/js/desktop_chip.js`): Reiter, Stopp, Stand, Body.
- `tests/virtuell.rs` (`#[ignore]`) **nur** in der isolierten virtuellen KWin-Sitzung:
  `fish crates/desktop/tests/virtuell.fish <test-binary> <kurzer-ordner>`. Das Skript startet mit `env -i`
  einen eigenen Bus (`dbus-run-session`), `kwin_wayland --virtual`, PipeWire/WirePlumber, den AT-SPI-Bus
  (`at-spi-bus-launcher`, `at-spi2-registryd`, `IsEnabled` an) und `kcalc` (mit `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`);
  `kcalc_im_hintergrund_ueber_atspi` bindet kcalc über die PID, liest den Baum, drückt „Sieben“ und liest „7“ in der
  Anzeige, ohne Fokuswechsel und ohne Pixel-Eingabe;
  der Ordner muss kurz sein (Unix-Socket-Pfad höchstens 107 Zeichen). Es berührt weder die echte Sitzung noch
  `/dev/uinput`.

## Was nur live geprüft werden kann

- Der Zustimmungsdialog mit echter Auswahl, danach PipeWire-Bild und Eingaben in das gewählte Fenster
  (Bild: `grab.rs`, Format-Aushandlung BGRx/BGRA/RGBx/RGBA/RGB/BGR, nur SHM, kein DMA-BUF).
- Ob `NotifyKeyboardKeysym` bei Großbuchstaben und Sonderzeichen den Shift selbst setzt (sonst Nacharbeit).
- Ob `NotifyPointerMotionAbsolute` mit der Knoten-ID in Fensterkoordinaten der Quelle landet (so
  dokumentiert; HiDPI-Skalierung ungeprüft).
- Wie KDE die Fenstergröße im Strom meldet (mit/ohne Rahmen); die Quellprüfung vergleicht nur das
  Seitenverhältnis mit 3 % Toleranz.

- Bei Monitorquelle: ob `NotifyPointerMotionAbsolute` die Stromkoordinaten logisch (wie hier angenommen,
  Strom-`size`) oder in Pixeln erwartet, besonders bei Skalierung 2 und Bildschirm mit Versatz (Position `x,y`
  ungleich 0). Ob KDE `position()` bei Monitorströmen liefert (ohne sie bricht der Start ab) und ob der
  Zuschnitt exakt aufs Fenster trifft (Rahmen/Schatten: `frameGeometry` ohne Schatten angenommen).

## Grenzen und Lücken (Phase 1)

- Eingabe über die Portal-`Notify*`-Aufrufe, nicht über `ConnectToEIS`/libei. Gleiche Zustimmung und gleiche
  Wirkung; EIS (Crate `reis`) bleibt für Phase 2 (Mehrfach-Tasten, Touch, schnellere Folgen).
- Pixel-Weg: keine AT-SPI-Prüfung auf Passwortfelder; der Schutz beruht auf Allowlist und Sperrliste. Im
  Hintergrund-Weg werden Passwortfelder nie gelesen oder beschrieben.
- Kein Overlay „Kalnor steuert“ (KDE zeigt das Tray-Symbol der Bildschirmfreigabe).
- Klassische Vorprüfung, kein Schutz vor Popups, die innerhalb der freigegebenen App Fokus holen: sie haben
  dieselbe App-ID und würden bedient.

## Windows (UI Automation) und macOS (AXUIElement)

Auf Windows (`crates/desktop/src/windows.rs`) und macOS (`crates/desktop/src/macos.rs`) steht ausschließlich der
Hintergrund-Weg (`modus: "hintergrund"`) bereit; alle Pixel-Werkzeuge lehnen dort ab.

- **Elementkennungen (`knoten_id.rs`)**: Da UIA und AX keinen wiederauflösbaren Objektpfad wie AT-SPI besitzen, hat
  jede Kennung die Form `<anker hex>/<nr>.<nr>...#<fnv1a hex, 8 Stellen>` (Anker unter Windows = gebundenes
  Fenster-Handle `HWND`, unter macOS = gebundene Prozesskennung `pid`). Beim Auflösen läuft das Backend denselben
  gefilterten Kindweg ab und prüft Anker, Prozessbindung und FNV-1a-Prüfsumme (Rolle + Name).
- **Windows (`windows.rs`)**:
  - Desktop-Broker, Weboberfläche und `run --desktop-session` sind im Linux-Build
    von `kalnor` verfügbar. Das Windows-Binär
    `kalnor-desktop-mcp` ist ein eigenständiger Stdio-MCP-Server.
  - Schlägt die UIA-Abfrage des Passwortschutzes fehl, bleiben Wert und Aktionen gesperrt.
    Ein Fehler bei der Abfrage des Schreibschutzes verhindert Änderungen.
  - App-ID ist der kleingeschriebene Dateiname mit `.exe` (`plattform::exe_id`), zweite Kennung die
    `AppUserModelID` (`plattform::aumid_id`).
  - Bei `applicationframehost.exe` (UWP-Rahmen) wird über `EnumChildWindows` der eigentliche Kindprozess der
    Store-App aufgelöst; gelingt das nicht, bleibt `applicationframehost.exe` stehen und greift über
    `FEST_WINDOWS` (fail-closed).
  - Installierte Apps werden aus den `.lnk`-Dateien des Startmenüs byteweise ohne Shell-/COM-Aufruf gelesen
    (`installiert.rs`).
- **macOS (`macos.rs`, Stand: kompiliert gegen `aarch64-apple-darwin`, live ungeprüft mangels Mac)**:
  - App-ID ist die kleingeschriebene `CFBundleIdentifier` (`NSWorkspace` / `Info.plist`).
  - Das Apple-Menü (`AXMenuBarItem`/`AXMenu` mit Titel/Beschreibung `Apple` oder `\u{f8ff}`) wird beim Traversieren
    immer ausgefiltert.
  - Vor dem Binden prüft der Server `AXIsProcessTrusted()`.
