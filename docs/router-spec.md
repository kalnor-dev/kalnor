# Router-Kern der Auftragsketten

Spezifikation für Politikdatei, Entscheidungsmodul, Kontextschicht,
die lesende Funktion `chain.route`, Supervisor-Integration und Flags (`auto`).
umgesetzt, die Festlegungen stehen in den Abschnitten „Umsetzung P4“ und „Umsetzung P5“;
wo dieser Text einen Stand vor P5 beschreibt (CLI-Aufruf von `chain route`, Parameter der
Web-Route, Kontingente `not_queried`), gilt „Umsetzung P5“. Grundlagen: `docs/auftragsketten-spec.md` (R21, v3), der Entwurf
R23 Teil B (Branch `docs/r23-entwuerfe`, nicht bindend; diese Spec ersetzt ihn
für P3), eigene Entscheidungen vom 2026-11-14 und die Bestandsaufnahme am Code.
Alle Zeilenangaben beziehen sich auf `main` `fef23cf`.

## Ziel

Der Router wählt je Kettenschritt Backend, Modell und Effort nach vier Regeln:

1. der günstigste geeignete Eintrag,
2. Eskalation um genau eine Stufe nach einem gescheiterten Qualitätsgate,
3. kein stiller Wechsel auf Teureres,
4. ein Budget-Gate vor jedem Schritt, für echtes Geld und für den API-Gegenwert.

Er ist deterministisch, ruft kein Modell auf und hat keine Ein- und Ausgabe.
P3 baut ihn so, dass P4 ihn ohne Umbau vor die Schrittfreigabe setzen kann, und
macht ihn über `chain.route` in CLI und Web sichtbar.

## Umfang P3

1. Politikdatei `config/router.v1.json` mit Schema `schemas/router.schema.json`,
   eingebettet, Override unter `~/.config/kalnor/router.v1.json`.
2. Reines Modul `crates/kalnor/src/kette/router.rs`:
   `waehle(&Politik, &Kontext, &Anfrage) -> Entscheidung` und
   `erklaeren(&Politik, &Kontext) -> Value`.
3. Kontextschicht `crates/kalnor/src/kette/router_kontext.rs`: bildet den
   `Kontext` aus Preisen, Kontingenten, Klasse, Effort-Tabelle,
   Ordner- und Planmerkmalen und den Aggregaten der Kettenauswertung.
4. Lesende Funktion `chain.route`: `kalnor chain route --explain` und
   `GET /api/chains/route` mit demselben JSON, dazu eine schlichte Ansicht in der
   Arbeitsfläche (Abschnitt „Ansicht“). Sie startet keinen Lauf und schreibt
   nichts.
5. Kleine Zuarbeiten im Bestand: `basis_baum` mit Zählern und ein reiner
   Zähllauf `basis_zaehlen` (`crates/arbeitskopie/src/stand.rs`), Gruppierung
   `role_model` in `kette/auswertung.rs` (nur intern), ein strenger Ladepfad
   `ketten_laden_streng` daneben (Abschnitt „Kontextschicht“), Einbettung und
   Override in `konfig.rs`, `jsonschema` als Abhängigkeit von `crates/kalnor`.

## Nicht in P3

- Einbindung in den Supervisor: `chain run` verhält sich in P3 unverändert und
  liest `router.v1.json` nicht.
- Neue oder erweiterte Ereignisse (`routing_decision` im Ketten-Strom,
  `chain_started.router`, `escalation_blocked` in `chain_ready.note`).
- Die Flags `--route`, `--max-tier`, `--allow-escalation`, `--budget-equiv-usd`
  an `chain run` und die Voreinstellung `--route auto`.
- Der Ausfallpfad (Wechsel auf einen anderen Eintrag, wenn ein Schritt wegen
  Kontingent oder Erreichbarkeit scheitert, Entwurf „sidestep“). Heute endet die
  Kette bei jedem gescheiterten Schritt (`supervisor.rs:657`); ein Abnehmer
  entsteht erst mit einem Ausfallpfad in P4 oder später.
- Ein interaktiver Rückfragepfad (Entscheidung 3).
- Lernen aus Abnahmen, Reviewer-Pool, parallele Tickets.
- Der gestraffte Planer-Prompt (Entscheidung 7, eigener Branch
  `feat/planer-prompt-straffen`).

## Entscheidungen vom 2026-11-14 und wo sie wirken

| Nr. | Entscheidung | Wirkt in |
|---|---|---|
| 1 | Kostenmaß ist der API-Gegenwert, Abo-Läufe zählen mit Listenpreis; zusätzlich ein Budget auf den Gegenwert | „Kosten“, Filter 13 bis 15, „Budget-Gate“, „Gepinnte Rollen“ |
| 2 | Haiku darf erste Stufe des Umsetzers sein; lokale Modelle nie von sich aus; Startwerte aus `routing.start.json` | „Startwerte“ (Haiku auf Stufe 1 in `implement.routine`), `never_auto` und Regel C7 |
| 3 | Fable nur über `--allow-escalation MODELL`, sonst `escalation_blocked`; `auto: false`; kein Rückfragepfad | `never_auto`, Filter 2, „Eskalation“, „Planer-Retry“ |
| 4 | Reviewer nie unter der Stufe des Umsetzers, immer anderes Backend; Hostbefunde gewinnen | „Reviewer-Regel“, Filter 7, 8, 9 und 12, „Gepinnte Rollen“ |
| 5 | Planer-Retry eine Stufe höher, nur mit `auto`, `--max-tier` und Budget | „Planer-Retry“, Annahmen A2 und A3 |
| 6 | Voreinstellung `--route auto`; ohne `--max-tier` höchstens die höchste auto-Stufe | Filter 2 und 3, „Ausblick P5“ |
| 7 | Planer-Prompt wird gestrafft (eigenes Paket) | nicht in P3; Annahme A10 |
| 8 | Anzeigefehler und Kettenbericht im Web (P2) sind erledigt | Datenquelle „Messwerte“ |
| 9 | „Einfach lesen“ (2026-11-14): Die Vorschau öffnet das Ledger wie `chain report`, ohne `unsafe`-Code und ohne Sonderwerk im Ledger-Crate. Keine Ereignisse und keine Änderung am Ledger; leere SQLite-Hilfsdateien (`-wal`, `-shm`) sind erlaubt. Der Datenordner wird nicht migriert, nur „Datei nicht gefunden“ ist `no_ledger`, Zugriffsfehler sind Fehler | „Kontextschicht“ (Ledger), „Seiteneffekte“, Pflichttests „Erklärbefehl ohne Seiteneffekte“ |

Die Antworten auf die offenen Punkte O1 bis O11 (2026-11-14) stehen im Abschnitt
„Entscheidungen zu den offenen Punkten“ am Ende.

## Abweichungen vom Entwurf

1. P0 ist erledigt: `waehle_fenster` wählt bei anthropic und openai das einzige
   Fenster (`crates/ledger/src/preise.rs:156`). Abo-Läufe haben einen
   berechneten Gegenwert.
2. Namen der Aufgabenklassen sind englisch (`small`, `large`, `routine`,
   `hard`), weil Konfigurationsschlüssel englisch und ASCII sind.
3. Neu ist die Startstufe je Leiter (`start_tier`). Sie hält die Startordnung von
   `routing.start.json` fest, ohne die Kostenregel aufzugeben (Abschnitt
   „Stufe und Kostenordnung“).
4. `reviewer_pairing` aus `routing.start.json` wird nicht als Tabelle übernommen.
   Die Reviewer-Regel (Entscheidung 4) steht fest im Code, die Paarung ergibt sich
   aus den Review-Leitern und ihren Startstufen.
5. Das Budget-Gate ist ein Filter. Ein „Downshift“ entsteht dadurch von selbst bei
   der ersten Wahl, nie bei einer Eskalation.
6. `chain route --explain` fragt keine Kontingente ab, weil
   `Kontingente::laden` Seiteneffekte hat (Abschnitt „Kontextschicht“).
7. Der Seitenwechsel (`sidestep`, `needs_approval`) ist nicht in P3. Er hat
   ohne Ausfallpfad keinen Abnehmer und gehört zu dessen Spezifikation
   (Abschnitt „Nicht in P3“, „Ausblick P4“).

## Begriffe

- **Rolle**: `plan`, `implement`, `review` (wie `chains.v1.json`). Der Schritt
  `repair` nutzt die Leiter von `implement`, wie heute `self.rollen.implement`
  (`crates/kalnor/src/kette/supervisor.rs:969`).
- **Schritt**: `plan`, `implement`, `repair`, `review`, gleiche Namen wie
  `KettenSchritt`.
- **Aufgabenklasse**: Für den Planer `small` oder `large`, aus Ordnermerkmalen,
  weil vor dem Plan kein Plan existiert. Für `implement`, `repair` und `review`
  gilt eine gemeinsame Arbeitsklasse `routine` oder `hard` aus den Planmerkmalen.
  Sie wird je Kette einmal nach dem angenommenen Plan bestimmt.
- **Leiter**: die Einträge einer Rolle in einer Aufgabenklasse, dazu die
  Startstufe.
- **Eintrag**: `tier`, `backend`, `model`, `effort`, `auto`, `rank`, optional
  `source`. Seine ID ist `backend:model`, mit `@effort`, wenn ein Effort gesetzt
  ist. Das ist das Eingabeformat von `Rolle::parsen` (`kette/rollen.rs:36`) und der
  Modell-Schlüssel des Kettenberichts (`kette/auswertung.rs:351`).
- **Stufe** (`tier`): eine ganzzahlige Leistungsklasse von 1 bis 9. Sie gilt
  global über alle Leitern, und dasselbe Modell (Backend und Modell) hat überall
  dieselbe Stufe. Der Effort ändert die Stufe nicht. Verglichen wird die Stufe bei
  der Eskalation (genau +1), bei `--max-tier` und in der Reviewer-Regel.
- **Startstufe** (`start_tier`): die Stufe, ab der eine Leiter bei der ersten Wahl
  sucht. Einträge darunter sind nur billigerer Ersatz, wenn ab der Startstufe
  nichts geeignet ist.
- **Rang** (`rank`): die statische Reihenfolge innerhalb einer Leiter, je Leiter
  eindeutig. Ohne Messwerte ersetzt er das Kostenmaß innerhalb einer Stufe. Die
  Startwerte übernehmen den Rang aus `routing.start.json`.
- **auto**: Der Router darf den Eintrag von sich aus nehmen. Einträge mit
  `auto: false` sind nur bei einer Eskalation (Reparatur) oder deren
  Wiederholung mit `--allow-escalation` erreichbar (Filter 2), nie bei der ersten Wahl und nie
  beim Planer-Retry (Annahme A3).
- **API-Gegenwert**: Kosten nach dem Listenpreis aus `prices.v3.json`, auch für
  Abo-Backends. Lokal kostet 0.
- **Echtes Geld**: Gegenwert nur für API-Backends (`deepseek`, `kimi`).
  `claude`, `codex` und `local` zählen 0, wie heute im Supervisor
  (`kette/schritt.rs:69`).
- **Messwert**: Anzahl, Median und p80 der Kosten eines Eintrags in einer Rolle,
  aus der Kettenauswertung.
- **Kandidat**: jeder Eintrag der Leiter in der Entscheidung, gefiltert oder
  nicht; bei einer gepinnten Rolle nur der Pin. **Geeignet** ist ein Kandidat
  ohne Filtergrund.

### Stufe und Kostenordnung

- Die Stufe ordnet nach Leistung, die Kostenordnung ordnet innerhalb einer Stufe.
  Beides ist getrennt, weil die Startordnung Qualität fast nirgends misst. Belegt
  ist nur der Preis.
- Die Startwerte der Stufen folgen dem API-Listenpreis (Entscheidung 1):
  1 `light` = Haiku 5.5, gpt-6-luna, deepseek-flash; 2 `standard` = Sonnet 5.5,
  gpt-6.1-sol, deepseek-v4-pro (O7); 3 `strong` = Opus 5.5; 4 `frontier` =
  Fable 5.1.
- **Günstigster geeigneter Eintrag** bei der ersten Wahl heißt:
  1. die niedrigste Stufe ab der Startstufe, auf der es geeignete Kandidaten gibt;
  2. gibt es ab der Startstufe keinen, die höchste Stufe darunter;
  3. innerhalb der Stufe der kleinste gemessene Median, wenn alle geeigneten
     Kandidaten der Stufe gemessen sind, sonst der kleinste Rang.
- Begründung für die Startstufe: Die Startordnung setzt in vier von sechs Leitern
  bewusst nicht das billigste Modell auf Rang 1 (`plan.klein`, `plan.repo_gross`,
  `review.routine`, `review.streng`). Dort plant Opus große Repos und Sonnet
  kleine, und Sonnet, Sol und Opus prüfen nach `reviewer_pairing`. Eine reine
  Kostenwahl würde das ohne Beleg umwerfen. Die Startstufe hält diese Wahl fest. Darüber
  entscheiden Kosten, darunter liegt nur billigerer Ersatz. Wer reine Kostenwahl
  will, setzt `start_tier` auf die kleinste Stufe der Leiter. Dafür ist keine
  Codeänderung nötig.

## Politikdatei `config/router.v1.json`

### Laden

- Eingebettet per `include_str!("../../../config/router.v1.json")` in
  `konfig.rs`, Zugriff über `konfig::router_eingebettet()`.
- Override: `konfig::router_override() -> Result<Option<String>, io::Error>`,
  gebaut wie `ketten_override` (`konfig.rs:172`). Eine fehlende Datei ergibt
  `Ok(None)`, jeder andere Lesefehler `Err` ohne Rückfall. Der Ordner ist
  `KALNOR_CONFIG`, sonst `~/.config/kalnor` (`konfig.rs:35`).
- `router_kontext::politik_laden()` (Datei lesen ist Ein- und Ausgabe und gehört
  deshalb in die Kontextschicht): Gibt es einen Override, gilt
  `Politik::laden(text)`, sonst `Politik::standard()` (eingebetteter Text, ohne
  Datei). Der Override **ersetzt** die Datei vollständig,
  gemischt wird nicht. Ein vorhandener, aber unlesbarer oder ungültiger Override
  ist ein Fehler: in `chain route` ein Bedienfehler (Exit 2), in der Web-Route
  500, ab P4 ein Startfehler von `chain run`.
- `Politik::laden(text)` arbeitet in vier Schritten:
  1. JSON parsen und ganzzahlige Zahlen wie `5.0` oder `5e0` verlustfrei zu
     Ganzzahlen normalisieren (JSON Schema zählt sie als `integer`; echte
     Bruchwerte bleiben und scheitern am Schema);
  2. gegen `schemas/router.schema.json` prüfen, eingebettet, Draft 2020-12, mit
     `jsonschema::options().offline()` wie `ledger/src/preise.rs:98`;
  3. die Prüfungen C1 bis C7 im Code;
  4. `sha256` berechnen, mit `kalnor_protokoll::kanonisch::hash_wert` über den
     geparsten Wert.

  Fehlertexte sind deutsch und beginnen mit `router.v1.json: `.
- Die Startwerte werden nicht aus `routing.start.json` gelesen. Diese Datei
  bleibt Forschungsstand und liefert weiter nur `policy_version` für `kalnor run`
  (`crates/kalnor/src/routing.rs:28`).

### Aufbau

Alle Objekte haben `additionalProperties: false`. Pflicht ist alles außer `note`
und `source`.

| Feld | Typ und Regel |
|---|---|
| `version` | `const 1` |
| `note` | Text, optional, Muster `^[ -~]*$` (druckbares ASCII, wie `chains.v1.json`) |
| `tiers` | Liste mit 1 bis 9 Einträgen `{tier, name}`; `tier` ganzzahlig 1..9, `name` Muster `^[a-z][a-z0-9_]{0,31}$` |
| `task_classes.plan` | `{large_if_any: {repo_files, repo_bytes}, when_unknown}`; Schwellen ganzzahlig ≥ 1 oder `null` (Merkmal wird nicht beachtet); `when_unknown` ist `small` oder `large` |
| `task_classes.work` | `{hard_if_any: {tickets, criteria, write_paths}, when_unknown}`; Schwellen wie oben; `when_unknown` ist `routine` oder `hard` |
| `ladders` | genau `plan.{small,large}`, `implement.{routine,hard}`, `review.{routine,hard}`; jede Leiter `{start_tier, entries}` |
| `ladders.*.*.start_tier` | ganzzahlig 1..9 |
| `ladders.*.*.entries` | 1 bis 32 Einträge (eine leere Leiter ist ungültig) |
| Eintrag `tier` | ganzzahlig 1..9 |
| Eintrag `backend` | `claude`, `codex`, `deepseek`, `kimi` oder `local` |
| Eintrag `model` | Text, Länge 1 bis 200, Muster `^[^\s-][^\s]*$` |
| Eintrag `effort` | `low`, `medium`, `high`, `xhigh`, `max` oder `null` |
| Eintrag `auto` | Wahrheitswert |
| Eintrag `rank` | ganzzahlig 1..999 |
| Eintrag `source` | Text bis 200 Zeichen, Muster `^[ -~]*$`, optional (Herkunft) |
| `reviewer` | `{other_backend: const true, min_builder_tier: const true}`; dokumentiert Entscheidung 4, kann nicht gelockert werden |
| `never_auto` | Liste eindeutiger Texte, Muster `^(claude\|codex\|deepseek\|kimi\|local)(:[^\s]+)?$`; `BACKEND` trifft alle Modelle des Backends, `BACKEND:MODELL` ein Modell |
| `quota.block_status` | Liste eindeutiger Werte aus `low`, `empty`, `exhausted` |
| `measurement` | `{min_samples: 1..1000, last_chains: 1..100}` |
| `static_estimate_tokens` | `{plan, implement, review}`, je `{input, cache_read, output}` ganzzahlig 0..100.000.000 |

### Prüfungen im Code

| Nr. | Regel |
|---|---|
| C1 | `tiers` ist lückenlos `1..k`, jeder Wert und jeder Name kommt nur einmal vor. |
| C2 | Jeder Eintrag hat eine Stufe aus `tiers`. |
| C3 | Je Leiter sind `(backend, model)` und `rank` eindeutig. Die Stufen der Leiter sind lückenlos (`min..max`), `start_tier` ist eine davon. |
| C4 | Gleiches `(backend, model)` hat in allen Leitern dieselbe Stufe. |
| C5 | `effort` passt zum Backend nach `effort::pruefen` (`crates/kalnor/src/effort.rs:35`): deepseek und kimi nur `null`, codex nicht `max`, local höchstens `high`. |
| C6 | `Rolle::parsen("backend:model[@effort]")` gelingt (gleiche Modellregeln wie `chains.v1.json`) und liefert Backend, Modell und Effort des Eintrags unverändert zurück (Roundtrip). Ein Modell `x@high` ohne Effort fällt damit durch: es bände als Modell `x` mit Effort `high` und umginge C3, C4 und C7. |
| C7 | Ein Eintrag, den `never_auto` trifft, hat `auto: false`. Ein Eintrag mit Backend `local` hat immer `auto: false`, auch wenn `never_auto` `local` nicht nennt (Entscheidung 2, fest im Code). |

Weil C5 beim Laden greift, braucht `waehle` keinen Laufzeitfilter für den Effort
der Einträge. Nur ein Effort-Override wird zur Laufzeit geprüft (Filter 6).

### Startwerte

Der vollständige Inhalt von `config/router.v1.json` in P3:

