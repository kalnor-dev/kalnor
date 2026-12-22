# Provider-Pfad

`crates/provider` ist der eigene Adapter für OpenAI-kompatible
Chat-Completions-APIs (DeepSeek, Kimi, lokal). Er führt die
Werkzeugschleife selbst; Codex und Claude stehen nicht dazwischen.

## Aufbau

- Der Kalnor-Prozess hält den API-Schlüssel und spricht synchron per `ureq`
  (`POST {base_url}/chat/completions`, `Authorization: Bearer <key>`).
- Die Werkzeuge laufen in einem eigenen Kind: `kalnor` im versteckten
  Werkzeug-Modus, gestartet über Trampolin und Lauf-cgroup in einer
  Lese-Sandbox ohne Netz.
- Eltern und Kind sprechen JSON-Zeilen über stdin und stdout. Das Kind sieht
  weder den Schlüssel noch das Netz.
- Ein Backend der Klasse `external` läuft immer in der Lese-Sandbox;
  abschalten lässt sich das nicht.

## Windows

Unter Windows baut das Crate die Offline-Bausteine: Anbieterprofile und
URL-Prüfung, Anthropic-JSON-Übersetzung, SSE-Parser und Werkzeugprotokoll.
Sie verarbeiten übergebene Daten und starten weder HTTP-Anfragen noch
Werkzeugprozesse.

Transport, Provider-Lauf, Werkzeugmodus und Sitzungsdateien bleiben an den
Linux-Build gebunden. Für einen Windows-Lauf fehlen der isolierte
Werkzeugprozess mit überprüfter Prozessbaum-Kontrolle, die Trennung von
Schlüssel und Werkzeugen, die Dateisicht mit Arbeitskopie und die
Netzisolation. Außerdem sind sichere lokale Sitzungs- und
Freigabedateien mit Windows-Berechtigungen sowie die Integration eines
Windows-Ledgers nachzuweisen. Erst dann kann ein Windows-Provider-Lauf mit
denselben Grenzen angeboten werden.

## Anbieter-Registry

`config/providers.v1.json` beschreibt `deepseek`, `kimi` und `anthropic-api` als Daten
(Protokoll, `base_url`, Name der Schlüsselvariable, Dialekt, Fehlercodes, Modelle, Preise);
`kalnor provider list|show|check` und `GET /api/providers` zeigen sie (`cli.md`, `web.md`).
Der Lauf liest die eingebettete Registry und die Datei im Konfigordner (P4): `AnbieterProfil`,
Dialekt, Schlüsselvariable und Ziel stammen aus dem Eintrag. Einträge aus der Datei mit
`protocol: openai_chat` sind lauffähig (siehe „Eigene Anbieter“).
Die Oberflächen folgen derselben Liste (P3): die Werteliste von `--backend` (`run`, `chat`,
`selftest`) und `/backend` im Chat sind claude, codex, die lauffähigen eingebetteten Anbieter
(`openai_chat` und, seit P5, `anthropic-api`) und local; Anzeigename und Datenschutzhinweis im Web
kommen aus `display_name` und dem optionalen `data_note` (ohne Hinweis ein allgemeiner mit dem
Host); Guthaben werden nach `balance.kind` abgefragt (`deepseek`, `kimi`), ein Eintrag ohne
`balance` ergibt `unknown`, eine unbekannte Art nie den Pfad einer anderen.
Regeln des Laders: Schema mit `additionalProperties: false` (kein Feld für einen Schlüsselwert),
`https` Pflicht (`http` nur für Loopback und, mit `auth.kind: none`, für private Adressliterale),
keine Zugangsdaten, Query oder Fragment in der `base_url`, jede Schlüsselvariable gehört zu
genau einem Host (auch gegen einen Eintrag, der einen eingebetteten ersetzt), `extra_headers`
nur aus einer Erlaubtliste, nichts, das wie ein Schlüssel aussieht, nur die Klasse `external`.
Die Schlüsselvariable muss auf `_API_KEY` enden (`KALNOR_*` reserviert, ausser den eingebetteten);
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY` und `CODEX_API_KEY` gelten nur für `api.anthropic.com`
bzw. `api.openai.com`; `balance` ist nur eingebetteten Einträgen erlaubt. Die Datei muss eine
normale, eigene, nicht gruppen- oder welt-schreibbare Datei bis 1 MiB sein.

## Anthropic Messages API (`anthropic-api`, P5)

`kalnor run --backend anthropic-api --class external ...` spricht die Messages API
(`POST https://api.anthropic.com/v1/messages`) mit demselben Lauf wie die anderen Anbieter:
Werkzeugschleife, Lese-Sandbox, Ledger, Kostenrechnung, Fehlerklassen, Ketten-Ausweichen.

- **Schlüssel:** `KALNOR_ANTHROPIC_API_KEY`, bewusst nicht `ANTHROPIC_API_KEY`: eine
  Claude-Code-Sitzung in derselben Shell rechnet so nicht über die API ab (F5, S5). Der Schlüssel
  geht als `x-api-key` nur an `api.anthropic.com` (S1 bis S4, keine Weiterleitungen) und nie ins
  Werkzeug-Kind (`env_clear`), den Rohstrom, das Ledger oder die Sitzungsdatei. Ohne Variable
  endet `run` mit einem Bedienfehler vor der ersten Anfrage.
- **Modelle:** `claude-sonnet-5-5` (Standard), `claude-opus-5-5`, `claude-haiku-5-5`; kein freier
  Modellname (`allow_unlisted_models: false`). `--effort low|medium|high|xhigh|max` wird als
  `output_config.effort` gesendet. Thinking ist auf diesen Modellen adaptiv und Standard; Kalnor
  sendet kein `thinking`-Feld und nie `budget_tokens`, gibt die Thinking-Blöcke der Antwort aber
  unverändert zurück (sonst 400).
- **Umsetzung:** Die Schleife hält ihre interne Nachrichtenform (OpenAI-Muster); `HttpClient` setzt
  an der Transportgrenze um (`crates/provider/src/anthropic.rs`): System oben, Werkzeuge als
  `{name, description, input_schema}` mit `tool_choice: auto`, Aufrufe als `tool_use`,
  Ergebnisse als `tool_result` (`is_error` bei Werkzeugfehlern), `max_tokens` 16384 ohne und
  64000 mit Strom. Die Inhaltsblöcke der Antwort liegen in der Nachricht (`anthropic_content`,
  auch in der Sitzungsdatei) und gehen beim nächsten Request unverändert zurück. Strom:
  `dialect.stream: true` (eingebettet an); `AnthropicStromAggregat` setzt `message_start`,
  `content_block_*` (`text_delta`, `thinking_delta`, `signature_delta`, `input_json_delta`),
  `message_delta` und `message_stop` wieder zur fertigen Messages-Antwort zusammen. Sichtbar
  gestreamt werden nur Textdeltas, nie Thinking oder Werkzeugargumente. Ein Server ohne SSE
  (JSON-Antwort) bleibt gültig.
- **Caching und Preis:** zwei Haltepunkte `cache_control`: System-Block mit `ttl: 1h`, wandernder
  Haltepunkt am letzten Block des Verlaufs mit `5m` (nur ein Schreibtarif in `prices.v3.json`:
  alle Schreib-Token zum 1h-Tarif). `usage` zählt `input_tokens` (ohne Cache),
  `cache_read_input_tokens`, `cache_creation_input_tokens` (zum 1h-Tarif) und `output_tokens` (mit
  Thinking, `output_tokens_details.thinking_tokens` als Anteil); die Rechnung nutzt
  `prices.v3.json` unter `anthropic` (Haiku 5.5 mit dem Fenster über 100k Prompt-Token).
