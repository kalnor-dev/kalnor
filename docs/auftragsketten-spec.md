# Auftragsketten

Spezifikation für mehrstufige Auftragsketten (Orchestrator, Abnahmekette,
Datenmodell und Verträge `schemas/plan_ticket`, `schemas/review`).
Ergänzt `docs/architektur.md`.

## Ziel

Ein Auftrag läuft in festen Schritten durch mehrere Modelle:

1. **Planen**: ein Modell zerlegt den Auftrag in ein PlanTicket (Tickets
   mit prüfbaren Kriterien und erlaubten Schreibpfaden). Nur Lesen.
2. **Umsetzen**: ein Modell setzt alle Tickets in einem Lauf in der
   Ketten-Arbeitskopie um.
3. **Prüfen**: der Host führt die Prüfbefehle aus, die vor dem ersten
   Modelllauf aus dem Projekt geladen wurden.
4. **Review**: ein anderes Modell beurteilt jedes Kriterium.
5. **Nachbessern**: bei Mängeln höchstens **ein** Reparaturlauf, danach
   erneut Prüfen und Review.

Am Ende steht **„bereit zur Übernahme“**, nie „fertig“. Der Mensch sieht
Plan, Änderungen, Prüfergebnis und Review und übernimmt oder verwirft.

## Bewusst nicht in R21

- Candidate-Commit, Receipt, Delivery-Branch, Integration (R22).
- Router, automatische Eskalation, Reviewer-Pool, parallele Tickets,
  ein Umsetzungslauf je Ticket.
- Automatische Fortsetzung nach Absturz: Recovery räumt auf und meldet,
  setzt nie fort.
- Neue Planungsphase während der Reparatur.
- MCP und Skills in Schrittläufen (MCP aus, Skills `none`).
- `codex` mit Zugriff `exec` in Ketten (Befehlsnetz, siehe
  `zugriff.rs`; die Trifecta-Deklaration von `run` bildet das nicht ab).

## Begriffe

- **Kette**: eigener Lauf mit Backend `chain` (Ketten-Supervisor), eigene
  `run_id`, Ereignisse mit Hash-Kette, sichtbar in Status und Laufliste.
- **Schrittlauf**: ein `kalnor run`-Kindprozess für Planen, Umsetzen,
  Reparieren oder Review, je mit **frischer Session** (keine
  Wiederaufnahme, kein `--follows`). `task_submitted.parent_run_id` =
  `run_id` der Kette bedeutet Mitgliedschaft; die Reihenfolge steht in den
  Ketten-Ereignissen.
- **Arbeitskopie-ID** (`workcopy_id`): neue, von Backend-Session und
  Ketten-ID unabhängige ID `wc_` plus 32 Hex. Ketten-Arbeitskopien
  werden nie auf eine Backend-Session umbenannt. `run_started` bekommt
  das optionale Feld `workcopy_id`; `changes`, `apply`, `discard`,
  Vorschau und Ergebnisse lösen zentral auf: zuerst `workcopy_id`, sonst
  wie bisher `session_id`. Beide Projektionspfade (Hülle für claude/codex,
  Provider-Adapter) nehmen die ID entgegen.

## Schrittberechtigung (statt `--workcopy`)

Eine Kommandozeilenoption allein ist keine Berechtigung.

- **Vertrauensgrenze**: geschützt wird gegen die Modelle in ihren
  Sandboxen (sie sehen weder `KALNOR_DATA` noch geerbte Deskriptoren des
  Supervisors). Andere Prozesse derselben UID außerhalb einer Sandbox
  gelten als vertrauenswürdig; sie könnten das Datenverzeichnis ohnehin
  lesen und schreiben. Rechte 0600 schützen nicht gegen sie.
- **Freigabe**: vor dem Start schreibt der Supervisor
  `chains/<chain_run_id>/steps/<step_run_id>.grant` (atomar, 0600) mit
  `{chain_run_id, step_run_id, role, workcopy_id, basis, access, class,
  backend, model, effort, lease_epoch, nonce}`. Dem Schrittlauf übergibt er nur
  die Nonce über einen geerbten Pipe-Deskriptor (`--step-grant-fd N`,
  versteckt).
- **Einlösen**: der Schrittlauf liest die Nonce, schließt den Deskriptor
  sofort (vorher `CLOEXEC` gesetzt; nie an Backend, Hülle oder Prüfcode
  weitergegeben), und benennt die Freigabe atomar per `rename` in
  `<step_run_id>.claimed` um (genau ein Gewinner). Dann vergleicht er
  **alle** Felder mit seinen eigenen Startparametern und die Nonce mit
  dem Deskriptor-Wert. Abgelehnt wird bei: fehlender oder bereits
  eingelöster Freigabe, Abweichung eines Feldes, gesetztem
  `cancel_requested`, totem Owner (PID plus Startzeit) oder veralteter
  `lease_epoch`.
- Rolle, Zugriff, Klasse, Backend und Modell der Freigabe sind bindend.
  Nonce und Freigabe stehen weder im Prompt noch im Ledger (nur
  `grant_sha256`).
- Ohne eingelöste Freigabe kann kein Lauf eine Ketten-Arbeitskopie öffnen.

## Sperren

Zwei getrennte Zuständigkeiten:

1. **Kettenreservierung je Arbeitsordner**, persistent:
   `chains/locks/<sha256(kanonischer Ordner)>.json` mit
   `{chain_run_id, owner_pid, owner_start, lease_epoch}`. Angelegt unter
   einer flock-Sperre auf `<…>.lock`; **jeder** Einstieg (`chain run`,
   `apply`, `discard`, Läufe mit `write`/`exec` auf diesen Ordner)
   nimmt kurz dieselbe flock-Sperre und lehnt ab, solange die
   Reservierungsdatei existiert, auch wenn ihr Owner tot ist. Entfernt
   wird sie nur nach bestätigtem Aufräumen: vom Supervisor am Ende oder
   von `recover`, jeweils unter der flock-Sperre. `recover` ist
   wiederholbar; schlägt das Aufräumen fehl (cgroup nicht leer, Mount
   nicht weg), bleibt die Reservierung stehen und `recover` meldet das.
2. **Arbeitskopiesperre** wie bisher je aktivem Mount: nimmt der
   Schrittlauf bzw. die Prüfung, nicht der Supervisor. Der nächste Schritt
   beginnt erst, wenn Prozess, Lauf-cgroup und Mount des vorigen
   nachweislich weg sind (cgroup leer, Sperre frei).

## Prüfdefinition und Prüfen

- Geladen **einmal beim Kettenstart aus dem echten Ordner, vor jedem
  Modelllauf**: `--check-json '["cargo","test","--offline"]'`
  (wiederholbar) oder `.kalnor/checks.json`
  (`{"version":1,"checks":[{"label":"Tests","argv":["cargo","test","--offline"]}]}`).
  Validiert (argv 1..32 Einträge, je ≤ 4 KiB, keine NUL), gehasht
  (`check_set_sha256` in `chain_started`). Änderungen am Projekt wirken
  erst in einer neuen Kette; Änderungen des Umsetzers an
  `.kalnor/checks.json` sind ein Pfadverstoß (immer verboten).
- Ausführung über einen **direkten argv-Executor** (keine Shell) in einer
  eigenen Prüf-Sandbox: Overlay der Ketten-Arbeitskopie nur lesend, ein
  separates beschreibbares Build-Verzeichnis (`CARGO_TARGET_DIR`,
  `TMPDIR` dorthin), kein Netz, keine Zugangsdaten, keine
  Backend-Sitzungsablagen, feste Grenzen (Zeit 600 s, Speicher und
  Prozesszahl über die Lauf-cgroup).