```json
{
  "version": 1,
  "note": "Router-Politik der Auftragsketten (docs/router-spec.md). Startwerte aus config/routing.start.json (start-0.2.0) und den Entscheidungen vom 2026-11-14; Stufen nach API-Listenpreis (config/prices.v3.json). Ein vorhandener Override ersetzt diese Datei vollstaendig.",
  "tiers": [
    { "tier": 1, "name": "light" },
    { "tier": 2, "name": "standard" },
    { "tier": 3, "name": "strong" },
    { "tier": 4, "name": "frontier" }
  ],
  "task_classes": {
    "plan": {
      "large_if_any": { "repo_files": 100, "repo_bytes": 2097152 },
      "when_unknown": "large"
    },
    "work": {
      "hard_if_any": { "tickets": 4, "criteria": 20, "write_paths": 8 },
      "when_unknown": "hard"
    }
  },
  "ladders": {
    "plan": {
      "small": {
        "start_tier": 2,
        "entries": [
          { "tier": 2, "backend": "claude", "model": "claude-sonnet-5-5", "effort": null, "auto": true, "rank": 1, "source": "routing.start.json plan.klein rank 1" },
          { "tier": 1, "backend": "deepseek", "model": "deepseek-flash", "effort": null, "auto": true, "rank": 2, "source": "routing.start.json plan.klein rank 2" },
          { "tier": 1, "backend": "claude", "model": "claude-haiku-5-5", "effort": null, "auto": true, "rank": 3, "source": "routing.start.json plan.klein rank 3" },
          { "tier": 3, "backend": "claude", "model": "claude-opus-5-5", "effort": "high", "auto": true, "rank": 4, "source": "routing.start.json plan.klein fallback_chain; effort chains.v1.json plan" }
        ]
      },
      "large": {
        "start_tier": 3,
        "entries": [
          { "tier": 3, "backend": "claude", "model": "claude-opus-5-5", "effort": "high", "auto": true, "rank": 1, "source": "routing.start.json plan.repo_gross rank 1; effort chains.v1.json plan" },
          { "tier": 2, "backend": "codex", "model": "gpt-6.1-sol", "effort": null, "auto": true, "rank": 2, "source": "routing.start.json plan.repo_gross rank 2" },
          { "tier": 4, "backend": "claude", "model": "claude-fable-5-1", "effort": null, "auto": false, "rank": 3, "source": "routing.start.json plan.repo_gross rank 3 (nur_eskalation, approval user)" }
        ]
      }
    },
    "implement": {
      "routine": {
        "start_tier": 1,
        "entries": [
          { "tier": 1, "backend": "codex", "model": "gpt-6-luna", "effort": null, "auto": true, "rank": 1, "source": "routing.start.json implement.routine rank 1" },
          { "tier": 2, "backend": "deepseek", "model": "deepseek-v4-pro", "effort": null, "auto": true, "rank": 2, "source": "Projektentscheidung 2026-11-14 (O7); Rang 2: auf Stufe 2 am billigsten, statisch 165440 gegen 360000 Mikro-USD" },
          { "tier": 2, "backend": "claude", "model": "claude-sonnet-5-5", "effort": "medium", "auto": true, "rank": 3, "source": "routing.start.json implement.routine rank 2 (hier Rang 3 wegen O7); effort chains.v1.json implement" },
          { "tier": 1, "backend": "claude", "model": "claude-haiku-5-5", "effort": null, "auto": true, "rank": 4, "source": "routing.start.json implement.routine rank 3 (hier Rang 4 wegen O7); Entscheidung 2" },
          { "tier": 1, "backend": "deepseek", "model": "deepseek-flash", "effort": null, "auto": true, "rank": 5, "source": "routing.start.json implement.routine rank 4 (hier Rang 5 wegen O7; effort low nicht abbildbar)" }
        ]
      },
      "hard": {
        "start_tier": 2,
        "entries": [
          { "tier": 2, "backend": "deepseek", "model": "deepseek-v4-pro", "effort": null, "auto": true, "rank": 1, "source": "Projektentscheidung 2026-11-14 (O7); Rang 1: auf Stufe 2 am billigsten, statisch 165440 gegen 360000 Mikro-USD" },
          { "tier": 2, "backend": "claude", "model": "claude-sonnet-5-5", "effort": "high", "auto": true, "rank": 2, "source": "routing.start.json implement.schwer rank 1 (hier Rang 2 wegen O7)" },
          { "tier": 2, "backend": "codex", "model": "gpt-6.1-sol", "effort": null, "auto": true, "rank": 3, "source": "routing.start.json implement.schwer rank 2 (hier Rang 3 wegen O7)" },
          { "tier": 3, "backend": "claude", "model": "claude-opus-5-5", "effort": null, "auto": true, "rank": 4, "source": "routing.start.json implement.schwer rank 3 (hier Rang 4 wegen O7)" },
          { "tier": 4, "backend": "claude", "model": "claude-fable-5-1", "effort": null, "auto": false, "rank": 5, "source": "routing.start.json implement.schwer rank 4 (hier Rang 5 wegen O7; nur_eskalation, approval user)" }
        ]
      }
    },
    "review": {
      "routine": {
        "start_tier": 2,
        "entries": [
          { "tier": 2, "backend": "claude", "model": "claude-sonnet-5-5", "effort": null, "auto": true, "rank": 1, "source": "routing.start.json review.routine rank 1" },
          { "tier": 1, "backend": "codex", "model": "gpt-6-luna", "effort": null, "auto": true, "rank": 2, "source": "routing.start.json review.routine rank 2" },
          { "tier": 1, "backend": "deepseek", "model": "deepseek-flash", "effort": null, "auto": true, "rank": 3, "source": "routing.start.json review.routine rank 3" },
          { "tier": 1, "backend": "claude", "model": "claude-haiku-5-5", "effort": null, "auto": true, "rank": 4, "source": "routing.start.json review.routine rank 4" },
          { "tier": 2, "backend": "codex", "model": "gpt-6.1-sol", "effort": "high", "auto": true, "rank": 5, "source": "routing.start.json user_rules.reviewer_pairing.claude; effort chains.v1.json review" }
        ]
      },
      "hard": {
        "start_tier": 3,
        "entries": [
          { "tier": 3, "backend": "claude", "model": "claude-opus-5-5", "effort": null, "auto": true, "rank": 1, "source": "routing.start.json review.streng rank 1" },
          { "tier": 2, "backend": "codex", "model": "gpt-6.1-sol", "effort": "high", "auto": true, "rank": 2, "source": "routing.start.json review.streng rank 2; effort chains.v1.json review" },
          { "tier": 4, "backend": "claude", "model": "claude-fable-5-1", "effort": null, "auto": false, "rank": 3, "source": "routing.start.json review.streng rank 3 (nur_eskalation, approval user)" }
        ]
      }
    }
  },
  "reviewer": { "other_backend": true, "min_builder_tier": true },
  "never_auto": ["local", "claude:claude-fable-5", "claude:claude-fable-5-1", "claude:claude-fable-5-2"],
  "quota": { "block_status": ["exhausted", "empty"] },
  "failover": {
    "max_sidesteps": 2,
    "max_wait_ms": 1800000,
    "rules": {
      "overloaded": { "then": "sidestep" },
      "rate_limited": { "then": "wait_then_sidestep", "cooldown_ms": 60000 },
      "quota_window": { "then": "sidestep_then_wait" },
      "billing": { "then": "sidestep" },
      "context_length": { "then": "sidestep_larger_context" },
      "auth": { "then": "fail" },
      "policy": { "then": "fail" },
      "invalid_request": { "then": "fail" },
      "other": { "then": "fail" }
    }
  },
  "measurement": { "min_samples": 5, "last_chains": 50 },
  "static_estimate_tokens": {
    "plan": { "input": 20000, "cache_read": 60000, "output": 8000 },
    "implement": { "input": 40000, "cache_read": 400000, "output": 24000 },
    "review": { "input": 30000, "cache_read": 120000, "output": 6000 }
  }
}
```

### Herleitung der Startwerte

- **Modelle und Rang**: Kandidaten und `rank` stammen aus den Aufgabentypen
  `plan.klein`, `plan.repo_gross`, `implement.routine`, `implement.schwer`,
  `review.routine` und `review.streng` in `routing.start.json`. Zusätzlich
  aufgenommen sind drei Modelle:
  - Opus in `plan.small`, aus der `fallback_chain` von `plan.klein`;
  - Sol in `review.routine`, aus `user_rules.reviewer_pairing.claude`. Ohne Sol
    hätte ein claude-Umsetzer auf Stufe 2 dort keinen Reviewer;
  - `deepseek-v4-pro` in `implement.routine` und `implement.hard`, Stufe 2,
    Backend `deepseek`, Effort `null`, `auto: true`. Herkunft: Projektentscheidung
    2026-11-14 (O7), abweichend von der Empfehlung (die Startordnung führt das
    Modell nicht; Maintainer nimmt es für die Klasse `external` auf). Die Stufe ist
    eine Eigenschaft des Modells (A1); die Politik hat keine globale
    Stufentabelle, Regel C4 hält sie je `(backend, model)` über alle Leitern
    gleich. Das Modell steht nur in Umsetzer-Leitern, es gibt also keinen
    Widerspruch.
- **Nicht aufgenommen**:
  - lokale Modelle (Entscheidung 2). Sie bleiben über eine feste Rollenangabe
    `--implement local:MODELL` erreichbar. Die Startordnung nennt nur
    `qwen3-coder:30b (16k)`, und das ist kein gültiger `--implement`-Wert.
  - die in der Startordnung gesperrten oder ausgefilterten Modelle (`blocked`,
    `filtered_out_proposal`).
  - `deepseek-v4-pro` als Reviewer: bewusst nicht aufgenommen (O7 nennt nur die
    Umsetzer-Leiter). Ein v4-pro-Umsetzer bekommt Sonnet, Sol oder Opus als
    Reviewer (andere Backends, nicht unter Stufe 2); deepseek-flash bleibt der
    einzige deepseek-Reviewer, und `same_backend_as_builder` hält ihn von
    v4-pro fern. Ein Reviewer-Eintrag bräuchte eine eigene Entscheidung.
  - `gpt-6-astra`: hat einen Preis, steht aber nicht in der Startordnung.
- **Rang von deepseek-v4-pro**: Ohne Messwerte ersetzt der Rang das Kostenmaß
  innerhalb einer Stufe. Auf Stufe 2 kostet v4-pro statisch 165.440 Mikro-USD je
  Umsetzer-Schritt (peak, `prices.v3.json`), Sonnet und Sol je 360.000. Es ist
  dort der billigste Eintrag und bekommt den kleinsten Rang der Stufe: Rang 1 in
  `hard`, Rang 2 in `routine` (nach Luna auf Stufe 1, Rang 1). Die Ränge der
  übrigen Einträge rücken nach; die Herkunft aus der Startordnung steht
  unverändert in `source`. Gemessen entscheidet weiter der Median (Abschnitt
  „Auswahl“). Für `subscription` ändert sich nichts, weil Filter 4 das Backend
  `deepseek` ausfiltert (Folgen, Punkt 7). Der Rang vergleicht nur den
  Gegenwert. Beim echten Geld ist v4-pro der einzige Stufe-2-Umsetzer mit Kosten
  (165.440 Mikro-USD je Umsetzer-Schritt, Sonnet und Sol 0): Mit einem
  USD-Budget unter dem Schätzwert filtert Filter 13 v4-pro (`over_budget_usd`),
  und Sonnet übernimmt (Rang 2 in `hard`, Eskalation in `routine`). Der Rang ist
  eine Annahme des Umsetzers, nicht eigene Antwort (O7 nennt nur die Stufe);
  Maintainer bestätigt ihn oder setzt v4-pro hinter Sonnet und Sol.
- **Startstufe**: die Stufe des Kandidaten mit Rang 1 der Startordnung. v4-pro ist
  nur in `hard` Rang 1 und liegt dort auf der Startstufe 2; die Startstufe
  ändert sich nicht.
- **Effort**: Er steht nur, wo er belegt ist: `sonnet@high` aus `implement.schwer`
  (Startordnung), `opus@high` als Planer, `sonnet@medium` als Umsetzer und
  `sol@high` als Reviewer (alle aus `chains.v1.json`). Sonst steht `null` für den
  Standard des Backends. deepseek-flash bekommt `null`, weil „effort low“ aus der
  Startordnung mit dem Backend nicht abbildbar ist (`effort.rs:29`).
- **auto**: `false` nur für Fable (Entscheidung 3). Haiku ist in
  `implement.routine` `auto: true` auf Stufe 1 (Entscheidung 2).
- **Schwellen, Schätzprofil und Messung**: Annahmen A5, A7 und A8.

## Aufgabenklasse

Die Merkmale sind ganze Zahlen oder unbekannt (`None`):

| Merkmal | Quelle |
|---|---|
| `repo_files` | Zahl der nicht ignorierten Einträge (Dateien, Symlinks, Sondereinträge) aus dem Basis-Baum-Lauf (`stand.rs:73`, Zähler `dateien`) bzw. dem gleichwertigen Zähllauf `basis_zaehlen` |
| `repo_bytes` | Summe der Größen regulärer Dateien aus demselben Lauf (Zähler `bytes`) |
| `tickets` | `plan.tickets.len()` des host-validierten Plans |
| `criteria` | Summe von `ticket.kriterien.len()` |
| `write_paths` | `plan.erlaubte_pfade().len()` (Vereinigung, ohne Duplikate, `kette/plan.rs:57`) |

Regel für den Planer (`large_if_any`, Merkmale in der Reihenfolge `repo_files`,
`repo_bytes`) und gleich für die Arbeit (`hard_if_any`, Reihenfolge `tickets`,
`criteria`, `write_paths`). Merkmale mit Schwelle `null` zählen nicht.

1. Erreicht ein bekanntes Merkmal seine Schwelle (`wert >= schwelle`), gilt die
   obere Klasse. `task_class_source` ist dann `features`, `task_class_feature` das
   erste solche Merkmal in der Reihenfolge.
2. Sonst, wenn mindestens ein beachtetes Merkmal unbekannt ist, gilt
   `when_unknown`. `task_class_source` ist dann `unknown_default`.
3. Sonst gilt die untere Klasse mit `task_class_source: features` und
   `task_class_feature: null`.

`erklaeren` und die Startprüfung gepinnter Umsetzer in P4 dürfen die Klasse
vorgeben (`task_class_source: forced`), weil es dort noch keinen Plan gibt.

## Kosten

Alle Beträge sind ganzzahlige Mikro-USD (`u64`), ohne Gleitkomma.

### Statische Schätzung

- Für jeden Kandidaten gilt:
  `listenpreis(fenster, TokenZaehler{input_uncached: input, cache_read, cache_write: 0, output, reasoning: 0})`
  (`preise.rs:205`, kaufmännisch gerundet). Die Mengen stammen aus
  `static_estimate_tokens` der Rolle; `repair` nutzt `implement`.
- Der Preis-Provider hängt am Backend: claude zu `anthropic`, codex zu `openai`,
  deepseek zu `deepseek`, kimi zu `kimi`. Der Eintrag wird exakt mit
  `finde_eintrag(provider, model)` gesucht (`preise.rs:123`), ohne
  Präfix-Abgleich.
- Bei mehreren Fenstern gilt das Maximum über alle Fenster (bei deepseek also
  `peak`). Ist ein Fenster unbekannt, ist die ganze Schätzung unbekannt.
- `local` kostet 0, ohne Preiseintrag (wie `BillingModus::Local`).
- Cache-Schreiben wird nicht modelliert (`cache_write: 0`), weil openai dafür
  `unknown` führt und die Schätzung sonst für jedes codex-Modell unbekannt wäre.
- Gegenwert = dieser Wert. Echtes Geld = derselbe Wert für deepseek und kimi,
  0 für claude, codex und local.

Startwerte der statischen Schätzung (Gegenwert):

| Eintrag | plan | implement, repair | review |
|---|---:|---:|---:|
| claude-haiku-5-5 (teureres Fenster, siehe unten) | 33.000 | 100.000 | 36.000 |
| gpt-6-luna | 6.600 | 20.000 | 7.200 |
| deepseek-flash (peak) | 15.960 | 43.200 | 16.920 |
| deepseek-v4-pro (peak) | 60.720 | 165.440 | 68.640 |
| claude-sonnet-5-5, gpt-6.1-sol | 126.000 | 360.000 | 132.000 |
| claude-opus-5-5 | 252.000 | 720.000 | 264.000 |
| claude-fable-5-1 | 615.000 | 1.700.000 | 630.000 |

### Messwerte

- Quelle: `ketten_laden_streng(ledger, preise, last_chains)` (neu, Abschnitt
  „Kontextschicht“; Auswahl wie `ketten_laden`, `kette/auswertung.rs:542`), danach
  `gruppen(ketten, "role_model")`. Das Fenster
  ist global: die letzten `last_chains` Ketten insgesamt, neueste zuerst, ohne
  Trennung nach Klasse (`auswertung.rs:545-550`). Ketten anderer Klassen können
  Messwerte also verdrängen; eine Trennung je Klasse ist nicht vorgesehen.
  Der Schlüssel `role_model` ist neu und nur intern. Er lautet `<role>/<modell_schluessel>`,
  also etwa `implement/claude:claude-sonnet-5-5@medium`. Host-Schritte ohne
  Modell entfallen. `chain report --by` und der Web-Parameter `by` bleiben bei
  `role|model|verdict`.
- `Messwert` = `cost_micro_usd.{n, unknown, median, p80}` der Gruppe. Das sind die
  Schrittkosten des Kettenberichts: berechneter Gegenwert vor gemeldetem, Abo zum
  Listenpreis (`auswertung.rs:134`; Entscheidung 1). Median und p80 sind die
  Funktionen des Berichts (`auswertung.rs:309`, `:319`): ganzzahliger Mittelwert
  der zwei mittleren Werte und Nearest-Rank. `n` zählt nur bekannte Kosten.
- Gelesen wird unter dem Schlüssel `<rolle>/<id mit wirksamem Effort>`. `repair`
  liest den Messwert von `implement`. Bekannt ist ein Messwert, wenn es den
  Schlüssel gibt; **gemessen** ist er, wenn zusätzlich `n >= min_samples` gilt
  und ein Median vorliegt.
- Messwerte bestimmen die Kostenordnung innerhalb einer Stufe und die
  Budgetschätzung. Über die Budgetfilter (13 bis 15) können sie einen Kandidaten
  ausschließen; Stufe, Klasse und Leiter ändern sie nie. Das folgt der Grundregel
  von `routing.start.json`: „Nutzung zeigt Verbrauch, nicht Eignung“.

### Budgetschätzung

- **Budgetschätzung** je Kandidat: bei gemessenem Messwert der p80, sonst die
  statische Schätzung (`estimate_basis`: `measured_p80` oder `static`). Echtes Geld
  folgt der Regel aus „Statische Schätzung“.
- Für Haiku unterschätzt die Tabelle die Rolle `implement`, weil
  `prices.v3.json` nur den Tarif bis 100K Prompt-Tokens führt (Abschnitt
  „Widersprüche im Bestand“).

## Entscheidungsverfahren `waehle`

### Anfrage und Anlass

| Anlass (`reason`) | zulässig für | Bedeutung |
|---|---|---|
| `initial` | plan (Versuch 1), implement, review (je Runde Versuch 1) | erste Wahl |
| `plan_retry` | plan (Versuch 2) | nach `invalid_output` (Entscheidung 5); `vorher` = Wahl von Versuch 1 |
| `escalation` | repair | nach dem Review-Urteil `repair`; `vorher` = Umsetzer der Runde |
| `repeat` | alle | derselbe Eintrag noch einmal (Review Versuch 2, Rückfall beim Planer-Retry, in P4 optional die Reparatur auf gleicher Stufe) |

- Für `review` ist `umsetzer` Pflicht: der tatsächliche Umsetzer der Runde.
- `vorher` ohne Stufe (`Wahl.tier == None`) bei `escalation` oder `plan_retry`
  ist ein Aufruffehler. Das kommt nicht vor: Eine geroutete Wahl hat immer eine
  Stufe, und gepinnte Rollen eskalieren nicht (Ablauf, Schritt 3).
- Eine andere Kombination ist ein Aufruffehler (`Err`, Programmierfehler) und
  keine Entscheidung. Das gilt auch für `vorher` und `umsetzer`, deren Stufe nicht
  der Stufe von `(backend, model)` in der Politik entspricht: Eskalation, Planer-Retry
  und Reviewer-Regel rechnen mit der Stufe der Politik, nicht mit der des Aufrufers.

### Ablauf

1. **Vorprüfung Budget**, auch für gepinnte Rollen: Bei gesetztem
   `budget_micro_usd` und unbekannten bisherigen Kosten ist das Ergebnis
   `blocked` mit `unknown_cost_usd`; für den Gegenwert analog
   `unknown_cost_equiv`. Geprüft wird in dieser Reihenfolge. Die
   Kandidatenliste bleibt dann leer.
2. **Aufgabenklasse** nach Abschnitt „Aufgabenklasse“, danach die Leiter. Sie
   wird auch für gepinnte Rollen bestimmt, weil Filter 12 die Review-Leiter der
   Arbeitsklasse braucht.
3. **Gepinnt**: Ist die Rolle per `--plan`, `--implement` oder `--review` fest
   angegeben, besteht die Kandidatenliste nur aus dem Pin, bei jedem Anlass. Er
   durchläuft die Pin-Filter aus Abschnitt „Gepinnte Rollen“; das Ergebnis ist
   `pinned` oder `blocked` mit dem Grund. Die Eskalation eines gepinnten Umsetzers
   ist ausgeschlossen; die Reparatur läuft mit derselben Rolle wie in R21. Die
   Schritte 4 bis 6 entfallen, `basis` ist `null`.
