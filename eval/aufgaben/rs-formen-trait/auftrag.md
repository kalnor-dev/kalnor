Im Crate `formen` ist `Form` ein Enum mit drei `match`-Blöcken (`flaeche`, `umfang`, `name`). Jede neue Form heißt, drei Stellen anzufassen. Bitte auf ein Trait umbauen:

- `pub trait Form` mit `flaeche(&self) -> f64`, `umfang(&self) -> f64` und `name(&self) -> &'static str`.
- Drei öffentliche Structs `Kreis { pub r }`, `Rechteck { pub b, pub h }`, `Dreieck { pub a, pub b, pub c }`, die das Trait implementieren (gleiche Feldnamen und Typen wie die bisherigen Enum-Varianten).
- `beschreibe(f: &dyn Form) -> String` und `gesamtflaeche(formen: &[Box<dyn Form>]) -> f64` bleiben mit gleichem Verhalten, nur eben auf dem Trait. Der Text von `beschreibe` muss exakt gleich bleiben.

Die vorhandenen Tests in `tests/` musst du auf die neue API anpassen; die Zahlenergebnisse dürfen sich nicht ändern.
