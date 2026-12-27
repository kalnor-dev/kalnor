Unser kleiner `Emitter` in `src/emitter.ts` braucht mehr, als er kann. Bitte ergänzen:

- `once(event, fn)`: wie `on`, aber der Handler läuft höchstens einmal (auch dann, wenn er innerhalb seines eigenen Aufrufs dasselbe Event noch einmal auslöst). Liefert ebenfalls eine Abmelde-Funktion.
- `off(event, fn)`: meldet einen Handler ab. Ist dieselbe Funktion mehrfach registriert, wird nur die erste Registrierung entfernt. Funktioniert auch für Handler, die mit `once` registriert wurden. Ein unbekannter Handler ist kein Fehler.
- `listenerCount(event)`: Anzahl der aktuell registrierten Handler.
- `emit` liefert jetzt ein `boolean`: `true`, wenn es mindestens einen Handler gab, sonst `false`.
- Meldet sich ein Handler während `emit` selbst oder einen anderen ab, dürfen dadurch keine Handler übersprungen werden: es läuft in diesem `emit` die Liste, wie sie beim Start war. Handler, die erst während des `emit` hinzukommen, laufen erst beim nächsten.
- Wirft ein Handler, laufen die übrigen trotzdem; danach wird der erste aufgetretene Fehler weitergeworfen.

Tests mit `npm test`.
