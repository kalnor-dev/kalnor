# Kalnor-Farbsystem

## Zweck und Herkunft

`config/themes.v1.json` enthält 20 eigene Kalnor-Paletten: zehn helle und
zehn dunkle. Jede Farbfamilie hat beide Modi. Das Standardpaar ist
`kalnor-lime-light` / `kalnor-lime-dark`.

Die Werte entstehen aus einem lokalen, nachvollziehbaren HSL-Rezept in
`scripts/themes-generate.py`. Es werden keine VS-Code-Theme-Dateien,
Monokai-Pro-Dateien, fremden Icons oder Netzressourcen eingelesen. Die
Paletten sind eigene Zuordnungen zu Kalnors Oberflächenrollen. Vertraute
Gestaltungsprinzipien wie ruhige Flächen, ein deutlicher Akzent und
semantische Statusfarben sind der Ausgangspunkt, keine übernommenen
Theme-Pakete.

Kalnor Lime Dunkel hat leicht warme Anthrazitflächen, einen gelbgrünen
Akzent, Cyan für Informationen, Pink für Fehler und Gelb für Warnungen.
Das helle Gegenstück nutzt neutrales, leicht warmes Weiß und einen dunkleren
Grünakzent, damit Text auf Buttons und wichtige Bedienelemente lesbar bleiben.
Die Farben des Lime-Logos sind eine getrennte Markenentscheidung: Das Logo
wird durch einen Theme-Wechsel nicht umgefärbt.

Die bisherigen acht Paletten können als zusätzliche Kompatibilitätsauswahl
erhalten bleiben. Der eigene Katalog ersetzt ihre Herkunfts- und
Lizenzangaben nicht. Insbesondere macht ein eigener Anzeigename fremde
Bestandteile nicht zu eigenen Werken.

## Die zehn Farbfamilien

| ID-Stamm | Anzeigename | Charakter |
|---|---|---|
| `kalnor-lime` | Kalnor Lime | Warme neutrale Flächen, markanter Grünakzent |
| `kalnor-ink` | Kalnor Tinte | Kühle Tintenflächen, klarer blauer Akzent |
| `kalnor-coast` | Kalnor Küste | Petrolfarbene Neutralwerte, Türkisakzent |
| `kalnor-sand` | Kalnor Sand | Warme Sand- und Graphittöne, goldener Akzent |
| `kalnor-forest` | Kalnor Wald | Gedämpfte grüne Neutralwerte, frischer Grünakzent |
| `kalnor-copper` | Kalnor Kupfer | Warme dunkle Flächen, Kupfer- und Aprikosenakzent |
| `kalnor-berry` | Kalnor Beere | Leicht rötliche Neutralwerte, Beerenakzent |
| `kalnor-lavender` | Kalnor Lavendel | Kühle violette Neutralwerte, Lavendelakzent |
| `kalnor-graphite` | Kalnor Graphit | Nahezu neutrale Flächen, zurückhaltendes Stahlblau |
| `kalnor-cocoa` | Kalnor Kakao | Dezente braune Neutralwerte, warmer Beigeakzent |

Die vollständigen IDs enden jeweils auf `-light` und `-dark`. Namen dürfen
Umlaute enthalten; IDs und Rollen bleiben englisch und ASCII.

## Rollen statt beliebigem CSS

Jeder Eintrag besteht aus `version`, `id`, `name`, `mode` und `colors`.
`version` ist die Ganzzahl `1`, `mode` ist `light` oder `dark` und alle
Farbwerte sind deckende sRGB-Werte als `#rrggbb`. Es gibt genau 27 Rollen:

- Flächen: `background`, `surface`, `surface_alt`, `hover`.
- Grenzen: `border` für dekorative Gliederung, `border_strong` für
  wesentliche Bedienelemente.
- Text: `text`, `text_muted`, `text_subtle`.
- Primäraktion: `accent`, `accent_hover`, `accent_text`.
- Auswahl: `selection`, `selection_text`, `selection_border`.
- Information: `info`, `info_surface`, `info_text`.
- Status: `success`, `error`, `error_surface`, `warning`, `warning_surface`.
- Diff: `diff_add`, `diff_add_surface`, `diff_remove`, `diff_remove_surface`.

Die Katalogdatei enthält weder CSS-Selektoren noch Skripte oder URLs.
Die Abbildung auf CSS, Desktop-Chrome und Terminalfarben gehört in die
Oberflächenadapter. Ein importiertes Paket muss dieselben Rollen und die
Vertrauensgrenzen des Theme-Imports einhalten; das Generatorskript ist kein
Ersatz für die Laufzeitvalidierung im Harness.

## Kontrast und Zustände

