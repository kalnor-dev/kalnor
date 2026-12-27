# Kalnor Desktop-Shell

Schlanker Desktop-Host für Kalnor mit integriertem Chromium-Inline-Browser (Tabs, Adressleiste, Live-Audio, isoliertes Browser-Profil, Download-Staging und Agent-Overlay).

Die Shell stellt keinen CDP-Port bereit. Ein prozessweiter Debug-Zugang würde
auch die angemeldete Kalnor-Ansicht öffnen. Die frühere Umgebungsvariable
`KALNOR_CDP_PORT` hat keine Wirkung mehr. In `web/inline-browser.json` und in
der Antwort von `GET /targets` entfällt das Feld `cdp_port`.

Die lokale Kontroll-API bleibt über `control_port` mit dem Bearer-Token aus
derselben Datei erreichbar. Sie listet Browser-Tabs und Downloads auf, öffnet
HTTP(S)-Tabs und steuert das Agent-Overlay. Für vollständige Browserautomation
brauchst du einen separaten Browserprozess, etwa über Playwright-MCP.

Der Linux-Integrationstest verwendet ein leeres Profil und einen simulierten Login.
Er benötigt Node.js, Electron, Xvfb und xauth. Setze `ELECTRON_BIN`,
wenn `electron` nicht im Suchpfad liegt.

```sh
xvfb-run -a node --test desktop-shell/security.test.js
```

## Systembereich und Hintergrundstart

Kalnor erscheint unter Linux im Systemabschnitt, unter Windows im Infobereich und unter macOS in der Menüleiste. **Desktop-App öffnen** zeigt das vorhandene Fenster und bringt es nach vorn. **Im Browser öffnen** öffnet die Arbeitsfläche im Standardbrowser.

Das Schließen des Fensters blendet es aus. Offene Tabs und Eingaben bleiben bis zum nächsten Öffnen erhalten. **Desktop beenden** schließt Fenster, Browser-Tabs und Tray. Der Webdienst läuft mit seinen Aufträgen weiter. `--tray` startet die Shell im Hintergrund. Erst beim Öffnen der Arbeitsfläche verbindet sie sich mit dem Webdienst oder startet ihn bei Bedarf.

Die Logik für alle drei Plattformen und die mitgelieferten Icons prüft `node --test desktop-shell/tray.test.js`.

## Direktstart unter Linux (System-Electron)

Auf Arch Linux und CachyOS installiert `fish scripts/install.fish`
aus der Repo-Wurzel das lokale pacman-Paket einschließlich Menüeintrag.
Öffne anschließend **Kalnor** im Anwendungsmenü oder starte die Oberfläche
mit `kalnor web open --desktop`.

Auf Arch / CachyOS mit installiertem `electron` (z. B. `/usr/lib/electron44`):

```sh
kalnor web open --desktop
```

Für eine manuelle Benutzerinstallation lässt sich ein eigener Starter anlegen:

```sh
kalnor web install-desktop
```

Die Shell verbindet sich automatisch mit einem laufenden `kalnor web`-Dienst oder startet bei Bedarf still einen eigenen lokalen Server-Prozess — Endnutzer brauchen kein Terminal.

## Pakete und Verbindung

Die [Build-Befehle](../README.md#pakete-aus-dem-checkout-bauen) erzeugen die Pakete aus der Repo-Wurzel. Die Windows- und macOS-Installer enthalten die Desktop-Oberfläche mit Chromium, Tray und Browseransicht. Der lokale Paketbau lädt keine fertigen Pakete zu einem Release-Dienst hoch.

**Windows (x64).** Starte die Setup-EXE. Der NSIS-Installer richtet Kalnor für dein Benutzerkonto ein und registriert die Deinstallation unter „Installierte Apps“.

**macOS.** Öffne das DMG oder entpacke das ZIP für Apple Silicon (`arm64`) bzw. Intel (`x64`). Ziehe `Kalnor.app` nach „Programme“. Die lokalen Pakete verwenden eine Ad-hoc-Signatur. Eine Apple-Notarisierung und eine Developer-ID-Signatur sind ein eigener Veröffentlichungsschritt.

Für einen Querbau auf Linux lädt `node scripts/package.mjs macos` das Werkzeug `rcodesign` 0.29.0 von der [Projektseite](https://github.com/indygreg/apple-platform-rs/releases/tag/apple-codesign%2F0.29.0), prüft die gepinnte SHA-256-Summe und signiert die Anwendung einschließlich der Chromium-Hilfsprozesse. Auf macOS übernimmt Apples lokales `codesign` den Signaturschritt. Vor der Weitergabe lässt sich ein ausgepacktes Bundle auf einem Mac mit `codesign --verify --deep --strict --verbose=2 Kalnor.app` prüfen.

Für den Betrieb mit einem Linux-Harness auf einem anderen Rechner:

1. Starte dort `kalnor web` bzw. nutze den bereits laufenden Dienst.
2. Leite den Dienstport auf deinen Desktop weiter, zum Beispiel mit `ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:8741:127.0.0.1:8741 benutzer@linux-host`. Passe beide Portnummern an den tatsächlich verwendeten Port an.
3. Rufe auf dem Linux-Rechner `kalnor web login` auf. Öffne Kalnor auf dem Desktop und füge den ausgegebenen Anmeldelink in den Verbindungsdialog ein. Halte den Tunnel für die Dauer der Sitzung offen.

Der Desktop hält die Sitzung über den Tunnel im Arbeitsspeicher. Wenn du das Fenster schließt, bleibt sie im Tray geöffnet. Nach „Desktop beenden“ brauchst du eine neue Anmelde-Adresse. Für „Im Browser öffnen“ erzeugst du ebenfalls eine neue Adresse, damit der Standardbrowser eine eigene Sitzung bekommt.

Die Weiterleitung hält den Dienst an Loopback gebunden. Dateipfade und Werkzeuge der Aufträge beziehen sich auf den Rechner, auf dem der Harness läuft.