- **Fehler:** 500, 504, 529 sind `overloaded` (Wiederholung mit Pause), 429 `rate_limited` (nach
  `Retry-After`; ein Monatslimit der Stufe hat keinen und wird bis zur Versuchsgrenze wiederholt),
  402 `billing` (auch der 400 „credit balance is too low“), 401 und 403 `auth`, der 400 „prompt is
  too long“ und `model_context_window_exceeded` `context_length`, 413 `invalid_request`,
  abgeschnittene Antworten (`max_tokens`, bei `openai_chat` `length`): Werkzeugaufruf mit
  Fehlerergebnis und weiter, Schlussantwort `output_truncated`,
  `stop_reason: refusal` `policy` ohne Ausweichen (F9), sonstige 4xx `invalid_request`.
- **Router:** keine eingebaute Leiter nennt `anthropic-api`; es erscheint in einer Leiter nur über
  `router.v1.json` im Konfigordner (Familie `anthropic`, F11: ein Bau mit Claude wird nicht von
  einem Claude-Modell geprüft). Als Kandidat in `routing_decision` und im Kontingentstatus
  erscheint es nur, wenn `KALNOR_ANTHROPIC_API_KEY` gesetzt ist (jeder `anthropic_messages`-
  Eintrag, auch ein ersetzender aus der Datei, mit seiner eigenen Schlüsselvariable);
  `routing_decision.candidates` hängt dadurch von der Umgebung ab. Ein Leiter-Eintrag ohne
  Schlüssel ist für den Router `not_configured` (in `--explain` sichtbar). `--backend
  anthropic-api` und die Prüfung von Leitern kennen es immer.
- **Rohstrom:** er zeigt die interne Nachrichtenform der Schleife (und die umgesetzte Antwort mit
  `stop_reason`), nicht den Draht-Body; ohne Header, ohne Schlüssel.

## Eigene Anbieter (`providers.v1.json`)

Ein Eintrag in `~/.config/kalnor/providers.v1.json` (oder `$KALNOR_CONFIG/providers.v1.json`)
macht einen OpenAI-kompatiblen Dienst lauffähig: OpenRouter, ein LiteLLM-Proxy, vLLM oder
LM Studio im LAN, Mistral, Groq. Der Eintrag **ergänzt** die eingebetteten je `id`; eine gleiche
`id` ersetzt den eingebetteten Eintrag vollständig (die Schlüsselvariable bleibt dabei an dessen
Host gebunden). Aufruf: `kalnor run --backend ID --class external ...`, `chat --backend ID`.
`kalnor provider check` prüft die Datei offline; der Schlüssel steht **nie** in der Datei,
sondern in der Umgebung (`export OPENROUTER_API_KEY=...` in der Shell, die `kalnor` startet).

Was im Lauf gilt (nicht nur im Lader):

- **Schlüssel:** nur aus der Variable des Eintrags, Name `^[A-Z][A-Z0-9_]{0,55}_API_KEY$`,
  `KALNOR_*` reserviert. `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` und `CODEX_API_KEY` gehen nur an
  `api.anthropic.com` bzw. `api.openai.com`. Jede Variable gehört zu genau einem Host; die
  Variablen der eingebetteten Einträge bleiben am eingebetteten Host. Die Bindung gilt für den
  Origin (Schema, Host, effektiver Port): `FOO_API_KEY` an `127.0.0.1:4000` geht nicht auch an
  `127.0.0.1:8080`; https-Hosts bleiben bei Port 443. Der Schlüssel verlässt
  den Kalnor-Prozess nie: nicht ins Werkzeug-Kind (`env_clear`), nicht in Ledger, Rohstrom,
  Sitzungsdatei, Audit, stdout, stderr oder Fehlermeldungen (Meldungen nennen nie Werte aus der
  Datei; ein Kopfzeilenwert, der den Schlüssel enthält, sperrt den Lauf). Der Schlüssel des
  aktiven Laufs wird in Ledger und Rohstrom schon ab 6 Zeichen geschwärzt (die allgemeine
  Umgebungsregel verlangt 12). Nicht gefiltert werden bewusst die Roh-Kopie `roh-text`, die
  Modell-Historie der Sitzung und der Modelltext auf stdout.
- **Adresse:** `https` Pflicht. `http` nur an Loopback und, **ohne Schlüssel** (`auth.kind:
  none`), an private Adressliterale (`192.168.x.y`, `10.x`, `172.16-31.x`, `fd00::/8`); Namen
  wie `homeserver.lan` zählen nicht. Keine Zugangsdaten, Query oder Fragment in der URL. Die
  Prüfung läuft im Lader, vor jedem Lauf und vor jeder Anfrage. Keine HTTP-Weiterleitungen:
  ein `302` auf einen zweiten Host wird nicht gefolgt.
- **Klasse:** jeder eigene Anbieter ist `external` (auch ein LAN-Server); `run` verlangt
  `--class external`, die Vertraulichkeitsregeln gelten wie für `deepseek` und `kimi`.
- **Streaming:** `dialect.stream` (boolean, optional) ist der Standard für Antworten als Strom;
  ohne Angabe `false` (konservativ: ob ein Server SSE und `stream_options` versteht, weiß nur
  der Eintrag). `run --stream=on` übersteuert es.
- **Kopfzeilen:** `dialect.extra_headers` nur `X-Title`, `HTTP-Referer`, `anthropic-beta`
  (höchstens 8, Werte druckbares ASCII bis 200 Zeichen), nie Authentifizierung.
- **Preise:** `models[].price` mit Pflichtfeld `source` (Quelle mit Abrufdatum), genau ein
  Fenster, Preise in ganzen Mikro-USD je 1 Mio. Tokens oder `"unknown"`. Dasselbe Paar
  `(price_provider, model)` zugleich in `prices.v3.json` und inline ist ein Ladefehler. Ohne
  Preis sind die Kosten `unknown`; mit gesetztem Budget (Kettenschritt) stoppt das Gate dann mit
  `unknown_cost:`. Inline-Preise gehören in einen eigenen Preisraum: ein `price_provider`, der in
  `prices.v3.json` oder bei einem eingebetteten Eintrag vorkommt (`anthropic`, `openai`,
  `deepseek`, `kimi`), ist für Inline-Preise ein Ladefehler. Ein Eintrag ohne Inline-Preise darf
  auf Tabellenpreise eines `price_provider` ohne Zeitfenster zeigen (zum Beispiel `anthropic`);
  die Kosten stehen dann auch unter der eigenen `id`, aber nie unter einer `id`, die in der
  Tabelle schon vorkommt. Ein Inline-Preis von 0 bei `api_metered` ergibt den Hinweis
  `free_price` (die Kosten gelten als 0; bei einem kostenpflichtigen Dienst ist das ein Fehler).
- **Modelle:** `--model` muss in `models` stehen, ausser `allow_unlisted_models: true`; ohne
  `default`-Modell ist `--model` Pflicht. `--effort` und `--reasoning` gibt es für eigene Anbieter
  nicht (der Adapter sendet kein `reasoning_effort`); `models[].reasoning` hat daher keine
  Wirkung.
- **Token-Zähler:** `dialect.usage: openai` liest `prompt_tokens` (abzüglich
  `prompt_tokens_details.cached_tokens` oder `prompt_cache_hit_tokens`), `completion_tokens` und
  `completion_tokens_details.reasoning_tokens`; meldet der Dienst nichts zum Cache, gilt nichts
  als gecacht (die Kosten werden eher über- als unterschätzt).
