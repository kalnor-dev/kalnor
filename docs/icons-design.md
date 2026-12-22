# Kalnor-Bedienicons

## Zweck und Herkunft

`config/icons.v1.json` ist der eigene, neu gezeichnete Kalnor-Symbolsatz für
Navigation, Aktionen, Aufträge und Laufzustände. Die Geometrien wurden für
Kalnor aus einfachen Linien, Kurven und Bögen aufgebaut; es wurden keine
Pfaddaten aus einem fremden Icon-Paket übernommen. Allgemein verständliche
Metaphern wie Lupe, Schloss und Ordner bleiben bewusst vertraut. Neu gezeichnet
bedeutet nicht, dass solche universellen Metaphern einzigartig oder als Marke
schutzfähig wären.

Das feste Lime-App-Logo ist eine eigene Marke außerhalb dieses Bedienicon-Satzes.
Ein Theme darf die Bedienicons färben, soll aber nicht das App-Logo abhängig von
seinem Akzent neu einfärben.

## Darstellung

- Gemeinsamer Koordinatenraum: `viewBox="0 0 24 24"`.
- Einheitliche Kontur: `stroke="currentColor"`, `stroke-width="1.75"`,
  `stroke-linecap="round"`, `stroke-linejoin="round"`, `fill="none"`.
- Keine eingebauten Farbwerte, Schatten, Verläufe oder Filter. Das Theme liefert
  die semantische Farbe der jeweiligen Aktion oder des Zustands.
- Die meisten Geometrien liegen auf dem optischen Raster von 2 bis 22 Einheiten;
  Kurven können innerhalb des zulässigen Bereichs von 0 bis 24 weiter ausgreifen.
- Primäre Zielgrößen sind 16, 24 und 32 Pixel. Details und Konturen dürfen nicht
  als zusätzliche Information gebraucht werden, wenn sie in der kleinen Fassung
  nicht mehr erkennbar sind.
- Abweichende optische Breiten sind beabsichtigt: Ein schmales Mikrofon und ein
  breites Auge brauchen keine künstlich identischen äußeren Begrenzungen.

## Zustände sind nicht nur Farbe

Die festen Symbol-IDs bewahren die vorhandene Bedeutung. Insbesondere:

| Zustand | Form |
| --- | --- |
| Läuft (`s-run`) | Dreieck |
| Wartet (`s-wait`) | Sanduhr |
| Erfolgreich (`s-ok`) | Kreis mit Haken |
| Fehler (`s-err`) | Achteck mit Kreuz |
| Gestoppt (`s-stop`) | Achteck mit Quadrat |
| Unbekannt (`s-unk`) | Kreis mit Fragezeichen |

Die Bedienoberfläche zeigt zusätzlich verständliche Texte bzw. zugängliche
Beschriftungen. Ein angepasster Symbolsatz darf die Handlung eines Knopfs nicht
verändern. Importierte Geometrie ist Darstellung, kein ausführbarer Inhalt.

## Katalogvertrag

Die JSON-Datei enthält ein Objekt. Jeder Schlüssel ist eine bestehende
Symbol-ID aus `crates/kalnor/src/web/index.html`; jeder Wert ist ein Array aus
1 bis 8 SVG-Pfadzeichenfolgen. Alle 62 vorhandenen IDs sind explizit enthalten.
Es gibt keine Referenzen auf Dateien, URLs, Fonts oder andere Symbolpakete.

Die gebündelten Pfade verwenden einen bewusst kleinen SVG-Teilumfang:
absolute `M`, `L`, `H`, `V`, `C`, `S`, `Q`, `T`, `A` und `Z`, endliche Zahlen,
Koordinaten und Radien innerhalb von 0 bis 24, Bogenrotation 0 und binäre
Bogenflags. Ein Pfad ist höchstens 4096 UTF-8-Bytes lang. Markup, Styles,
Event-Handler, XML und externe Ressourcen gehören nicht in dieses Datenformat.

Die öffentliche Theme-Import-Schnittstelle muss ihre eigenen Grenzen serverseitig
prüfen. Der Katalog-Check ersetzt diese Laufzeitvalidierung nicht.

## Nachweis

```sh
python3 scripts/icons-check.py --selftest
```

Der Check prüft exakte ID-Abdeckung gegenüber der HTML-Sprite, Pfadanzahl,
Byte-Länge, Zeichenumfang, Befehlsargumente, Koordinaten, Radien und Bogenflags.
Die synthetischen Ablehnungsfälle umfassen fehlende/fremde IDs, doppelte
JSON-Schlüssel, aktive Daten, falsche Pfadsyntax, Grenzübertritte und ungültige
Listen. Er arbeitet ohne XML-Renderer und verändert keine Quelldateien.

Die erste optische Durchsicht wurde auf einer hellen und einer dunklen Fläche
mit 1,75 Einheiten Kontur durchgeführt. Die spätere Einbindung muss zusätzlich
in der tatsächlichen Bedienoberfläche und in den Zielgrößen geprüft werden.