4. **Kandidaten**: alle Einträge der Leiter, sortiert nach `(tier, rank, id)`.
   Die ID wird als Bytefolge verglichen. Für jeden Kandidaten werden vorab die
   statische Schätzung, der Messwert und die Budgetschätzung berechnet.
5. **Filter** in fester Reihenfolge. Ein Kandidat bekommt den Grund des ersten
   Filters, an dem er scheitert.
6. **Auswahl** nach Anlass.
7. **Ergebnis**: `chosen` mit `Wahl` oder `blocked` mit Grund. Der wirksame Effort
   ist der Effort-Override der Rolle, sonst der Effort des Eintrags.

### Filter

| Nr. | Code | gilt für | gefiltert, wenn … | Text |
|---|---|---|---|---|
| 1 | `not_target_tier` | `escalation`, `plan_retry` | `tier != vorher.tier + 1` | nicht auf der Zielstufe |
| 1 | `not_previous` | `repeat` | `(backend, model)` ≠ `vorher` | nicht der bisherige Eintrag |
| 2 | `needs_allow_escalation` / `not_auto` | alle | `auto: false` oder `never_auto` trifft. Ausnahme nur im Schritt `repair` bei `escalation` und `repeat` (Begriffe, `auto`): `(backend, model)` steht in `allow_escalation` (exakter Vergleich, Effort zählt nicht). Bei diesen zwei Anlässen im Schritt `repair` heißt der Grund `needs_allow_escalation`, sonst `not_auto` (auch bei `plan_retry` und bei `repeat` in `plan`, `implement` und `review`, Annahme A3) | nur mit `--allow-escalation` / nicht automatisch wählbar |
| 3 | `above_max_tier` | alle | `max_tier` gesetzt und `tier > max_tier` | über `--max-tier` |
| 4 | `class_not_allowed` | alle | `!backend.klasse().darf_klasse(datenklasse)` (`backend.rs:61`, `sandbox/src/klasse.rs:25`) | Klasse erlaubt das Backend nicht |
| 5 | `codex_exec` | implement, repair | Backend `codex` und Zugriff `exec` (`rollen.rs:305`) | codex nie mit exec |
| 6 | `effort_unsupported` | alle | Effort-Override der Rolle gesetzt und nicht in `effort_stufen(backend)` | Backend kennt den Effort nicht |
| 7 | `same_backend_as_builder` | review | `backend == umsetzer.backend` | gleiches Backend wie der Umsetzer |
| 8 | `below_builder_tier` | review | `tier < umsetzer.tier`; ist die Stufe des Umsetzers unbekannt, `tier < start_tier` der Review-Leiter (Annahme A13) | unter der Stufe des Umsetzers |
| 9 | `pinned_reviewer_conflict` | implement, repair | Reviewer gepinnt und entweder `backend == pin.backend` oder Stufe des Pins bekannt und `tier > pin_tier` | passt nicht zum festen Reviewer |
| 10 | `no_price` | alle außer `local` | statische Schätzung unbekannt | kein Preis |
| 11 | `quota_exhausted` / `quota_empty` / `quota_low` | alle | Kontingentstatus des Backends steht in `quota.block_status` | Kontingent erschöpft / leer / knapp |
| 12 | `no_reviewer` | implement, repair, Reviewer nicht gepinnt | kein Eintrag der Review-Leiter derselben Arbeitsklasse besteht mit diesem Kandidaten als Umsetzer die Filter 2 (ohne Freischaltung), 3, 4, 6 (Override von review), 7, 8, 10 und 11 | kein zulässiger Reviewer |
| 13 | `over_budget_usd` | alle | Budget gesetzt und `ausgaben + schaetzung_usd > budget`; ein Überlauf zählt als größer | über dem Budget (USD) |
| 14 | `over_budget_equiv` | alle | wie 13 für den Gegenwert | über dem Gegenwert-Budget |
| 15 | `no_reviewer_in_budget` | implement, repair, mindestens ein Budget gesetzt | es gibt keinen Reviewer R, mit dem jedes gesetzte Budget hält: `ausgaben + schaetzung(Kandidat) + schaetzung(R) <= budget`, je Budget, mit `checked_add` und den Budgetschätzungen. R ist ein Eintrag der Review-Leiter, der die Bedingungen von Filter 12 erfüllt, bei gepinntem Reviewer der Pin; eine unbekannte Schätzung von R hält kein Budget | kein Reviewer im Budget |

- Ein Kontingentstatus `unknown` filtert nie.
- Ohne `--max-tier` gibt es keine Stufengrenze. Filter 2 allein sorgt dafür, dass
  der Router höchstens die höchste Stufe mit einem `auto`-Eintrag nimmt
  (Entscheidung 6). Ausnahme sind die mit `--allow-escalation` ausdrücklich
  freigegebenen Einträge bei der Eskalation (Entscheidung 3). Ein gesetztes
  `--max-tier` gilt auch für sie, denn Filter 3 folgt auf Filter 2.
- Die Reihenfolge geht von Politik und Flags über Klasse und Zugriff zur
  Reviewer-Regel, dann Preis, dann die veränderlichen Daten (Kontingent,
  Machbarkeit, Budget, Machbarkeit im Budget).

### Auswahl

`G` sind die geeigneten Kandidaten. Innerhalb der gewählten Stufe `t*` gilt: Sind
alle geeigneten Kandidaten der Stufe gemessen, wird nach `(median, rank, id)`
sortiert, Grundlage `measured`. Sonst wird nach `(rank, id)` sortiert, Grundlage
`unmeasured_start_order`. Gewählt ist der erste.

| Anlass | `t*` | `G` leer |
|---|---|---|
| `initial` | kleinste Stufe in `G` mit `tier >= start_tier`. Liegt sie über `start_tier`, ist `fallback: above_start_tier`. Gibt es keine, die größte Stufe in `G` mit `fallback: below_start_tier`. In beiden Fällen ist `fallback_cause` der Grund des ersten Kandidaten auf `start_tier` | `blocked`, `no_candidate` |
| `escalation` | `vorher.tier + 1` | `blocked`: `top_tier`, wenn die Leiter keine Stufe `vorher.tier + 1` hat, sonst der Grund des ersten Kandidaten dieser Stufe |
| `plan_retry` | `vorher.tier + 1` | Rückfall auf `repeat` von `vorher` (siehe „Planer-Retry“) |
| `repeat` | Stufe von `vorher` | `blocked`: der Grund von `vorher`, oder `previous_not_in_ladder`, wenn `vorher` nicht in der Leiter steht |

`above_start_tier` ist auch mit den Startwerten erreichbar, und zwar über die
modellabhängigen Filter 10 (Preis fehlt, etwa in einem Preis-Override) und 13
bis 15 (Budget). Beispiel `plan.small`, Gegenwert-Budget 100.000, Ausgaben 0:
Sonnet ist ungemessen (statisch 126.000) und scheitert an `over_budget_equiv`;
Opus@high ist gemessen mit p80 50.000 und besteht. Gewählt wird Opus mit
`fallback: above_start_tier`, Ursache `over_budget_equiv`, obwohl Haiku auf
Stufe 1 geeignet wäre, denn Stufen ab der Startstufe gehen vor. Die übrigen
Filter hängen an Backend, Politik oder Flags oder werden mit höherer Stufe
strenger (9, 12). Auf jeder Startstufe stehen Backends, die auch die Stufen
darüber belegen, und die Review-Leitern haben über der Startstufe keinen
`auto`-Eintrag. Ohne Budget und ohne Preislücke tritt der Fall mit den
Startwerten deshalb nicht auf. Das Kennzeichen macht die teurere erste Wahl im
Protokoll sichtbar (Regel 3).

### Eskalation (Reparatur)

- Auslöser ist in P4 das Urteil `repair` (`kette/review.rs:241`). Es entsteht nur
  bei reparierbaren Befunden (rote Prüfung oder Modellmängel), bei
  `plan_covers_request == true` und offener Reparatur. Pfadverstoß,
  Basisänderung, Standabweichung und Infrastrukturfehler eskalieren nie, weil sie
  `repair` nicht erreichen. `urteil` bleibt unverändert; Hostbefunde gewinnen
  weiter (Entscheidung 4).
- Gesucht wird genau `vorher.tier + 1`, nie zwei Stufen und nie zurück.
  Freischalten kann nur `--allow-escalation` (Filter 2). `--max-tier` (Filter 3),
  die Budgets (Filter 13 bis 15) und die Machbarkeit des Reviews (Filter 12)
  begrenzen.
- Ist nichts geeignet, ist das Ergebnis `blocked` mit Grund. P4 bildet daraus
  `chain_ready(changes_remaining)` mit `note: escalation_blocked(<grund>)`
  (Entwurf, Entscheidung 3). Bei anderen Gründen als `needs_allow_escalation`
  repariert P4 nach Entscheidung O1 stattdessen auf gleicher Stufe mit demselben
  Umsetzer (`repeat`, wie R21); `escalation_blocked(<grund>)` steht als Hinweis
  in der Entscheidung. P3 liefert dafür `repeat`.
- Wegen `max_repairs <= 1` (`supervisor.rs:229`) gibt es höchstens eine
  Eskalation je Kette.

### Planer-Retry (Entscheidung 5)

1. Nach `invalid_output` von Versuch 1 sucht der Router auf `vorher.tier + 1`.
   Zulässig sind dort nur Einträge mit `auto: true`; `--allow-escalation` schaltet
   beim Planer-Retry nichts frei (Annahme A3, Wortlaut von Entscheidung 5).
   `--max-tier` und beide Budgets begrenzen wie bei der Eskalation.
2. Ist dort nichts geeignet oder hat die Leiter keine höhere Stufe, folgt
   **Versuch 2 auf derselben Stufe mit demselben Eintrag wie in R21**
   (`supervisor.rs:915`, Schleife mit derselben Rolle), kein Abbruch.
   Das ist Annahme A2. Grund: Beide Planfehler vom 2026-11-14 kamen aus einem
   Missverständnis zwischen Prompt und Schema (`source_paths` fehlte bei
   `executed_check`). Ein teurerer Versuch hätte nicht geholfen.
3. Beim Rückfall wird `vorher` mit Anlass `repeat` neu gefiltert (Filter 2 bis 15).
   Besteht er, ist das Ergebnis `chosen` mit `fallback: same_tier` und
   `fallback_cause` = Grund des ersten Kandidaten auf `vorher.tier + 1` (oder
   `top_tier`). Besteht er nicht, ist das Ergebnis `blocked` mit dem Grund von
   `vorher`.
4. Die Kandidatenliste zeigt die Gründe aus Schritt 1. Beim Rückfall steht
   `vorher` mit dem Ergebnis der Neubewertung darin.
5. Der Fehlertext des Validators geht in beiden Fällen wie heute in den Prompt
   (`prompts::planer(..., fehler)`). Das ist Sache von P4, nicht des Routers.

### Kein stiller Wechsel (Regel 3)

Jede spätere Wahl derselben Rolle, die teurer ausfällt, hat einen protokollierten
regelgebundenen Anlass. Das sind `plan_retry` (Entscheidung 5), `escalation` und
`initial` in Review-Runde 2 mit neuem Umsetzer (Entscheidung 4, `builder` steht
in der Entscheidung). Alles andere geht über `repeat`. Einen Wechsel nach einem
Ausfall gibt es in P3 nicht.

### Reviewer-Regel (Entscheidung 4)

- Der Reviewer hat immer ein anderes Backend als der Umsetzer (Filter 7). Das ist
  strenger als `chain_unabhaengig` (`crates/protokoll/src/vertrag.rs:409`), die
  dasselbe Backend mit zwei genannten Modellen zulässt. Die Vertragsprüfung bleibt
  unverändert als zweite Sicherung (`kette/review.rs:325`).
- Die Stufe des Reviewers ist mindestens die des Umsetzers (Filter 8). Die Stufe
  eines Umsetzers ist die Stufe seines `(backend, model)` in der Politik. Ist sie
  unbekannt (Pin ohne Modell wie `--implement claude`, ein gepinntes lokales
  Modell, ein Modell außerhalb der Politik wie `kimi-k3.1-pro`), muss der
  Reviewer mindestens auf der `start_tier` der Review-Leiter liegen; ein
  Rückfall `below_start_tier` ist dann ausgeschlossen (Annahme A13). Das gilt
  auch für einen gepinnten Reviewer mit bekannter Stufe (Pin-Filter 8 und 9).
- Ein Umsetzer ist nur geeignet, wenn es für ihn einen zulässigen Reviewer gibt
  (Filter 12), oder er muss zu einem gepinnten Reviewer passen (Filter 9), und
  wenn Umsetzer und ein solcher Reviewer zusammen in die gesetzten Budgets passen
  (Filter 15). So fallen nach der Schätzung keine Kosten für einen Schritt an, der
  nicht geprüft werden kann. Die Schätzung kann von den echten Kosten abweichen;
  dann greift das Budget-Gate vor dem Review.
- Review Versuch 2 nach `invalid_output` nimmt `repeat` (wie R21); Filter 7 und 8
  gelten dabei weiter. Runde 2 nach einer Reparatur nimmt `initial` gegen den
  neuen Umsetzer.
- Die Paarung aus `user_rules.reviewer_pairing` ergibt sich aus den Startstufen
  (Abschnitt „Erwartete Erklärung der Startwerte“).

### Budget-Gate (Entscheidung 1)

- Zwei unabhängige Budgets: `budget_micro_usd` (echtes Geld, heute
  `--budget-usd`) und `budget_equiv_micro_usd` (Gegenwert, P5
  `--budget-equiv-usd`). Jedes greift nur, wenn es gesetzt ist.
- Ein Kandidat ist geeignet, wenn `ausgaben + budgetschaetzung <= budget` gilt. Bei
  genau gleichem Wert ist er geeignet. Gerechnet wird mit `checked_add`.
- Das Gate gilt vor jedem Schritt, auch für gepinnte Rollen (Abschnitt
  „Gepinnte Rollen“).
- Abo-Läufe schätzen 0 echtes Geld. `--budget-usd 0` lässt also nur Abo und lokal
  zu, solange die Ausgaben das Budget nicht übersteigen. Das Gegenwert-Budget
  bremst auch reine Abo-Ketten.
- Die vorhandenen Prüfungen des Supervisors bleiben: vor dem Schritt
  (`supervisor.rs:564`), alle 1,5 s im Schritt (`kette/schritt.rs:361`) und danach
  (`supervisor.rs:616`). Eine Bedingung passt P4 im Modus `auto` an:
  `vor_schritt` stoppt heute schon bei `bekannt > 0 && bekannt >= budget`
  (`supervisor.rs:582`). Verbraucht ein API-Umsetzer das Budget genau, könnte das
  Abo-Review, das Filter 15 mit Schätzung 0 zugesagt hat, sonst nicht starten. Im
  Modus `auto` entfällt diese Bedingung; die Budgetfrage vor dem Schritt
  beantwortet das Router-Gate (`ausgaben + schaetzung <= budget`). Die Prüfung
  auf unbekannte Kosten in `vor_schritt` bleibt, im Modus `fixed` bleibt
  `vor_schritt` ganz unverändert. Für den Gegenwert ergänzt P4 die Prüfungen nach
  denselben Regeln.

### Gepinnte Rollen und Effort-Override

- Gepinnt heißt `Ueberschreibung.<rolle>.is_some()` (`rollen.rs:109`). Der Router
  wählt für eine gepinnte Rolle nichts aus, prüft den Pin aber (Annahme A14).
  Der Pin ist der einzige Kandidat: `tier` = `stufe_von(backend, model)` oder
  `null`, `rank` und `auto` `null`, Schätzungen wie bei Leitereinträgen
  (unbekannt ohne Modell oder ohne Preis), Messwert unter seiner ID.
- **Pin-Filter** in dieser Reihenfolge, Codes wie in der Filtertabelle:
  - 4 (Klasse) und 5 (codex mit exec);
  - 7 und 8, nur review, gegen den Umsetzer. 8 greift, wenn die Stufe des
    Reviewer-Pins bekannt ist: gegen die Stufe des Umsetzers, oder, wenn diese
    unbekannt ist, gegen `start_tier` der Review-Leiter der Arbeitsklasse (A13).
    Ein Reviewer-Pin ohne bekannte Stufe (etwa `--review codex`) wird nicht nach
    Stufe geprüft;
  - 9, nur implement und repair bei gepinntem Reviewer: gleiches Backend; oder
    die Stufe des Reviewer-Pins ist bekannt und entweder liegt der Umsetzer-Pin
    mit bekannter Stufe darüber, oder die Stufe des Umsetzer-Pins ist unbekannt
    und der Reviewer liegt unter `start_tier` der Review-Leiter (A13);
  - 10 in dieser Form: Eine unbekannte Schätzung des Pins, deren Budget gesetzt
    ist, ergibt `no_price`; ohne Budget filtert ein fehlender Preis nicht;
  - 12, nur implement und repair bei geroutetem Reviewer;
  - 13 bis 15.

  Nicht geprüft werden 1, 2, 3, 6 und 11: Ein Pin ist eine ausdrückliche
  Angabe, auch für Fable oder über `--max-tier`, wie in R21.
- Damit gilt Entscheidung 4 auch für vollständig gepinnte Paare: Sonnet als
  Umsetzer mit Haiku als Reviewer scheitert an Filter 9 bzw. 7, Opus mit Luna an
  Filter 9 bzw. 8.
- `Belegung::aufloesen` prüft im Router-Modus (ab P4) je gepinnter Rolle nur
  Klasse und codex mit exec. `chain_unabhaengig` zwischen implement und review
  prüft es dort nicht mehr, weil es nicht gepinnte Rollen aus der festen
  Belegung ergänzt (`rollen.rs:265-292`) und damit gegen den falschen Partner
  prüfen würde. Die Paarung prüft der Router (Filter 7, 8, 9, 12). Im Modus
  `fixed` bleibt `aufloesen` unverändert.
- Ein reiner Effort-Override (`--plan-effort` usw.) pinnt nicht. Er filtert die
  Kandidaten (Filter 6) und ersetzt den Effort der Wahl (Annahme A9). Der
  Messwert wird unter dem wirksamen Effort gelesen.

## Typen

Rust-Bezeichner sind deutsch (ASCII), JSON-Felder englisch.

