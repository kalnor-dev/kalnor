Wir brauchen für das API-Gateway einen Rate-Limiter. In `limiter.py` liegt nur ein Gerüst (`Limiter`, alles `NotImplementedError`). Bitte implementier es, ohne externe Pakete.

Anforderungen:

- `Limiter(regeln, uhr=time.monotonic)`: `regeln` ist eine Liste von `(fenster_sekunden, max_anfragen)`, z. B. `[(1, 5), (60, 100)]` = höchstens 5 pro Sekunde und 100 pro Minute. Eine Anfrage ist nur erlaubt, wenn **alle** Regeln eingehalten sind. `uhr` ist eine Funktion ohne Argumente, die die aktuelle Zeit in Sekunden liefert (die Tests injizieren eine eigene Uhr).
- Gleitendes Fenster (Sliding Window Log, keine festen Zeitscheiben): Eine Anfrage zum Zeitpunkt `t` zählt bei Zeitpunkt `jetzt` für ein Fenster `f` mit, solange `jetzt - t < f` gilt.
- `erlaube(schluessel) -> bool`: prüft und zählt die Anfrage nur dann mit, wenn sie erlaubt ist. Abgelehnte Anfragen verbrauchen kein Kontingent.
- `warte_sekunden(schluessel) -> float`: `0.0`, wenn eine Anfrage jetzt erlaubt wäre, sonst die Zeit bis zur frühestmöglichen erlaubten Anfrage (das Maximum über alle verletzten Regeln). Zählt nichts mit.
- Speicher darf nicht unbegrenzt wachsen: Einträge, die älter sind als das größte Fenster, werden verworfen, Schlüssel ohne verbleibende Einträge werden entfernt. `anzahl_schluessel()` liefert die Zahl der Schlüssel mit mindestens einem Eintrag im größten Fenster.
- Ungültige Regeln (Fenster <= 0, max_anfragen < 1) oder eine leere Regelliste lösen `ValueError` aus.

Die Schlüssel sind beliebige hashbare Werte und völlig unabhängig voneinander.