- Ergebnis strukturiert: `exit_code` oder `signal`, `timed_out`,
  `output_sha256` über den **vollständigen** Ausgabestrom,
  gespeicherter Ausschnitt (≤ 1 MiB) mit Kennzeichen `truncated`. Der
  Ausschnitt liegt als Ergebnisdatei der Kette vor.
- Prüfcode ist Projektcode und bleibt fremd; die Sandbox ist die Grenze,
  nicht das argv-Format.

## Stand-Identität

- **Basis-Baum-Hash** (`base_tree_sha256`): Hash über den gesamten
  Arbeitsordner (Pfad, Typ, Rechte, Inhalts-Hash aller Dateien, sortiert),
  ohne `.git/` und ohne die Pfade, die die Arbeitskopie als ignoriert
  führt. Berechnet beim Kettenstart vor jedem Modelllauf, vor dem
  Prüfen, nach dem Review und bei `chain_ready`. Jede Abweichung →
  Ende `error`, Grund `base_changed`. Grenze: Ordner über 2 GiB oder
  200.000 Dateien (ohne Ignoriertes) → Startfehler mit Hinweis.
- **Kandidaten-Hash** (`candidate_sha256`): `base_tree_sha256` plus
  Hash der Änderungsliste der Arbeitskopie (Pfad, Art, Typ, Rechte,
  Inhalts-Hash, sortiert). Prüfung, Review und Ready müssen denselben
  Kandidaten-Hash haben, sonst Ende `error`.
- **Ignorierte Änderungen**: Vor dem Prüfen entfernt der Host alle
  ignorierten Einträge aus der Arbeitskopie (sie würden beim Übernehmen
  ohnehin nicht übernommen) und listet sie im Ereignis. So kann kein
  Prüfergebnis auf Dateien beruhen, die später fehlen. Build-Ausgaben
  der Prüfung landen im separaten Build-Verzeichnis, nicht in der
  Arbeitskopie.
- Die vorhandene Standprüfung beim Übernehmen bleibt zusätzlich.

## Pfadregel

- Erlaubt ist die Vereinigung der `write_paths` aller Tickets
  (Präfix auf Pfadsegmentgrenze); gilt für Umsetzen und Reparatur gleich.
- Geprüft wird nach jedem Schrittlauf der Unterschied **gegenüber dem
  Stand vor diesem Schritt**, inklusive Löschungen und aller betroffenen
  Nachfahren gelöschter oder ersetzter Ordner. Unvollständige
  Ermittlung → Abbruch.
- Abgelehnt im Plan: leere Pfade, `.`, `..`, absolute Pfade,
  Backslash, NUL, `.git` als beliebiger Pfadbestandteil,
  `.kalnor/` als Präfix. Symlinks und Sonderdateien lehnt die
  Arbeitskopie bereits ab (`aenderungen.rs`).
- Das ist eine Regel für den resultierenden Kandidaten, keine
  Schreibsperre während des Laufs; der Kandidat wird bei Verstoß nicht
  geprüft und nicht reviewt.

## Planen

- Prompt: Auftrag plus eingebettete Planer-Anweisung (Englisch): genau ein
  JSON-Objekt nach `plan_ticket`, 1..6 Tickets.
- Kriterien: so wenige wie nötig, um den Auftrag vollständig abzudecken, eines je
  überprüfbarer Eigenschaft. Jedes beschreibt ein beobachtbares Ergebnis **dieses**
  Auftrags (neues oder geändertes Verhalten oder Inhalt; bei einem ausdrücklich beauftragten
  Nachweis, ohne etwas zu ändern, die nachzuweisende Eigenschaft); keine pauschalen Kriterien,
  die nur „bleibt unverändert“ oder „Tests/Build/Prüfbefehle grün“ sagen (die Prüfbefehle
  führt der Host selbst aus, eine rote Prüfung verhindert `pass` immer). Verlangt der Auftrag
  den Erhalt ausdrücklich (etwa Refactoring bei gleichbleibender öffentlicher API), steht genau
  diese Anforderung als Kriterium im Plan, sonst fehlte sie dem Plan. Die Grenzen (1..6 Tickets,
  1..8 Kriterien je Ticket) und die Regel „der Plan deckt den GANZEN Auftrag ab“ bleiben;
  der Validator prüft den Inhalt der Kriterien nicht (siehe R23-Entscheidungen unten).
- Nachweise: je Kriterium genau ein Eintrag in `evidence_requirements`, jeder mit `kind`
  **und** `source_paths` (Liste, leer wenn keine Datei passt); der Regeltext nennt beides.
- Host liest das letzte JSON-Objekt, prüft Vertrag plus Host-Regeln alles
  oder nichts: Zyklen in `abhaengig_von`, Pfadregeln, Grenzen;
  **nicht unterstützt und abgelehnt**: `existing_work_item_id` ≠ null,
  Evidenzart `external`.
- Ungültig → genau ein neuer Planer-Schrittlauf mit frischer Session, der
  Auftrag und Fehlermeldung als Kontext bekommt; dann
  `chain_plan_rejected` und Ende `error`.

## Umsetzen und Reparieren

- Ein Umsetzer-Schrittlauf für alle Tickets in Abhängigkeitsfolge;
  Prompt: Tickets als Daten (abgegrenzt), erlaubte Pfade. Zugriff
  `write` (Standard) oder `exec`.
- Reparatur: ein Schrittlauf derselben Rolle mit den nicht erfüllten
  Kriterien, Befunden und Hostbefunden als Daten. Gleiche Rechte, gleiche
  Pfade.

## Review

- Neuer Vertrag `schemas/chain_review.schema.json` (Version 1). Der
  **Host** setzt Identität und Herkunft: `chain_run_id`, `round`,
  `plan_sha256`, `candidate_sha256`, `check_results` (Referenzen),
  tatsächliche Rollen (Backend, Modell, Profil aus der Schrittfreigabe
  von Umsetzer und Reviewer), `prev_review_sha256`.
- Das **Modell** liefert nur `criteria`: je Ticket-ID und
  Kriteriumsindex genau ein Urteil (`satisfied`, `unsatisfied`,
  `uncertain`) mit Begründung, plus `findings`. Der Host prüft exakte und
  vollständige Abdeckung aller Plan-Kriterien (keine fehlenden, keine
  doppelten, keine fremden) und dass das Modell den Originalauftrag
  gegen den Plan bewertet (Pflichtfeld `plan_covers_request`).
- Unabhängigkeit: Reviewer-Backend und -Modell ≠ Umsetzer (aus den
  Freigaben, nicht aus dem JSON). In Klasse `local` ist das Reviewer-
  Modell Pflichtangabe.
- Ungültig → ein neuer Reviewer-Schrittlauf; dann Ende `error`, Urteil
  `unreviewed`.
- **Hostbefunde gewinnen**: rote Prüfung, Pfadverstoß, Basisänderung oder
  Stand-Abweichung lassen sich durch ein Modell-`pass` nicht aufheben.
  `pass` der Kette verlangt: `plan_covers_request == true`, alle
  Kriterien `satisfied`, keine Befunde, alle Prüfungen grün. Ohne
  Prüfbefehle heißt das Urteil `pass_unchecked` und wird so angezeigt.