```rust
// crates/kalnor/src/kette/router.rs  (rein: keine Datei, kein Netz, keine Uhr, kein Prozess)

pub enum LeiterRolle { Plan, Implement, Review }
pub enum RouterSchritt { Plan, Implement, Repair, Review } // repair -> LeiterRolle::Implement

pub struct Eintrag {
    pub tier: u8, pub backend: Backend, pub model: String,
    pub effort: Option<String>, pub auto: bool, pub rank: u32, pub source: Option<String>,
}
pub struct Leiter { pub start_tier: u8, pub eintraege: Vec<Eintrag> }

/// Nur ueber `laden` und `standard` erzeugbar (validiert). Das Lesen des Overrides
/// liegt in `router_kontext::politik_laden`.
pub struct Politik { /* privat */ }
impl Politik {
    pub fn laden(text: &str) -> Result<Politik, String>;   // quelle = Override
    pub fn standard() -> Result<Politik, String>;          // eingebettet, quelle = Eingebettet
    pub fn sha256(&self) -> &str;
    pub fn quelle(&self) -> PolitikQuelle;               // Eingebettet | Override
    pub fn leiter(&self, rolle: LeiterRolle, klasse: &str) -> &Leiter;
    pub fn stufe_von(&self, backend: Backend, model: &str) -> Option<u8>;
    pub fn stufe_nach_name(&self, name: &str) -> Option<u8>; // fuer P5 --max-tier NAME
}

pub struct Merkmale {
    pub repo_files: Option<u64>, pub repo_bytes: Option<u64>,
    pub tickets: Option<u64>, pub criteria: Option<u64>, pub write_paths: Option<u64>,
}
pub struct Messwert { pub n: u64, pub unknown: u64, pub median: Option<u64>, pub p80: Option<u64> }
pub struct Ausgaben { pub usd: u64, pub usd_unbekannt: bool, pub equiv: u64, pub equiv_unbekannt: bool }
pub enum KontingentQuelle { NichtAbgefragt, Snapshot { observed_at: u64 } }
pub enum MessQuelle { Kettenbericht { ketten: usize }, KeinLedger }

pub struct Kontext<'a> {
    pub klasse: String,                          // subscription | external | local
    pub datenklasse: Vertraulichkeitsklasse,     // konfig::klasse_parsen(&klasse)
    pub zugriff: String,                         // write | exec
    pub merkmale: Merkmale,
    pub preise: &'a PreisTabelle,
    pub effort_stufen: fn(Backend) -> &'static [&'static str], // effort::stufen_fuer
    pub kontingente: BTreeMap<String, String>,   // Backend-Name -> Status; fehlt = "unknown"
    pub kontingent_quelle: KontingentQuelle,
    pub messwerte: BTreeMap<String, Messwert>,   // "<rolle>/<id>"
    pub mess_quelle: MessQuelle,
    pub pins: [Option<Rolle>; 3],                // plan, implement, review
    pub effort_override: [Option<String>; 3],
    pub max_tier: Option<u8>,
    pub allow_escalation: Vec<(Backend, String)>, // (backend, model), exakt; Effort zaehlt nicht
    pub budget_micro_usd: Option<u64>,
    pub budget_equiv_micro_usd: Option<u64>,
    pub ausgaben: Ausgaben,
}

pub struct Wahl { pub backend: Backend, pub model: Option<String>, pub effort: Option<String>, pub tier: Option<u8> }
impl Wahl {
    pub fn id(&self) -> String;     // backend[:model][@effort]
    pub fn rolle(&self) -> Rolle;   // genau das, was schritt::vorbereiten bindet
}

pub enum Anlass {
    Initial,
    PlanRetry { vorher: Wahl },
    Eskalation { vorher: Wahl },
    Wiederholung { vorher: Wahl },
}
pub struct Anfrage {
    pub schritt: RouterSchritt,
    pub versuch: u64,
    pub runde: Option<u64>,               // nur review
    pub anlass: Anlass,
    pub umsetzer: Option<Wahl>,           // Pflicht bei review
    pub klasse_erzwungen: Option<String>, // erklaeren und Startpruefung von P4
}

pub enum Ergebnis { Gewaehlt(Wahl), Gepinnt(Wahl), Blockiert(&'static str) }
pub struct Kandidat { /* Eintrag oder Pin, Messwert, Schaetzungen, Schaetzbasis, gefiltert: Option<&'static str> */ }
pub struct Entscheidung { /* Felder wie das JSON unten */ }
impl Entscheidung { pub fn json(&self) -> serde_json::Value; pub fn ergebnis(&self) -> &Ergebnis; }

pub fn waehle(p: &Politik, k: &Kontext, a: &Anfrage) -> Result<Entscheidung, String>; // Err nur bei Aufruffehlern
pub fn erklaeren(p: &Politik, k: &Kontext) -> serde_json::Value;
pub fn plan_merkmale(plan: &Plan) -> (u64, u64, u64); // tickets, criteria, write_paths
```

`Grundlage` ist `kalnor_protokoll::ereignis::Grundlage` (`measured`,
`unmeasured_start_order`).

## Kontextschicht

`crates/kalnor/src/kette/router_kontext.rs`. Die Schicht ist dünn, hat
Ein- und Ausgabe und ist vom reinen Modul getrennt.

| Funktion | Quelle | Verhalten |
|---|---|---|
| `ordner_merkmale(cwd)` | neu `arbeitskopie::stand::basis_zaehlen(ordner) -> BasisZahlen {dateien, bytes}`: derselbe Lauf wie `basis_baum`, gleiche Ignorierregeln und Grenzen, aber ohne Inhalts-Hash (liest keine Dateiinhalte). Für P4 zusätzlich `basis_baum(ordner) -> BasisBaum {sha256, dateien, bytes}`; `basis_baum_sha256` wird zur Hülle darum, Verhalten byte-gleich | jeder Fehler des Laufs (Grenzen 2 GiB und 200.000 Dateien, Ein- und Ausgabe, Git) ist ein Bedienfehler wie beim Kettenstart (`supervisor.rs:311-317`) |
| `messwerte(ledger, preise, politik)` | `ketten_laden_streng` plus `gruppen(.., "role_model")` | liefert die Abbildung und die Zahl der Ketten; jeder Lesefehler ist `Err` (siehe „Ledger“) |
| `kontingent_status(snapshot)` | `Option<&KontingenteSnapshot>` | Name über `Backend::name_normalisiert`; der erste Eintrag je Backend zählt; `None` ergibt `NichtAbgefragt` und alle Werte `unknown` |
| `erklaer_kontext(..)` | alles oben, `preise_laden(&konfig::preise())` je Aufruf in CLI **und** Web (nicht `AppState.preise`, das beim Serverstart geladen wird), `effort::stufen_fuer`, `konfig::klasse_parsen` | Zugriff `write`, keine Pins, kein Override, kein `max_tier`, leeres `allow_escalation`, keine Budgets, Ausgaben 0 |

- **Kontingente in P3**: `Kontingente::laden` legt den Datenordner an, schreibt je
  Backend `quota_observed` ins Ledger, startet `codex app-server` und fragt
  deepseek, kimi und lokale Server über das Netz ab (`kontingente.rs:83`, `:156`).
  `chain route` ruft es deshalb nicht auf (`NichtAbgefragt`). Nach O9 liest
  `chain route` die Kontingente erst in P5, dann lesend aus dem Ledger („Ausblick
  P5“); der Snapshot über `Kontingente::laden(false)` gilt nach O8 nur für den
  Kettenstart in P4 („Ausblick P4“).
- **Skala der Auslastung**: Der Router liest nur `status` (`ok`, `low`, `empty`,
  `exhausted`, `unknown`), nie `utilization` oder `used_per_mille`. Die Schwellen
  bleiben in `aktualisiere_snapshot` (`kontingente.rs:864`). Befund 5 des Entwurfs
  bleibt damit ausgespart.
- Der Status gilt je Backend, nicht je Modell. Ein abgewiesenes Modellfenster
  sperrt das ganze Backend (Annahme A6).
- **Klasse**: nur `--class`. `confidentiality.json` nutzen Ketten nicht.
- **Ledger**: CLI und Web über `router_kontext::ledger_lesen`. Es öffnet über den
  vorhandenen Nur-Lesen-Pfad `SqliteLedger::oeffnen_nur_lesen`, wie `chain report`
  (Entscheidung 9); im Ledger-Crate gibt es dafür keine Sonderfunktion und keinen
  `unsafe`-Code. Weil `oeffnen_nur_lesen` mit `is_file()` jeden Zugriffsfehler als
  „fehlt“ meldet, prüft `ledger_lesen` vorher die Metadaten von `ledger.sqlite`: Nur
  `NotFound` ist fehlend (`no_ledger`); jeder andere Fehler (fehlende Rechte, Eintrag
  ist keine Datei) ist ein Fehler (CLI Exit 1, Web 500 ohne Pfad). Das Lesen legt keine
  Ereignisse an und ändert `ledger.sqlite` nicht; SQLite verwaltet im WAL-Modus
  aber die Hilfsdateien `ledger.sqlite-wal` und `ledger.sqlite-shm` selbst und legt sie
  bei einem geschlossenen Ledger leer an, wie heute bei `chain report`. Ein fehlendes
  Ledger bleibt `no_ledger` ohne neue Datei. Den Datenordner bestimmt die CLI mit
  `konfig::daten_verzeichnis_lesend()`, also ohne `migriere_datenordner`
  (`sitzungen` und `arbeitskopien` werden nicht umbenannt).
- **Strenger Ladepfad**: `ketten_laden` überspringt heute Ketten, deren
  `kette_json_mit` scheitert (`auswertung.rs:564`), und `schritt_json` ersetzt
  einen Lesefehler des Schrittlaufs durch leere Ereignisse
  (`auswertung.rs:92`, `unwrap_or_default`). Die Erklärung würde dann mit
  unvollständigen Messwerten und statischen Ersatzschätzungen rechnen. P3 baut
  daneben `ketten_laden_streng(ledger, preise, last)`: dieselbe Auswahl ohne
  `since`, aber jeder Fehler von `kette_json_mit` und jeder Lesefehler eines
  verknüpften Schrittlaufs bricht mit `Err` ab. `chain report` und
  `GET /api/chains/report` bleiben unverändert tolerant.

## Lesende Funktion `chain.route`

### CLI

```
kalnor chain route --explain [--cwd DIR] [--class subscription|external|local] [--json]
```

(Stand P3; seit P5 kommen die Flags des Probelaufs dazu, siehe „Umsetzung P5“.)

- Neu: `ChainBefehl::Route(ChainRouteArgs)` in `cli.rs` mit Hilfetext
  `HILFE_BLATT`, Aufruf in `main.rs`, Ausführung `kette::befehl::route`.
- `--explain` ist Pflicht. Ohne ihn ist es ein Bedienfehler mit Hinweis (Exit 2),
  damit P5 weitere Modi ergänzen kann.
- `--class` hat die Werte wie `chain run`, Standard `subscription`. `--cwd` muss
  ein Verzeichnis sein und wird kanonisiert. Ohne `--cwd` sind die
  Ordnermerkmale unbekannt; der aktuelle Ordner wird nicht gelesen.
- Exit 0 auch dann, wenn Entscheidungen `blocked` sind, denn die Erklärung ist
  gelungen.
- Exit 2 (`Fehler::Bedienung`) bei fehlendem `--explain`, ungültigem `--cwd`,
  ungültigem Override von `router.v1.json` und bei jedem Fehler des Ordnerlaufs
  (Grenzen, Ein- und Ausgabe, Git). Das entspricht `chain run`
  (`supervisor.rs:311-317`).
- Ein Fehler der Preistabelle (`Fehler::Preis`) oder ein Lesefehler am Ledger
  endet mit dem Exitcode seiner Fehlerklasse (1, `fehler.rs:59`), wie bei
  `chain report`.

### Web

```
GET /api/chains/route[?cwd=DIR][&class=subscription|external|local]
```

(Stand P3; seit P5 kommen die Parameter des Probelaufs dazu, siehe „Umsetzung P5“.)

- Statische Route vor `/api/chains/{id}`, wie `report` (`routen()`,
  `web/ketten.rs:56`).
- Erlaubt sind nur die Parameter `cwd` und `class`, nicht leer, sonst 400 mit
  `Eingabe ungültig: <name>` (Muster `bericht_parameter`). `cwd` prüft
  `pruefe_cwd` (absolut, unter `HOME`, nicht im Datenordner).
- Die Arbeit läuft in `spawn_blocking`: Politik und Preise je Anfrage über
  `politik_laden()` (wie `Belegung::mit_override()` in `GET /api/chains/defaults`)
  und `preise_laden(&konfig::preise())`, Ordnerlauf, Messwerte, `erklaeren`. So
  gelten in CLI und Web dieselben Dateistände, auch nach einer Änderung nach dem
  Serverstart. Ein Fehler des Ordnerlaufs ergibt 400 mit
  `Eingabe ungültig: cwd` und der Meldung (wie Exit 2 der CLI).
- Antwort 200 mit **demselben JSON** wie `chain route --explain --json`. 500 bei
  ungültiger Politik, mit deutscher Meldung und Audit wie
  `GET /api/chains/defaults`. Sonstige Serverfehler über `serverfehler`.

### Ansicht

Beide Oberflächen (CLI und Web) decken jede Funktion ab.
P3 liefert eine schlichte, rein lesende Ansicht; Bedienelemente für Flags folgen
mit P5.

- Ort: Dialog „Neuer Lauf“, Modus Kette (`web/app.js`, Abschnitt „Neuer Lauf:
  Modus Kette“), aufklappbarer Abschnitt „Router-Vorschau“.
- Ein Knopf „Vorschau laden“ ruft `GET /api/chains/route` mit `cwd` und `class`
  des Dialogs auf, nicht automatisch bei jeder Eingabe.
- Kopfzeile wie die Textausgabe der CLI. Tabelle je Entscheidung: Schritt,
  Versuch bzw. Runde, Anlass, Klasse, Ergebnis, Wahl mit Stufe bzw. deutscher
  Grund, Grundlage. Die Kandidaten einer Entscheidung sind aufklappbar (Stufe,
  ID, Rang, Gegenwert in USD, deutscher Filtertext).
- Hinweistext: In P3 beeinflusst die Vorschau den Lauf nicht.
- Texte nur über `textContent`; Fehler der Route erscheinen als Meldung im
  Abschnitt.

### Seiteneffekte

`chain.route` schreibt nichts: keine Ledger-Ereignisse, keine Änderung am Ledger
(`ledger.sqlite` bleibt byte-gleich), keine sonstigen Dateien im Daten- oder
Konfigurationsordner, keine Reservierung; ein fehlender Datenordner wird nicht
angelegt. Einzige Ausnahme sind die von SQLite verwalteten, leeren Hilfsdateien
`ledger.sqlite-wal` und `ledger.sqlite-shm`, die das lesende Öffnen eines
WAL-Ledgers anlegen darf (Entscheidung 9). Es startet keinen Lauf, kein
Backend und keinen Modellprozess, und es macht keine Netzabfrage. Die einzigen
Hilfsprozesse sind die lesenden Git-Aufrufe des Zähllaufs, und nur mit `cwd`:
`git rev-parse --is-inside-work-tree` (`arbeitskopie/src/aenderungen.rs:787`)
und `git check-ignore`.

### JSON der Erklärung

```json
{
  "policy": { "source": "embedded", "sha256": "<64 hex>" },
  "class": "subscription",
  "access": "write",
  "pins": { "plan": null, "implement": null, "review": null },
  "effort_overrides": { "plan": null, "implement": null, "review": null },
  "limits": { "max_tier": null, "allow_escalation": [], "budget_micro_usd": null, "budget_equiv_micro_usd": null },
  "spent": { "micro_usd": 0, "micro_usd_unknown": false, "equiv_micro_usd": 0, "equiv_micro_usd_unknown": false },
  "features": { "repo_files": 5, "repo_bytes": 3120, "tickets": null, "criteria": null, "write_paths": null },
  "quota": { "source": "not_queried", "status": { "claude": "unknown", "codex": "unknown", "deepseek": "unknown", "kimi": "unknown", "local": "unknown" } },
  "measurements": { "source": "chain_report", "chains": 0, "last_chains": 50, "min_samples": 5 },
  "decisions": [ "<Entscheidung>", "..." ]
}
```

`policy.source` ist `embedded` oder `override`, ohne Pfad. `quota.source` ist
`not_queried`, `snapshot` oder (seit P5, `chain route`) `ledger`. `measurements.source` ist `chain_report` oder
`no_ledger`. `limits.allow_escalation` ist eine sortierte Liste von
`backend:model`.

Eine Entscheidung (`Entscheidung::json`, auch die Grundlage für P4), hier
Nr. 3 aus der Tabelle unten:

```json
{
  "step": "implement",
  "attempt": 1,
  "round": null,
  "reason": "initial",
  "previous": null,
  "task_class": "routine",
  "task_class_source": "forced",
  "task_class_feature": null,
  "builder": null,
  "outcome": "chosen",
  "chosen": { "id": "codex:gpt-6-luna", "backend": "codex", "model": "gpt-6-luna", "effort": null, "tier": 1 },
  "blocked_reason": null,
  "fallback": null,
  "fallback_cause": null,
  "basis": "unmeasured_start_order",
  "candidates": [
    { "id": "codex:gpt-6-luna", "backend": "codex", "model": "gpt-6-luna", "effort": null, "tier": 1, "rank": 1, "auto": true, "measured": null, "estimate_equiv_micro_usd": 20000, "estimate_micro_usd": 0, "estimate_basis": "static", "filtered": null },
    { "id": "claude:claude-haiku-5-5", "backend": "claude", "model": "claude-haiku-5-5", "effort": null, "tier": 1, "rank": 4, "auto": true, "measured": null, "estimate_equiv_micro_usd": 100000, "estimate_micro_usd": 0, "estimate_basis": "static", "filtered": null },
    { "id": "deepseek:deepseek-flash", "backend": "deepseek", "model": "deepseek-flash", "effort": null, "tier": 1, "rank": 5, "auto": true, "measured": null, "estimate_equiv_micro_usd": 43200, "estimate_micro_usd": 43200, "estimate_basis": "static", "filtered": "class_not_allowed" },
    { "id": "deepseek:deepseek-v4-pro", "backend": "deepseek", "model": "deepseek-v4-pro", "effort": null, "tier": 2, "rank": 2, "auto": true, "measured": null, "estimate_equiv_micro_usd": 165440, "estimate_micro_usd": 165440, "estimate_basis": "static", "filtered": "class_not_allowed" },
    { "id": "claude:claude-sonnet-5-5@medium", "backend": "claude", "model": "claude-sonnet-5-5", "effort": "medium", "tier": 2, "rank": 3, "auto": true, "measured": null, "estimate_equiv_micro_usd": 360000, "estimate_micro_usd": 0, "estimate_basis": "static", "filtered": null }
  ],
  "policy_sha256": "<64 hex>"
}
```

Feldwerte:

| Feld | Werte |
|---|---|
| `step` | `plan`, `implement`, `repair`, `review` |
| `attempt` | plan 1 oder 2; review 1 oder 2 je Runde; implement 1; repair = Nummer der Reparatur (1) |
| `round` | Review-Runde 1 oder 2, sonst `null` |
| `fallback_cause` | bei `fallback` ein Filtercode oder `top_tier`, sonst `null` |
| `reason` | `initial`, `plan_retry`, `escalation`, `repeat` |
| `previous`, `builder`, `chosen` | `{id, backend, model, effort, tier}` oder `null` |
| `task_class_source` | `features`, `unknown_default`, `forced` (auch bei `pinned`, Ablauf Schritt 2) |
| `outcome` | `chosen`, `pinned`, `blocked` |
| `blocked_reason` | ein Filtercode oder `no_candidate`, `top_tier`, `unknown_cost_usd`, `unknown_cost_equiv`, `previous_not_in_ladder` |
| `fallback` | `null`, `above_start_tier`, `below_start_tier`, `same_tier` |
| `basis` | `measured`, `unmeasured_start_order`; bei `pinned` und `blocked` `null` |
| `measured` | `{n, unknown, median_micro_usd, p80_micro_usd}`, sobald es den Schlüssel gibt, sonst `null` |
| `estimate_basis` | `measured_p80` oder `static`; Schätzwerte sind `null`, wenn unbekannt |
| `filtered` | `null` oder ein Code aus der Filtertabelle |
| `tier`, `rank`, `auto` (Kandidat) | bei einem Pin sind `rank` und `auto` `null`, `tier` ist `null`, wenn die Stufe unbekannt ist |

### Szenarien der Erklärung

`erklaeren` ruft `waehle` in dieser festen Folge auf. Fällt eine Voraussetzung aus
(sie ist nicht `chosen`), entfallen die abhängigen Einträge.

1. plan, Versuch 1, `initial`; Klasse aus den Merkmalen.
2. plan, Versuch 2, `plan_retry` (vorher = 1).
3. bis 6. Arbeitsklasse `routine` (`forced`): implement `initial`, review Runde 1
   `initial` (Umsetzer = 3), repair `escalation` (vorher = 3), review Runde 2
   `initial` (Umsetzer = 5).
7. bis 10. dasselbe für `hard`.

### Erwartete Erklärung der Startwerte

Voraussetzungen: Klasse `subscription`, Zugriff `write`, kleiner Ordner
(`repo_files` 5, `repo_bytes` unter 2 MiB), keine Messwerte, Kontingente nicht
abgefragt, keine Grenzen. Diese Tabelle ist der goldene Test.

| Nr. | Schritt | Anlass | Klasse | Ergebnis | Wahl / Grund | Rückfall |
|---|---|---|---|---|---|---|
| 1 | plan, V1 | initial | small | chosen | `claude:claude-sonnet-5-5` (Stufe 2) | – |
| 2 | plan, V2 | plan_retry | small | chosen | `claude:claude-opus-5-5@high` (Stufe 3) | – |
| 3 | implement | initial | routine | chosen | `codex:gpt-6-luna` (Stufe 1) | – |
| 4 | review R1 | initial | routine | chosen | `claude:claude-sonnet-5-5` (Stufe 2) | – |
| 5 | repair | escalation | routine | chosen | `claude:claude-sonnet-5-5@medium` (Stufe 2) | – |
| 6 | review R2 | initial | routine | chosen | `codex:gpt-6.1-sol@high` (Stufe 2) | – |
| 7 | implement | initial | hard | chosen | `claude:claude-sonnet-5-5@high` (Stufe 2) | – |
| 8 | review R1 | initial | hard | chosen | `codex:gpt-6.1-sol@high` (Stufe 2) | `below_start_tier`, Ursache `same_backend_as_builder` |
| 9 | repair | escalation | hard | blocked | `no_reviewer` (Opus hätte keinen Reviewer anderen Backends ab Stufe 3) | – |
| 10 | review R2 | – | hard | entfällt | – | – |

