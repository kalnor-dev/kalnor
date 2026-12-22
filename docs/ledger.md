# Ledger

Das Ledger-Crate (`crates/ledger`) hält die append-only Hash-Kette, den
Lauf-Zustand mit Lease/CAS und leitet daraus `request`- und
`billing`-Datensätze sowie Berichte ab.

## Nativer Windows-Stand

Die Ledger-Bibliothek lässt sich unter Windows bauen. Die dateibasierten
Öffnungen für Lesen und Schreiben geben einen Fehler zurück, bevor SQLite
oder die Rohtext-Ablage auf den Pfad zugreifen. Es gibt keinen flüchtigen
Ersatz im Produktivbetrieb.

Für persistente Nutzung müssen der Datenordner sowie SQLite-Datei, WAL,
SHM und Rohtextdateien auf dem Zielvolumen geschützt sein. Dazu gehören
private, vererbbare NTFS-ACLs für neu angelegte Dateien und Schutz vor
Reparse Points, Hardlinks und Austausch der Pfade zwischen Prüfung und
Zugriff. SQLite öffnet die Datenbank und ihre Begleitdateien selbst über
den Pfad. In der gebündelten SQLite-Version 3.54.1 verwenden sowohl
`winOpen` (Datenbank und WAL) als auch `winHandleOpen` (SHM) namensbasierte
`CreateFileW`-Aufrufe ohne `FILE_FLAG_OPEN_REPARSE_POINT` und ohne expliziten
Sicherheitsdeskriptor. `SQLITE_OPEN_NOFOLLOW` hängt an der Rückmeldung des
VFS für den Hauptpfad. Das Flag prüft weder die Hardlink-Zahl noch sichert
es die separaten Begleitdateien. In einem synthetischen Windows-Test nahm
SQLite eine hart verlinkte Datenbank trotz dieses Flags an.

Eine mögliche Umsetzung ist ein geprüfter Windows-VFS mit verankertem
NTFS-Verzeichnishandle und sicheren Bindings. Er muss jede Datenbank-,
Journal- und WAL-Datei sowie den SHM-Pfad relativ zum gehaltenen Handle
öffnen oder atomar privat erzeugen, den Dateityp, die Hardlink-Zahl und
ACL am geöffneten Handle prüfen und Austausch verhindern. Auch Zugriff,
Löschen und temporäre Dateien müssen in derselben Grenze bleiben.
Die Rohtext-Ablage braucht dieselben handle-relativen Datei- und ACL-Prüfungen
sowie eine prozessübergreifende Sperre für Prüfung und Anhängen einer Zeile.
Die vorhandenen handle-relativen Wissensleser und ACL-Prüfungen sind
Bausteine, bieten SQLite aber keinen solchen VFS. Ein privates Verzeichnis
mit Standard-VFS wäre nur mit belegter exklusiver Kontrolle über seinen
Namensraum ausreichend. Das erfordert eine vom untrusted Prozess getrennte
Windows-Identität und eine verifizierte Einrichtung des gesamten Pfads.
Die Mehrprozess-, Absturz- und Wiederanlaufprüfungen müssen den echten
Windows-Dateispeicher einschließlich dessen Sidecars abdecken.

Die Windows-Tests prüfen die Öffnungssperre und im SQLite-Speicher die
gemeinsame Transaktionslogik, Hash-Kette, Lease/CAS und Redaktion. Sie
belegen keine Datei- oder Mehrprozessgarantien unter Windows.

Die Lebenszyklus-Tests verwenden dasselbe synthetische Fixture über die
Windows-Entwicklungsabhängigkeit mit dem expliziten Feature
`test-fixture`. Der Test für parallele Recovery mit mehreren Verbindungen
zu derselben Datei läuft erst mit einem dateibasierten Speicher unter
Windows. Reguläre Ledger-Öffnungen wählen das Fixture nie automatisch.

## Ereignis und Zustand atomar

`EventStore` und `StateStore` bleiben getrennte Traits. Für Abläufe, die
beides brauchen, gibt es `LaufSpeicher`:

- `LaufSpeicher: EventStore + StateStore`
- `uebergang_mit_ereignis` hängt ein Ereignis an und führt den zugehörigen
  Übergang in **derselben** `BEGIN IMMEDIATE`-Transaktion aus.
- Zwischen Ereignis und Übergang existiert daher kein beobachtbarer
  Absturzzustand.
