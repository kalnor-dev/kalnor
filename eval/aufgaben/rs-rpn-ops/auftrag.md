Der RPN-Rechner im Crate `rpn` kann nur die vier Grundrechenarten und lässt Murks durchgehen (Division durch 0 ergibt `inf`, überzählige Werte auf dem Stack werden ignoriert). Bitte erweitern:

- Neue binäre Operatoren `^` (Potenz, `a b ^` = a hoch b) und `%` (Rest wie Rusts `%` auf f64).
- Neue unäre Operatoren `neg` (Vorzeichen umkehren) und `sqrt`.
- Neue Fehlervarianten in `RpnError`: `DivisionDurchNull` (bei `/` und `%` mit Divisor 0), `Definitionsbereich` (`sqrt` einer negativen Zahl) und `UnbenutzteWerte(n)`: bleiben am Ende mehr als ein Wert auf dem Stack, ist `n` die Anzahl aller Werte, die dort liegen (das Ergebnis eingerechnet, also ergibt `"1 2"` den Fehler `UnbenutzteWerte(2)`).
- Ein leerer Ausdruck bleibt `StackUnterlauf`, unbekannte Tokens bleiben `Unbekannt(token)`.

Bestehendes Verhalten sonst nicht ändern.