- **Router:** ein eigener Anbieter steht nur in einer Leiter, wenn `router.v1.json` ihn nennt; sonst
  ist er nur mit ausdrücklichem `--backend` wählbar (`provider check`: `not_in_ladders`).
- **Restrisiko:** Die Datei ist so vertrauenswürdig wie die Prozessumgebung. Wer sie schreiben
  kann, kann jede gesetzte `*_API_KEY` an einen beliebigen https-Host binden (neue Variable ist
  an den neuen Origin gebunden, aber eine schon gesetzte, noch nicht gebundene Variable, etwa
  `OPENROUTER_API_KEY`, lässt sich an einen fremden Host richten). Wirksam wird das nur mit
  ausdrücklichem `--backend ID` oder einem Leitereintrag in `router.v1.json`. Gemildert wird es
  durch die Prüfung der Datei (eigener Besitzer, nicht gruppen- oder welt-schreibbar, normale
  Datei), durch `provider list|check` (Host je Anbieter, Schlüssel gesetzt) und dadurch, dass
  `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `CODEX_API_KEY` und die Variablen der eingebetteten
  Einträge fest an ihren Host gebunden sind. Die Regeln schützen vor Versehen, nicht vor einem
  Angreifer mit Schreibrecht im Home.
- **Datei und Fehler:** normale Datei, eigener Besitzer, nicht gruppen- oder welt-schreibbar,
  höchstens 1 MiB. Eine ungültige Datei (oder eine kaputte `prices.v3.json`) macht **nur
  eigene Anbieter** nicht lauffähig: `run --backend ID` endet mit Exit 2 und nennt den Grund, die
  eingebetteten Anbieter (`deepseek`, `kimi`) laufen unverändert weiter. `provider list|show|check`
  melden den Fehler ohne Rückfall. Geladen wird einmal je Prozess; die Arbeitsfläche liest die
  Datei beim Start, eine Änderung wirkt nach Neustart. `KALNOR_PROVIDER_BASE_URL`,
  `DEEPSEEK_BASE_URL` und `KIMI_BASE_URL` gelten nur für eingebettete Einträge; ein Eintrag aus
  der Datei geht immer nur an seine eigene `base_url`. `kalnor selftest` lehnt eigene Anbieter
  ab (der Fake-Schlüssel ginge sonst an den echten Host).

Beispiele (ungeprüft gegen die jeweiligen Dienste; Adresse, Modellnamen und Preise vor dem
Einsatz bei Anbieter und Dienst nachlesen). Die Beispiele tragen **keine Preise**, damit eine
kopierte Zeile nie falsche Kosten meldet: `models` ist leer und `allow_unlisted_models` erlaubt
jedes Modell per `--model`. Preise ergänzt man erst nach Blick auf die Preisseite des Anbieters.

OpenRouter (Schlüssel im Konto des Anbieters anlegen, `export OPENROUTER_API_KEY=...`):

```json
{
  "version": 1,
  "providers": [
    {
      "id": "openrouter",
      "display_name": "OpenRouter",
      "protocol": "openai_chat",
      "base_url": "https://openrouter.ai/api/v1",
      "auth": { "kind": "bearer", "key_source": { "env": "OPENROUTER_API_KEY" } },
      "class": "external",
      "billing_mode": "api_metered",
      "price_provider": "openrouter",
      "allow_unlisted_models": true,
      "dialect": {
        "reasoning_replay": "drop",
        "tool_message": "tool_call_id",
        "max_tokens_field": "max_tokens",
        "usage": "openai",
        "extra_headers": {}
      },
      "models": []
    }
  ]
}
```

Aufruf: `kalnor run --backend openrouter --model ANBIETER/MODELL --class external --cwd . -- "..."`
(das Modell nach dem Muster der Modellliste des Dienstes). Ohne Preis sind die Kosten `unknown`.

LM Studio im LAN (Server auf einem Rechner im Heimnetz, Standardport 1234; **Adresse an das
eigene Netz anpassen**). Ohne Schlüssel und mit privatem Adressliteral ist `http` erlaubt; der
Server zählt als Klasse `external`, der Prompt verlässt also diesen Rechner:

```json
{
  "version": 1,
  "providers": [
    {
      "id": "lan-lmstudio",
      "display_name": "LM Studio im Heimnetz",
      "protocol": "openai_chat",
      "base_url": "http://192.168.1.50:1234/v1",
      "auth": { "kind": "none" },
      "class": "external",
      "billing_mode": "self_hosted",
      "price_provider": null,
      "allow_unlisted_models": true,
      "dialect": {
        "reasoning_replay": "drop",
        "tool_message": "tool_call_id",
        "max_tokens_field": null,
        "usage": "openai",
        "extra_headers": {}
      },
      "models": []
    }
  ]
}
```

Aufruf: `kalnor run --backend lan-lmstudio --model MODELLNAME --class external ...`. Ein
Server auf demselben Rechner heißt weiter `local` (`local-servers.json`, Klasse `local`,
Loopback); `self_hosted` kostet 0 und wird im Bericht wie `local` geführt. Verlangt der LAN-Server
einen Schlüssel, geht das nur über `https`.

Einen Preis trägt man je Modell ein, mit Quelle und Abrufdatum (Zahlen sind Mikro-USD je 1 Mio.
Tokens; 0,30 USD je 1 Mio. Tokens sind `300000`; unbekannte Teile bleiben `"unknown"`):

```json
{ "id": "ANBIETER/MODELL", "family": "hersteller", "tools": true, "context_tokens": "unknown",
  "price": {
    "source": "SEITE-DES-ANBIETERS (Abruf JJJJ-MM-TT)",
    "windows": [ { "name": "always",
      "input_uncached_micro_usd_per_mtok": "unknown",
      "cache_read_micro_usd_per_mtok": "unknown",
      "cache_write_micro_usd_per_mtok": "unknown",
      "output_micro_usd_per_mtok": "unknown",
      "reasoning_micro_usd_per_mtok": "unknown" } ] } }
```

Mit LiteLLM-Proxy, vLLM, Mistral oder Groq gilt dieselbe Form (`base_url`, Schlüsselvariable,
Modelle des Dienstes); die Fehlercodes des Dienstes lassen sich je Klasse unter `errors`
eintragen (`context_codes`, `rate_limit_codes`, `overload_codes`, `billing_codes`).

## Anbieterprofil

Alle Anbieterunterschiede liegen als Daten im Profil (`profil.rs`), nicht im
Schleifencode:

- `name`: `deepseek`, `kimi`.
- `base_url`: DeepSeek `https://api.deepseek.com`, Kimi
  `https://api.moonshot.ai/v1`; per `DEEPSEEK_BASE_URL`/`KIMI_BASE_URL`
  überschreibbar (Tests dürfen `http://127.0.0.1` verwenden). Zusätzlich
  überschreibt `KALNOR_PROVIDER_BASE_URL` beide Anbieter mit Vorrang; sie
  ist für Integrationstests und `kalnor selftest` gedacht und gilt in jedem Build nur mit
  Loopback-Adresse (127.0.0.0/8, `::1`, `localhost`): `kalnor run` endet bei einer fremden
  Adresse mit Bedienfehler (Exit 2), die Guthabenabfrage meldet einen festen Grund; es gibt
  nie einen stillen Rückfall auf den Standard. `DEEPSEEK_BASE_URL` und `KIMI_BASE_URL`
  bleiben dokumentierte Funktion (der Schlüssel geht dann an diese Adresse).
- Standardmodelle: `deepseek-flash`, `kimi-k3.1-pro`. `kimi-k2.6` gilt als
  veraltet.