- Erkennt die Operation, dass der Zielzustand bereits erreicht ist, liefert
  sie `LaufErgebnis::BereitsAusgefuehrt` und schreibt nichts.

Die Umsetzung liegt ausschließlich in `crates/ledger/src/sqlite.rs`.

## Auftrag im Ledger

Der Prompt eines Laufs ist Teil der append-only Hash-Kette: `kalnor run`
schreibt als erstes Ereignis nach `routing_decision` ein `task_submitted` mit
`{prompt: string, access?: "none"|"read"|"write"|"execute"}`. Der Payload
bewahrt den Auftrag woertlich und die Zugriffsstufe; aus ihm leiten
`/api/laeufe` (`titel`, erste nicht-leere Zeile, gekuerzt auf 120 Zeichen)
und `/api/laeufe/{id}` (`auftrag`) ihre Werte ab. Fehlt das Ereignis (etwa
bei importierten Altlaeufen), bleiben beide `null`. Der Audit-Log der
Arbeitsflaeche enthaelt weiterhin keine Prompts.

Uebernehmen und Verwerfen einer Arbeitskopie haengen `changes_applied` bzw.
`changes_discarded` an den letzten Lauf der Unterhaltung an; die Zahlen sind
Audit-Fakten ohne Inhalte.

Ab contract 0.17.0 tragen beide Ereignisse optional `entries` (`path`, `kind`
`new|changed|deleted`, `size`; hoechstens 1000): die Dateiliste der Uebernahme
bzw. der verworfenen Aenderungen. Aeltere Ereignisse haben nur die Zahlen. Die
Ergebnisliste (`kalnor files`) wertet beides aus.

Auftragsketten mit `chain run --route auto` (contract 0.19.0, additiv; `router-spec.md`):
vor jedem `chain_step_started` eines Modellschritts steht im Ketten-Strom ein
`routing_decision` mit `step` (`plan`, `implement`, `repair`, `review`; `repair` ist neu),
`task_type` `<rolle>.<klasse>` (etwa `implement.routine`; die Reparatur nutzt die Leiter
`implement`), `candidates` (IDs `backend:modell[@effort]`), `filtered_out` (Filtercode der
Spec), `chosen`, leeren `scores` (der Router vergleicht Mikro-USD, keine Promille), `basis`
(`null` bei einer gepinnten Rolle, sonst `measured` oder `unmeasured_start_order`) und
`policy_version` (SHA-256 der Politik). Eine blockierte Entscheidung wird nicht geschrieben; sie
ist ein Startfehler, beendet die Kette oder steht als `escalation_blocked(<grund>)` in
`chain_ready.note` (endet die Kette danach ohne `chain_ready`, am Ende des Details von
`run_finished`). `chain_step_started` und `chain_step_finished` der Schrittläufe tragen
optional `role_spec` (`backend`, `model`, `effort` wie die Schrittfreigabe), `chain_started`
optional `router` (`policy_source`, `policy_sha256`, `repo_files`, `repo_bytes`,
`quota_source`, `quota_status`, `measured_chains`, `budget_equiv_micro_usd`). Im Modus
`fixed` fehlen alle neuen Felder; die Ereignisse sind byte-gleich zu 0.18.0. Ein Leser von
0.18.0 kann Ketten im Modus auto nicht lesen (die Payloads lehnen unbekannte Felder ab);
neue Leser lesen alte Ketten unverändert.

Fehlerklassen (contract 0.20.0, additiv): `run_finished` trägt bei `error` und `rate_limited`
optional `failure` mit `class` (`overloaded`, `rate_limited`, `quota_window`, `billing`,
`auth`, `context_length`, `policy`, `invalid_request`, `other`), `provider` (Backend bzw.
Anbieter-ID), `model`, `http_status`, `code` (bereinigter Fehlercode, nie Freitext),
`retry_after_ms` und `resets_at` (Unix-Sekunden wie `rate_limit.resets_at`); jedes Feld außer
`class` und `provider` ist `Wert` (`"unknown"`). `detail` bleibt unverändert. Bei `completed`,
`killed`, `timeout`, `orphaned`, `crashed`, `unknown` und bei Budgetgrenzen fehlt `failure`;
das Schema lehnt es dort ab. Leser von 0.19.0 lesen Läufe ohne `failure` unverändert (Erfolgsläufe
und Ketten bleiben byte-gleich); Läufe mit `failure` kann ein Leser von 0.19.0 nicht lesen
(`deny_unknown_fields`). Die Klasse ersetzt das Parsen von `detail`; die Erkennung je Backend
steht in `provider.md`, `runner-claude.md` und `runner-codex.md`.