Die Gestaltungsgrenzen folgen den WCAG-Kontrastregeln und haben zusätzliche
Reserve. Entscheidungen verwenden das ungerundete Verhältnis der tatsächlich
ausgegebenen 8-Bit-sRGB-Farben; Rundung erfolgt nur für die Berichtsausgabe.

| Kombination | Katalog-Grenze | Gemessenes Minimum über alle 20 Themes |
|---|---:|---:|
| Alle drei Textrollen auf Grundfläche, Fläche, erhöhter Fläche und Hover | 4,8:1 | 5,002:1 |
| Akzent und Akzent-Hover auf allen vier Grundflächen sowie `accent_text` auf beiden Akzentflächen | 4,8:1 | 4,810:1 |
| Auswahltext auf Auswahlfläche | 4,8:1 | 7,127:1 |
| Informationstext auf Informationsfläche | 4,8:1 | 5,229:1 |
| Wesentliche Kontrollgrenze und Auswahlrand auf allen vier Grundflächen; Auswahlrand auch auf Auswahlfläche | 3,2:1 | 3,212:1 |
| Statusfarben auf allen vier Grundflächen und zugehörigen Statusflächen | 4,8:1 | 4,802:1 |

`border` ist bewusst dezenter. Es darf nicht allein die Grenze eines
Bedienelements oder einen notwendigen Zustand vermitteln. Dafür ist
`border_strong` vorgesehen. Normaler und gehovter Akzent haben verschiedene
Farbwerte; Fokus, Auswahl, Fehler, Erfolg und Warnungen benötigen zusätzlich
eine geeignete sichtbare Form, Beschriftung oder ein Symbol. Farbe allein
reicht dafür nicht.

Diese Messung prüft die Farbpaare des Katalogs. Sie bescheinigt keine
vollständige WCAG-Konformität der Anwendung. Die Integration muss weiterhin
normale und deaktivierte Bedienelemente, Fokus, Auswahl, kleine Schrift,
Transparenz, Überlagerungen sowie hellen und dunklen Modus prüfen.
Graustufen- und Farbfehlsichtigkeitsansichten ergänzen diese Prüfung.

## Reproduzieren und prüfen

Aus der Repo-Wurzel:

```fish
python3 scripts/themes-generate.py
python3 scripts/themes-generate.py --check
```

Der erste Befehl erzeugt ausschließlich `config/themes.v1.json`. Der zweite
schreibt nichts. Er verlangt exakt zehn helle und zehn dunkle Themes,
eindeutige IDs, gültige und vollständige Rollen, begrenzte Anzeigenamen,
kanonische Hexwerte, alle Kontrastpaare und Übereinstimmung mit dem Rezept.

Der Check prüft außerdem seine Ablehnungen an isolierten synthetischen
Katalogkopien: fehlender Kontrast, CSS-/URL-Text als Farbwert, unbekannte
Rolle, boolesche statt ganzzahlige Version, doppelte ID, falsche Moduszahl und
Steuerzeichen im Anzeigenamen. Schwarz/Weiß mit 21:1 und identische Farben
mit 1:1 dienen als Referenzfälle für die Kontrastberechnung.

## Quellen und Grenzen der Empfehlungen

Stand der fachlichen Quellenprüfung: **10.12.2026**.

- [W3C: Contrast Minimum](https://www.w3.org/WAI/WCAG22/Understanding/contrast-minimum):
  4,5:1 für normalen Text und 3:1 für große Schrift. Ein knapp unterschrittenes
  Verhältnis darf nicht zur bestandenen Grenze aufgerundet werden.
- [W3C: Non-text Contrast](https://www.w3.org/WAI/WCAG22/Understanding/non-text-contrast):
  3:1 für zur Identifikation notwendige Bedienelemente, grafische Information
  und Zustände; dies verlangt nicht 3:1 für jede dekorative Trennlinie.
- [Material Design: Color System](https://m3.material.io/styles/color/the-color-system/):
  semantische Farbrollen, insbesondere Flächen, Primärfarben, zugehörige
  Vordergrundfarben und Fehlerrollen.
- [IBM Carbon: Color](https://www.carbondesignsystem.com/building-blocks/foundations/color/overview):
  konsistente Oberflächenschichten und Farbrollen über mehrere Themes.
- [Adobe Color: Accessibility](https://color.adobe.com/create/color-accessibility):
  ergänzende Werkzeuge für Farbharmonien und Farbfehlsichtigkeit.

Moodboards und Beispiele aus sozialen Medien können die Stimmung einer
Palette anregen. Sie sind weder eine Lizenzfreigabe noch ein Nachweis für
Kontrast oder Bedienbarkeit. Für die genannten Mindestkontraste sind die
W3C-Quellen maßgeblich; die übrigen Quellen geben Gestaltungsprinzipien und
Prüfwerkzeuge vor.