- `local` (Ollama, OpenAI-kompatibel): `base_url` Standard
  `http://127.0.0.1:11434/v1`, ueberschreibbar per `KALNOR_LOCAL_BASE_URL`
  (zusaetzlich wirkt `KALNOR_PROVIDER_BASE_URL` nur fuer Integrationstests).
  Standardmodell `qwen3:8b`, kein Schluessel (`AuthArt::Kein`, kein
  Authorization-Header). Klasse `local`; Auftraege jeder Klasse sind
  zulaessig. Billing-Modus `local`.
- Schlüsselvariable: `DEEPSEEK_API_KEY` bzw. `KIMI_API_KEY`, gelesen aus der
  Prozessumgebung des Kalnor-Prozesses, nie geloggt.
- Klasse: `external`.
- Reasoning-Regel: DeepSeek sendet `reasoning_content` in Folgeanfragen mit
  Tools mit; Kimi K3 gibt die Assistant-Nachricht unverändert zurück; lokal
  gibt Reasoning weder als `assistant_text` aus noch zurueck und entfernt
  zusaetzlich defensiv `<think>...</think>` aus `content` (aeltere Ollama-Versionen).
- Tool-Message-Form: Kimi setzt `name` zusätzlich zu `tool_call_id`,
  DeepSeek und lokal nur `tool_call_id`.
- Token-Grenzfeld: DeepSeek `max_tokens`, Kimi `max_completion_tokens`;
  lokal sendet kein Limit-Feld.
- Fehlerregeln: leeres Guthaben ist DeepSeek 402 und Kimi 429
  `exceeded_current_quota_error`; beides bricht sofort mit `detail: "guthaben"`
  ab und wird nie wiederholt.
- Fehlerregeln lokal: abgelehnte Verbindung (Ollama aus) ergibt
  `detail: "lokal_nicht_erreichbar"` mit klarer Meldung und hoechstens zwei
  Versearch; fehlendes Modell (404 bzw. "not found" im Fehlertext) ergibt
  `detail: "modell_fehlt"` ohne Wiederholung.
- Vorstart (`ProviderLaufSpez::vorstart`, nur `local` mit verwaltetem Server): ein Haken, den
  der Lauf nach `run_started`, nach dem Start des Werkzeug-Kinds (PID-Datei steht) und vor der
  Werkzeugschleife aufruft, mit Abbruch-Handle und Restzeit. `Err` beendet den Lauf ohne
  Modellanfrage: `Abgebrochen` (`killed`), `Zeitueberschritten` (`timeout`) oder
  `LokalStart` (`error`, `detail: "llama:<category>"`).

## Werkzeuge

Zuerst fuenf lesende bzw. planende Werkzeuge (Dateipfade relativ zum
Arbeitsverzeichnis und kanonisch geprüft, kein Ausbruch per `..` oder Symlink):

- `read_file(path, optional offset/limit/line_numbers)`: liest eine Textdatei
  (Standard 250 Zeilen, max. 2000 Zeilen, bis 256 KiB); `line_numbers=true`
  stellt `{nr:>4} | ` voran.
- `list_directory(path)`: listet ein Verzeichnis.
- `find_files(path, optional pattern)`: findet Dateipfade unter `path` mit
  Stdlib-Glob (`*`, `?`, `**`), ignoriert standardmaessig `.git`, `target`,
  `node_modules`, `.venv`, `venv`, `__pycache__`, `.next`, `dist`, `build`,
  `.mypy_cache`, `.pytest_cache` (sofern Startpfad nicht explizit darin liegt)
  und kappt bei 200 Treffern.
- `search(pattern, path, optional case_insensitive, optional file_glob)`:
  einfache Textsuche ohne Fremdprogramm; ueberspringt die Standard-Ignore-Ordner
  und kappt Trefferzeilen bei 300 Zeichen.
- `update_plan(steps, optional notes)`: laeuft direkt im Eltern-Prozess ohne
  Kind-Delegation (`ToolCall`/`ToolResult` im Ledger); pflegt bis zu 16
  Schritte (`pending|in_progress|done|blocked`, Titel max. 120 Zeichen).

Bei `--access write` kommen zwei Schreibwerkzeuge hinzu; der
Arbeitsordner wird dann der einzige beschreibbare Pfad in der
Overlay-Projektion, das Kind bleibt ohne Netz:

- `write_file(path, inhalt)`: legt eine Datei an oder ueberschreibt sie,
  Elternordner werden angelegt. `inhalt` ist auf 1 MiB begrenzt.
- `replace_file(path, old, new)`: ersetzt `old` durch `new`; `old` muss
  genau einmal vorkommen. `new` ist auf 1 MiB begrenzt. Bei 0 Treffern
  werden nahe Whitespace-tolerante Zeilennummern gemeldet, bei Mehrfachtreffern
  die Startzeilen (ohne Geheimnisdateien als Orakel preiszugeben).

Fuer Schreibpfade werden `..`, absolute Pfade ausserhalb, jeder
`.git`-Bestandteil und Symlink-Ausbrueche einschliesslich Symlink ins Leere
abgelehnt. Neue Dateien erhalten Modus 0644; bestehende Dateien behalten
ihren Modus.

Bei `--access exec` (schliesst `write` ein) kommt
`execute_command {befehl, timeout_s?}` hinzu. Exit-Code `!= 0` gilt
ehrlich als Fehler-Ergebnis (`ok: false`, `is_error` und realer `exit_code` im
Ledger); nur Exit 0 ist Erfolg. Der Befehl laeuft ueber
`/usr/bin/sh -c` im Arbeitsordner mit leerem stdin, stdout und stderr zusammen;
Standard-Frist 120 s, höchstens 900 s. Der Elternprozess wartet auf die
Antwort höchstens `timeout_s` plus 15 s, begrenzt durch die Restzeit des Laufs.
Läuft zuerst die Befehlsfrist ab, entsteht ein Fehler-Ergebnis
(`is_error`, Exit-Code 124 im Ledger, erste Ausgabezeile `exit=timeout
dauer=<ms>ms`). Endet der Befehl genau an der Grenze noch von selbst (Exit-Status
statt Signal beim Beenden), zaehlt sein Ergebnis (`exit=0 ...`), nie beides
zugleich. Jeder Befehl laeuft in einer **inneren
Sandbox**: einem zweiten bwrap innerhalb des Werkzeug-Kinds mit eigenem
User- und PID-Namespace, frischem `/proc`, `--die-with-parent`,
`--new-session` und `--disable-userns`. Die Sicht ist die des Kinds (`/`
wird auf `/` gebunden, schreibbar ist nur, was dort schon schreibbar war);
der Befehl sieht weder das Kind noch dessen Deskriptoren und kann keine
Protokollzeilen faelschen. Bei Fristablauf wird der innere bwrap beendet und
mit ihm der ganze Namespace, auch abgekoppelte Enkel (`setsid`); dasselbe
gilt, wenn der Befehl selbst endet: Hintergrundprozesse ueberleben ihn nicht.
Die Ausgabe wird waehrend der Laufzeit gelesen und auf die ersten und die
letzten 32 KiB gekuerzt (dazwischen ein Vermerk mit der Zahl der
ausgelassenen Bytes); ungueltiges UTF-8 wird ersetzt. In dieser Stufe sieht
die Sandbox statt ganz `/etc` nur eine feste Auswahlliste und zusaetzlich die
Toolchain-Pfade aus `sandbox.v1.json`; die Umgebung ist auf `PATH`, `HOME`,
`LANG`, `TERM`, `CARGO_HOME`, `RUSTUP_HOME` und die Offline-Schalter
beschraenkt. `read` und `write` behalten die engere Sicht. Ein
Toolchain-Pfad wird abgelehnt, wenn er Home selbst oder ein Vorfahr von Home
ist, mit `KALNOR_DATA` kollidiert, unter `/run`, `/proc`, `/sys`, `/dev`,
`/etc`, `/var` oder `/root` liegt, `~/.cargo` selbst ist (zulässig bleiben
dessen Unterordner `bin`, `registry` und `git`), einen Geheimnis-Ort enthaelt oder wenn
unter ihm ein Geheimnis-Ort liegt (feste Liste unter Home: `.ssh`, `.gnupg`,
`.config`, `.claude`, `.codex`, `.aws`, `.kube`, `.docker`, `.password-store`,
`.mozilla`, `.local/share/keyrings`); `~/.local` scheitert damit, auch wenn
`keyrings` nicht existiert.

