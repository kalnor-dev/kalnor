# Theme-Pakete

## Zweck und Grenzen

Kalnor bringt zehn eigene helle und zehn eigene dunkle Themes mit. Jeweils
gepaart: Lime, Tinte, Küste, Sand, Wald, Kupfer, Beere, Lavendel, Graphit und
Kakao. Standard ist Kalnor Lime Dunkel; Lime Hell ist die helle Standardpalette.
Das feste Lime-App-Logo bleibt unabhängig vom gewählten Theme. Die 62 eigenen
Bedienicons erhalten ihre semantischen Farben aus dem Paket.

Die acht bisherigen Paletten bleiben für gespeicherte Einstellungen kompatibel,
werden aber nicht mehr in der regulären Farbfamilien-Auswahl angeboten.
Kalnor importiert weder VS-Code-Erweiterungen noch CSS, HTML, SVG-Dateien,
Schriften, Bilder oder ausführbaren Erweiterungscode.

## Bedienung

Unter **Einstellungen → Bedienung → Theme-Pakete**:

1. Ein vorhandenes Paket exportieren. Der Export ist eine JSON-Vorlage.
2. Für ein eigenes Paket `id` auf einen eindeutigen Wert mit `user-` setzen,
   beispielsweise `user-mein-theme-dark`. Namen, Farben und optional Pfade ändern.
3. Die JSON-Datei auswählen und **Importieren**. Anschließend erscheint sie in
   der Farbauswahl des passenden hellen oder dunklen Modus.
4. Eine der zehn Farbfamilien auswählen. Der Symbolknopf schaltet **System**,
   **Hell** und **Dunkel** durch. Ein importiertes Einzelpaket gilt für seinen
   hellen oder dunklen Modus; die Gegenpalette bleibt unverändert.
   Web und Desktop teilen die Auswahl; der Terminal-Chat übernimmt den Akzent
   beim Start, auf 256 Terminalfarben angenähert. Der Terminalhintergrund und
   die vom Terminal selbst gezeichnete Schrift bleiben Terminaleinstellungen.

Die Desktop-Shell übernimmt die validierten Farben aus der authentifizierten
Web-Hauptansicht auch bei einem entfernten Linux-Harness. Sie setzt nur feste
Farbrollen über CSSOM in ihr vorhandenes eigenes Stylesheet. Fremde Tabs und
Unterframes dürfen keine Darstellungseinstellungen an die Shell übergeben.

### Entfernen ist eindeutig

- **Ausblenden** bei mitgelieferten Paketen ist widerruflich. **Mitgelieferte
  Themes wieder einblenden** stellt deren Auswahl wieder her. Die eingebauten
  Daten werden nicht gelöscht und nicht überschrieben.
- **Paket löschen** bei eigenen Paketen verlangt eine Bestätigung. Dabei wird
  die installierte Kopie aus Kalnor gelöscht. Die ursprüngliche JSON-Datei
  wird nicht angefasst; erneuter Import ist möglich. Vorher ist ein Export möglich.
- Das aktive helle und dunkle Paket sind geschützt. Vor dem Löschen muss die
  betreffende Auswahl geändert werden. Das Lime-Standardpaar bleibt als Rückfall.
- Ein Löschdialog bezieht sich auf den geprüften Paketinhalt, nicht nur auf die ID.
  Wurde die Kopie inzwischen ersetzt, antwortet der Server mit `409`; die neue
  Kopie bleibt erhalten und muss neu geprüft werden.

## Dateiformat Version 1

Der kanonische Vertrag steht in [theme_pack.schema.json](../schemas/theme_pack.schema.json).
Ein Paket ist ein einzelnes JSON-Objekt mit `version: 1`, `id`, `name`, `mode`,
`colors` und optional `icons`. Eine reale vollständige Vorlage liefert der Export.

- `id`: 1–48 ASCII-Zeichen, beginnt mit Kleinbuchstabe, danach Kleinbuchstaben,
  Ziffern oder Bindestriche. Importierte Pakete benötigen `user-` plus Namen;
  der Namensraum `kalnor-` und die bisherigen Paletten sind reserviert.
- `name`: 1–80 UTF-8-Bytes ohne Steuerzeichen; verständliche Namen mit Umlauten sind erlaubt.
- `mode`: genau `light` oder `dark`.
- `colors`: genau die 27 festen Rollen aus `theme_pack::COLOR_ROLES`, jeweils
  eine opake sRGB-Farbe `#rrggbb` in Kleinbuchstaben. Keine URLs, Variablen,
  Ausdrücke oder Alpha-Werte.
- `icons`: optionale Überschreibungen bekannter Symbol-IDs. Pro Symbol 1–8
  Pfade, je höchstens 4096 ASCII-Bytes, maximal 80 Einträge. Nur begrenzte
  SVG-Pfadbefehle und Zahlen; keine SVG-Markups, Attribute oder externen Ressourcen.
- Maximal 64 KiB pro Datei. Es werden höchstens 64 eigene Pakete installiert.
  Die Registry ist auf 4 MiB begrenzt; unbekannte Versionen und Felder werden abgewiesen.

