# Lizenzen

Kalnor selbst steht unter der **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)**, siehe [LICENSE](../LICENSE). Jede Weitergabe sowie jede modifizierte Bereitstellung (auch als gehosteter Web-/Netzwerkdienst) muss den vollständigen Quelltext unter derselben Lizenz offenlegen.

Bei eingebundenen Fremdbibliotheken akzeptiert Kalnor nur freizügige Lizenzen (MIT, Apache-2.0, BSD, ISC, Zlib, …), sodass keine Lizenzkonflikte mit `AGPL-3.0-or-later` entstehen. Copyleft-Lizenzen (GPL, LGPL, AGPL, MPL, EUPL und ähnliche) sind für eingebundenen Fremdcode weiterhin ausgeschlossen.

## Das Lizenz-Tor

`crates/kalnor/tests/lizenzen.rs` läuft mit `cargo test` und prüft jede
Fremdbibliothek aus `Cargo.lock` anhand ihrer SPDX-Angabe:

- Bei `OR` genügt eine erlaubte Alternative. Ein Crate mit
  `MIT OR Apache-2.0 OR LGPL-2.1-or-later` wird unter MIT oder Apache-2.0
  genutzt.
- Bei `AND` müssen alle Teile erlaubt sein.
- Fehlt die Angabe oder ist die Lizenz nicht freigegeben, scheitert der
  Test und damit das Merge-Testtor.

Freigegeben sind: MIT, MIT-0, Apache-2.0 (auch mit LLVM-exception),
BSD-2-Clause, BSD-3-Clause, ISC, Zlib, 0BSD, Unlicense, BSL-1.0,
Unicode-3.0, CDLA-Permissive-2.0.

Eine neue Lizenz kommt nur nach Prüfung in die Liste: Lizenztext lesen,
Pflichten notieren (unten) und die Begründung im Commit festhalten.

## Pflichten bei Weitergabe

Solange Kalnor nur auf eigenen Rechnern installiert wird, gibt es keine
Weitergabe. Vor einer Weitergabe des Programms (Binärpaket, Download,
Verkauf) gilt:

- MIT, BSD, ISC, Zlib, BSL-1.0 und Unicode-3.0 verlangen, dass der
  Urheberrechtsvermerk und der Lizenztext mitgeliefert werden. Dafür erzeugt
  `python3 scripts/third-party-licenses.py` die Datei `THIRD-PARTY-LICENSES`
  deterministisch aus `Cargo.lock` (inklusive gebündelter Assets, `NOTICE`-
  Dateien und deduplizierter Lizenztexte). Die CI prüft sie offline mit
  `python3 scripts/third-party-licenses.py --check`.
- Release-Tarball, Arch-Paket, Debian-Paket, Docker-Image und
  Desktop-Installer legen `LICENSE` und `THIRD-PARTY-LICENSES` bei. In der
  Web-Oberfläche sind sie unter `/licenses/LICENSE` und
  `/licenses/THIRD-PARTY-LICENSES` erreichbar und unter **Einstellungen →
  Bedienung → Über & Lizenzen** (sowie auf den Quellcode auf GitHub) verlinkt.
- Apache-2.0 verlangt zusätzlich, vorhandene `NOTICE`-Dateien der Crates
  weiterzugeben und Änderungen an deren Quelltext zu kennzeichnen. Kalnor
  ändert keine Fremd-Crates; vorhandene `NOTICE`-Dateien (z. B. `cfg_aliases`)
  sind wörtlich in Abschnitt 3 von `THIRD-PARTY-LICENSES` enthalten.
- SQLite ist über `rusqlite` mit der Funktion `bundled` eingebunden und
  gemeinfrei.

## Externe Programme

Diese Programme bindet Kalnor nicht ein, sondern ruft sie als eigenen
Prozess auf. Ihre Lizenz erstreckt sich deshalb nicht auf Kalnor.
Kalnor liefert sie nicht mit, der Nutzer installiert sie selbst:

| Programm | Lizenz | Hinweis |
|---|---|---|
| bubblewrap (`bwrap`) | LGPL-2.0-or-later | Sandbox; nur aufgerufen, nicht gelinkt |
| Claude Code (`claude`) | proprietär (Anthropic) | Nutzung nach den Bedingungen von Anthropic |
| Codex CLI (`codex`) | Apache-2.0 | Nutzung des Kontos nach den Bedingungen von OpenAI |
| Ollama, LM Studio, Strata, llama.cpp | je eigene | lokale Server, nur über HTTP angesprochen |