**Grenzen (alle Stufen):** `/tmp` 1 GiB, Home-tmpfs 2 GiB, `/dev/shm`
256 MiB (strenger als das Home-Limit), `/etc`-tmpfs der schmalen Sicht 1 MiB;
`/dev` ist nach dem Anlegen nur lesbar. Das Kind setzt sich auf nicht
dumpbar, setzt `RLIMIT_CORE` auf 0 und senkt `RLIMIT_NPROC` auf 512, `RLIMIT_FSIZE` auf 2 GiB und
`RLIMIT_NOFILE` auf 1024; Befehle erben sie (gesetzt ueber `rustix`, ohne
`unsafe` und ohne `prlimit`-Hilfsprogramm; scheitert das Setzen, startet das
Kind nicht). `RLIMIT_NPROC` zaehlt je User-Namespace: im inneren Namespace
bleibt eine Forkbombe bei 512 Prozessen stehen, ohne Prozesse des Nutzers
ausserhalb zu stoeren. Der Eltern-Prozess prueft nach jedem Befehl und nach
jedem Schreibwerkzeug die Summe der Dateigroessen in `oben` (Grenze 10 GiB,
Besuchsgrenze 1 000 000 Eintraege; der Durchlauf laeuft deskriptorbasiert
ueber `kalnor_arbeitskopie::ordner_groesse`, folgt keinem Symlink und ist
gegen Tausch Ordner/Symlink waehrend des Befehls fest) und waehrend eines laufenden Befehls alle 5 s; eine
Ueberschreitung beendet das Kind und den Lauf mit Fehler. Die Stufen `read`
und `write` laufen im aeusseren bwrap zusaetzlich mit `--unshare-user
--disable-userns` und `--new-session` (kein `unshare -Ur`); `exec`
braucht im Aeusseren weiterhin User-Namespaces fuer das innere bwrap und
sperrt sie erst im Befehl.

**seccomp-Filter (alle Stufen):** Das aeussere bwrap startet mit `--seccomp 3`.
Das Programm (klassisches BPF, in sicherem Rust erzeugt, `kalnor_sandbox::
seccomp`) prueft die Architektur (fremde: `KILL_PROCESS`; auf x86_64 zusaetzlich
die x32-ABI, Nummer mit Bit `0x40000000`, `EPERM`) und weist `add_key`,
`request_key`, `keyctl`, `kexec_load`, `kexec_file_load`, `init_module`,
`finit_module`, `delete_module`, `bpf`, `perf_event_open` und `userfaultfd` mit
`EPERM` ab; alles andere ist erlaubt. Damit ist der Sitzungs-Schluesselbund des
Hosts aus der Sandbox nicht mehr erreichbar. Der Filter vererbt sich auf das
innere bwrap und die Befehle; `clone`, `unshare`, `mount` und `pivot_root`
bleiben frei, weil das innere bwrap sie braucht. Die Syscall-Nummern (x86_64
und aarch64) stehen mit Quelle im Code und werden im Test gegen die
Kernel-Header des Rechners geprueft. Uebergabe: Sicheres Rust kann keinen
Deskriptor ausser stdin, stdout und stderr vererben (stdio gehoert dem
Werkzeug-Protokoll). Deshalb schreibt der Eltern-Prozess das Programm in eine
Datei (Modus 0600, `O_EXCL`, in `XDG_RUNTIME_DIR`, sonst im Temp-Ordner), und
ein kleiner Starter (`/usr/bin/sh -c 'exec 3<"$1"; shift; exec "$@"'`, die
Argumente gehen nie durch die Shell-Auswertung) oeffnet sie auf Deskriptor 3 und
startet bwrap per `exec` (gleiche PID, die cgroup-Zuordnung des Trampolins
bleibt). bwrap schliesst den Deskriptor, im Kind ist er nicht sichtbar. Die
Datei wird mit dem Kind entfernt. Fehlt die Datei, startet nichts. Auf
anderen Architekturen als x86_64 und aarch64 startet das Werkzeug-Kind nicht
(Meldung: kein seccomp-Filter fuer diese Architektur).

**Restrisiken:** Der seccomp-Filter ist eine Sperrliste und kein vollstaendiger
Schutz: Jeder nicht genannte Syscall bleibt erlaubt, und eine Sperrliste
veraltet mit neuen Kernel-Schnittstellen. Es gibt keine cgroup-Grenzen fuer
Speicher und CPU im Befehl (nur `RLIMIT_NPROC`, `RLIMIT_FSIZE`,
`RLIMIT_NOFILE`, die tmpfs-Groessen und die Groessenpruefung von `oben`): ein
Befehl kann Arbeitsspeicher und Rechenzeit des Hosts bis zur Frist ausreizen;
cgroup-Grenzen folgen mit R17. Der Schutz der Sitzung beruht ausserdem auf
`--new-session`, dem getrennten User-Namespace und nicht dumpbarem Kind; ein
Kernel-Fehler in einem erlaubten Syscall bleibt ein Ausbruchsweg.

Jede Antwort ist auf 256 KiB Inhalt begrenzt, die serialisierte Zeile auf
280 KiB; bei Kürzung erscheint ein Hinweis. Der Eltern-Prozess liest
Antwortzeilen mit einer festen Obergrenze von 300 KiB und ordnet jede Antwort
der laufenden Anfrage zu (`id`). Eine zu lange Zeile, ungueltiges JSON oder
UTF-8, eine Antwort mit falscher Nummer oder eine Zeile ohne Anfrage beenden
das Kind; der Lauf endet mit `error` und `detail`
`werkzeug:Protokollverletzung im Werkzeug-Kind: ...`.
Das Kind läuft ohne Netz und sieht `~/.ssh` sowie `~/.gnupg` nie. Es
beendet sich nicht mit dem Supervisor, sondern bleibt als Waise in der
Lauf-cgroup und wird von `kalnor recover` abgeräumt (`docs/cli.md`).

Schreib- und Ausfuehr-Werkzeuge arbeiten in der Arbeitskopie der Session
(`KALNOR_DATA/worktrees/<session_id>`), nicht im echten Ordner. Der
echte Ordner aendert sich erst durch `kalnor apply <run_id>`.

Ignoriert bleiben in einem Git-Arbeitsbaum genau die Pfade, die
`git check-ignore` meldet. Ohne Git-Arbeitsbaum gilt eine feste Liste
bekannter Cache-Ordner: `target` nur, wenn im selben Ordner eine `Cargo.toml`
liegt (Kandidatenstand; bei gelöschten Pfaden die Basis), sowie `node_modules`, `__pycache__`,
`.pytest_cache`, `.mypy_cache` und `.venv`. Diese Einträge bleiben in der
Arbeitskopie und werden beim Übernehmen übersprungen.

## Schleife

- System-Prompt (Rolle, Arbeitsweise, Werkzeuge, Arbeitsverzeichnis) plus
  optionaler Projekt-Guide aus `AGENTS.md` (keine Symlinks, max. 8 KiB,
  gefiltert durch `kalnor_geheimnis::filtern`), danach der Nutzer-Prompt und
  die `tools`-Definitionen der erlaubten Werkzeuge.