Grundlage bei allen gewählten Einträgen `unmeasured_start_order`, bei Nr. 9
`null`. Mit großem Ordner (`repo_files >= 100`)
gilt für den Planer: Nr. 1 ist `claude:claude-opus-5-5@high`. Nr. 2 fällt auf
denselben Eintrag zurück (`same_tier`, Ursache `not_auto`, weil Fable beim
Planer-Retry nie zulässig ist, Annahme A3).

### Textausgabe

Ohne `--json` gibt es deutschen Text mit demselben Inhalt:

- eine Kopfzeile mit Politik (Quelle, die ersten 12 Hexzeichen von `sha256`),
  Klasse, Zugriff, Merkmalen, Kontingentquelle und Zahl der Ketten;
- je Entscheidung eine Zeile mit Schritt, Versuch oder Runde, Anlass, Klasse,
  Wahl, Stufe und Grundlage, bzw. dem deutschen Grund;
- je Kandidat eine Zeile mit Stufe, ID, Rang, Gegenwert in USD (zwei
  Nachkommastellen) und deutschem Filtertext aus der Filtertabelle.

Die Textform ist nicht vertraglich, Tests prüfen das JSON. Steuerzeichen werden
wie in `chain status` entschärft.

## Vertrauen

- `router.v1.json` und ihr Override sind Konfiguration des Nutzers und gelten als
  vertrauenswürdig, wie `chains.v1.json`. Der Konfigurationsordner muss außerhalb
  der Schreibwurzeln der Modelle liegen (`schreibwurzeln_pruefen`; ein Arbeitsverzeichnis,
  das ihn nur enthält, wird in der Hülle ausgeblendet). Ein ungültiger Override fällt nie still auf den
  Standard zurück.
- Modellausgaben und Projektinhalte beeinflussen die Wahl **nur** über diese
  Zahlen:
  - `repo_files` und `repo_bytes`: Host-Zählung des Basis-Baums;
  - `tickets`, `criteria` und `write_paths`: Zählungen am host-validierten Plan.

  Texte gehen nie ein: kein Auftrag, keine Plantexte, Kriterien oder Pfadnamen,
  kein Review- oder Modell-JSON, keine Prüfausgaben. `Kontext` hat dafür kein
  Feld; die Regel ist damit strukturell gesichert.
- Die Wirkung dieser Zahlen ist begrenzt: Sie verschieben nur zwischen unterer
  und oberer Aufgabenklasse. Begrenzt wird das durch `auto`, `--max-tier`, die
  Budgets und die Schwellen in der Nutzerkonfiguration.
- Der Auslöser der Eskalation ist das Host-Urteil `repair` aus dem strukturierten
  Review. Ein Reviewer kann eine Reparatur und damit eine Eskalation provozieren,
  wie heute eine Reparatur. Das ist begrenzt auf eine Reparatur, auf `auto` und
  `--max-tier`, die Budgets und für Fable auf das Flag.
- Messwerte und Kontingente sind Host-Daten (Ledger, Preistabelle, Snapshot).
  Messwerte ordnen Kosten und gehen über die Budgetschätzung in die Filter 13
  bis 15 ein; Kontingente schließen über Filter 11 aus. Stufe, Klasse und Leiter
  ändern beide nie.
- Ab P4 fällt die Entscheidung vor `schritt::vorbereiten` (`kette/schritt.rs:173`,
  einziger Aufrufer `supervisor.rs:677`). Die Freigabe bindet Backend, Modell und
  Effort von `Wahl::rolle()` (`kette/freigabe.rs:104`). Ein Wechsel danach ist
  ausgeschlossen.

## Folgen der Startwerte

1. **Planer**: Kleine Ordner plant Sonnet, große Opus (wie eigene Wunsch für die
   feste Belegung). Sol plant nur als billigerer Ersatz, wenn Opus ausfällt.
2. **Umsetzer `routine`**: Luna. In `subscription` mit `--access exec` Haiku,
   Reviewer Luna, denn Filter 5 gilt nicht für Reviewer (`rollen.rs:303-305`).
   In `external` mit erschöpftem codex-Kontingent Haiku, Reviewer
   deepseek-flash.
3. **Abo-Kontingent in `subscription`**: Ein erschöpftes claude- oder
   codex-Kontingent blockiert jede Umsetzer-Wahl (`no_candidate`), denn jeder
   Umsetzer braucht einen Reviewer des jeweils anderen Abo-Backends und deepseek
   ist in dieser Klasse nicht zulässig. Beispiel codex erschöpft: Luna scheitert
   an Filter 11, Haiku und Sonnet an Filter 12 (Reviewer nur Luna oder Sol, beide
   erschöpft). `user_rules.codex_quota` („übernimmt claude-sonnet-5-5“) ist unter
   Entscheidung 4 in keiner Klasse erfüllbar (Widersprüche, O4). Nach O4 startet
   die Kette dann nicht und nennt die Auswege (`--route fixed`, feste Rollen,
   `--class external`).
4. **Reviewer**: Die Ergebnisse decken sich mit `reviewer_pairing`. Ein
   codex-Umsetzer bekommt in `routine` Sonnet, in `hard` Opus, ein claude-Umsetzer
   Sol.
5. **Klasse `hard`**: Die Eskalation ist immer blockiert (`no_reviewer`). Die
   Startordnung kennt kein Modell eines anderen Anbieters ab Stufe 3, das Opus
   prüfen dürfte (Entscheidung 4). Nach O1 repariert P4 dann auf gleicher Stufe
   mit demselben Umsetzer (`repeat`, wie R21); ohne diese Regel hätte eine
   schwere Kette mit `--route auto` keine Reparatur.
6. **Fable** ist mit den Startwerten nie erreichbar, auch nicht mit
   `--allow-escalation`: Erste Wahl und Planer-Retry lassen nur `auto` zu
   (Filter 2, A3), als Umsetzer fehlt ihm ein Reviewer anderen Backends ab Stufe 4
   (Filter 12), und Reviewer eskalieren nicht. Das Flag wirkt erst mit einer
   Politik, die einen solchen Reviewer führt. Nach O3 schaltet das Flag den
   Planer-Retry nie frei.
7. **Klasse `external`**: deepseek-flash ist nur billigerer Ersatz (Planer
   `small`, Reviewer `routine`) oder letzte Wahl auf Stufe 1 (Umsetzer
   `routine`). `deepseek-v4-pro`, Umsetzer der festen Belegung, steht nach O7 auf
   Stufe 2 der Umsetzer-Leitern:
   - `hard`: erste Wahl (Rang 1, Startstufe 2), Reviewer Opus (`review.hard`);
     Sonnet und Sol sind dort nur Ersatz, etwa bei erschöpftem claude-Kontingent
     (Sonnet `quota_exhausted`, v4-pro bleibt);
   - `routine`: Luna bleibt erste Wahl, v4-pro ist die Eskalation auf Stufe 2
     (vor Sonnet), Reviewer Sonnet; flash scheitert an
     `same_backend_as_builder`, Luna und Haiku an `below_builder_tier`;
   - sind claude und codex erschöpft, hat v4-pro keinen Reviewer
     (`no_reviewer`), denn deepseek-flash liegt unter Stufe 2;
   - gemessen entscheidet der Median: Ist Sonnet gemessen billiger, gewinnt es
     (Abschnitt „Auswahl“);
   - `subscription` bleibt unverändert: Filter 4 filtert das Backend `deepseek`
     (Vertraulichkeit) als `class_not_allowed` vor jedem anderen Grund aus. Die
     Wahl in `subscription` ist byte-gleich der Tabelle „Erwartete Erklärung der
     Startwerte“; nur die Kandidatenliste der Umsetzer-Entscheidungen führt v4-pro
     als gefilterten Eintrag;
   - ein gepinnter v4-pro-Umsetzer hat jetzt eine bekannte Stufe 2 (A13): Der
     Reviewer muss mindestens auf Stufe 2 liegen, in `hard` also nicht mehr auf
     der Startstufe 3. Sol als Reviewer ist damit zulässig, wie in der festen
     Belegung von `external`.
8. **Klasse `local`**: Lokale Modelle stehen in keiner Leiter, alle übrigen
   Einträge scheitern an Filter 4. Jede Entscheidung endet mit `no_candidate`, alle
   Rollen bleiben Pflichtangabe wie heute.
9. **Pins im Router-Modus** (A14): Ein gepinnter Umsetzer ab Stufe 3 startet in
   `subscription` nicht mehr, außer mit einem gepinnten Reviewer anderen Backends
   ohne bekannte Stufe (etwa `--review codex`). Beispiel Opus als Umsetzer
   (`--implement claude:claude-opus-5-5`): Mit gerouteter Review ergibt das
   `no_reviewer` (Sol liegt unter Stufe 3, Fable ist nicht `auto`), mit
   `--review codex:gpt-6.1-sol` `pinned_reviewer_conflict`. In R21 prüfte Sol
   diese Belegung. Ausweg ist `--route fixed` (O10).

## Widersprüche im Bestand

Diese Widersprüche werden nicht still aufgelöst, sondern hier mit Quelle
festgehalten:

- **Preise von Luna und Sol**: Die Kostentexte in `routing.start.json` sagen
  „API-Listenpreis GPT-6 Luna in keiner Quelle in USD“ und „GPT-6.1 Sol keine
  Credit-/USD-Angabe“. `prices.v3.json` (Abruf 2026-11-13) führt 0,1/0,5 bzw.
  2/10 USD. Die Spec rechnet mit `prices.v3.json`, der operativen Quelle des
  Ledgers; der Text in `routing.start.json` ist nachzuziehen.
- **Haiku als Umsetzer**: `routing.start.json` sagt „Haiku nur Tests und Doku“,
  Entscheidung 2 lässt Haiku als erste Stufe zu. Der Router kann „Tests und
  Doku“ nicht erkennen (keine Planmerkmale dafür). Für ihn gilt Entscheidung 2.
- **deepseek-flash**: `routing.start.json` nennt „effort low“, `effort.rs:29` lässt
  für deepseek keinen Effort zu. Die Leiter führt `null`; die Messung 33/33 lief
  mit einer anderen Stellgröße.
- **Bei erschöpftem codex-Kontingent**: `user_rules.codex_quota`
  (`routing.start.json:1967`) sagt „übernimmt claude-sonnet-5-5“. Nach
  Entscheidung 4 braucht ein claude-Umsetzer einen Reviewer anderen Backends ab
  seiner Stufe; das ist in `subscription` nur Sol (codex, erschöpft), in
  `external` gibt es keinen ab Stufe 2. Sonnet ist also nie wählbar. Für den
  Router gilt Entscheidung 4 (Folgen, Punkt 3; O4). Maintainer hat entschieden (O4):
  `user_rules.codex_quota` ist in `config/routing.start.json` als überholt
  gekennzeichnet (neues Feld `user_rules.codex_quota_status`, der ursprüngliche Text bleibt stehen).
- **Haiku-Langprompt-Tarif (aufgelöst, O11)**: `prices.v3.json` führt für
  `claude-haiku-5-5` seit 2026-11-14 zwei Fenster nach Promptlänge (bis
  100.000 Tokens 0,10/0,50, darüber 0,50/2,50 USD je 1M; `prompt_tokens_over`).
  Die Abrechnung und damit die Messwerte wählen das Fenster je Request. Die
  statische Schätzung kennt nur Summen je Schritt (Profil `implement`: 440K
  Prompt-Tokens über mehrere Requests) und nimmt deshalb wie bei den
  Zeitfenstern das teurere Fenster als Obergrenze (A7): Haiku schätzt jetzt
  33.000 / 100.000 / 36.000 statt 6.600 / 20.000 / 7.200. Die Reihenfolge der
  Wahl ändert sich ohne Messwerte nicht (Rang); das Budget-Gate rechnet Haiku
  bis zu ersten Messwerten vorsichtiger.

## Pflichttests

**Unit-Tests ohne Prozesse** (`router.rs`; Politik, Kontext und Preistabelle als
Testdaten):

1. Die eingebettete Politik ist gültig und entspricht den Tabellen dieser Spec
   (Stufen, Startstufen, Einträge, Effort, `auto`, Rang).
2. Ungültige Politiken werden abgelehnt, je Mutation ein Fall:
   - `version` ≠ 1, ein unbekannter Schlüssel, eine fehlende Leiter oder Klasse,
     eine leere Leiter;
   - ein unbekanntes Backend; ein Modell leer, mit Leerzeichen oder mit
     führendem `-`;
   - `deepseek@low`, `codex@max`, `local@xhigh`;
   - eine Stufe nicht in `tiers`, `tiers` mit Lücke, eine Leiter mit Stufenlücke,
     `start_tier` nicht in der Leiter;
   - doppeltes `(backend, model)` oder doppelter `rank` in einer Leiter, eine
     abweichende Stufe für dasselbe Modell;
   - `never_auto` trifft einen Eintrag mit `auto: true`, `local` mit `auto: true`;
   - ein unbekannter `block_status`, `min_samples` 0, `last_chains` 0 oder 101,
     eine Schwelle 0, `reviewer.other_backend: false`.
3. Ein Override ersetzt die Politik vollständig (über `laden`); `sha256` und
   `quelle` ändern sich.
4. Aufgabenklasse:
   - jede Schwelle genau erreicht ergibt die obere Klasse, eins darunter die
     untere;
   - ein unbekanntes Merkmal ohne Treffer ergibt `when_unknown`, unbekannt mit
     Treffer eines anderen ergibt die obere Klasse;
   - eine Schwelle `null` wird übergangen;
   - `task_class_feature` folgt der festen Reihenfolge.
5. Erste Wahl, `implement.routine`:
   - `subscription` ergibt Luna;
   - `subscription` mit codex `exhausted` ergibt `no_candidate` (Luna
     `quota_exhausted`, Haiku und Sonnet `no_reviewer`); ebenso mit claude
     `exhausted`;
   - `subscription` mit `--access exec` ergibt Haiku (Luna `codex_exec`, Reviewer
     Luna zulässig);
   - `external` mit codex `exhausted` ergibt Haiku (Reviewer deepseek-flash);
   - `external` mit claude erschöpft und `--access exec` ergibt deepseek-flash
     (Reviewer Sol);
   - `external` mit claude und codex erschöpft ergibt `no_candidate`, weil
     deepseek-flash an `no_reviewer` scheitert;
   - `local` ergibt `no_candidate`;
   - deepseek-v4-pro (O7): Stufe 2 und auf Stufe 2 der billigste Umsetzer
     (statisch 165.440), in keiner Review-Leiter; `external` `hard` wählt v4-pro
     mit Reviewer Opus, `routine` eskaliert von Luna auf v4-pro mit Reviewer
     Sonnet (flash `same_backend_as_builder`, Luna und Haiku
     `below_builder_tier`); ohne claude-Kontingent bleibt v4-pro, ohne claude und
     codex ist es `no_reviewer`; gemessen entscheidet der Median; mit
     `budget_micro_usd` unter 165.440 filtert `over_budget_usd` v4-pro und Sonnet
     gewinnt (v4-pro ist der einzige Stufe-2-Umsetzer mit echten Kosten);
     gepinnt (Umsetzer v4-pro, Reviewer Sol, `hard`) ist die Belegung zulässig,
     ein Umsetzer ohne bekannte Stufe (kimi) ergibt dort
     `pinned_reviewer_conflict`;
     `subscription` filtert v4-pro mit `class_not_allowed` und wählt wie zuvor;
   - Testpolitik mit ganz gefilterter Startstufe und geeigneter höherer Stufe:
     `fallback: above_start_tier`, `fallback_cause` = Grund des ersten
     Kandidaten der Startstufe.
6. Startstufe: `plan.large` ergibt Opus, mit claude erschöpft Sol mit
   `below_start_tier`. `plan.small` ergibt Sonnet. `--max-tier 1` ergibt in
   `plan.small` Haiku mit `below_start_tier`. Mit der unveränderten
   Startpolitik, `plan.small`, Gegenwert-Budget 100.000, Sonnet ungemessen und
   Opus@high gemessen (n = 5, p80 50.000): Opus mit `fallback: above_start_tier`,
   Ursache `over_budget_equiv` (Abschnitt „Auswahl“).
7. Messung:
   - sind alle geeigneten Kandidaten einer Stufe gemessen, entscheidet der
     Median, auch gegen den Rang;
   - ist einer ungemessen, entscheidet der Rang;
   - bei gleichem Median entscheidet der Rang;
   - `n = min_samples - 1` gilt als ungemessen; unbekannte Kosten zählen nicht
     zu `n`.
8. Filterreihenfolge: Ein Kandidat mit mehreren Mängeln meldet den ersten
   (tabellengetrieben, je benachbartes Filterpaar ein Fall).
9. `auto: false` und `never_auto` werden bei `initial` (plan, implement, review)
   und `plan_retry` nie gewählt, auch nicht als einziger oder billigster
   Kandidat und auch nicht, wenn `allow_escalation` das Modell enthält.
10. Eskalation:
    - nur `+1`, auch wenn eine höhere Stufe gemessen billiger ist;
    - `top_tier`;
    - ohne Flag `needs_allow_escalation`, mit Flag Fable (Testpolitik mit einem
      Reviewer anderen Backends auf Stufe 4);
    - Flag und `--max-tier` unter der Stufe von Fable ergibt `above_max_tier`;
    - der Flag-Abgleich ist exakt `(backend, model)`: derselbe Modellname unter
      einem anderen Backend schaltet nicht frei, der Effort spielt keine Rolle;
    - blockiert durch `above_max_tier`, `over_budget_equiv`, `no_reviewer` oder
      `no_reviewer_in_budget`;
    - `blocked_reason` ist der Grund des ersten Kandidaten der Zielstufe;
    - ein gepinnter Umsetzer ergibt `pinned`;
    - `vorher` ohne Stufe ergibt `Err`.
11. Planer-Retry:
    - `+1`;
    - Rückfall `same_tier` bei `not_auto` (Fable, auch mit Flag, A3), bei
      `above_max_tier`, bei Budget und ohne höhere Stufe;
    - `vorher` selbst über Budget ergibt `blocked`;
    - `vorher` ohne Stufe ergibt `Err`;
    - die Kandidatenliste zeigt die Gründe des ersten Durchgangs.
12. Reviewer:
    - anderes Backend ist Pflicht, auch wo `chain_unabhaengig` dasselbe Backend
      mit zwei Modellen zuließe;
    - die Stufe ist mindestens die des Umsetzers;
    - Umsetzer ohne bekannte Stufe (Pin ohne Modell, lokales Modell, Modell
      außerhalb der Politik): Reviewer erst ab `start_tier` der Review-Leiter,
      kein `below_start_tier` (A13);
    - `pinned_reviewer_conflict` bei gepinntem Reviewer;
    - Runde 2 wählt neu gegen den neuen Umsetzer;
    - `repeat` in Review Versuch 2 prüft Filter 7 und 8 weiter.
13. Gepinnte Rollen (A14):
    - ein Pin ergibt `pinned` mit genau einem Kandidaten; Filter 1, 2, 3, 6 und
      11 greifen nicht (ein gepinntes Fable ist zulässig);
    - beide gepinnt, Sonnet und Haiku (beide claude): implement
      `pinned_reviewer_conflict`, review `same_backend_as_builder`;
    - beide gepinnt, Opus und Luna: implement `pinned_reviewer_conflict`, review
      `below_builder_tier`;
    - gepinnter Umsetzer Opus mit gerouteter Review in `subscription`:
      `no_reviewer`;
    - beide gepinnt, Umsetzer ohne bekannte Stufe (`local:unbekannt`) und
      Reviewer Luna, ohne Budget, Arbeitsklasse `routine`: implement
      `pinned_reviewer_conflict`, review `below_builder_tier` (Luna liegt unter
      `start_tier` 2, A13); mit `--review codex` (Stufe unbekannt) beide
      `pinned`;
    - Pin mit zu kleinem Restbudget: `over_budget_usd` bzw. `over_budget_equiv`;
      Pin ohne Preis bei gesetztem Budget: `no_price`, ohne Budget `pinned`;
      bisherige Kosten unbekannt: `unknown_cost_usd` bzw. `unknown_cost_equiv`;
    - gepinnter Umsetzer ohne Reviewer im Budget: `no_reviewer_in_budget`.
14. `repeat`: derselbe Eintrag; ist er gefiltert, ergibt das `blocked` mit seinem
    Grund; steht er nicht in der Leiter, `previous_not_in_ladder`.