- Regressionen (bestehendes Verhalten oder Inhalt, den der Auftrag nicht ändern sollte, den
  der Kandidat aber zerstört hat, auch in den genannten geänderten Pfaden) meldet der Reviewer als
  `findings`; dafür gibt es in der Regel keine Plan-Kriterien („bleibt erhalten“ entfällt),
  jeder Befund verhindert `pass`. Der Reviewer sieht die Arbeitskopie (nur den Kandidaten), die
  geänderten Pfade und einen **vom Host erzeugten Diff** des Kandidaten gegen den Ausgangsstand
  (das ursprüngliche Projekt) für diese Pfade (Block `DIFF`): geänderte, neue und gelöschte
  Dateien mit Minus- und Pluszeilen, Rechteänderungen in der Kopfzeile. Der Diff ist der
  einzige Ort, an dem der ursprüngliche Inhalt sichtbar ist.
  - **Gleicher Stand:** Der Diff entsteht im Prüfschritt unmittelbar nach der Bestätigung des
    `candidate_sha256` (unter der gehaltenen gemeinsamen Sperre der Arbeitskopie) und gehört zu
    genau dem Kandidaten, den die Prüfung sah. Der zweite Review-Versuch bekommt denselben
    Diff (bei knappem Byte-Budget bleibt ihm wegen des angehängten Fehlers unter Umständen
    weniger Platz), das Review nach einer Reparatur den Diff des neuen Kandidaten. Reparatur-
    und Planer-Prompt enthalten keinen Diff.
  - **Quelle und Form:** `Arbeitskopie::datei_diff` je Pfad (kein zweiter Diff-Algorithmus),
    geformt in `kette/diffblock.rs`. Je Pfad eine Kopfzeile `=== "pfad" (new|changed|deleted[,
    permissions alt>neu])` und darunter die Hunks (`@@ -a,n +b,m @@`, Zeilen mit ` `, `-`, `+`).
    Binärdateien und Nicht-UTF-8-Inhalt, auch gültiger Text mit NUL-Bytes (wie bei git binär,
    sonst bräche das Prozessargument des Anbieters), zu große Dateien (über 4 MiB oder über 262.144 Zeilen je Seite),
    Symlinks, Sonderdateien und Ordner erscheinen nur als Vermerk mit Art (und
    Kandidatengröße, wo bekannt), nie mit Inhalt. Reihenfolge der Anzeige: nach Pfad.
    `datei_diff` liest die Basisseite einer geänderten oder gelöschten Datei nur, wenn der
    Basis-Baum-Hash den Pfad samt Vorfahren nicht ausschließt (derselbe Test wie bei
    `basis_datei_diff`), auch wenn der Kandidatenstand die Datei nicht ignoriert (z.B. eine
    ohne Manifest in einem opaken `rust` neu geschriebene `rust/target/cache.txt`):
    es gibt dann einen Fehler, im Block den Vermerk „diff could not be created“, nie den alten
    Inhalt.
    Eine neue Datei (Art `new`) hat keine Basisseite: sie wird nie aus der Basis gelesen, auch
    nicht, wenn dort nach der Ermittlung (z.B. durch einen parallelen Build) dieselbe Datei
    entstanden ist; die alte Seite ist dann leer.
  - **Gelöschte und ersetzte Ordner:** Der Kandidatenstand führt die Dateien eines gelöschten
    oder durch eine Datei ersetzten Ordners der Basis nicht einzeln (nur die Dateizahl,
    `files`). `diffblock::sammeln` löst solche Einträge deshalb **vor** der Auswahl in die
    einzelnen Dateien des Ausgangsstands auf (`Arbeitskopie::basis_dateien`: nur lesend,
    deskriptorbasiert, ohne Symlinks zu folgen, ohne `.git`, nach Pfad in Ordnerreihenfolge,
    mit den Besuchs- und Tiefengrenzen der Änderungsermittlung). **Ignorierte Pfade** (dieselben
    Regeln wie beim Basis-Baum-Hash: Git-Ignorierregeln im Arbeitsbaum, sonst die feste Liste
    bekannter Cache-Ordner) werden nicht aufgelistet und nicht betreten, ihre Dateien nur
    gezählt: Name und Inhalt kommen nie in den Prompt (ihr Inhalt wäre auch nicht an den
    `candidate_sha256` gebunden) und sie verbrauchen keinen der 40 Plätze. Die Prüfung gilt
    **vor** jeder Aufzählung und jedem Lesen auch für den Startpfad und alle seine Vorfahren
    (`basis_dateien` und `basis_datei_diff`): ist einer davon ignoriert, wird nichts gelesen,
    der Teilbaum erscheint nur als Zählung. Der Ignorierstatus eines **gelöschten** Pfads
    folgt ohne Git den Regeln der Basis (`target` zählt, wenn die `Cargo.toml` in der Basis
    liegt), nicht dem Kandidatenstand: ein ohne Manifest neu angelegter, opaker Elternordner
    macht `rust/target` also nicht zu einem sichtbaren Eintrag. Dateien aus
    `node_modules` verdrängen also nie die Quelldateien. Jede übrige Datei bekommt einen eigenen
    Eintrag `=== "ordner/datei" (deleted)` mit ihrem bisherigen Inhalt als Minuszeilen
    (`Arbeitskopie::basis_datei_diff`: derselbe Diff gegen leer, kein zweiter Algorithmus);
    Binär-, zu große, NUL-haltige, Sonder-, Symlink- und Nicht-UTF-8-Namen-Dateien stehen nur
    als Vermerk, Symlinks werden nie verfolgt. Es werden insgesamt höchstens 40 Dateien
    aufgezählt (mehr bekäme ohnehin keinen Eintrag). Stehen **alle** Dateien eines gelöschten
    Ordners einzeln im Block und ist nichts ignoriert, entfällt sein Eintrag (er zählt nicht
    gegen die 40 Pfade). Ob das so ist, entscheidet erst `diff_block` nach der endgültigen
    Byte-Auswahl: `sammeln` behält den Ordner-Eintrag in den Daten, und fallen Dateien dem
    Byte-Budget zum Opfer, erscheint der Vermerk trotzdem. Sonst bleibt er als Vermerk mit der Dateizahl, der Zahl der gezeigten
    und der nicht gezeigten Dateien (`directory with N files; K of them have their own entries
    in this block (kind deleted), the contents of the other M files are not shown (their names
    appear at most in the final note of this block)`, bei ignorierten Dateien zusätzlich `;
    ignored files (by the project's ignore rules, never shown): I`; sind alle Dateien
    ignoriert, steht das als Vermerk). Die Zahl K im Vermerk wird **nach** der endgültigen
    Byte-Auswahl in `diff_block` berechnet (Dateieinträge, die dem Budget zum Opfer fallen,
    stehen im Schlussvermerk und zählen nicht als gezeigt). Ein leerer oder nicht aufzählbarer
    Ordner (Fehler dann mit Fehlertext) behält den Vermerk mit der Dateizahl. Der
    Eintrag der ersetzenden Datei bleibt immer (`a directory with N files was replaced by this
    file; ...`, mit Kandidatengröße) und zeigt nie einen Diff gegen ein „leeres Original“.
    Dateien, die wegen der 40 Pfade oder des Byte-Budgets keinen Eintrag bekommen, stehen
    namentlich im Schlussvermerk. Namen stehen auch hier nur quotiert und maskiert; Vermerke
    nur in Zeilen mit `[`.
  - **Auswahl bei vielen Pfaden:** Höchstens 40 Pfade bekommen einen Eintrag, ausgewählt nach
    Art (zuerst `deleted`, auch die aufgelösten Dateien und Ordner-Vermerke, dann `changed`,
    dann `new`, je nach Pfad; ein sehr großer gelöschter Ordner kann damit alle 40 Einträge
    belegen, die übrigen Pfade stehen dann namentlich im Schlussvermerk): neue Dateien stehen
    vollständig in der Arbeitskopie, entfernte oder geänderte Inhalte nur hier und dürfen nicht
    hinter neuen Dateien zurückfallen.
  - **Grenzen ohne stilles Abschneiden:** Inhalt je Datei höchstens 8.000 Bytes, Diff-Zeile
    höchstens 400 Zeichen, der Block höchstens 30.000 Bytes **und** höchstens der Rest des
    Byte-Budgets des ganzen Prompts (siehe unten). Bytes statt Zeichen, weil Codex und Claude den
    Prompt als ein einziges Argument bekommen (Linux: höchstens 128 KiB je Argument; sonst
    scheitert der Start mit E2BIG). Die Dateibudgets werden fair verteilt (kleine Diffs ganz,
    große teilen den Rest), eine große Datei verdrängt keine andere. Jede Kürzung steht mit Pfad
    und Zeilenzahl im Block (`[diff truncated: N of M lines not shown ...]`). Wird eine einzelne
    Zeile über 400 Zeichen gekürzt, bleibt die Inhaltszeile reiner Inhalt (nur ` `, `-` oder `+`
    und Text); die Kürzung steht in einer eigenen Vermerkzeile direkt danach (`[note: the previous
    line is truncated, N more characters are not shown]`), die mit `[` beginnt und damit als
    Host-Vermerk gilt (der Prompt erklärt nur Zeilen mit `[` zu Vermerken). Zeile und Vermerk
    werden nur gemeinsam gezeigt oder ausgelassen. Pfade ohne eigenen
    Eintrag (über dem Pfadlimit oder wegen knappen Platzes, dann zuerst `new`, zuletzt
    `deleted`) stehen namentlich im Schlussvermerk. Der Prompt sagt dem Reviewer, dass er den
    Kandidaten solcher Pfade selbst in der Arbeitskopie ansehen muss und ihren ursprünglichen
    Inhalt nicht sieht.
  - **Byte-Budget des Reviewer-Prompts:** Der ganze Prompt (Anweisung, Marker, alle Blöcke,
    Wiederholungsfehler) hat höchstens 120.000 Bytes (`REVIEWER_PROMPT_MAX`, Reserve unter den
    131.072 Bytes des Arguments). Auftrag, Plan, Prüfausgaben und Wiederholungsfehler sind
    weiter auf Zeichen gekürzt; würden sie mit Mehrbyte-Zeichen die Grenze sprengen, teilen sie
    sich den Platz fair (Kürzung in Bytes mit Vermerk `[... truncated, N more bytes ...]`). Dem
    Diff bleiben dabei mindestens 12.000 Bytes, sonst der Rest bis 30.000. NUL-Bytes in
    Datenblöcken werden durch U+FFFD ersetzt (3 statt 1 Byte), eine im Inhalt vorkommende Marke
    durch `[marker removed]` (`abgegrenzt`). Die Budgetverteilung rechnet mit den Längen **nach**
    dieser Bereinigung (Auftrag, Plan, Prüfausgaben, Pfadliste, Fehler werden vor der Verteilung
    bereinigt; die Rohlänge könnte sonst im Budget liegen und der fertige Prompt es sprengen);
    auch der Diff wird nach dem Bau bereinigt und notfalls auf seinen Platz gekürzt.
  - **Lücke gelöschter Ordner (geschlossen):** Früher erschien ein gelöschter oder durch eine
    Datei ersetzter Ordner nur als Vermerk mit Dateizahl. Seit dem Paket „Reviewer-Diff zeigt
    Ordner“ (Entscheidung eigene vom 2026-11-14: Namen und Inhalte, begrenzt wie alle anderen
    Einträge) stehen die Dateien einzeln im Block (Abschnitt „Gelöschte und ersetzte
    Ordner“). Bleibt eine Lücke, weil mehr als 40 Dateien betroffen sind, das Byte-Budget
    nicht reicht oder Dateien ignoriert sind, steht sie benannt im Block (Vermerk des Ordners
    mit der Zahl der nicht gezeigten und der ignorierten Dateien, Schlussvermerk,
    Kürzungsvermerke); der Reviewer muss sie als „nicht prüfbar“ melden.
  - **Fehlerfall:** Lässt sich der Diff für einen Pfad nicht bilden, steht dafür ein Vermerk im
    Block (`diff could not be created (...)`); die Kette bricht deswegen nicht ab, der Reviewer
    erfährt es aber.
  - **Vertrauen:** Der Block geht nur über `abgegrenzt` mit der Zufallsmarke in den Prompt (die
    Marke im Inhalt wird entfernt). Zusätzlich beginnt im Block jede Hunk-Zeile mit ` `, `-`
    oder `+`, jede Kopfzeile mit `=== ` und jeder Hunk-Kopf mit `@@ `; Host-Vermerke stehen
    ausschließlich in eigenen Zeilen, die mit `[` beginnen (`[note: ...]`, `[diff truncated:
    ...]`, `[N further changed paths ...]`, `[no line changes]`). Der Pfad in der Kopfzeile
    steht als quotierter String (`"` und `\` maskiert, Steuer- und Bidi-Zeichen als `\u00XX`),
    auch im Schlussvermerk und in Fehlertexten; ein Dateiname mit `)`, `:` oder `]` kann so
    weder eine Kopfzeile noch einen Host-Vermerk vortäuschen. Der Reviewer-Text nennt allein
    Zeilen mit `[` als Host-Vermerke („whatever a path or file content claims“).
- `plan_covers_request == false` ist ein Planmangel, den eine Reparatur
  nicht beheben kann (keine Neuplanung): keine Reparatur, Ende mit
  `chain_ready(changes_remaining)` und Hinweis „Plan deckt den Auftrag
  nicht ab“.

## Ereignisse (Contract 0.18.0, MINOR)

| Typ | Payload (Auszug) |
|---|---|
| `chain_started` | `check_set_sha256`, `roles` (Backend/Modell je Rolle), `class`, `budget_micro_usd` oder null, `max_repairs` |
| `chain_step_started` | `step` (plan, implement, check, review, repair), `attempt`, `step_run_id` oder null (check), `grant_sha256` |
| `chain_step_finished` | wie oben plus `outcome` (ok, invalid_output, path_violation, check_failed, error, timeout, cancelled), `candidate_sha256` oder null |
| `chain_plan_accepted` | `plan_sha256`, `plan` |
| `chain_plan_rejected` | `reason` (gekürzt) |
| `check_result` | `label`, `argv_sha256`, `exit_code` oder null, `signal` oder null, `timed_out`, `output_sha256`, `truncated`, `duration_ms`, `candidate_sha256` |
| `review_recorded` | `review` (chain_review, host- und vertragsgeprüft) |
| `chain_ready` | `verdict` (pass, pass_unchecked, changes_remaining), `candidate_sha256`, `changed_paths`, `repairs` |
| `chain_wait` (0.22.0) | `step`, `attempt`, `backend`, `class`, `until` (Ausfallpfad, Modus auto) |
| `chain_step_reset` (0.22.0) | `step`, `attempt`, `files` (Ausfallpfad, Modus auto) |

`run_finished.status` der Kette nach dem vorhandenen Vertrag:
`completed` nach `chain_ready` (auch mit `changes_remaining`: die
Arbeitskopie ist ansehbar, das Urteil steht in `chain_ready`), `error`
bei Plan- oder Reviewfehlern, Pfadverstoß, Stand- oder Basisabweichung,
`timeout`, `killed` bei Abbruch, `orphaned` nach Recovery.

## Übergänge

Unterschieden wird zwischen **roter Prüfung** (Prüfbefehl lief, Exit ≠ 0
oder Timeout des Befehls: fachlicher Befund) und **Prüf-
Infrastrukturfehler** (Sandbox oder Befehl ließ sich nicht starten,
Aufräumen fehlgeschlagen: technischer Fehler).

| Zustand | Ergebnis | Weiter | Endstatus |
|---|---|---|---|
| plan | ok | implement | – |
| plan | invalid_output, 1. Versuch | plan, 2. Versuch | – |
| plan | invalid_output 2. Versuch, error, timeout des Schritts | Ende | `error` |
| implement/repair | ok | check, ohne Prüfbefehle review | – |
| implement/repair | path_violation | Ende | `error` |
| implement/repair | error, timeout des Schritts | Ende | `error` |
| check | alle grün oder rot | review (rote Prüfung als Hostbefund) | – |
| check | Infrastrukturfehler | Ende | `error` |
| review | invalid_output, 1. Versuch | review, 2. Versuch | – |
| review | invalid_output 2. Versuch, error, timeout des Schritts | Ende, Urteil unreviewed | `error` |
| review | pass und keine Hostbefunde | ready (pass / pass_unchecked) | `completed` |
| review | Mängel, Reparatur offen, Plan deckt Auftrag ab | repair | – |
| review | Mängel, keine Reparatur mehr oder Plan unvollständig | ready (changes_remaining) | `completed` |
| plan/implement/repair/review (nur `--route auto` mit `failover`) | error mit Fehlerklasse | Ausfallpfad: Ende, Warten und derselbe Eintrag, oder Ausweichen auf einen Ersatz (Router-Spec, „Umsetzung P8“) | – oder `error` |
| jeder | Kettenzeit erschöpft | Schritt abbrechen, Ende | `timeout` |
| jeder | Budget erschöpft oder unbekannte Kosten bei gesetztem Budget | Schritt abbrechen, Ende | `timeout` |
| jeder | `max-steps` erreicht vor einem nötigen Schritt | Ende | `timeout` |
| jeder | Abbruch | Schritt abbrechen, Ende | `killed` |
| Warten (Ausfallpfad) | Abbruch | sofort Ende | `killed` |
| jeder | Aufräumen nach einem Schritt fehlgeschlagen | Ende, Reservierung bleibt | `error` |

Im Modus `auto` mit Abschnitt `failover` (eingebettet seit P8) endet ein Schrittlauf mit
strukturierter Fehlerursache nicht mehr zwingend die Kette; die Zeile „error mit Fehlerklasse“
verweist auf den Ablauf in der Router-Spec. Im Modus `fixed` und ohne `failover` gilt die
Tabelle unverändert.

`timeout` trägt im Detail den Grund (`chain_time`, `budget`,
`unknown_cost`, `max_steps`). Die Reservierung wird bei jedem Ende nur
nach bestätigtem Aufräumen freigegeben, sonst bleibt sie bis zu einem
erfolgreichen `recover`.

## Abbruch, Absturz, Recovery

- **Abbruch**: setzt zuerst atomar `cancel_requested` (Datei unter
  `chains/<id>/`), damit kein neuer Schritt startet; beendet dann den
  laufenden Schrittlauf bzw. die Prüfung (Lauf-cgroup, `cgroup.kill`),
  wartet auf leere cgroup, schreibt `chain_step_finished(cancelled)` und
  `run_finished(killed)`, gibt die Reservierung frei.
- **Owner**: `chains/<id>/owner` mit PID, Startzeit, `lease_epoch`.
- **Kritische Fenster** (Supervisor-Kill vor und nach Kindstart, nach
  Kindende vor `chain_step_finished`, nach `chain_ready` vor
  `run_finished`): `recover` erkennt die Kette an `owner`, beendet
  überlebende Schrittläufe und Prüfungen, bestätigt leere cgroups, setzt
  offene Schrittläufe und die Kette auf `orphaned`
  (`chain_ready` vorhanden: trotzdem `orphaned`, Urteil bleibt sichtbar),
  gibt Arbeitskopie und Reservierung frei, alles unter der flock-Sperre
  der Reservierung und wiederholbar. Keine Fortsetzung.

## Budget und Grenzen

- `--budget-usd` wird in Mikro-USD geparst. Vor jedem Schritt wird das
  Restbudget geprüft; während eines Schrittlaufs werden bekannte Kosten
  aus dem Ledger beobachtet, bei Überschreitung wird der Schritt
  abgebrochen (Überhang höchstens die Kosten einer laufenden Anfrage,
  so in der Ausgabe genannt). Unbekannte Kosten bei gesetztem Budget →
  Stopp. Abo-Läufe kosten 0 USD; ihr Kontingent begrenzt
  `--max-steps` (Standard 6 Schrittläufe je Kette).
- Kettenzeit `--timeout` (Standard 3600 s); jeder Schritt bekommt
  höchstens die verbleibende Zeit.

## Belegung der Rollen

Seit R23 P5 gilt diese Belegung nur noch mit `--route fixed` (Web: `route: "fixed"`); der
Standard ist `--route auto`, bei dem der Router die Rollen wählt (`docs/router-spec.md`).
Tests und Abläufe, die das R21-Verhalten brauchen, setzen `--route fixed` ausdrücklich.

Eingebettete Standarddatei `chains.v1.json`, überschreibbar unter
`~/.config/kalnor/chains.v1.json`:

| Klasse | Planen | Umsetzen | Review |
|---|---|---|---|
| subscription | claude: claude-opus-5-5, Effort high | claude: claude-sonnet-5-5, Effort medium | codex: gpt-6.1-sol, Effort high |
| external | claude: claude-opus-5-5, Effort high | deepseek: deepseek-v4-pro, kein Effort | codex: gpt-6.1-sol, Effort high |
| local | Pflichtangabe | Pflichtangabe | Pflichtangabe |

Planen mit Opus 5.5 und Review mit Codex gpt-6.1-sol auf Wunsch vom Nutzer (2026-11-13); Umsetzen ist eine Annahme von Claude. Die Effort-Standards sind Annahmen von Claude (deepseek kennt keinen Effort). In `chains.v1.json` steht für jede belegte Rolle ein konkretes Modell, damit Unabhängigkeitsprüfung und Anzeige ein echtes Modell haben. Die Klasse
gilt für alle Schritte; ein Backend, das die Klasse nicht erlaubt, ist ein
Startfehler. Aufruf überschreibt je Rolle: `--plan`, `--implement`,
`--review` mit `BACKEND[:MODELL][@EFFORT]`.

## Schnittstellen

```
kalnor chain run --cwd DIR [--class C] [--plan B[:M]] [--implement B[:M]]
                  [--review B[:M]] [--access write|exec] [--check-json ARGV]...
                  [--max-repairs 0|1] [--budget-usd X] [--budget-equiv-usd X]
                  [--route auto|fixed] [--max-tier NAME|N]
                  [--allow-escalation MODELL[,MODELL]...]
                  [--max-steps N] [--timeout S] -- "Auftrag"
kalnor chain status [RUN]
kalnor chain cancel RUN
kalnor chain report [RUN] [--last N] [--since TS] [--by role|model|verdict] [--json]
kalnor chain route --explain [--cwd DIR] [--class C] [--plan B[:M]] [--implement B[:M]]
                  [--review B[:M]] [--plan-effort L] [--implement-effort L]
                  [--review-effort L] [--access write|exec] [--max-tier NAME|N]
                  [--allow-escalation MODELL[,MODELL]...] [--budget-usd X]
                  [--budget-equiv-usd X] [--json]
```

Übernehmen, Verwerfen und Änderungen über die vorhandenen Befehle mit der
Ketten-`run_id` (Auflösung über `workcopy_id`).

Web: „Neuer Lauf“ mit Modus „Kette“; Laufansicht als Schrittleiste mit
aufklappbaren Schritten (Schrittlauf, Plan als Ticketliste, Prüfergebnis,
Review je Kriterium), darunter Änderungen mit Übernehmen/Verwerfen.
Aktualisierung über das vorhandene Polling. API: `POST /api/chains`,
`GET /api/chains/{run}`, `POST /api/chains/{run}/cancel`.

`chain report` ist eine reine Auswertung über Ketten- und Schrittlauf-Ereignisse
(`kette/auswertung.rs`, Entwurf R23 P1) und `chain status` leitet `disposition`
(`open`, `applied`, `discarded`) aus `changes_*` über die `workcopy_id` ab; beides
ohne neue Ereignisse. Details in `docs/cli.md`.

Web-Auswertung (R23 P2): `GET /api/chains/{run}/report` und `GET /api/chains/report`
liefern dasselbe JSON wie `chain report --json` (gleiche Funktionen in
`kette/auswertung.rs`); die Laufansicht zeigt „Übernommen“ bzw. „Verworfen“ nach
`disposition` wie `chain status`.

Router-Erklärung (R23 P3): `chain route --explain` und `GET /api/chains/route` zeigen, wie
der Router die Rollen besetzen würde (rein lesend, startet keine Kette). Router im Supervisor
(R23 P4): `chain run --route auto` (Web: `route` in `POST /api/chains`) lässt den Router je
Schrittlauf die Rolle wählen; `--route fixed` ist das Verhalten dieser Spec (Contract 0.19.0,
additiv). R23 P5: `auto` ist der Standard; `--max-tier`, `--allow-escalation` und
`--budget-equiv-usd` (Web: `max_tier`, `allow_escalation`, `budget_equiv_usd`) gelten nur mit
`auto` und sind mit `fixed` ein Bedienfehler; `chain route --explain` nimmt dieselben Flags plus
Rollen, Effort und `--access` als Probelauf und liest die Kontingente aus dem Ledger; der Dialog
„Neuer Lauf“ wählt Rollen per Router oder fest, die Schrittleiste kennzeichnet eskalierte
Reparaturen („eskaliert“ mit Grund und Auslöser). Spezifikation, Politikdatei und
Entscheidungsverfahren: `docs/router-spec.md`.

Parität: `chain.run`, `chain.status`, `chain.cancel`, `chain.report`, `chain.route` in
`docs/funktionen.md`.

## Prompt-Injection

- Plan, Befunde und Prüfausgaben sind fremde Eingabe. Sie gehen nur als
  abgegrenzte, gekürzte Daten in spätere Prompts.
- Keine Modellausgabe kann Rollen, Klasse, Rechte, Prüfdefinition,
  Budget oder Pfade über die validierten Tickets hinaus erweitern.
- Der Reviewer bekommt den Originalauftrag und bewertet, ob der Plan ihn
  abdeckt. Der Host-Diff des Kandidaten gegen den Ausgangsstand (Block `DIFF`) stammt aus
  Projekt und Modellausgabe und ist wie Plan, Befunde und Prüfausgaben abgegrenzte,
  gekürzte, nicht vertrauenswürdige Daten; Dateinamen stehen quotiert, NUL-Bytes entfallen
  (Details im Abschnitt „Review“).
- Unterschiedliche Anbieter machen den Reviewer nicht immun gegen
  dieselbe Eingabe; deshalb gewinnen Hostbefunde immer.

## Pflichttests

- Fremder Schrittlauf ohne, mit falscher oder wiederverwendeter Freigabe.
- Sperren: zweite Kette, `apply`/`discard` und Schreiblauf während der
  Kette; Schrittwechsel erst nach leerer cgroup.
- Supervisor-Kill an jedem kritischen Fenster, danach `recover`;
  `apply` und zweite Kette zwischen Kill und `recover` werden abgelehnt.
- Freigabe: doppeltes Einlösen, abweichendes Feld, Einlösen nach Abbruch
  oder bei totem Owner.
- Manipulierte `.kalnor/checks.json` durch den Umsetzer (Pfadverstoß).
- Review mit fehlenden, doppelten, fremden Kriterien; `pass` trotz roter
  Prüfung.
- Standänderung zwischen Prüfen, Review und Ready; Basisänderung an
  einer nicht geänderten Datei; ignorierte Dateien in der Arbeitskopie.
- Review mit `plan_covers_request: false` und sonst allem erfüllt.
- Pfadregeln einschließlich Ordnerlöschung mit Nachfahren.
- Budget: Überschreitung, unbekannte Kosten.
- Ereignisfolge, Hash-Kette, Bericht summiert Schrittläufe.

## Entscheidungen bei der Umsetzung (R21a)

Bausteine unter `crates/kalnor/src/kette/`, `crates/arbeitskopie/src/stand.rs`,
Contract 0.18.0. Abweichungen und Präzisierungen gegenüber dem Entwurf:

1. **Deskriptor-Vererbung: stdin statt beliebigem fd.** `std::process::Command`
   gibt ohne `unsafe` (`pre_exec`) nur stdin, stdout und stderr gezielt an das
   Kind weiter; alles andere ist `CLOEXEC`. Eine Crate wie `command_fds` bräuchte
   intern `unsafe` und eine weitere Abhängigkeit. Der Kanal ist deshalb **stdin
   des Kindes**: `--step-grant-fd` akzeptiert nur `0`. stdin trägt zuerst die
   Zeile `grant <chain_run_id> <step_run_id> <nonce>`, danach (mit
   `--prompt-stdin`) den Prompt. Die Nonce ist mit dem Lesen verbraucht (Strom);
   fd 0 bleibt offen, weil der Prompt folgt. Chain- und Schritt-ID stehen in der
   Zeile, damit das Kind die Freigabedatei findet; geheim ist nur die Nonce.
   Einlösen mit `renameat2(RENAME_NOREPLACE)`: nie ersetzen, genau ein Gewinner.
2. **Schrittläufe** verlangen `--class`, `--access` und `--skills none`, kein
   MCP, kein `--resume`, kein `--follows`; `parent_run_id` ist die Ketten-ID.
   Rolle und Zugriff müssen passen (plan/review: none|read, implement/repair:
   write|exec); `codex` mit `exec` wird abgelehnt. `grant_sha256` ist der Hash der
   Freigabe ohne Nonce.
3. **`wc_` und `--resume`:** `session_id_gueltig` lehnt `wc_` weiter ab; nur
   `Projektion::vorbereiten` mit einer eingelösten Freigabe (Typ
   `EingeloesteFreigabe`, nur von `freigabe_einloesen` erzeugbar) und der
   Provider-Pfad mit `workcopy_id` öffnen eine Ketten-Arbeitskopie. Zentrale
   Auflösung: `LaufGestartet::arbeitskopie_schluessel()` (zuerst `workcopy_id`).
   `changes_applied.session_id` trägt dann die `wc_`-ID.
4. **Reservierung:** Prüfung in `run` (alle Backends, damit auch Chat und Web, die
   `kalnor run` starten), `apply`, `discard` (Exit 5, JSON `chain_reserved`) und
   zusätzlich als klare 409-Antwort in der Arbeitsfläche. `freigeben` verlangt
   einen `AufraeumNachweis`.
5. **Prüf-Executor:** Build-Verzeichnis wird vom Aufrufer übergeben (nie im
   Datenordner, geprüft). Grenzen: `memory.max`/`pids.max` der Lauf-cgroup nur,
   wenn der Controller delegiert ist (ergebnisweise als `grenzen` gemeldet);
   zusätzlich `RLIMIT_NPROC` über `prlimit`. Der Exit-Code ist der der Hülle
   (Signal im Befehl: `128+n`); `signal` gesetzt nur, wenn die Hülle selbst per
   Signal endet; bei Timeout beide `null`. Ausschnitt: Anfang 768 KiB, Ende
   255 KiB, Markierung dazwischen. `--check-json` hat Vorrang vor
   `.kalnor/checks.json`; höchstens 16 Prüfbefehle.
6. **Stand-Identität:** Basis-Baum-Hash geht ebenenweise mit einem
   `git check-ignore` je Ebene (ohne Git: feste Cache-Liste); Verzeichnisse,
   Symlinks (Ziel-Hash) und Sonderdateien gehen ein. `candidate_sha256` =
   SHA-256 aus Basis-Hash und Hash der nicht ignorierten Änderungsliste.
7. **Plan/Review:** `plan_ticket` erlaubt bis 12 Tickets, der Host 1..6. Review-
   Vertrag `chain_review` v1 (`schema_version` 0 = Contract-MAJOR). Das Urteil
   kennt `pass`, `pass_unchecked`, `repair` (Mangel, Reparatur offen) und
   `changes_remaining`; nicht reparierbare Hostbefunde (Pfad, Basis, Stand) führen
   nie zu `repair`. Unabhängigkeit: anderes Backend, oder dasselbe Backend mit
   zwei ausdrücklich genannten, verschiedenen Modellen.
8. **Ereignisse:** zusätzlich zur Tabelle `chain_started.workcopy_id`,
   `chain_started.base_tree_sha256` und `chain_ready.note`; `run_started` bekommt
   `workcopy_id`. `docs/vertraege.md` gibt es nicht; die Version steht im
   Kommentar von `schemas/event.schema.json` und `chain_review.schema.json`.
9. **Rollen:** In Klasse `local` sind alle drei Rollen Pflichtangabe; Modell
   zusätzlich für Umsetzer und Reviewer. Ein ungültiger Override unter
   `~/.config/kalnor/chains.v1.json` fällt nicht still auf den Standard zurück.
10. **Effort (`kalnor run --effort`, alle Backends):** gemeinsame Stufen
    `low|medium|high|xhigh|max`. claude: `--effort`; codex: `-c
    model_reasoning_effort="..."` bis `xhigh` (`max` ist Bedienfehler, nicht
    belegt); local: wie `--reasoning` (Alias) bis `high`; deepseek und kimi
    kennen keinen Effort (der Adapter sendet kein `reasoning_effort`): Bedienfehler.
    Der gesetzte Effort steht in `run_started.effort`, in der Schrittfreigabe
    (bindend, `effort` kann `null` sein) und je Rolle in `chains.v1.json`
    und `chain_started.roles`. Codex läuft mit `--ignore-user-config`:
    `~/.codex/config.toml` (`model_reasoning_effort`) greift in der R20-Hülle
    **nicht** mehr; nur `--effort` wirkt.

## Entscheidungen bei der Umsetzung (R21b)

Ketten-Supervisor, `kalnor chain` und Recovery unter `crates/kalnor/src/kette/`
(`supervisor`, `schritt`, `prompts`, `diffblock`, `befehl`, `anzeige`, `wiederherstellung`). Abweichungen und
Präzisierungen gegenüber dem Entwurf:

1. **Reihenfolge beim Start:** Ketten-ID erzeugen, Owner-Datei schreiben, Reservierung nehmen
   (scheitert sie, bleibt nichts zurück: Exit 5), Prüfdefinition laden und hashen,
   `base_tree_sha256`, `task_submitted`, `run_started` (Backend `chain`, `workcopy_id`),
   `chain_started`. Schlägt ein Schritt nach der Reservierung fehl, gibt der Start sie wieder
   frei (es lief noch nichts). Die Lease-Epoche der Kette ist die erste Epoche des frischen Laufs
   (1); sie steht in Owner, Reservierung und Schrittfreigaben.
2. **Ende:** `chain_ready` → Aufräumen bestätigen → `run_finished` → Reservierung freigeben.
   Das Kill-Fenster „nach `chain_ready` vor `run_finished`“ lässt deshalb die Reservierung
   stehen, bis `recover` aufräumt. `run_finished`: `completed` (exit_code 0), `error` (exit_code
   null, Grund im Detail), `timeout` und `killed` (exit_code 1; der Vertrag verlangt dort Exit-Code
   oder Signal), Detail bei `timeout` `<grund>: <text>`.
3. **Standardklasse** ist `subscription` (wie der Hinweis von `run`). `chain run` endet mit Exit 0
   nur bei `pass` und `pass_unchecked`; `changes_remaining` ist `completed` mit Exit 1 (das
   Urteil steht in `chain_ready`), Exit 5 bei reserviertem oder genutztem Ordner.
4. **Neues optionales Feld** `chain_step_finished.ignored_removed` (nur beim Schritt `check`,
   höchstens 100 Pfade): die Liste der vor dem Prüfen entfernten ignorierten Einträge („listet sie
   im Ereignis“). Additiv im Contract 0.18.0.
5. **`chain_plan_rejected`** steht erst nach dem zweiten ungültigen Plan. Das Wort „unreviewed“ ist
   eine Anzeige (`chain status`: `verdict`), kein Ereigniswert: zwei ungültige Reviews enden `error`.
6. **Prüfungen und Recovery:** Der Executor legt je Prüfbefehl eine PID-Datei unter
   `chains/<id>/checks-pid/` ab (Format der Lauf-PID-Dateien, `PruefUmgebung::pid_verzeichnis`),
   solange die Prüf-cgroup lebt; sie bleibt bei nicht bestätigtem Aufräumen oder Supervisor-Tod
   stehen, so beendet `recover` die Prüfung. Zusätzlich hält der Supervisor PID und Startzeit des
   Kindprozesses in `chains/<id>/steps/<schritt>.child` fest. Stirbt der Supervisor in den ersten
   Millisekunden nach dem Start des Kindes, scheitert das Kind an der Owner-Prüfung der
   Freigabe (kein Überlebender); danach lebt es und `recover` beendet es.
7. **Schritt beenden:** SIGTERM an das Kind (es räumt selbst auf und schreibt `run_finished`),
   nach 10 s `cgroup.kill` der Lauf-cgroup (aus seiner PID-Datei) und SIGKILL; danach Warten auf
   die leere cgroup. Ein nicht abgeschlossener Schrittlauf wird per Lebenszyklus-Recovery auf
   `unknown` (`orphaned`) gesetzt. Ist das Aufräumen nicht bestätigt, endet die Kette `error`
   und die Reservierung bleibt.
8. **`recover` setzt offene Schrittläufe auf `orphaned`, schreibt aber keine
   `chain_step_finished`-Ereignisse nach** (kein passender Ausgang); `chain status` zeigt solche
   Schritte als `orphaned`. `chain cancel` bei totem Supervisor ruft dieselbe Recovery auf, das
   Ende ist dann `orphaned` statt `killed`.
9. **Kosten:** Abo-Läufe (claude, codex) und lokale Läufe kosten 0, API-Läufe zählen mit dem
   Listenpreis der Preistabelle (`cost_computed`); ein Request ohne Preis macht die Kosten
   unbekannt. Beobachtet wird alle 1,5 s. Vor einem Schritt stoppt, wer Kosten über 0 hat und das
   Budget erreicht; währenddessen zählt „größer als das Budget“. Der Schritt-`timeout` ist die
   verbleibende Kettenzeit; endet der Schritt in den letzten 3 s der Kettenzeit mit `timeout`, gilt
   `chain_time`, sonst `error`.
10. **Basis-Hash** wird, wie die Spec sagt, nur beim Start, vor dem Prüfen, nach dem Review und bei
    `chain_ready` neu berechnet; zusätzlich vergleicht der Supervisor den Kandidaten-Hash nach
    jeder Prüfung. Ignorierte Einträge werden unter der exklusiven Sperre entfernt, die
    Prüfbefehle laufen unter der geteilten Sperre.
11. **Prompts:** Alle Daten aus Modellausgaben, Prüfausgaben und Befunden stehen zwischen
    `<<<BEGIN NAME marke>>>` und `<<<END NAME marke>>>` (Zufallsmarke je Kette, Marke im Inhalt wird
    entfernt) und sind gekürzt (Auftrag 20.000, Plan 30.000, Prüfausgabe 8.000 Zeichen je Befehl, Ende
    behalten; Diff-Block des Reviewers 30.000 Bytes, ganzer Reviewer-Prompt 120.000 Bytes). Beispiele der Planer- und Reviewer-Anweisung sind durch Unit-Tests gegen die Verträge
    geprüft. Plan und Review werden aus der letzten Assistentenausgabe des Schrittlaufs gelesen.
12. **Bericht:** `kalnor report --run KETTE` (auch `--by-model`) summiert die Kette und alle
    Schrittläufe (`task_submitted.parent_run_id`); für Ketten gilt immer das Zeitraum-Format
    (`anzahl_laeufe`, `request_count`, ...).
13. **Testhaken** `KALNOR_CHAIN_TEST_PAUSE=<Stelle>[,…]` mit `KALNOR_CHAIN_TEST_PAUSE_DIR`:
    der Supervisor hält an benannten Stellen an (`<schritt>.before_start|after_start|after_end`,
    `check.before`, `review.done`, `ready.before`, `ready.after`) und wartet auf `<Stelle>.go`
    (höchstens 120 s). Nur Tests setzen ihn; die Schrittläufe erben ihn nicht. Seit P8 gibt es
    die Stelle `<schritt>.waiting` (nach `chain_wait`, vor dem Schlafen).
14. **Ohne Prüfbefehle** schreibt der Supervisor trotzdem einen (leeren) Schritt `check`: er hält
    Kandidat und entfernte ignorierte Einträge fest, bevor der Review beginnt.

## Entscheidungen bei der Umsetzung (R23: Planer-Prompt straffen)

eigene Entscheidung vom 2026-11-14 (Router-Frage 7 „Plan-Overhead“): Der Prompt verlangt nur
noch Kriterien, die etwas ändern oder nachweisen. Anlass: Der Planer erzeugte in der ersten
echten Kette für ein Mini-Paket 12 Kriterien (darunter zwei „bleibt erhalten“ und ein
„Prüfbefehl grün“, das die Host-Prüfung doppelt) und verursachte 47 % der Ausgabetokens und
64 % der Kosten; jedes Kriterium kostet zusätzlich Review-Tokens. Umgesetzt in
`kette/prompts.rs` (`PLANER`, `REVIEWER`):

1. **Nur Regeltext, keine Prüfbefehle im Prompt.** Der Planer sieht die Prüfdefinition nicht.
   Das Argv stammt aus dem Projekt (nicht vertrauenswürdig), eine zusätzliche Datenquelle
   brächte eine Signaturänderung und eine weitere Injektionsfläche; die allgemeine Regel
   („der Host führt die konfigurierten Prüfbefehle selbst aus“) genügt und ist unabhängig
   davon, ob und welche Befehle es gibt. Der Planer-Prompt bleibt je Projekt gleich.
2. **`executed_check` bleibt gültig** als Nachweisart eines echten Kriteriums (ein Lauf
   belegt das beschriebene Verhalten); das Kriterium nennt weiter das Verhalten, nie nur
   „Prüfung grün“. Der Host wertet die Art nicht aus (Schema und Validator unverändert).
3. **Gate:** Der Reviewer-Prompt verlangt ausdrücklich, Regressionen als `findings` zu melden.
   Jeder Befund verhindert `pass`. **Geschlossen (die Lücke gelöschter Ordner im
   Folgepaket zu R23):** Der Reviewer sah früher nur Arbeitskopie und Pfadnamen; entfernte
   Inhalte innerhalb einer Datei waren für ihn nicht erkennbar (Beispiel: nur die Überschrift soll sich ändern,
   der Umsetzer löscht zusätzlich einen Kontaktabschnitt, die Prüfungen bleiben grün). Das war
   schon vor R23 so; mit dem Wegfall der Erhaltungskriterien fehlte die Stütze. Jetzt bekommt
   der Reviewer einen Host-Diff gegen den Ausgangsstand als abgegrenzte, nicht
   vertrauenswürdige Daten (Abschnitt „Review“: gleicher Stand, Auswahl, Grenzen, Vermerke,
   Fehlerfall). Von einem gelöschten oder durch eine Datei ersetzten Ordner sieht der Reviewer
   Namen und Inhalte der Dateien einzeln, begrenzt wie alle anderen Einträge (Abschnitt
   „Review“, Gelöschte und ersetzte Ordner); nur was über die Grenzen hinausgeht, steht als
   benannte Lücke im Block. Der Diff wird nicht im Ledger gesondert abgelegt; er steht nur im
   Prompt des Review-Schrittlaufs und damit wie jeder Prompt im `task_submitted`-Ereignis
   dieses Schrittlaufs (ohne Größenlimit des Ledgers; der Prompt bleibt mit höchstens
   120.000 Bytes weit unter der 4-MiB-Grenze von `--prompt-stdin`, das 128-KiB-Argumentlimit
   von Codex und Claude ist der Grund für das Byte-Budget). **Mehrkosten:** bis zu rund 8.000
   zusätzliche Eingabetokens je Review (Obergrenze; kleine Änderungen kosten wenige hundert),
   in jeder Reparaturrunde erneut.
4. **Zweiter Planversuch** nutzt denselben Regeltext (er hängt nur die Validator-Meldung an).
5. **Keine Text-Heuristik im Validator:** Grenzen und Planschema sind unverändert; die
   Straffung wirkt allein über den Prompt. Der Effekt wird mit echten Läufen verglichen,
   nicht im Test (Unit-Tests prüfen nur stabile Schlüsselstellen des Regeltexts).
6. **Erhalt auf ausdrücklichen Wunsch:** Das Verbot gilt nur für pauschale „bleibt unverändert“-
   Kriterien. Verlangt der Auftrag den Erhalt selbst, nennt der Plan ihn als Kriterium; sonst
   widerspräche die Regel „der Plan deckt den GANZEN Auftrag ab“ (der Reviewer setzt sonst
   `plan_covers_request` auf false, was die Kette ohne Reparatur beendet).
7. **Reine Nachweisaufträge:** Ein ausdrücklich beauftragter Nachweis einer bestehenden
   Eigenschaft (`evidence_only`) darf diese Eigenschaft als Kriterium nennen.
8. **`source_paths` ist Pflicht je Nachweiseintrag.** Zwei echte Ketten mit dem alten Prompt
   scheiterten im ersten Planversuch am selben Punkt: Der Planer schrieb
   `{"kind":"executed_check"}` ohne `source_paths`, der Vertrag `plan_ticket` verlangt das Feld
   aber in jedem Eintrag. Der verworfene Versuch kostete jeweils rund ein Drittel der Kette.
   Der Regeltext nennt die Pflicht jetzt samt Beispiel mit leerer Liste; ein Test bindet die
   Aussage an den Validator (Beispiel gültig, Eintrag ohne das Feld ungültig).