Ausweichen (contract 0.21.0, additiv): `routing_decision` trägt bei Entscheidungen des
Ketten-Routers (Modus `auto`) optional `reason` (`initial`, `plan_retry`, `escalation`,
`repeat`, `sidestep`, `resume`) und `after_failure` (`step_run_id` des gescheiterten
Schrittlaufs, `class`); bei `sidestep` ist `after_failure` Pflicht, erlaubt ist es nur bei
`sidestep` und `repeat`. `chain_step_finished` trägt optional `failure_class` (Klasse des
Schrittlaufs, wie `run_finished.failure.class`). Im Modus `fixed` und bei Einzelläufen fehlen
alle drei Felder; die Ereignisse sind byte-gleich zu 0.20.0. Ein Leser von 0.20.0 kann Ketten
im Modus `auto` mit den neuen Feldern nicht lesen (`deny_unknown_fields`); neue Leser lesen
alte Ketten unverändert. `failure_class` schreibt der Ausfallpfad des Supervisors (0.22.0).

Ausfallpfad (contract 0.22.0, additiv): zwei neue Ketten-Ereignisse. `chain_wait` (`step`,
`attempt`, `backend`, `class`, `until` als RFC 3339 UTC) steht, wenn die Kette nach einem Ausfall
bis `until` wartet und dann denselben Eintrag noch einmal startet. `chain_step_reset` (`step`,
`attempt`, `files`) steht, wenn die Arbeitskopie eines gescheiterten ersten Umsetzers vor dem
neuen Versuch verworfen wurde. Ohne Ausfall entstehen beide nicht; Ketten ohne Ausfall bleiben
byte-gleich zu 0.21.0. Ein Leser von 0.21.0 kann Ketten mit den neuen Typen nicht lesen.

Bilder (contract 0.23.0, additiv): `tool_result` trägt bei Ergebnissen, aus denen der Gateway
(claude, codex) Bilder an das Modell durchgereicht hat, optional `images` (1 bis 20 Einträge):
`n` (Nummer im Lauf), `path` (relativ zum Datenordner, `bilder/<run_id>/<n>.<png|jpg|webp>`),
`sha256` der Datei, `size` in Bytes und `mime` (`image/png`, `image/jpeg`, `image/webp`). Nie die
Bilddaten (kein base64 im Ledger); die Datei liegt in der Ablage des Laufs (0600), Regeln und
Grenzen in `werkzeugkatalog-spec.md`, „Bilder in Werkzeugergebnissen“. Ohne Bild fehlt das Feld;
solche Ereignisse sind byte-gleich zu 0.22.0. Ein Leser von 0.22.0 kann `tool_result` mit `images`
nicht lesen (`deny_unknown_fields`); neue Leser lesen alte Läufe unverändert.

Freigaben je Aufruf (contract 0.16.0) stehen als `approval_requested`
(`approval_id`, `call_id`, `server`, `tool`, `input`) und `approval_decided`
(`approval_id`, `decision` allow|deny, `decided_by` terminal|cli|web|timeout|policy)
im Strom. Das erste wechselt in derselben Transaktion von `running` nach
`waiting_input`, das zweite zurück nach `running`.

## Verwaltung von Gesprächen (kein Ledger-Ereignis)

Umbenennen, Anheften, Lesemarker, Archiv, Papierkorb und Projektzuordnung stehen **nicht** im
Ereignisstrom, sondern in `gespraeche.v1.json` und `projects.v1.json` (`web.md`, Abschnitt
Verwaltung). Das Ledger bleibt append-only. Trigger sperren `DELETE` auf `ereignis`, `uebergang`
und `kopf`. „Endgültig löschen“ blendet das Gespräch aus und entfernt Rohablage (`roh/`), ungefilterte
Antworttexte (`roh-text/`), Bilder sowie nicht geteilte Sitzungsdateien und saubere, nicht geteilte
Arbeitskopien. Die [Web-Verwaltung](web.md) bereinigt zurückgebliebene Antworttexte älterer
Löschungen beim Frist-Durchgang. Ein späteres Ereignis `conversation_meta` wäre additiv (MINOR)
und bräuchte eine Migration der Dateien.

## Projektion