15. Budget:
    - echtes Geld: Abo wird bei Ausgaben ≤ Budget nie gefiltert, auch bei
      Budget 0; bei Ausgaben über dem Budget auch Abo `over_budget_usd`;
    - API genau auf dem Rest ist geeignet, 1 Mikro-USD darüber ergibt
      `over_budget_usd`;
    - das Gegenwert-Budget filtert Abo;
    - bisherige Kosten unbekannt ergibt `unknown_cost_usd` bzw.
      `unknown_cost_equiv`;
    - ein Überlauf zählt als über dem Budget;
    - p80 statt statisch, sobald gemessen;
    - Reviewer im Budget: `implement.hard`, Gegenwert-Budget 400.000, Ausgaben 0.
      Sonnet@high (360.000) plus kleinster Reviewer Sol (132.000) liegt darüber,
      Sol als Umsetzer plus Opus (264.000) ebenso; Ergebnis `no_candidate`, Sonnet
      und Sol mit `no_reviewer_in_budget`. Bei 492.000 ist Sonnet geeignet.
16. Statische Schätzung:
    - die Startwerte der Tabelle oben;
    - deepseek nimmt das Maximum über die Fenster;
    - ohne Preiseintrag `no_price`;
    - `local` ist 0 ohne Eintrag;
    - openai bleibt bekannt trotz `cache_write: unknown`.
17. Effort-Override: ersetzt den Effort und filtert deepseek und kimi und bei
    `max` codex; der Messwert-Schlüssel nutzt den wirksamen Effort.
18. Determinismus:
    - zweimal derselbe Aufruf ergibt byte-gleiches JSON;
    - die Kandidatenfolge hängt nicht von der Reihenfolge in der Datei ab.
19. Vertrauen: Zwei Pläne mit gleichen Zählungen und anderen Texten ergeben
    gleiche `plan_merkmale` und gleiche Entscheidungen.
20. `erklaeren` ergibt für die Startwerte die Tabelle „Erwartete Erklärung der
    Startwerte“, auch in der Variante mit großem Ordner.
21. `kontingent_status`: Abbildung, fehlendes Backend `unknown`, `low` filtert
    nicht nach Standard, `quota_low`, wenn `low` in `block_status` steht.

**Zähllauf** (`crates/arbeitskopie/tests/stand.rs`):

- `basis_baum_sha256` ergibt für einen festen Probeordner (Inhalte, Rechte,
  Symlink, ignorierte Datei) einen Golden-Wert, der vor dem Umbau mit dem alten
  Code ermittelt wird, und bleibt danach byte-gleich. Die vorhandenen Tests
  (`stand.rs:97-125`) vergleichen nur relativ.
- `basis_zaehlen` liefert dieselben Zähler wie `basis_baum`, auch für ignorierte
  Pfade, und liest keine Inhalte: Eine Datei ohne Leserecht lässt `basis_zaehlen`
  gelingen, `basis_baum` nicht.

**Schema-Tests**:

- `schemas/router.schema.json` ist gültiges JSON Schema 2020-12 und offline
  baubar.
- Die eingebettete Politik besteht es.
- Die strukturellen Mutationen aus Test 2 scheitern schon am Schema. Die Regeln
  C1 bis C7 scheitern erst im Code, mit eigener Meldung.

**Parität und Struktur**:

- `ketten_oberflaeche_und_paritaet_mit_funktionen_md` (`crates/kalnor/tests/web.rs:6178`)
  wird erweitert:
  - Kennung `chain.route` mit `kalnor chain route` und
    `GET /api/chains/route`;
  - Unterbefehl `route`;
  - Routenpfad `"/api/chains/route"` in `web/ketten.rs`;
  - `web.md` nennt die Route;
  - `web/app.js` ruft `/api/chains/route` auf (Ansicht).
- Ein neuer Test vergleicht CLI und Web. Gleicher Daten- und
  Konfigurationsordner, gleiche `cwd` und Klasse ergeben dasselbe JSON
  (`chain route --explain --json` gegen `GET /api/chains/route`), auch nachdem
  nach dem Serverstart ein Preis-Override in `KALNOR_CONFIG` geändert wurde.
- `cli_namen_sind_englisch_und_ascii_ohne_aliase` (`tests/schnittstellen.rs:6`)
  bleibt grün.

**Erklärbefehl ohne Seiteneffekte** (Integration, echtes Binary, neue Datei
`tests/kette_route.rs`):

- Die Messwerte stammen aus einem Ledger mit nachgebauten Ketten (Muster
  `tests/kette_bericht.rs`), mindestens 5 Schritte eines Schlüssels. Die
  Entscheidung zeigt dann `basis: measured`.
- Daten- und Konfigurationsordner sind vorher und nachher gleich (Dateiliste,
  Größen, SHA-256, Zahl der Ereignisse); erlaubt sind ausschließlich die von SQLite
  verwalteten Hilfsdateien `ledger.sqlite-wal` und `ledger.sqlite-shm` (ein neues
  `-wal` ist leer), `ledger.sqlite` bleibt byte-gleich. Es gibt kein neues
  `quota_observed`, keine `chains/`, `pid/` oder `worktrees/`. Dasselbe gilt für die
  Web-Route (Vergleich ab dem fertig gestarteten Server, vor dem ersten Aufruf; die
  eigenen Dateien des Servers wie `web/` und `extern-usage.sqlite` entstehen schon
  beim Start) und für ein Ledger mit offenem Schreiber (Ereignisse über -wal und -shm
  gezählt).
- Zugriffsfehler sind kein fehlendes Ledger: `ledger.sqlite` als Verzeichnis und ein
  nicht zugreifbarer Datenordner ergeben CLI Exit 1 ohne Ausgabe und Web 500 ohne
  Pfad (`no_ledger` nur bei „Datei nicht gefunden“).
- Eine ungültige Preistabelle ergibt CLI Exit 1 und Web 500 ohne Pfad.
- Alte Unterordner (`sitzungen`, `arbeitskopien`) des Datenordners werden nicht
  migriert.
- Gefälschte `claude`- und `codex`-Programme im `PATH` schreiben beim Start eine
  Marke; die Marke fehlt danach.
- Ohne Ledger: Exit 0, `measurements.source: no_ledger`, keine Datei angelegt.
- Strenger Ladepfad: Ein Ereignis einer Kette und, in einem zweiten Fall, eines
  verknüpften Schrittlaufs lässt sich nicht deserialisieren (im Test per SQL
  eingefügt). `chain route --explain` endet mit Exit 1, das Web mit 500; es gibt
  keine Erklärung mit unvollständigen Messwerten. `chain report` über dasselbe
  Ledger verhält sich wie vorher.
- Mehr als 50 nachgebaute Ketten gemischter Klassen: Nur die neuesten 50 gehen
  in die Messwerte ein (globales Fenster, `measurements.chains` = 50).
- `chain report --by role_model` bleibt ein Bedienfehler (Exit 2), ebenso
  `GET /api/chains/report?by=role_model` (400).
- Ungültiger Override von `router.v1.json` (über `KALNOR_CONFIG`): Exit 2 mit
  Dateiname in der Meldung, Web 500. Das ist zugleich der fehlende Test für das
  Override-Laden über die Umgebung.
- Ohne `--explain`, mit ungültiger `--class` oder einem `--cwd`, der kein
  Ordner ist: Exit 2. Im Web ergibt `cwd` außerhalb von `HOME` oder ein
  unbekannter Parameter 400.

## Doku in P3

- `docs/funktionen.md`: neue Zeile `chain.route` mit
  `kalnor chain route --explain [--cwd DIR] [--class C] [--json]` und
  `GET /api/chains/route[?cwd=DIR][&class=C]` (dasselbe JSON) und der Ansicht
  „Router-Vorschau“ im Dialog „Neuer Lauf“, Modus Kette.
- `docs/cli.md`, Abschnitt „Auftragsketten“: `chain route`.
- `docs/web.md`: die Route und die Ansicht.
- `docs/auftragsketten-spec.md`, Abschnitt „Schnittstellen“: der Befehl und ein
  Verweis auf diese Spec.

## Ausblick P4 und P5

**P4: Supervisor.** P3 stellt dafür bereit: `router_kontext::politik_laden`,
`waehle`, `Wahl::rolle`, `Entscheidung::json`, `plan_merkmale`, `basis_baum`, `messwerte`
und `kontingent_status`.

- **Übergang** (P5 hat ihn vollzogen, siehe „Umsetzung P5“): P4 übernimmt `--route auto|fixed` mit dem Standard `fixed`. Erst
  P5 stellt mit `--max-tier`, `--allow-escalation` und `--budget-equiv-usd` auf
  `auto` um (Entscheidung 6). So bleibt `main` nach P4 allein im R21-Verhalten,
  und der Router wird erst Standard, wenn seine Schranken als Flags bereitstehen
  (Annahme A15).
- **Ersetzen**: Der Router ersetzt `self.rollen.plan`, `.implement` und
  `.review` an `supervisor.rs:916`, `:969`, `:1256` sowie `builder_rolle` an
  `:1326` und `:1390`. Die Entscheidung fällt je Aufruf von `lauf_schritt`
  (`:661`) und vor `schritt::vorbereiten`.
- **Anlässe**:
  - plan V2 nimmt `plan_retry`;
  - review V2 nimmt `repeat`;
  - Runde 2 nimmt `initial` mit neuem Umsetzer;
  - repair nimmt `escalation`. Ist sie blockiert, folgt
    `chain_ready(changes_remaining)` mit `note: escalation_blocked(<grund>)`,
    nach O1 stattdessen `repeat` auf gleicher Stufe.
- **Start**: Die Ordnermerkmale kommen aus demselben `basis_baum`-Lauf wie
  `base_tree_sha256`, ohne Mehrkosten. Messwerte werden einmal vor dem Start
  geholt (`ketten_laden_streng`); ein Lesefehler dabei ist ein Startfehler, die
  Laufzeit am echten Ledger ist ungemessen. Der Kontingent-Snapshot wird nach O8
  einmal vor dem Kettenstart über `Kontingente::laden(false)` geholt (schreibt
  `quota_observed`, bis 10 s je Anbieter), nicht vor jedem Schritt.
- **Fehlende Angaben**: Eine Rolle, die der Router nicht besetzen kann und die
  nicht gepinnt ist (etwa in Klasse `local`), ist ein Startfehler.
- **Erschöpftes Kontingent (O4)**: Findet der Router wegen eines erschöpften
  Kontingents keine zulässige Kombination (`no_candidate` der ersten Umsetzer-
  oder Reviewer-Wahl, Beispiel codex erschöpft in `subscription`, Folgen Punkt 3),
  startet die Kette nicht. Die Meldung ist ein Startfehler und nennt die Auswege:
  `--route fixed`, feste Rollen (`--plan`, `--implement`, `--review`) oder
  `--class external`. Wortlaut und Exitcode legt P4 fest; `user_rules.codex_quota`
  in `config/routing.start.json` ist bereits als überholt gekennzeichnet.
- **Pins beim Start**: Ist der Umsetzer gepinnt, ruft P4 vor dem Start
  `waehle(implement, initial)` mit `klasse_erzwungen` für beide Arbeitsklassen
  auf. Ist der Pin in
  keiner `pinned`, ist das ein Startfehler mit dem Grund; so läuft kein teurer
  Schritt, dessen Review unbesetzbar ist. Ist er nur in einer Klasse blockiert,
  fällt die Entscheidung nach dem Plan, und die Kette endet vor dem
  Umsetzer-Schritt. `Belegung::aufloesen` prüft im Modus `auto` nur Klasse und
  codex mit exec je Pin (Abschnitt „Gepinnte Rollen“).
- **Budget**: `Kosten` (`kette/schritt.rs:46`) bekommt einen Gegenwert-Teil.
  Abo-Läufe werden mit `projiziere_billing` zum Listenpreis gezählt. Dazu kommt
  die Beobachtung im Schritt für `budget_equiv`. Das Restbudget in der Freigabe
  bleibt echtes Geld. `vor_schritt` verliert im Modus `auto` die Bedingung
  `bekannt >= budget` (Abschnitt „Budget-Gate“). Pflichttest in P4: Ein
  API-Umsetzer verbraucht das USD-Budget genau, danach startet im Modus `auto`
  das Abo-Review; im Modus `fixed` endet die Kette wie heute mit `budget`.
- **Ereignisse** (Contract 0.19.0, additiv):
  - `routing_decision` im Ketten-Strom vor `chain_step_started`, nur nach der
    Reihenfolge der Appends. Eine gemeinsame Transaktion für Ketten-Ereignisse
    gibt es nicht (`supervisor.rs:523`).
  - Abbildung: `candidates` = IDs, `filtered_out` = `{candidate: id, reason: filtered}`
    (`GefilterterKandidat`, `ereignis.rs:787`), `chosen` = ID, `basis`,
    `policy_version` aus `policy_sha256`, `task_type` = `<rolle>.<klasse>`.
  - Offen für P4, weil der Vertrag es heute nicht abbildet
    (`schemas/event.schema.json:1095` ff.): `repair` fehlt im Enum `Schritt`
    (`ereignis.rs:767`); `scores` sind Promille, nicht Mikro-USD; `candidates`
    verlangt mindestens einen Eintrag, die Vorprüfung Budget liefert eine leere
    Liste; `basis` ist Pflicht und nicht `null`, bei `pinned` und `blocked` ist
    sie `null`. P4 erweitert den Vertrag oder schreibt `routing_decision` nur für
    `chosen`.
  - Weiter: `chain_started.router`, `role_spec` an den Schritt-Ereignissen,
    `chain_ready.note` mit `escalation_blocked(...)`.
- `--max-steps` zählt `plan_retry` und `repeat` wie bisher mit.
- **Ausfallpfad** (Entwurf „sidestep“, P4 oder später): wird mit dem Pfad
  spezifiziert, der nach einem gescheiterten Schritt weiterläuft. Vorgaben: Ein
  gemeldeter Grund `quota_*` sperrt das ganze Backend (A6), nicht nur das
  Modell; `needs_approval` nur, wenn alle Kandidaten allein am Kostenvergleich
  scheitern, sonst `no_candidate`.

**P5: Flags und Oberfläche** (umgesetzt, siehe „Umsetzung P5“; hier der Auftrag).

- `chain run`:
  - `--route auto|fixed` (aus P4), Standard jetzt `auto` (Entscheidung 6);
    `fixed` ist das R21-Verhalten mit `chains.v1.json`;
  - `--max-tier NAME|N` (`Politik::stufe_nach_name`);
  - `--allow-escalation MODELL[,MODELL…]`, je Wert `MODELL` oder
    `BACKEND:MODELL`, ohne Effort. Bedienfehler sind: ein Modell, das in keiner
    Leiter steht; ein bloßes `MODELL`, das in den Leitern unter mehr als einem
    Backend steht; ein Wert mit `@`. Der Kontext erhält exakte
    `(backend, model)`-Paare;
  - `--budget-equiv-usd X` (Parser `budget_parsen`).
- `chain route --explain` bekommt dieselben Flags, dazu `--plan`, `--implement`,
  `--review`, die Effort-Flags und `--access`. Damit wird es zum Probelauf des
  Routings; das JSON enthält die Felder dafür schon.
- **Kontingente in `chain route` (O9)**: Die Vorschau zeigt Kontingente erst in P5
  und liest sie dann lesend aus dem Ledger, ohne `Kontingente::laden`, also ohne
  Netzabfrage und ohne Schreiben; CLI und Web gleich über `router_kontext`. Bis
  dahin bleibt `quota.source` `not_queried`.
- Web: `POST /api/chains` mit `route`, `max_tier`, `allow_escalation` und
  `budget_equiv_usd`; der Dialog „Neuer Lauf“ mit Rollen fest oder Router; die
  Schrittleiste mit „eskaliert“ und Grund; die Router-Vorschau bekommt die
  Flags.

## Umsetzung P4 (2026-11-14)

Umgesetzt auf dem Branch `feat/router-p4` nach dem Abschnitt „Ausblick P4“. Festlegungen und
Annahmen dieses Pakets:

- **Übergang (A15)**: `kalnor chain run --route auto|fixed`, Standard `fixed`; Web
  `POST /api/chains` mit `route` (Standard `fixed`). Im Modus `fixed` bleiben Ereignisse,
  Exitcodes und Rollen aus `chains.v1.json` byte-gleich (Test
  `route_fixed_ist_bit_gleich_zum_r21_stand`: ohne Flag und mit `--route fixed` gegen den Lauf
  des Binarys vor P4, `testdaten/kette/fixed-r21-lauf.json` mit Exitcode, stdout, stderr und
  vollem Ketten-Strom, nur IDs, Zeiten, Pfad und Hashes über Lauf-IDs normalisiert); der
  Basis-Baum-Hash kommt aus `basis_baum`,
  byte-gleich zu `basis_baum_sha256`.
- **Ort der Entscheidung**: je Aufruf von `lauf_schritt` nach `vor_schritt` (Abbruch, Zeit,
  `--max-steps`, unbekannte Kosten) und vor `schritt::vorbereiten`; die Freigabe bindet
  `Wahl::rolle()`. Anlässe: Planer Versuch 2 `plan_retry`, Review Versuch 2 `repeat`, Review
  Runde 2 `initial` gegen den Umsetzer der Reparatur, Reparatur `escalation`. Die Arbeitsklasse
  stammt aus `plan_merkmale` des angenommenen Plans.
- **Start**: Pins prüfen nur Klasse und codex mit exec (`rollen::pins_pruefen`), ein
  Effort-Override einer festen Rolle wird wie in R21 gegen ihr Backend geprüft. Vor der
  Reservierung: Politik (`politik_laden`), Messwerte (`messwerte` über `ketten_laden_streng` am
  Ledger der Kette), Kontingent-Snapshot über `Kontingente::laden(false)` (O8). Nach dem
  Basis-Baum-Lauf (Ordnermerkmale) die Startprüfung: Planer `initial`; für `routine` und `hard`
  (`klasse_erzwungen`) Umsetzer `initial` und Reviewer Runde 1 gegen ihn. Besetzbar ist die
  Kette, wenn der Planer und mindestens eine Arbeitsklasse besetzbar sind; sonst Startfehler mit
  Exit 2 (Muster der vorhandenen Startfehler, `Fehler::Bedienung`), ohne Reservierung und ohne
  Lauf. Annahme: Die Reviewer-Wahl gehört zur Startprüfung, weil O4 „Umsetzer- oder
  Reviewer-Wahl“ nennt; eine Rolle, die nur in einer Klasse blockiert ist, endet nach dem Plan.
- **Wortlaut der Startfehler**: Liegt es an Kontingenten (ohne Kontingentstatus, alle
  `unknown`, wäre die Kette besetzbar): „Der Router findet wegen erschöpfter Kontingente keine
  zulässige Besetzung (<Gründe>). Auswege: --route fixed, feste Rollen (--plan, --implement,
  --review) oder --class external“ (O4). Sonst bei einer nicht gepinnten Rolle „Der Router kann
  die Rolle <rolle> nicht besetzen (<Gründe>). Gib sie fest an (--<rolle> BACKEND:MODELL) oder
  nutze --route fixed“, bei einer gepinnten „Die feste Rolle --<rolle> ist im Router-Modus nicht
  zulässig (<Gründe>). Ausweg: eine andere feste Rolle oder --route fixed“ (O10). `<Gründe>`
  nennt je Arbeitsklasse Rolle, Code und deutschen Text.
- **`chain_started.roles` im Modus auto** (Annahme): die Startbesetzung, also die Wahl des
  Planers für Versuch 1 und Umsetzer und Reviewer der ersten besetzbaren Arbeitsklasse in der
  Reihenfolge `routine`, `hard`. Die tatsächlichen Rollen je Schritt stehen in `role_spec`
  und `routing_decision`; `chain status` beschriftet die Zeile als Startbesetzung.
- **Blockiert im Lauf**: Kann der Router einen Schritt nach dem Start nicht besetzen, endet die
  Kette vor dem Schritt: `over_budget_usd`, `over_budget_equiv`, `no_reviewer_in_budget` als
  `timeout` mit Grund `budget`, `unknown_cost_*` als `unknown_cost`, alles andere als `error`.
- **Eskalation (O1)**: Ist `escalation` blockiert, repariert derselbe Umsetzer mit `repeat`;
  `chain_ready.note` beginnt mit `escalation_blocked(<grund>)` (bei Mängeln danach
  `; <bisheriger Hinweis>`). Endet die Kette danach ohne `chain_ready` (Fehler, Zeit, Budget,
  `--max-steps`, Abbruch), endet das Detail von `run_finished` mit
  `; escalation_blocked(<grund>)`; das `routing_decision` der Reparatur hat kein Hinweisfeld
  und trägt den Grund nicht. Nur `needs_allow_escalation` endet ohne Reparatur mit
  `chain_ready(changes_remaining)` und `note: escalation_blocked(needs_allow_escalation)`.
  Ein gepinnter Umsetzer bleibt bei der Reparatur (`pinned`).
