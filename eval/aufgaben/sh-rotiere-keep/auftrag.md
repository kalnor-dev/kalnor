Ich brauche ein kleines Log-Rotations-Skript `rotiere.sh` (liegt als leeres Gerüst im Repo). Aufruf: `rotiere.sh DATEI [--keep N]`, die Option darf vor oder nach dem Dateinamen stehen.

Beim Aufruf wird `DATEI` zu `DATEI.1`, ein vorhandenes `DATEI.1` wird zu `DATEI.2` und so weiter. Es bleiben höchstens N rotierte Dateien (`.1` bis `.N`) übrig, ältere (auch solche mit größerer Nummer, die von einem früheren Lauf mit größerem N stammen) werden gelöscht. Standard für N ist 5. Danach existiert `DATEI` wieder als neue, leere Datei. Pfade mit Leerzeichen müssen funktionieren.

Fehlerfälle: Fehlt `DATEI`, endet das Skript mit Exit 1 und einer Meldung auf stderr und legt nichts an. Falsche Benutzung (kein Dateiname, N keine positive ganze Zahl, unbekannte Option, mehr als ein Dateiname) endet mit Exit 2 und einer Usage-Zeile auf stderr.