Die Projektion ist eine reine Funktion über den Ereignisstrom. Ein
`usage`-Ereignis steht für genau eine physische Anfrage und trägt bereits
Delta-Zähler:

- `provider` (Pflicht), `provider_request_id` (`Wert<String>`, einzeln),
  `raw` (Backend-Rohobjekt verbatim) und `models` wie bisher.
- Es gibt kein `scope` und keine kumulative Vorwert-Rechnung mehr. Der
  Adapter rechnet vor dem Ereignis in Deltas um.

`modell_served` ist nur dann bekannt, wenn genau ein nicht-`unknown`-Modell
gemeldet wurde. Bei mehreren Modellen wird nicht geraten; der Listenpreis
bleibt `unknown`.

## Deduplikation

`dedupe_key` ist `sha256` über die kanonische Form:

- bevorzugt `{provider, provider_request_id}`,
- sonst `{provider, run_id, session_id?, laufende_nummer, Zaehler}` mit `session_id` nur,
  wenn sie bekannt ist.

Die laufende Nummer beginnt je Lauf von vorn. Ohne Provider-ID bleiben deshalb zwei Anfragen
mit denselben Zählern und derselben Nummer in verschiedenen Läufen einer Sitzung getrennt.
Ein erneuter Import desselben Laufs zählt nur einmal. Bei bekannter Provider-ID erkennt der
Bericht dieselbe Anfrage auch über Laufgrenzen hinweg.

Die Deduplikation passiert im Bericht (`crates/ledger/src/bericht.rs`):

- Die erste Quelle gewinnt; die feste Ordnung ist `live` vor `import` vor
  allem anderen.
- Ein bereits gesehener `dedupe_key` wird verworfen und als
  `verworfen_duplikate` ausgewiesen.
- Nur nicht verworfene Requests fließen in Token- und Kostensummen ein.

## Kostenspalten

**Token-Semantik:** `tokens_reasoning` ist ein "davon"-Anteil von
`tokens_output` (Output enthält Reasoning/Thinking bereits; gilt für alle
Erzeuger: claude, codex, deepseek, kimi). Der Listenpreis ist
`output * output_preis + reasoning * (reasoning_preis - output_preis)`; bei
gleichen Preisen zählt Reasoning nicht zusätzlich und darf `unknown` sein.
Altereignisse von deepseek/kimi speichern `output_tokens` disjunkt (completion minus
reasoning); die Projektion nimmt dort `raw.completion_tokens` als Output, wenn
vorhanden und nicht kleiner als der gespeicherte Wert (kimi liefert dasselbe Feld).

| Feld | Bedeutung |
|---|---|
| `cost_reported_micro_usd` | Vom Backend/CLI gemeldeter Wert. |
| `cost_computed_micro_usd` | Listenpreis-Äquivalent aus der Preistabelle. Fenster: DeepSeek nach Zeit (peak/off_peak), Haiku 5.5 nach Promptlänge (siehe Preisfenster), sonst das einzige Fenster des Eintrags (`always`; anthropic, openai, kimi). Fehlender Preis/Eintrag: `unknown`, nie 0. |
| `cost_billed_micro_usd` | Nur bei einer echten Rechnung bekannt. |