Wer `bwrap` mit Kalnor zusammen ausliefern will, muss die LGPL-Pflichten
für `bwrap` erfüllen, also Quelltext anbieten und den Lizenztext beilegen.
Einfacher ist es, `bwrap` als Systempaket vorauszusetzen.

## Daten und Inhalte

- Die Preistabelle (`config/prices.v3.json`) enthält Listenpreise als
  Fakten mit Quellenangabe, keine übernommenen Texte.
- Die Web-Oberfläche enthält keine fremden Icons oder Skripte. Kommt so
  etwas dazu, gilt dasselbe wie für Crates: nur freie Lizenzen, Lizenztext
  in `THIRD-PARTY-LICENSES`.
- **Schrift:** Die Web-Oberfläche bündelt ein Subset von IBM Plex Sans
  (400, 500, 600) und IBM Plex Mono (400), SIL Open Font License 1.1,
  Copyright © 2017 IBM Corp. mit Reserved Font Name „Plex“. Das Subset
  (Latin-1, Latin Extended-A, Satzzeichen und Pfeile der Oberfläche) ist
  nach OFL-FAQ 2.6 und 3.1 eine Modified Version und darf den Namen „Plex“
  nicht tragen: die Familien heißen `Kalnor Sans` und `Kalnor Mono`,
  Copyright-, Marken- und Lizenzeinträge der Namenstabelle bleiben
  unverändert. Quelle ist das Systempaket `ttf-ibm-plex` 6.4.0, erzeugt mit
  `scripts/schrift-subset.py` (fontTools). Pflichten: Lizenztext mitliefern
  (`crates/kalnor/src/web/schrift/OFL.txt`, im Fenster unter
  `/schrift/OFL.txt`), die Schrift nicht allein verkaufen, abgeleitete
  Fassungen nur unter OFL. Der CSS-Stapel nennt nach der gebündelten Familie
  `"IBM Plex Sans"` bzw. `"IBM Plex Mono"` als lokal installierten Rückfall.

- **Terminal-Anzeige:** Die Web-Oberfläche bündelt xterm.js (`@xterm/xterm` 6.0.0 und
  `@xterm/addon-fit` 0.11.0), MIT, Copyright (c) The xterm.js authors, SourceLair und Christopher Jeffrey. Die Dateien liegen unter `crates/kalnor/src/web/vendor/xterm/` (Quelle, Pruefsumme, Patch gegen die
  CSP: `README.md` dort), der Lizenztext wird im Fenster unter `/terminal/LICENSE` ausgeliefert. Pflicht:
  Urheberrechtsvermerk und Lizenztext mitliefern (in `THIRD-PARTY-LICENSES` aufnehmen).

## Klassische Monokai-Farben

Die optionale bisherige Monokai-Classic-Palette orientiert sich an der
MIT-lizenzierten `theme-monokai`-Erweiterung
im Quellrepository von Microsoft VS Code, nicht die proprietäre Monokai-Pro-Erweiterung.
Die ursprüngliche Monokai-Palette stammt von Wimer Hazenberg. Interne ID: `monokai`.
Die zwanzig eigenen Kalnor-Pakete und Bedienicons werden unabhängig im Repo
erzeugt; Farbstimmung als Inspiration bedeutet keine Übernahme von Pro-Dateien.

Quellen (geprüft am 10.12.2026):

- https://github.com/microsoft/vscode/blob/main/extensions/theme-monokai/package.json
- https://github.com/microsoft/vscode/blob/main/extensions/theme-monokai/themes/monokai-color-theme.json
- https://github.com/microsoft/vscode/blob/main/LICENSE.txt

Der folgende Hinweis wird mit dieser Datei in den Linux-Paketen mitgeliefert:

```text
MIT License

Copyright (c) 2015 - present Microsoft Corporation

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Offen

- `publish = false` im Workspace verhindert eine versehentliche Veröffentlichung auf crates.io.
- Die Nutzungsbedingungen von Anthropic und OpenAI für die Steuerung ihrer Abo-CLIs sind vor einer breiteren Distribution zu beachten (Vertrags-, keine Lizenzfrage).