- **Budget**: `Kosten` trägt den Gegenwert (`equiv`, `equiv_unbekannt`; Abo-Läufe über
  `projiziere_billing` zum Listenpreis, lokal 0). `vor_schritt` verliert im Modus auto die
  Bedingung `bekannt > 0 && bekannt >= budget`; die Prüfung unbekannter Kosten bleibt, im Modus
  fixed ist `vor_schritt` unverändert. Die Beobachtung im Schritt und die Prüfung nach dem
  Schritt gelten für beide Budgets. `Optionen::budget_equiv_micro_usd` trägt das
  Gegenwert-Budget schon; das Flag `--budget-equiv-usd` folgt mit P5 (bis dahin `None`).
- **Ereignisse (Contract 0.19.0, additiv)**: Gewählt ist die Vertragserweiterung: `repair` im
  Enum `Schritt`, `basis` darf `null` sein. `routing_decision` steht für gewählte und gepinnte
  Rollen vor `chain_step_started` (`basis` bei `pinned` `null`), mit `scores` leer (der Router
  vergleicht Mikro-USD, keine Promille) und `policy_version` = `policy_sha256`. Blockierte
  Entscheidungen werden nicht geschrieben (Startfehler, Ende der Kette oder
  `chain_ready.note`). Optional neu: `chain_started.router` (`policy_source`, `policy_sha256`,
  `repo_files`, `repo_bytes`, `quota_source`, `quota_status`, `measured_chains`,
  `budget_equiv_micro_usd`) und `role_spec` an `chain_step_started` und `chain_step_finished`
  der Schrittläufe. Lesbarkeit: neue Leser lesen 0.18.0-Ketten unverändert, Ketten im Modus
  fixed sind byte-gleich zu 0.18.0. Ein Leser von 0.18.0 kann Ketten im Modus auto nicht lesen,
  weil die Payloads unbekannte Felder ablehnen (`deny_unknown_fields`); das ist die Grenze von
  „additiv“ in diesem Protokoll.
- **Status und Bericht**: `chain status` und `chain report` lesen die Rolle je Schritt aus
  `role_spec` und bestätigen sie mit `run_started` des Schrittlaufs; `chain status --json` trägt
  `router`.
- **Testhaken** (nur Debug-Builds, Muster `KALNOR_CHAIN_TEST_PAUSE`): Pausenstelle
  `<schritt>.routed` (nach `routing_decision`, vor `chain_step_started`) und
  `KALNOR_CHAIN_TEST_QUOTA` (JSON `{"<backend>": "<status>"}` statt Kontingentabfrage).
- **Nicht in P4**: Standard `auto`, `--max-tier`, `--allow-escalation`, `--budget-equiv-usd`,
  Web-Dialog und Schrittleiste (P5), Ausfallpfad (sidestep).

## Umsetzung P5 (2026-11-14)

Umgesetzt auf dem Branch `feat/router-p5` nach dem Abschnitt „Ausblick P5“. Festlegungen und
Annahmen dieses Pakets:

- **Standard `--route auto` (Entscheidung 6, A15)**: `kalnor chain run` ohne `--route` und
  `POST /api/chains` ohne `route` nutzen den Router. `--route fixed` ist das R21-Verhalten
  (Test `route_fixed_ist_bit_gleich_zum_r21_stand` mit `--route fixed`, gegen
  `testdaten/kette/fixed-r21-lauf.json`). Das Web-Kind bekommt immer ausdrücklich `--route auto`
  oder `--route fixed`. Weil der Standard Kontingente abfragt (`Kontingente::laden`, Netz, `codex
  app-server`), setzen alle Kettentests, die R21 prüfen, ausdrücklich `--route fixed`; Tests mit
  dem Router nutzen den Testhaken `KALNOR_CHAIN_TEST_QUOTA` (P4). Ein Selbsttest (`kalnor
  selftest`) und die Doku-Beispiele starten keine Kette.
- **`chain run`**: `--max-tier NAME|N`, `--allow-escalation MODELL[,MODELL]…` (auch wiederholbar)
  und `--budget-equiv-usd X` (`budget_equiv_parsen`, Format wie `budget_parsen`, Fehlertext mit
  dem Namen des Flags). Prüfung vor jedem Seiteneffekt (Exit 2, `Fehler::Bedienung`), gemeinsam
  mit dem Web in `router_kontext`:
  - `nur_mit_auto`: Mit `--route fixed` ist jedes der drei Flags ein Bedienfehler („`--max-tier`
    gilt nur mit `--route auto` (im Modus fixed gibt es keinen Router); lass die Angabe weg oder
    wähle `--route auto`“).
  - `max_tier_parsen`: ein Stufenname der Politik (`Politik::stufe_nach_name`, Groß- und
    Kleinschreibung zählt) oder die Nummer einer Stufe der Politik. Annahme: eine Nummer, die in
    `tiers` nicht vorkommt (`0`, `9`), ist ein Bedienfehler, kein stilles „keine Grenze“; die
    Meldung nennt die Stufen („light (1), standard (2), …“).
  - `freigaben_parsen`: je Wert `MODELL` oder `BACKEND:MODELL`, ohne Effort. Bedienfehler: ein
    Modell in keiner Leiter, ein bloßes `MODELL` unter mehr als einem Backend (die Meldung nennt
    die Backends; `Politik::backends_von_modell`), ein Wert mit `@`, ein leerer Wert, mehr als 64
    Werte. Ein Wert, dessen Teil vor dem ersten `:` kein Backend ist (etwa `qwen3:8b`), gilt als
    ganzes Modell. Der Kontext bekommt exakte `(backend, model)`-Paare ohne Doppelte in der
    Reihenfolge der Eingabe.
  - `Optionen` trägt `max_tier`, `allow_escalation` und `budget_equiv_micro_usd`; `KettenKontext`
    gibt sie an `Kontext` weiter (`max_tier`, `allow_escalation`, `budget_equiv_micro_usd`), das
    Budget-Gate rechnet damit wie in P4 vorbereitet. `chain_started.router` trägt weiter nur
    `budget_equiv_micro_usd`; Obergrenze und Freigaben stehen nicht im Ereignis (der Vertrag
    bleibt bei 0.19.0; offen, ob sie später hinein sollen).
  - Startfehler: Eine zu niedrige `--max-tier` (unter der Stufe aller Reviewer) lässt keinen
    Umsetzer mit Reviewer übrig; die Meldung des Startfehlers (Wortlaut P4) bekommt dann den
    Zusatz „Die Obergrenze --max-tier (Stufe N) gilt auch für den Reviewer: erhöhe sie oder lass
    sie weg“. Der Zusatz steht nur, wenn die Kette ohne `--max-tier` besetzbar wäre; scheitert
    die Besetzung aus anderem Grund (Klasse, Pin, Zugriff), bleibt die Meldung ohne ihn.
- **`chain route --explain`**: dieselben drei Flags plus `--budget-usd` (Annahme: das Budget in
  echtem Geld gehört zum Probelauf, das JSON hat `limits.budget_micro_usd` schon), `--plan`,
  `--implement`, `--review`, `--plan-effort`, `--implement-effort`, `--review-effort` und
  `--access`. Die Prüfung `probelauf_pruefen` entspricht dem Kettenstart im Modus auto
  (`pins_pruefen`: Klasse und codex mit exec; Effort einer festen Rolle gegen ihr Backend, der
  Effort wird Teil des Pins; Effort-Override auch ohne Pin; `--access` `write` oder `exec`). Die
  Vorgaben erscheinen im JSON (`pins`, `effort_overrides`, `access`, `limits`) und als Zeile
  „Vorgaben“ im Text. Ohne Flags ist die Erklärung byte-gleich zu P3/P4 (bis auf `quota`).
  Exit 2 bei jeder ungültigen Vorgabe, wie bei `chain run`. Kein Seiteneffekt: dieselben
  Tests wie in P3, jetzt auch mit den Flags.
- **Kontingente in `chain route` (O9)**: `router_kontext::kontingent_aus_ledger` liest über
  `SqliteLedger::quota_beobachtungen` (neu im Ledger-Crate; eine Abfrage über alle
  `quota_observed`, rein lesend, wie `ketten_starts`) je Backend die Beobachtung mit dem größten
  `observed_at` (bei Gleichstand die mit dem späteren Ereigniszeitpunkt `ts`, als Zeitpunkt
  verglichen, nicht als Text). Das Ereignis trägt keinen Status;
  er folgt aus den gespeicherten Werten mit denselben Regeln wie `Kontingente::laden`
  (`kontingente::status_aus_beobachtung`, über `aktualisiere_snapshot`): Guthaben leer oder
  niedrig (`balance_status`), Fenster erschöpft (`rejected` oder voll, bis der Reset verstrichen
  ist, ohne Reset höchstens 5 h ab Meldung), `low` ab 80 %. Eine fehlgeschlagene Abfrage steht
  ohne Werte im Ledger und ergibt `unknown`, ebenso ein nicht erreichbarer lokaler Server. Ohne
  Beobachtung bleibt der Status `unknown`. `quota.source` ist `ledger`, wenn ein Ledger gelesen
  wurde (auch ohne Beobachtung, dann alle `unknown`), sonst `not_queried`. CLI und Web rufen
  dieselbe Funktion über `router_kontext::erklaerung`; keine Netzabfrage, kein
  `Kontingente::laden`, kein Schreiben (Tests prüfen Dateien, Ereignisanzahl und dass keine
  Backend-Marke entsteht). Annahme: Es gibt keine Altersgrenze für Beobachtungen; die Vorschau
  zeigt weiter nur den Status, nicht das Alter. Ein altes „leer“ bleibt bis zur nächsten
  Beobachtung stehen (`kalnor quota --refresh` schreibt eine).
- **Web `POST /api/chains`**: `route` (Standard `auto`), `max_tier` (Text oder nichtnegative
  Ganzzahl), `allow_escalation` (Liste von Texten) und `budget_equiv_usd` (Text oder Zahl, wie
  `budget_usd`) mit derselben Prüfung wie die CLI (`nur_mit_auto`, `max_tier_parsen`,
  `freigaben_parsen`, `budget_equiv_parsen`); die Meldung ist `Eingabe ungültig: <feld>: <Text der
  CLI>`. Leere Werte (`""`, `null`, `[]`) gelten als nicht gesetzt. Eine ungültige Router-Politik
  ist dabei ein 500 mit deutscher Meldung (wie bei `GET /api/chains/route`).
- **Web `GET /api/chains/route`**: zusätzlich `plan`, `implement`, `review`, `plan_effort`,
  `implement_effort`, `review_effort`, `access`, `max_tier`, `allow_escalation` (kommagetrennt),
  `budget_usd`, `budget_equiv_usd`; Namen wie die CLI-Flags mit Unterstrich, jeder Wert nicht
  leer, geprüft mit `probelauf_pruefen`. 400 `Eingabe ungültig: <feld>[: <Text>]`. Das JSON ist
  dasselbe wie in der CLI (Test `route_explain_nimmt_die_flags_des_laufs_und_cli_und_web_stimmen_ueberein`).
- **Dialog „Neuer Lauf“, Modus Kette**: „Rollen: Router | Fest“ (Standard Router). Beim Router sind
  die Rollen optionale feste Vorgaben (leer: der Router wählt), dazu Obergrenze, Freigaben
  (kommagetrennt) und Gegenwert-Budget; bei „Fest“ ist jede Rolle Pflicht, vorbelegt aus
  `chains.v1.json`, mit der Unabhängigkeitsprüfung wie bisher (beim Router prüft der Router die
  Paarung beim Start). Die Router-Vorschau gibt Ordner, Klasse und die Angaben des Dialogs mit
  (`routerVorschauAbfrage`) und verschwindet, sobald sich eine davon ändert.
- **Schrittleiste**: `chain status` (CLI und Web, ein Code) setzt am Reparaturschritt `escalation`:
  `state: escalated` (`from`, `to` als `backend:model[@effort]` von `role_spec` bzw. `run_started`
  des vorherigen Umsetzer-Schritts und der Reparatur, `reason: quality_gate`, `trigger`:
  `check_failed`, wenn eine Prüfung der Runde rot war, sonst `review_findings`) oder, wenn die
  Reparatur wegen einer blockierten Eskalation (O1) auf der Rolle blieb, `state: blocked` mit dem
  Grund aus `chain_ready.note` bzw. dem Detail des Endes; dazu `escalation_blocked` (Grund oder
  `null`) für die ganze Kette, auch wenn keine Reparatur lief (`needs_allow_escalation`). Nur im
  Modus auto. Annahme: „eskaliert“ heißt, die Rolle der Reparatur unterscheidet sich von der des
  Umsetzers; `routing_decision` trägt den Anlass nicht, deshalb ist die Rolle der Beleg. Die Web-
  Schrittleiste zeigt „eskaliert“ am Chip der Reparatur (Grund und Auslöser im Titel und im
  Körper des Schritts) bzw. „Eskalation blockiert“; alle Texte über `textContent`.
- **Tests** (neu): `router_kontext::tests` (Ledger-Kontingente, Parser, Probelauf),
  `kette_route` (Kontingente aus dem Ledger, Flags, Parität CLI/Web, Fehlerfälle, keine
  Seiteneffekte), `kette_lauf` (Standard auto, `--allow-escalation` mit `--budget-equiv-usd`,
  blockierte Eskalation im Status, `--max-tier`, Flags mit fixed und ungültige Werte, Hilfetext,
  Parität mit `funktionen.md`), `web` (Felder von `POST /api/chains` samt Paritätsvergleich der
  Meldungen mit der CLI, statische Prüfung des Dialogs, Node-Tests von Vorschau-Abfrage und
  Schrittleiste), `anzeige::tests`.
- **Nicht in P5**: Ausfallpfad (sidestep), Altersgrenze der Ledger-Kontingente, Stufennamen aus der
  Politik im Dialog (die Obergrenze ist ein Textfeld, der Server prüft), Obergrenze und
  Freigaben in `chain_started`.

## Umsetzung P7 (2026-11-14): Anlass `sidestep`

P7 baut im Router die Entscheidung, **wohin** nach einem Ausfall ausgewichen wird
(`Anlass::Ausweichen`). Warten, Neustart des Schritts und die Regel für die
Arbeitskopie sind P8 (Supervisor); `--route fixed` kennt keinen Ausfallpfad und bleibt
byte-gleich.

- **Anlass.** `Anlass::Ausweichen { vorher, ausfall }` mit `Ausfall { klasse, step_run_id,
  bisher }`; im JSON `reason: "sidestep"` und `after_failure` (`step_run_id`, `class`,
  `sidesteps_so_far`). Zulässig für alle Schritte (`plan`, `implement`, `repair`,
  `review`), erst ab Versuch 2; die Obergrenze zählt der Supervisor.
- **`failover` in `router.v1.json`** (optional, Schema und Lader, Regel C9): `max_sidesteps`
  (0..8), `max_wait_ms`, `rules.<klasse>.then` (`fail`, `sidestep`,
  `sidestep_larger_context`, `wait_then_sidestep`, `sidestep_then_wait`), `cooldown_ms` nur
  bei `wait_then_sidestep`. Eine fehlende Klasse heißt `fail`. Die **eingebettete** Politik
  bekommt den Abschnitt erst mit P8 (F13); ohne ihn ist das Ergebnis `blocked:
  failover_off`, die Kette endet wie heute. `Politik::failover()` liest ihn,
  `erklaeren` zeigt ihn.
- **Kette der Prüfungen vor der Kandidatenliste** (jeweils `blocked`, ohne Kandidaten):
  `unknown_cost_*` (wie jede Wahl), `pinned_no_sidestep` (gepinnte Rollen weichen nicht
  aus), `failover_off`, `no_sidestep_for_class` (Regel `fail`), `max_sidesteps`
  (`bisher >= max_sidesteps`).
- **Neue Filter.** 1c `not_same_tier` (nur Anlass `sidestep`: dieselbe Stufe wie `vorher`,
  nie höher, nie tiefer); 11b `backend_blocked` (Sperrliste, in **jedem** Anlass, auch für
  die Reviewer-Menge von Filter 12; beim Ausweichen zusätzlich die gescheiterte Wahl
  selbst); 11c `context_too_small` (nur bei `sidestep_larger_context`: Kontextlänge des
  Kandidaten größer als die des gescheiterten Modells, unbekannt filtert); 11a
  `not_configured` (nur Leitern: ein Anbieter außerhalb von `Backend::alle()`, also ein
  `anthropic_messages`-Eintrag ohne gesetzte Schlüsselvariable, wird nicht gewählt).
  Filter 7 prüft zusätzlich die Familie (`same_family_as_builder`, auch Pin-Filter 7 und
  Filter 9), in jedem Anlass; eine unbekannte Familie fällt auf die Backend-Regel zurück.
  Alle übrigen Filter gelten unverändert: Klasse (4), codex mit exec (5), Effort (6),
  Preis (10), Kontingent (11), Machbarkeit des Reviews (12), Budgets (13 bis 15), `auto:
  false` bleibt gesperrt (2) und `--allow-escalation` schaltet beim Ausweichen nichts frei,
  `--max-tier` gilt (3).
- **Auswahl.** Gewählt wird nach den üblichen Regeln auf der Stufe von `vorher`
  (`(median, rank, id)` bzw. `(rank, id)`). Ein teurerer Kandidat derselben Stufe ist
  zulässig, solange die Budgets halten (F7); der Anlass steht im Ereignis (Regel 3). Ist
  nichts geeignet, ist der Blockgrund der des ersten Kandidaten der Stufe, der nicht an
  `backend_blocked` scheitert, sonst `no_sidestep_candidate`.
- **Sperrliste.** `Kontext.sperrliste: Vec<Sperre { backend, model, klasse }>`; der
  Supervisor führt Ablaufzeiten und übergibt nur gültige Sperren (der Router liest keine
  Uhr). `Sperre::nach_ausfall` sperrt bei `context_length` nur das Paar aus Backend und Modell,
  bei allen anderen Klassen das ganze Backend (A6).
- **Familie und Kontext.** `Kontext.modellinfo: fn(Backend, Option<&str>) -> Modellinfo`
  (Standard `router::modellinfo`): `claude` = `anthropic`, `codex` = `openai`, `local`
  unbekannt, Registry-Anbieter je Modell (`family`, `context_tokens`); `claude` und `codex`
  haben keine Kontextangabe. `anthropic-api` trägt dieselbe Familie wie `claude` (F11).
- **Ereignis.** `Entscheidung::ereignis` setzt `reason` immer (`initial`, `plan_retry`,
  `escalation`, `repeat`, `sidestep`) und bei `sidestep` `after_failure`. Ohne
  `step_run_id` (nur die Erklärung) gibt es kein Ereignis.
- **Erklärung.** `chain route --explain` zeigt `failover` und `blocklist` nur, wenn die
  Politik den Abschnitt hat bzw. etwas gesperrt ist, und dann je gewählter Rolle ein
  Szenario `sidestep` nach `overloaded`. Ohne beides bleibt die Ausgabe wie bisher.

Entscheidungstabelle (Regel `failover` des Entwurfs 4.5; „Router“ ist, was P7 entscheidet,
„Supervisor“ was P8 zusätzlich tut):

| Klasse | Regel | Router (P7) | Supervisor (P8) |
|---|---|---|---|
| `overloaded` | `sidestep` | Ersatz derselben Stufe; Backend gesperrt | Neustart mit neuem Eintrag |
| `rate_limited` | `wait_then_sidestep` | wie `sidestep` | erst warten bis Reset (`max_wait_ms`), sonst Router; Sperre `cooldown_ms` |
| `quota_window` | `sidestep_then_wait` | wie `sidestep`; Backend gesperrt bis `resets_at` | bei `blocked` warten, wenn Reset bekannt |
| `billing` | `sidestep` | wie `sidestep`; Backend gesperrt bis Kettenende | wie `overloaded` |
| `context_length` | `sidestep_larger_context` | Ersatz derselben Stufe mit größerem Kontext (11c); nur das Paar gesperrt | wie `overloaded` |
| `auth`, `policy`, `invalid_request`, `other` | `fail` | `blocked: no_sidestep_for_class` | Ende der Kette |