- Antwort mit `tool_calls` -> Werkzeug-Kind (bzw. `update_plan` im Eltern-Prozess)
  ausführen -> `tool`-Nachrichten -> nächste Anfrage; mehrere `tool_calls`
  werden nacheinander ausgeführt. Vor jedem Werkzeugaufruf und nach einer
  Freigabe prüft Kalnor Abbruch und Restzeit. Erreicht der Lauf sein
  Zeitlimit, endet er mit `timeout`. Weitere Aufrufe derselben Antwort
  werden nicht mehr gestartet. Erweiterungen erhalten die Laufzeitgrenze
  über ihr kooperatives Abbruch-Handle.
- Im Terminal zeigt die offene Freigabe Server, Werkzeug und alle Argumente
  als JSON mit sichtbaren Escape-Sequenzen für Steuerzeichen. Bei umgeleitetem
  `stderr` geht die Abfrage direkt an `/dev/tty`. Scheitert die Ausgabe, endet
  der Lauf ohne Werkzeugaufruf. Bei externer Entscheidung enthält der Hinweis
  auf `stderr` nur die Kennungen und Namen.
- Ein gesetztes Kostenlimit wird vor jedem Versand geprüft, auch vor
  Wiederholungen und dem zweiten Versuch ohne `stream_options`.
- Kontext-Hygiene (`kontext.rs`): Unterhalb von 55% geschätzter Auslastung
  bleibt der Verlauf für stabiles Prefix-Caching unberührt. Darüber kürzt Tier-1-Pruning
  ältere `tool`-Ausgaben (>1500 Bytes; letzte 4 Runden geschützt). Ab >=75%
  Auslastung (ab >=6 Runden) oder reaktiv bei `ContextLength` (höchstens 2×
  pro Lauf) verdichtet Tier-2 einen Teilverlauf zu einem strukturierten
  `[KONTEXT-HANDOFF nach Runde N]` mit Auftrag, `Arbeitsplan`, geänderten/gelesenen
  Dateien und letzten Befehlen/Fehlern unter Erhalt der letzten 2 Runden.
- Festfahr-Wächter und Runden-Hinweis: Nach 2× identischem Fehlschlag oder
  3 reinen Fehlerrunden in Folge injiziert die Schleife einen korrigierenden
  `[HARNESS-HINWEIS: ...]` (im Anthropic-Messages-Adapter in die bestehende
  `user`/`tool_result`-Nachricht gemergt); ab `runde + 2 == max_runden`
  (`max_runden >= 4`) folgt ein Wrap-up-Hinweis.
- Antwort ohne `tool_calls` beendet die Schleife und ergibt `assistant_text`.
  Auch in Werkzeugrunden wird nicht-leerer Begleittext (ohne `<think>`) als
  `assistant_text` VOR den `tool_call`-Ereignissen der Runde geschrieben.
- Textaufruf-Rettung (`AnbieterProfil::text_toolcall_rettung`, nur `local` an; DeepSeek und
  Kimi liefern strukturierte `tool_calls` und haben das Flag aus; die kommende Anbieter-Registry
  setzt es pro Anbieter): Lokale Modelle (Qwen3-Coder) geben den Aufruf mitunter als Text aus,
  weil Ollama ihn nicht in `tool_calls` umwandelt. Hat eine Antwort KEINE strukturierten
  `tool_calls` und gibt es Werkzeuge (Zugriff nicht `none`), liest `textaufruf.rs`
  Qwen-XML (`<function=NAME><parameter=K>V</parameter></function>`, optional in
  `<tool_call>`, verwaister `</tool_call>` ohne Wirkung) und Hermes-JSON
  (`<tool_call>{"name":...,"arguments":{...}}</tool_call>`), auch mehrere je Antwort.
  Der Name muss im Request angeboten worden sein; Parameter werden gegen das Schema geprueft
  (Pflichtparameter, bekannte Schluessel, Typen; XML-Werte werden nach Schema-Typ
  umgewandelt). Unvollstaendiges, unlesbares oder schemawidriges Markup wird nie geraten:
  ein schlechter Aufruf verwirft die ganze Antwort. Gerettete Aufrufe laufen danach
  denselben Weg wie strukturierte (Freigaben, Sandbox, Erweiterungen). Im Verlauf steht eine
  assistant-Nachricht mit `tool_calls` (IDs `rettung_<runde>_<index>`, `content` = Text ohne
  Markup) plus je eine `tool`-Nachricht; das Ledger zeigt `assistant_text`, `tool_call`,
  `tool_result` wie sonst, die ID-Vorsilbe macht gerettete Aufrufe erkennbar.
- Kein stilles `completed`: Endet ein Lauf (Flag an, Werkzeuge angeboten) mit einer
  Schlussantwort, die erkennbares, aber nicht verwertbares Werkzeug-Markup enthaelt
  (`<function=`, `<tool_call>`, `</tool_call>`, `<parameter=`), schliesst er mit
  `run_finished` Status `error`, Exit 1 und `detail:
  "werkzeug_markup_unbrauchbar: <grund>; runden:N;werkzeug_rettungen:M"`. Das schliesst den
  Fall "write/exec-Lauf ohne je ein Werkzeug in der ersten Runde" ein. Der Vertrag bleibt
  unveraendert (`detail` ist freier Text).
- Statistik: Gerettete Aufrufe stehen im `detail` von `run_finished` als
  `werkzeug_rettungen:M` (nur bei M > 0 bzw. im Fehlerfall; fehlt der Eintrag, war es 0).
- Grenzen: gestaffeltes Standard-`max_runden` (`none`/`read` 20, `write` 30,
  `exec` 40; explizit per `--max-rounds` überschreibbar), Zeitlimit des Laufs,
  Abbruch-Handle.
- `tool_choice` ist `auto`; Streaming siehe „Token-Streaming (R23)“.
- Jede HTTP-Anfrage ohne Strom laeuft in einem Arbeitsfaden; die Hauptschleife wartet
  mit 50-ms-Frist am Kanal, damit `kalnor kill` eine haengende Antwort sofort
  als `killed` abschliesst. Ein Strom liest im Arbeitsfaden und wertet im Lauffaden aus
  (gleicher 50-ms-Takt, siehe unten).

## Fehlerregeln

- Wiederholung je Fehlerklasse (Vertrag 0.20.0, `fehlerklasse.rs`): `overloaded` (5xx,
  Netzfehler, Code aus `errors.overload_codes`) wird begrenzt wiederholt: 3 Versuche mit
  zwei Pausen (2 s und 8 s), ein `Retry-After` verlängert die Pause bis `retry.max_retry_after_ms`
  (Standard 30 s; nur diese Obergrenze, keine dritte Pause). `rate_limited` (429) wird ebenso
  wiederholt, endet aber sofort ohne Warten, wenn `Retry-After` die Grenze übersteigt (Sekunden
  oder HTTP-Datum). Passt eine Pause nicht mehr in das Zeitlimit des Laufs, endet der Lauf
  sofort; die
  Wartezeit steht dann in `run_finished.failure.retry_after_ms`. `quota_window`, `billing`,
  `auth`, `context_length`, `policy`, `invalid_request` und `other` werden nie wiederholt.
  Lokal sind es höchstens zwei Versuche.