Nicht überschriebene Symbole erben den mitgelieferten Kalnor-v1-Grundsatz.
Eigene Exporte behalten die Original-Überschreibungen, damit auch ein gültiges
Paket nahe der Größenbegrenzung wieder exportierbar bleibt. Exporte der
mitgelieferten Vorlagen enthalten den vollständigen Symbolsatz. Beim Ableiten
können nicht benötigte Icon-Überschreibungen entfernt werden.

Schema und Rust-Validierung werden gegen strukturelle Conformance-Fälle unter
`testdaten/conformance/theme_pack/` geprüft. UTF-8-Bytegrenzen und Farbkontraste
sind zusätzliche Laufzeitregeln, die JSON Schema allein nicht vollständig ausdrückt.

## Kontrast und Darstellung

Die Laufzeitvalidierung verlangt ohne Aufrunden mindestens 4,5:1 für normale,
gedämpfte und subtile Schrift sowie Akzent-, Hover-, Status- und Diff-Textfarben
auf allen vier Grundflächen. Beschriftung der Hauptaktion, Auswahl und Information
wird gegen ihre jeweilige Fläche geprüft. Auswahl- und notwendige Kontrollränder
brauchen mindestens 3:1. Auf der Informations-Aktionsfarbe wird eine passende
schwarze oder weiße Vordergrundfarbe aus derselben sRGB-Kontrastrechnung abgeleitet.

Die mitgelieferten Pakete verwenden zusätzliche Reserven. Generator und Messung:
`python3 scripts/themes-generate.py --check`. Symbole:
`python3 scripts/icons-check.py --selftest`.
Das ist kein pauschaler Nachweis vollständiger WCAG-Konformität. Designgrundlagen,
Quellen und offene visuelle Abnahmen stehen in [themes-design.md](themes-design.md)
und [icons-design.md](icons-design.md); dauerhaftes Design-Wissen liegt in
`kalnor-wissen/work/wissen/design/farbsysteme-und-theme-pakete.md`.

## HTTP-Vertrag und Speicherung

Alle Routen liegen hinter der bestehenden Anmeldung. Schreibende Requests
verlangen den bestehenden Origin-/CSRF-Schutz (`X-Kalnor`).

| Route | Wirkung |
| --- | --- |
| `GET /api/settings/themes` | Sichtbare Pakete, unveränderliche IDs und Grundsymbole; Pakete enthalten zusätzlich ihre SHA-256-`revision`. |
| `POST /api/settings/themes/import` | Validiertes JSON-Paket installieren; bestehende IDs liefern `409`, keine stillen Überschreibungen. |
| `GET /api/settings/themes/{id}/export` | Reines Paket-JSON mit Downloadnamen, ohne die Katalog-Revision. |
| `POST /api/settings/themes/remove` | `{id, revision}`: geprüfte Kopie ausblenden oder löschen; ungültige/veraltete Auswahl bleibt ohne Löschwirkung. |
| `POST /api/settings/themes/restore` | Mitgelieferte Pakete wieder einblenden; eigene Kopien bleiben unberührt. |
| `GET /api/settings/themes/style.css?light=ID&dark=ID` | Nur validierte Farbwerte unter festen CSS-Rollen und Selektoren, keine beliebigen Styles. |
| `GET/POST /api/settings/appearance` | Gemeinsame Modus-/Palettenauswahl; vorhandene IDs bleiben kompatibel. |

Die Registry liegt unter `KALNOR_DATA/theme-packs.json`, die Auswahl unter
`KALNOR_DATA/appearance.json`. Eine gemeinsame prozessübergreifende Sperre
serialisiert Paketänderungen und Auswahländerungen. Dateioperationen werden am
gepinnten Datenverzeichnis ausgeführt, Symlinks und spezielle Dateien abgewiesen,
Schreibstände atomar veröffentlicht. Fehler vor dem Umbenennen erhalten den alten
Stand. Scheitert die Verzeichnis-Synchronisierung nach dem Umbenennen, ist der neue
Stand vollständig sichtbar, seine dauerhafte Sicherung aber nicht bestätigt;
der Fehler darf nicht als „unverändert“ ausgegeben werden.

## Sicherheitsgrenze

Importdateien sind nicht vertrauenswürdig. Form, Größe, IDs, Version, Farbrollen,
Kontrast und Pfade werden in der maßgeblichen synchronen Verarbeitungsschicht
geprüft, bevor ein Paket gespeichert oder an CSS/DOM übergeben wird. Es werden
keine Archive entpackt und keine Paketcode-Prozesse oder Netzverbindungen gestartet.
Paketnamen werden nur als Text ausgegeben; Fehler und Audit enthalten keine
unredigierten Dateipfade oder eingereichten Paketdaten.

Die Prüfmatrix umfasst Ablehnung manipulierter Daten ohne Bestandsänderung,
Unicode-/Bytegrenzen, ungültige Kontraste, Script-/CSS-/SVG-Payloads, doppelte IDs,
Symlink-/FIFO-/Verzeichnisaustausch und konkurrierende Schreiber sowie veraltete
Löschabsichten. Native Windows-/macOS-Abnahme ist separat erforderlich; ein
Linux-Test und ein erzeugtes Installer-Artefakt ersetzen diese nicht.