Abweichungen und Grenzen: (1) `chain_step_finished.failure_class` ist im Vertrag 0.21.0
(Typ, Schema, Conformance) angelegt, wird aber erst vom Supervisor-Ausfallpfad (P8)
geschrieben (seit P8, Vertrag 0.22.0). (2) `reason` steht ab 0.21.0 in jedem `routing_decision` der Ketten im Modus
`auto` (auch `initial`), nie im Modus `fixed` und nie bei Einzelläufen. (3) Die
Familienprüfung in Filter 7 ändert mit den eingebauten Leitern keine Wahl (Test).
(4) `wait_*`-Regeln und `cooldown_ms` werden vom Router nur gelesen; das Warten ist P8.

## Umsetzung P8 (2026-11-14): Ausfallpfad im Supervisor

P8 setzt den Ausfallpfad um (`kette/supervisor.rs`, `Kette::lauf_schritt` und
`nach_ausfall`). Er gilt **nur im Modus `auto`** und nur mit dem Abschnitt `failover` der
Politik (eingebettet seit P8, F13); `--route fixed` bleibt byte-gleich zum R21-Stand, auch das
Ereignis `chain_step_finished` trägt dort keine `failure_class`.

- **Eingang.** Ein Schrittlauf mit Endstatus `error` oder `rate_limited` und
  `run_finished.failure` (Klasse aus P6) ist ein Ausfall. Ohne strukturierte Ursache, bei
  `timeout`, Abbruch, Budget und Aufräumfehler gilt das bisherige Verhalten. Jeder Versuch ist ein
  neuer Schrittlauf mit eigener Freigabe, neuer `step_run_id` und `routing_decision`; der
  gescheiterte Lauf bleibt mit Ereignissen und Kosten stehen. Der `attempt` von
  `chain_step_started`/`finished` bleibt der logische Versuch des Schritts (zwei Läufe mit
  `plan`/1 sind möglich), unterschieden durch `step_run_id`; der Router sieht beim Ausweichen
  `versuch = max(attempt, 2)`.
- **Ablauf je Klasse** (eingebettete Regeln, Entwurf 4.5):

| Klasse | Regel | Ablauf im Supervisor |
|---|---|---|
| `overloaded` | `sidestep` | Backend für den Rest des Schritts gesperrt, Router `sidestep` auf derselben Stufe; blockiert: Ende mit Grund |
| `rate_limited` | `wait_then_sidestep` | Wartezeit = `Retry-After`, sonst `cooldown_ms` (60 s); passt sie in `max_wait_ms` und die Restzeit der Kette: warten, dann derselbe Eintrag (`repeat` mit `after_failure`, keine Sperre). Sonst Sperre für `cooldown_ms` und `sidestep` |
| `quota_window` | `sidestep_then_wait` | Sperre bis `resets_at` (ohne Angabe bis Kettenende), `sidestep`; blockiert und Reset erreichbar (bis `resets_at` plus 1 s, höchstens `max_wait_ms`, kürzer als die Restzeit): Sperre entfällt, warten, `repeat`; sonst Ende |
| `billing` | `sidestep` | Backend bis Kettenende gesperrt, `sidestep` |
| `context_length` | `sidestep_larger_context` | nur das Paar aus Backend und Modell für den Rest des Schritts gesperrt, Ersatz mit größerem Kontext (Filter 11c) oder Ende |
| `auth`, `policy`, `invalid_request`, `other` | `fail` | Ende wie bisher, Meldung unverändert |

  Gepinnte Rollen weichen nicht aus (`pinned_no_sidestep`); sie können nur warten (`rate_limited`,
  erreichbarer `quota_window`-Reset) oder enden. Ein Ende nach blockiertem Ausweichen hängt
  `kein Ausweichen: <grund> (<text>)` an die Meldung; Budgetgründe enden wie sonst als `timeout`.
- **Versuch.** Der Router sieht beim Ausweichen `max(logischer Versuch, 2)`; das Warten
  (`repeat`) behält den logischen Versuch der ursprünglichen Wahl (implement und repair haben nur
  Versuch 1). Vor Verwerfen und Warten prüft der Supervisor `vor_schritt` (`max_steps`, Budget,
  Abbruch, Kettenzeit) und dass die Wiederholung wählbar ist.
- **Mindest-Restzeit.** Gewartet wird nur, wenn nach der Wartezeit noch `max(5 min, 20 % der
  Kettenzeit)` bleibt: Ein Schritt braucht Minuten, und wer wartet und dann doch in `chain_time`
  läuft, hält die Ordner-Reservierung für nichts. Sonst: ausweichen bzw. enden.
- **Sperre `rate_limited`** gilt `max(Retry-After, cooldown_ms)`.
- **Kostenart (N3).** Filter 11d `sidestep_requires_budget`: Ausweichen von `claude`/`codex` auf
  einen `api_metered`-Anbieter nur mit gesetztem `--budget-usd`; der Wechsel steht in
  Fortschrittszeile und Status (`after_failure.cost_change`).
- **Arbeitskopie-Vergleich** schließt ignorierte Einträge ein (Build-Reste zählen als Änderung).
- **Status nach Supervisor-Tod:** `waiting` nur bei lebendem Supervisor, sonst
  `supervisor_gone: true` und der Hinweis auf `kalnor recover`.
- **Zählung.** `Kette.ausweichungen` zählt jeden Versuch des Ausfallpfads (Ausweichen und
  Warten) und ist `Ausfall.bisher` für den Router; `max_sidesteps` begrenzt auch das Warten.
  Jeder Schrittlauf zählt zu `--max-steps`, die Wartezeit zu `--timeout` (F8).
- **Sperrliste.** `Kette.sperren` (Eintrag: `Sperre::nach_ausfall` plus Ablauf `Zeit`,
  `Schritt(nr)` oder `Kettenende`); der Router bekommt in jeder Wahl nur die gerade gültigen
  Sperren (`aktive_sperren`), auch für die Reviewer-Menge von Filter 12. Ein Umsetzer-Ausweichen
  prüft darum die Machbarkeit des Reviews gegen die gesperrten Backends (`no_reviewer`).
- **Arbeitskopie (4.4, F10).** `plan` und `review` schreiben nicht. Ein Umsetzer, dessen Stand
  nach dem Ausfall vom Stand davor abweicht, wird verworfen (`Arbeitskopie::verwerfen`), das
  Ereignis `chain_step_reset` (`step`, `attempt`, `files`) steht vor der neuen
  `routing_decision`. Eine Reparatur mit Änderungen beendet die Kette
  (`kein Neustart: die Reparatur hat Änderungen hinterlassen`); eine Reparatur ohne Änderungen
  darf ausweichen oder warten.
- **Warten.** Ereignis `chain_wait` (`step`, `attempt`, `backend`, `class`, `until` als RFC 3339),
  Fortschrittszeile, Pausenstelle `<schritt>.waiting` (Test). Die Schleife prüft Abbruchmarke und
  Kettenzeit im 20-ms-Takt: ein Abbruch endet die Kette sofort mit `killed` (der gescheiterte
  Schritt bleibt `error` mit Klasse), die Kettenzeit mit `timeout`/`chain_time`. Die Reservierung
  bleibt stehen. Stirbt der Supervisor, räumt `recover` auf (`orphaned`) und setzt nicht fort;
  `chain status` zeigt `waiting` nur für eine laufende Kette.
- **Status.** `chain status --json`: je Schritt `failure_class`, `after_failure` (`reason`
  `sidestep` oder `repeat`, `step_run_id`, `class`), `reset_files`; oben `waiting` (`step`,
  `attempt`, `backend`, `class`, `until`) oder `null`. Text: „(Ausfall: …)“, „(ausgewichen nach
  …)“, „(wiederholt nach Warten, …)“, „(Arbeitskopie verworfen: n Datei(en))“ und die Zeile
  „Wartet bis …“. Web: Marke „ausgewichen“ an der Stufe, „wartet bis HH:MM“ während des Wartens
  (alles über `textContent`). Die Eskalationsanzeige überspringt gescheiterte Läufe.
- **Testhaken** (nur Debug-Builds): `KALNOR_CHAIN_TEST_FAILURE` (JSON-Array aus
  `{"try": n, "class": "...", "retry_after_ms": ms, "resets_at": unix_s}`: der n-te Schrittlauf der
  Kette gilt als gescheitert, auch wenn das Kind gelang), `KALNOR_CHAIN_TEST_WAIT_MS` (verkürzt
  nur die Schlafzeit des Wartens) und die Pausenstelle `<schritt>.waiting`.

Abweichungen und Grenzen: (1) Ein Flag `--failover auto|off` (Entwurf P8) gibt es nicht: wer den
Ausfallpfad nicht will, nutzt `--route fixed` oder eine Politikdatei ohne `failover`. (2) Der
Entwurf nennt `KALNOR_CHAIN_TEST_FAILURE` als Haken; er ersetzt hier das Ergebnis des n-ten
Schrittlaufs, ohne einen Anbieter, der `overloaded` oder `quota_window` liefert (die eingebetteten
Einträge kennen `quota_window` nicht, `overloaded` kostet 10 s Pause der Ebene 1). (3)
`chain report` zählt jeden Versuch als Schritt der Gruppe seines Modells; eine eigene Auswertung
der Ausfälle fehlt. (4) Die Familienregel beim Ausweichen des Reviewers wirkt in den Tests über
`same_backend_as_builder`; die reine Familienprüfung deckt P7 ab (Registry-Anbieter mit gleicher
Familie sind bis P5 nicht lauffähig). (5) Ein Ende der Kette nach einem Ausfall bleibt `error`
(Detail mit Klasse und Ursache), es gibt keinen eigenen Endstatus.

## Annahmen

- **A1** Stufe ist eine Eigenschaft des Modells, nicht des Efforts. Die Startwerte
  der Stufen kommen aus dem Listenpreis. Startstufe = Stufe des Rang-1-Kandidaten
  der Startordnung. Bestätigt durch O2 (Sol bleibt Stufe 2) und O6 (Startstufe
  bleibt); O7 setzt deepseek-v4-pro nach demselben Prinzip auf Stufe 2.
- **A2** Ist die höhere Stufe beim Planer-Retry nicht erlaubt oder nicht
  vorhanden, folgt Versuch 2 mit demselben Eintrag (R21), kein Abbruch. Nur wenn
  dieser Eintrag selbst gefiltert ist (etwa über dem Budget), ist das Ergebnis
  `blocked`.
- **A3** Beim Planer-Retry gilt der Wortlaut von Entscheidung 5: nur Einträge mit
  `auto: true`. `--allow-escalation` schaltet dort nichts frei; Fable fällt mit
  `not_auto` heraus und es folgt der Rückfall nach A2. Grund: konservative
  Lesart, und die Planfehler vom 2026-11-14 zeigen, dass ein teurerer Versuch
  Geld kosten kann, ohne zu helfen. Bestätigt durch O3: Die weitere Lesart gilt
  nicht.
- **A4** Review Versuch 2 nimmt denselben Reviewer (R21). Die Arbeitsklasse wird
  einmal je Kette bestimmt und gilt für implement, repair und review.
- **A5** (bestätigt durch O5, Prüfung nach etwa zehn Ketten) Schwellen der
  Aufgabenklassen:
  - Planer `large` ab 100 Einträgen oder 2 MiB (kalnor-core: 451 Dateien,
    5 MB; Probeordner: 5 Dateien);
  - Arbeit `hard` ab 4 Tickets, 20 Kriterien oder 8 Schreibpfaden;
  - unbekannte Merkmale ergeben die obere Klasse.
- **A6** Ein Kontingent filtert nur bei `exhausted` und `empty`, je Backend. Der
  Status `low` und Modellfenster werden nicht ausgewertet.
- **A7** Statisches Schätzprofil (Tokens je Rolle) wie in den Startwerten, als
  großzügige Obergrenze, ohne Cache-Schreiben. Bei deepseek gilt das teuerste
  Fenster.
- **A8** Messwerte aus den letzten 50 Ketten insgesamt (globales Fenster wie
  `ketten_laden`, ohne Trennung nach Klasse), mit Schritten jedes Ausgangs. Ab
  `n >= 5` gilt ein Wert als gemessen. `repair` nutzt die Messwerte von
  `implement`. Das Modell im Schlüssel ist `run_started.model` des
  Schrittlaufs, exakt verglichen.
- **A9** Ein Effort-Override ohne Modell pinnt nicht. Er filtert und ersetzt den
  Effort.
- **A10** Die Kriterien-Schwelle gilt für den heutigen Planer-Prompt. Nach dem
  gestrafften Prompt (Entscheidung 7) ist sie zu prüfen.
- **A11** Effort steht nur, wo die Startordnung oder `chains.v1.json` ihn
  belegen, sonst `null`.
- **A12** `prices.v3.json` gilt vor den Kostentexten in `routing.start.json`, für
  Luna und Sol ebenso wie für den Haiku-Langprompt-Tarif (KONFLIKT unter
  „Widersprüche im Bestand“, O11). Bestätigt durch O11: Das zweite Haiku-Fenster
  kommt als eigenes Preis-Paket.
- **A13** Ist die Stufe des Umsetzers unbekannt, muss der Reviewer mindestens auf
  der `start_tier` der Review-Leiter liegen, ohne Rückfall darunter, auch bei
  gepinntem Reviewer mit bekannter Stufe. Das ist die konservative Auslegung von
  Entscheidung 4 für Umsetzer außerhalb der Politik. Ein Reviewer-Pin ohne
  bekannte Stufe wird nicht nach Stufe geprüft (ausdrückliche Angabe).
- **A14** Entscheidung 4 und das Budget-Gate gelten im Router-Modus auch für
  gepinnte Rollen (Pin-Filter im Abschnitt „Gepinnte Rollen“). Im Modus `fixed`
  bleibt die R21-Prüfung `chain_unabhaengig`. Bestätigt durch O10: Die Ausnahme für
  Pins gilt nicht.
- **A15** P4 bringt `--route` mit dem Standard `fixed`, P5 stellt auf `auto` um
  (umgesetzt, siehe „Umsetzung P5“).

## Entscheidungen zu den offenen Punkten (2026-11-14)

Maintainer hat alle elf offenen Punkte am 2026-11-14 beantwortet. Zehn Antworten folgen
der Empfehlung, O7 weicht ab. Keine Antwort änderte den Kern von `waehle`; O7
ändert die Politik.

| Nr. | Frage | Entscheidung | Wirkt in | Stand |
|---|---|---|---|---|
| O1 | Eskalation aus anderem Grund als `needs_allow_escalation` blockiert | Derselbe Umsetzer repariert auf gleicher Stufe (`repeat`, wie R21); `escalation_blocked` steht als Hinweis in der Entscheidung. Wie empfohlen | „Eskalation (Reparatur)“, Folgen Punkt 5, „Ausblick P4“ | P3 liefert `repeat`; Einbindung in P4 |
| O2 | Sol auf Stufe 2 | Sol bleibt auf Stufe 2. Wie empfohlen | „Startwerte“, „Stufe und Kostenordnung“, A1 | umgesetzt, Startwerte unverändert |
| O3 | `--allow-escalation` für den Planer-Retry | Schaltet Fable für den Planer-Retry nicht frei (A3). Wie empfohlen | „Planer-Retry“, Filter 2, A3 | umgesetzt (Filter 2) |
| O4 | Erschöpftes Kontingent, keine zulässige Kombination | Die Kette startet nicht und nennt die Auswege (`--route fixed`, feste Rollen, `--class external`); `user_rules.codex_quota` ist als überholt gekennzeichnet. Wie empfohlen | Folgen Punkt 3, „Widersprüche im Bestand“, „Ausblick P4“ (Startfehler „Erschöpftes Kontingent“) | Kennzeichnung in `config/routing.start.json` umgesetzt; Meldung in P4 |
| O5 | Schwellen der Aufgabenklassen | Schwellen wie in A5, Prüfung nach etwa zehn Ketten mit `chain route --explain` und dem Bericht. Wie empfohlen | A5, A10 | Startwerte umgesetzt; Prüfung nach etwa zehn Ketten steht aus |
| O6 | Startstufe als Begriff | Bleibt. Wie empfohlen | „Stufe und Kostenordnung“, A1 | umgesetzt |
| O7 | `deepseek-v4-pro` in den Leitern | **Abweichend von der Empfehlung**: v4-pro kommt für die Klasse `external` auf Stufe 2 in die Umsetzer-Leitern `implement.routine` und `implement.hard`. Als Reviewer bewusst nicht aufgenommen | „Startwerte“, „Herleitung der Startwerte“, „Folgen der Startwerte“ Punkt 7 | umgesetzt (siehe unten); Rang zur Bestätigung durch Nutzer |
| O8 | Quelle des Kontingent-Snapshots | Einmal vor Kettenstart über `Kontingente::laden(false)`. Wie empfohlen | „Kontextschicht“ (Kontingente in P3), „Ausblick P4“ (Start) | P4 |
| O9 | Kontingente in `chain route` | Erst in P5, dann lesend aus dem Ledger; in P3 bleibt `not_queried`. Wie empfohlen | „Kontextschicht“ (Kontingente in P3), „Ausblick P5“ (Kontingente in `chain route`) | umgesetzt in P5 (`quota.source: ledger`) |
| O10 | Entscheidung 4 und Budget-Gate für gepinnte Rollen | Gelten im Router-Modus auch für gepinnte Rollen (A14). Wie empfohlen | „Gepinnte Rollen“, Folgen Punkt 9, A14 | umgesetzt (Pin-Filter) |
| O11 | Zweites Haiku-Fenster in `prices.v3.json` | Ja, nach Prompt-Länge (über 100K Tokens); eigenes Preis-Paket, nicht in P3 | „Widersprüche im Bestand“ (KONFLIKT), A12 | Preis-Paket steht aus; bis dahin unterschätzen Schätzung und Messwerte Haiku als Umsetzer |

### Bestätigte Annahmen

A1 (O2, O6), A3 (O3), A5 (O5), A12 (O11) und A14 (O10) sind durch Nutzers Antworten
bestätigt; die Annahmen selbst stehen unverändert im Abschnitt „Annahmen“. A2, A4,
A6 bis A11, A13 und A15 sind von den Antworten nicht berührt und gelten weiter als
Annahmen.

### O7 im Einzelnen

- **Einträge**: `deepseek:deepseek-v4-pro`, Effort `null`, `auto: true`, Stufe 2,
  in `implement.routine` (Rang 2) und `implement.hard` (Rang 1). Quelle in der
  Politik: „Projektentscheidung 2026-11-14 (O7)“.
- **Rang**: nach Kosten. Statisch 165.440 Mikro-USD gegen 360.000 bei Sonnet und
  Sol; auf Stufe 2 ist v4-pro der billigste Eintrag und hat daher den kleinsten
  Rang (Herleitung der Startwerte). Das ist der Vergleich nach Gegenwert. v4-pro
  ist zugleich der einzige Stufe-2-Umsetzer mit echten Kosten: Mit `--budget-usd`
  unter dem Schätzwert wählt der Router Sonnet (Test
  `deepseek_v4_pro_ist_der_einzige_stufe_2_umsetzer_mit_echten_kosten`). **Zur
  Bestätigung durch Nutzer**: Rang 1 bzw. 2 wie hier, oder hinter Sonnet und Sol,
  wenn echtes Geld vor Gegenwert gehen soll.
- **Preis**: `prices.v3.json` führt `deepseek-v4-pro` mit den Fenstern `peak` und
  `off_peak` (statische Schätzung nimmt `peak`). Filter 10 greift nicht.
- **Vertraulichkeit**: `subscription` erlaubt das Backend `deepseek` nicht
  (Filter 4, `class_not_allowed`); dort ändert sich keine Wahl. Ein Test belegt
  das für `hard`, `routine` und die Eskalation, auch mit erschöpftem claude.
- **Reviewer**: bewusst nicht als Reviewer-Kandidat aufgenommen (Herleitung der
  Startwerte). Zu entscheiden wäre dafür die Stufe der Prüfung eines
  Sonnet-, Sol- oder Opus-Umsetzers durch ein deepseek-Modell; die Reviewer-Regel
  (Entscheidung 4) und die Paarung aus der Startordnung geben dafür keinen Beleg.
- **Folge für Pins**: Die Stufe von v4-pro ist jetzt bekannt (A13, Folgen
  Punkt 7). Test `gepinnter_deepseek_v4_pro_hat_eine_bekannte_stufe_fuer_den_reviewer_pin`:
  in `external`/`hard` ist der Pin v4-pro mit Reviewer-Pin Sol zulässig, ein
  Umsetzer ohne bekannte Stufe (kimi) bleibt ein `pinned_reviewer_conflict`.