- Klassen der HTTP-Antwort (Reihenfolge): Guthabenregel der Registry (`billing`), Codes der
  Registry (`quota_window_codes`, `overload_codes`, `rate_limit_codes`, `context_codes`,
  `policy_codes`), dann der Status: 401/403 `auth`, 402 `billing`, 413 `context_length`, 429
  `rate_limited`, 5xx `overloaded`, 400 mit „maximum context length“, „context_length_exceeded“ oder „exceeds the context window“ im Text `context_length`, übrige
  4xx `invalid_request`. `finish_reason: content_filter` (HTTP 200) ist `policy`; die Kosten der
  Anfrage stehen vorher im Ledger. Kimi `rate_limit_reached_error` ist `rate_limited`, nicht
  `quota_window`: der Code meldet auch RPM und TPM, ein Tagesfenster ist daraus nicht ableitbar.
  `run_finished.failure` trägt nur Klasse, Anbieter, Modell, Status, einen bereinigten Code
  (`[A-Za-z0-9_.:-]`, höchstens 48 Zeichen, ohne Schlüsselpräfixe wie `sk-`), Wartezeit und Reset, nie den Fehlertext.
- Weiterleitungen (3xx) werden nie verfolgt, auch nicht bei externen
  Anbietern: ein Schluessel geht nur an den konfigurierten Host. `ureq` 3.5.1
  sendet `Authorization` bei einer Weiterleitung ohnehin nie mit
  (`RedirectAuthHeaders::Never`, Standard); `max_redirects(0)` gilt
  unabhaengig davon. Ein 3xx endet wie jeder andere unerwartete Status.
- Kimi 429 mit `engine_overloaded_error` zählt als wiederholbar;
  `exceeded_current_quota_error` bricht sofort mit `guthaben` ab.
- DeepSeek 402 und alle übrigen 4xx brechen sofort mit `detail` ab.
- Netzfehler werden wie 5xx behandelt.
- Kimi-Antworten über 900 s drohen bei non-stream Requests in einen 504 zu
  laufen; mit Streaming (Standard für kimi, R23) gibt es diese Grenze nicht mehr, mit
  `--stream=off` bleibt sie.

## Token-Streaming (R23)

Pakete 1 und 2 (Adapter, `chat`, Arbeitsfläche); ohne Vertragsänderung (Vertrag 0.22.0
unverändert).

- **Kettenschritte streamen nicht** (Abweichung von E7 im Entwurf): ein Abbruch nach dem
  ersten Token wäre nicht mehr wiederholbar, und `usage` unknown stoppte Ketten mit Budget;
  Ketten sollen robust sein. Entsprechend gibt es dort keine Live-Datei; die 900-s-Grenze von
  Kimi gilt in Ketten weiter.
- **Wer streamt:** `deepseek`, `kimi`, `anthropic-api` und Registry-Einträge mit `dialect.stream: true`
  (`AnbieterProfil::strom`; eingebettet an für deepseek, kimi und anthropic-api, eigene Einträge ohne die
  Angabe aus); `local` nur mit `--stream`. `run --stream[=on|off|auto]`, `KALNOR_STREAM=0|1`
  (bei `auto`) und die Voreinstellung des Anbieters, in dieser Reihenfolge. `claude` schreibt die
  Textdeltas aus `--include-partial-messages` über den Runner in dieselbe Live-Datei
  (`kalnor_runner::live`); `codex` hat keine Deltas.
- **Teiltext nach Abbruch:** reißt ein Strom nach dem ersten Inhalt ab oder wird der Lauf
  abgebrochen, steht der sichtbare Teil als `assistant_text` mit `partial: true` im Ledger
  (contract 0.25.0, geschwärzt wie jeder Ledger-Text) und in der Sitzungsdatei.
- **Aggregat statt zweiter Pfad:** `sse.rs` liest SSE (`\n`/`\r\n`, mehrzeiliges `data`,
  Kommentare, `[DONE]`, Zeile höchstens 1 MiB, Aggregat höchstens 10 MiB) und baut dasselbe
  Objekt wie der JSON-Body (`choices[0].message`, `usage`, `id`, `model`; Werkzeugaufrufe je
  `index`; `usage` auch aus `choices[0].usage`). Alles dahinter (Zähler, ein `usage` je Anfrage,
  Sitzung, Rohstrom, Kostenregeln) bleibt unverändert. `stream:true` mit
  `stream_options.include_usage`; lehnt der Server das Feld mit 400/422 ab, folgt genau ein
  Versuch ohne das Feld, bei jedem 400/422 auf eine Anfrage mit `stream_options` und unabhängig
  vom Meldungstext (nicht jeder Server nennt das Feld; ein echter Anfragefehler kostet so einen
  zweiten, ebenfalls abgelehnten Versuch); der Verzicht gilt für den Rest des Laufs, auch für
  Wiederholungen. Antwortet ein Server mit `application/json`,
  läuft der Body wie bisher (ein einziges Textereignis).
- **Fehlerregeln:** Vor dem ersten Inhalt (Text, Reasoning oder Aufruffragment) gelten die
  Wiederholungsregeln je Fehlerklasse unverändert; auch ein `error`-Rahmen vor dem ersten
  Inhalt wird nur wiederholt, wenn seine Klasse `overloaded` oder `rate_limited` ist (Guthaben,
  Auth, Kontext, Inhaltsregel enden sofort). Nach `finish_reason` zählt jeder Fehler ausser dem
  Abbruch nicht mehr (Antwort und `usage` bleiben). Danach gibt es keinen Wiederholversuch.
  Fehler und Abbruch nach Inhalt: `usage` mit `unknown`-Zählern, bekannter Dauer und
  `raw: {"strom":"abgebrochen"}`, der Teiltext **nicht** im Ledger (E3), als Assistent-Nachricht
  nur in der Sitzungsdatei (E4, damit ein Folgeauftrag funktioniert), angefangene Werkzeugaufrufe
  verworfen; `run_finished` `error` mit `detail: stromfehler:<grund>` (`verbindung`,
  `leerlauf`, `ungueltig`, `zu_gross`, `ohne_ende`; Klasse `overloaded` bzw. `other`) oder
  die klassifizierte Ursache eines `data:{"error":…}`-Rahmens, bzw. `killed`/`timeout`.
  Endet der Strom nach `finish_reason`, aber ohne `[DONE]`, ist er regulär; fehlt dann die Usage,
  schreibt der Lauf `usage` mit `unknown`-Zählern (`raw: {}`) und fragt nicht erneut.
- **Abbruch und Leerlauf:** Der Lauffaden prüft Abbruch-Handle, Zeitlimit und Leerlauf alle 50 ms,
  der Lesefaden blockiert allein. Abbruch (`kalnor kill`, Strg+C, `chain cancel`) wirkt
  sofort; ein blockierter Lesefaden bleibt als Waise zurück und endet mit der Verbindung bzw.
  dem Prozess. Leerlauffrist 60 s ohne ein Byte (Keep-Alive-Kommentare zählen), danach
  `stromfehler:leerlauf`; im Debug-Build über `KALNOR_TEST_STREAM_IDLE_MS` verkürzbar. Der
  Agent hat für Ströme keine Frist für den ganzen Body; die Laufzeit begrenzt das Zeitlimit.
- **Live-Datei:** `KALNOR_DATA/live/<run_id>.jsonl` (Ordner 0700, Datei 0600, `create_new`),
  Format Version 1 (`kopf`, `start`, `text`, `ende` mit `fertig|abbruch|fehler`, `gekappt`),
  Schreibtakt höchstens 50 ms oder 256 Bytes, höchstens 16 MiB je Lauf. `ende` steht vor `usage`
  und `assistant_text` im Ledger; der Lauf löscht die Datei am Ende, `recover` und der Start der
  Arbeitsfläche räumen Dateien beendeter oder (nach einem Tag) unbekannter Läufe auf. Kettenschritte
  nutzen den Strom nur als Transport und schreiben keine Live-Datei (E7). Die Datei ist kein Teil
  des Vertrags.
