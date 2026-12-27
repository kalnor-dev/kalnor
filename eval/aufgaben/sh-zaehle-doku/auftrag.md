`zaehle.sh` zählt Zeilen und Wörter je Datei. Es hat weder Hilfe noch Optionen, und die README sagt auch nichts dazu. Bitte:

1. `-h`/`--help`: gibt auf stdout einen Hilfetext aus, der mit `Verwendung: zaehle.sh` beginnt und alle Optionen nennt, Exit 0.
2. `-s`/`--summe`: hängt nach den Dateizeilen eine Zeile `gesamt: ZEILEN WÖRTER` an.
3. Unbekannte Optionen enden mit Exit 2 und dem Hilfetext auf stderr.
4. In `README.md` einen Abschnitt `## Verwendung` ergänzen, der die Aufrufform und beide Optionen erklärt.

Die bisherige Ausgabe je Datei (`ZEILEN WÖRTER DATEI`) darf sich nicht ändern.
