Wir brauchen einen kleinen JSON-Validator ohne Abhängigkeiten. In `src/validate.ts` stehen die Typen `Schema` und `Fehler` und eine Funktion `validate(schema, wert)`, die nur wirft. Bitte implementieren. Es werden **alle** Fehler gesammelt, nicht nur der erste. Jeder Fehler hat einen `pfad` und einen `code`; die Reihenfolge der Fehler ist egal.

Pfade: Wurzel ist `$`, Objekteigenschaften `$.name`, Arrayelemente `$.items[2]`, verschachtelt z. B. `$.items[2].name`.

Regeln je `schema.type`:
- Stimmt der Typ nicht, gibt es genau einen Fehler `type` für diesen Wert und keine weiteren Prüfungen darunter. `number` akzeptiert kein `NaN`; `object` akzeptiert weder `null` noch Arrays; `array` nur echte Arrays.
- `schema.nullable === true`: `null` ist dann immer gültig (sonst Fehler `type`).
- `string`: `minLength` -> `minLength`, `maxLength` -> `maxLength`, `pattern` (als RegExp-Quelltext, ungeankert gesucht) -> `pattern`.
- `number`: `min` -> `min`, `max` -> `max` (Grenzen sind inklusive erlaubt), `integer: true` -> `integer`.
- `array`: `minItems` -> `minItems`; `items` ist das Schema für jedes Element (Fehler der Elemente mit deren Pfad).
- `object`: Schlüssel aus `required`, die fehlen (oder `undefined` sind), ergeben `required` mit dem Pfad der fehlenden Eigenschaft (`$.name`). Vorhandene Eigenschaften werden gegen `properties` geprüft. Ist `additionalProperties === false`, ergibt jede nicht in `properties` genannte Eigenschaft einen Fehler `additional` mit ihrem Pfad; sonst sind zusätzliche Eigenschaften erlaubt.
- `enum` (für jeden Typ): Ist der Wert (nach bestandener Typprüfung) mit keinem Eintrag per `===` identisch, Fehler `enum` am Pfad des Wertes.

Eigene Tests dazu gehören in `test/`; `npm test` führt sie aus.