- **Vertraulichkeit:** Live zeigt nie mehr als das Ledger (Ausnahme: der Teiltext eines
  abgebrochenen Segments steht nur live und in der Sitzungsdatei, nie im Ledger). Jedes sichtbare Delta läuft durch den
  Markup-Filter (Textaufruf-Rettung: ab `<tool_call>`/`<function=` nichts mehr; die Rettung
  arbeitet auf dem aggregierten Text) und `kalnor_geheimnis::DeltaFilter` (Umgebungswerte,
  aktiver Laufschlüssel, Muster) mit Haltepuffer von drei Wörtern, ohne Schnitt zwischen
  Stichwort und Wert (auch `"Bearer`, `(Basic`) und mit jedem Privatschlüssel-Block ganz im
  Puffer, bis seine `-----END`-Zeile da ist. Ein Eigenschaftstest sichert für jede
  Zerlegungsbreite: Delta-Ausgabe gleich Gesamtfilter auf dem Gesamttext. Nach 4 KiB ohne
  sicheren Schnitt weicht die Zwangsfreigabe auf das letzte Zeichen ausserhalb von
  `[A-Za-z0-9_+/=~.-]` zurück; gibt es keins, ersetzt die Live-Anzeige das lange Token durch
  `[gekürzt: langes Token]` (das Ledger bekommt den ganz gefilterten Text). Datenzeilen eines
  SSE-Rahmens ohne Leerzeile sind auf 1 MiB begrenzt, Aufruf-`id` und -`name` zählen zum
  Aggregat. Reasoning wird nie gezeigt
  oder geschrieben. Auch fertige Antworten laufen in `chat` durch den Filter (E9). Die
  Diagnosezeilen des Rohstroms (`chunk`, alle 20 Ereignisse oder 1 s, mit Flush) tragen nur den
  gefilterten Text.
- **Rohstrom:** Anfrage wie bisher eine Zeile; die Antwort als
  `{"direction":"response_stream","content":<Aggregat>,"chunks":n,"ende":"…","erste_ms":…}`
  (ein Server ohne SSE schreibt wie bisher `response`).
- **Anzeige:** `chat` (Details `docs/chat-spec.md`) und Arbeitsfläche (`GET /api/runs/{id}/live`,
  `docs/web.md`) ersetzen das live Gezeigte durch den `assistant_text` des Ledgers.
- **Offen:** Teiltext nach Abbruch geht beim Neuladen der Arbeitsfläche verloren (E3);
  `usage.ttft_ms`, `assistant_text.partial`, SSE im Web und `claude`-Deltas sind spätere Pakete.

## Ereignisse und Rohstrom

- Pro Lauf: `routing_decision`, `run_started` (backend = Anbietername, model,
  `session_id` = `sess_` plus 32 Hex-Zeichen), je Antwort ein `usage`, dazu
  `assistant_text`, `tool_call`, `tool_result` und am Ende `run_finished`.
- `usage` trägt `provider` = Anbietername, `provider_request_id` = Antwort-`id`,
  die Zähler je Anbieter abgeleitet, `models` =
  `[Antwort-Modell]`, `duration_ms` = Dauer der Anfrage beim Anbieter in
  Millisekunden und `raw` = Usage-Objekt unverändert. Reasoning-Text wird
  nicht als eigenes Ereignis gespeichert.
- Kosten werden über `prices.v3.json` nach dem Zeitpunkt der Antwort (bei
  Haiku 5.5 nach der Promptlänge, `docs/ledger.md`) bestimmt; ohne belegten
  Preis bleibt der Wert `unknown`. Lokal gibt es keinen Preis:
  Listenpreis-Aequivalent und `cost_billed_micro_usd` bleiben `unknown`
  (`docs/ledger.md` und das Billing-Schema sehen fuer `local` keinen Billing-
  Betrag vor; `quota_window_id` ist `null`).
- Usage lokal: `prompt_tokens` und `completion_tokens`; `cache_read` aus
  `prompt_tokens_details.cached_tokens` (fehlt das Objekt, `unknown`),
  `cache_write` ist 0 (Ollama kennt keinen Cache-Write-Zaehler),
  `reasoning` ist `unknown` (wird nicht gemeldet).
- Rohstrom: jede Anfrage und Antwort als JSON-Zeile zstd-komprimiert unter
  `roh/<run_id>.provider.zst`, ohne Schlüssel und ohne `Authorization`-Header.
  Scheitert das Öffnen, räumt Kalnor das Werkzeugkind auf und schließt
  den Lauf mit `run_finished` und Status `error` ab. Es geht keine Anfrage
  an den Anbieter.

## Unterhaltungen

- Jeder Provider-Lauf vergibt eine Session-ID und meldet sie in
  `run_started.session_id`.
- Der Nachrichtenverlauf wird nach jeder Modellrunde (nach den
  Werkzeugergebnissen der Runde und vor der naechsten Anfrage) und beim Ende
  des Laufs gespeichert, auch nach Fehler oder Abbruch, unter
  `KALNOR_DATA/sessions/<session>.json` (Datei 0600, Ordner
  0700, atomar via Temp-Datei und `rename`). Die Datei enthaelt nur Anbieter,
  Modell und Nachrichten, nie API-Schluessel. Werkzeugaufrufe ohne Ergebnis
  (Abbruch oder Fehler mitten in einer Runde) werden im gespeicherten Verlauf
  mit dem Ergebnis "abgebrochen" abgeschlossen, damit die API des Anbieters
  den Verlauf bei `--resume` annimmt.
- `--resume <session>` laedt den Verlauf, haengt den neuen Auftrag an und
  verlangt passenden Anbieter und passendes Modell; unbekannte oder
  ungueltige Session-IDs sind ein Bedienfehler.

## Test-Hilfen

- `fakeanbieter` (`crates/provider/src/bin/fakeanbieter.rs`) ist ein echter
  HTTP/1.1-Server auf `127.0.0.1:0`: Er spielt ein JSONL-Skript mit Antworten
  ab (Status, Body, optional `delay_ms`, optional `retry_after`) und schreibt
  jede empfangene Anfrage (Header ohne Authorization-Wert, Body) in eine
  Datei. Er wird von den Provider-Integrationstests und von
  `kalnor selftest --offline --backend deepseek|kimi|local` verwendet;
  lokal laeuft gegen den Fake-Anbieter mit `KALNOR_LOCAL_BASE_URL`.
- Streaming-Eintraege des Fakes: `stream` (Liste von Rahmen: JSON-Objekt wird `data: <json>`,
  eine Zeichenkette wird roh gesendet), `chunk_delay_ms`, `ohne_done`, `abbruch_nach` (Verbindung
  nach n Rahmen ohne Ende schliessen), `haengen_nach` (nach n Rahmen 30 s schweigen), `content_type`.
  Antwort mit `Transfer-Encoding: chunked`. Das Golden fuer Streaming ist
  `crates/kalnor/tests/fixtures/anbieter_golden_strom.json` (neu aufnehmen nur bewusst mit
  `KALNOR_GOLDEN_STROM_AUFNEHMEN=1`); `anbieter_golden.json` laeuft mit `--stream=off` unveraendert.
- Das Sandbox-Kind kennt das versteckte Diagnose-Werkzeug
  `__kalnor_network_diagnostic__`: Es meldet die aus `/proc/net/dev` sichtbaren
  Netz-Schnittstellen (ohne `--share-net` nur `lo`). Es steht nur für Tests
  bereit und ist nicht in den Werkzeug-Definitionen der API sichtbar.