**Preisfenster:** Ein Fenster der Preistabelle (`windows`) wird nach Zeit
(DeepSeek), nach Promptlänge oder gar nicht gewählt (genau ein Fenster).
Promptlängen-Fenster tragen das optionale Feld `prompt_tokens_over`: Das Fenster
gilt, wenn die Promptlänge *größer* als dieser Wert ist, sonst gilt das einzige
Basisfenster ohne das Feld (der Eintrag braucht genau eines; `laden` weist
Einträge mit fehlendem oder doppeltem Basisfenster und doppelten Schwellen ab).
Promptlängen-Stufen sind nur bei Anbietern ohne Zeitwahl erlaubt: Bei `deepseek`
(Zeitfenster peak/off_peak) und `kimi` (Fenster `always`) lehnt `laden` jeden
Eintrag mit `prompt_tokens_over` ab, in der eingebetteten Tabelle wie in einer
Konfig-Überschreibung (`prices.v3.json`), mit einer Meldung ohne Dateiinhalt.
Ebenso lehnt `laden` ab, was die Wahl still mehrdeutig machte: ein
provider/model-Paar, das mehrfach in der Tabelle steht (es gälte nur der erste
Eintrag, die Stufen eines späteren griffen nie), und einen Fensternamen, der in
einem Eintrag mehrfach vorkommt (es gälte nur das erste Fenster), und jedes
Fenster, das die Wahl nie erreicht: bei `deepseek` andere Namen als `peak` und
`off_peak`, bei `kimi` andere als `always`, bei allen übrigen Anbietern ohne
Promptlängen-Stufen mehr als ein Fenster (die Kosten blieben sonst `unknown`). Die
Fensterwahl ist damit eindeutig: erst Zeit, sonst Promptlänge, sonst das einzige
Fenster; eine kombinierte Wahl nach Zeit und Länge gibt es bewusst nicht. Ebenso
abgelehnt wird eine Schwelle von `u64::MAX`, weil sie nie greifen würde.
Bisher nutzt nur `claude-haiku-5-5` das Feld (`up_to_100k` bis einschließlich
100.000 Tokens, `over_100k` darüber; Quelle Pricing-Seite der Claude-Doku, Abruf
2026-11-14). Die Promptlänge eines Requests ist die Summe aus `tokens_input_uncached`,
`tokens_cache_read` und `tokens_cache_write` (nach der Definition der
Preisseite: alle Eingabetokens einschließlich Cache-Read und Cache-Write; Output
zählt nicht). Jeder Request wird einzeln bepreist, auch bei teilweisem
Cache-Treffer. Fehlt eine der drei Zahlen (auch bei Altdaten), ist das Fenster
unbekannt und `cost_computed_micro_usd` ist `unknown`, nie geraten.
Berichte aus aggregierten Tokens ohne Request-Auflösung (externer Import,
`docs/kontingente-spec.md`) kennen die Promptlänge nicht und lassen solche
Einträge `unknown`. Maßgeblich ist das Feld `prompt_tokens_over`, nicht der
Fenstername: Hat irgendein Fenster eines Eintrags diese Schwelle, bleibt der
Eintrag dort `unknown`, auch in einer Konfig-Überschreibung mit frei benanntem
Basisfenster.

`cost_basis` und `cost_status`:

- `actual_bill`/`billed` nur, wenn zu einer `provider_request_id` ein
  Rechnungswert in den Projektionseingaben existiert (Import-Pfad).
- CLI-gemeldete Kosten sind `estimate`/`estimated`; `cost_billed_micro_usd`
  bleibt dann `unknown`.
- Listenpreis greift nur bei genau einem bekannten Modell und passendem
  Anbieter. Überlauf oder fehlender Preis ergeben `unknown`, nie einen
  gesättigten Wert.

`quota_window_id` ist:

- `null` für `api_metered` und `local`,
- `"unknown"` für ein Abo ohne bekanntes Fenster,
- eine Fenster-ID, wenn das Fenster als Projektionseingabe bekannt ist.

## Abbildung `run_finished -> Lauf-Zustand`

| Status | Lauf-Zustand | Begründung |
|---|---|---|
| `completed` | `succeeded` | Normaler Abschluss. |
| `error` | `failed` | Vom Backend/Prozess gemeldeter Fehler. |
| `rate_limited` | `failed` | Nicht erledigt, braucht einen neuen Versuch. Abgebrochen hat niemand. |
| `killed` | `cancelled` | Abbruch durch den Bediener (`kalnor kill`, Signal an den Supervisor). Erzwungenes Ende aus anderen Gründen ist `timeout` oder `crashed`. |
| `timeout` | `failed` | Zeitüberschreitung ist ein Fehlschlag. |
| `orphaned` | `unknown` | Kein beobachteter Endstatus; muss aufgelöst werden. |
| `crashed` | `failed` | Absturz des Prozesses. |
| `unknown` | `unknown` | Kein beobachteter Endstatus; muss aufgelöst werden. |

`unknown` ist nicht terminal. `recover` schreibt für verwaiste Läufe
(`starting`, `running`, `waiting_input`) genau ein `run_finished` vom Status
`orphaned` und den `unknown`-Übergang atomar. Ein nie gestarteter Lauf
(`queued`) wird mit Grund nach `cancelled` überführt. Lebenszyklus-
Entscheidungen werden als `run_resolved`-Ereignis mit `state` und
nicht-leerem `reason` geschrieben, nicht als `unknown`: `recover` aus
`queued` setzt `state: "cancelled"`, `aufloesen` aus `unknown` setzt den
Zielzustand aus den `resolution_states`. Läufe in `unknown` oder einem
terminalen Zustand bleiben unverändert.
