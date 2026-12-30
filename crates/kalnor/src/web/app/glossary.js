// Glossary data, search helpers, word-selection bar, and user-guide dialog controller.
// Strict CSP: zero inline markup, DOM updates exclusively via textContent.

export const GLOSSAR = [
  {
    begriff: "Erste Schritte",
    aliase: ["einrichtung", "start", "setup", "konfiguration"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Pflicht ist nur mindestens ein Backend unter Einstellungen → Backends (Abo-CLI wie Claude/Codex/Antigravity, API-Schlüssel oder lokaler Server). Alles Weitere (Wissen, Multi-Machine-Abgleich, Terminal, Desktop-Bedienung, Standards) ist optional.",
    beispiel: "Mit „Anmeldung prüfen“ bzw. „Schlüssel prüfen“ siehst du sofort, ob das Backend einsatzbereit ist."
  },
  {
    begriff: "Verbrauchsabgleich",
    aliase: ["usage_sync", "usage sync", "multi-machine", "maschinen", "sync"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Optionaler Abgleich von Kosten und Verbrauch über mehrere Rechner (z. B. Linux und Windows) über einen frei wählbaren Ordner in ~/.config/kalnor/sources.json (Block „usage_sync“ mit path, machine_id und git_sync).",
    beispiel: "Der Befehl `kalnor usage sync` schreibt je Maschine eigene Monatsdateien ohne Merge-Konflikte; unter Kosten & Verbrauch erscheint dann „Nach Maschine“."
  },
  {
    begriff: "Wissens-Repo",
    aliase: ["wissen", "sources.json", "wissensquelle", "schutzstufen", "scopes"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Optionales Markdown-Repository für Notizen mit den Schutzstufen public, work und private. Den Ordner verbindest oder erstellst du unter Einstellungen → Konfiguration.",
    beispiel: "Notizen aus private/ werden bei externen API-Backends automatisch zurückgehalten."
  },
  {
    begriff: "Geheimnisse",
    aliase: ["secrets", "keys.env", "mcp.env", "api-schlüssel", "schlüssel"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "API-Schlüssel und MCP-Zugangsdaten liegen lokal unter ~/.config/kalnor/secrets/keys.env und mcp.env mit Dateischutz 0600 (nur dein Benutzerkonto, nicht zusätzlich verschlüsselt). Sie werden nie wieder im Klartext angezeigt, in Werkzeug-Sandboxes ausgeblendet und vor dem Modell automatisch geschwärzt.",
    beispiel: "Unter Einstellungen → Konfiguration → Schlüssel & API-Keys trägst du Schlüssel für DeepSeek, Kimi, Anthropic API, OpenRouter oder MCP-Server ein."
  },
  {
    begriff: "Datenschutz-Badge",
    aliase: ["datenschutz", "lokal", "online", "local_only", "privacy"],
    kategorie: "Sicherheit & Dateien",
    kurz: "Das Badge im Gesprächskopf zeigt sofort, ob ein Gespräch lokal (Lokal), über ein Abo (Online · Abo) oder über eine externe API (Online · API) läuft – und warnt ehrlich, falls ein aktuell lokales Gespräch früher online war.",
    beispiel: "Beim Wechsel von einem rein lokalen Gespräch auf ein Online-Backend fragt Kalnor nach: Abbrechen, Ohne Verlauf online senden oder Mit Verlauf online senden."
  },
  {
    begriff: "Komprimieren (/compact)",
    aliase: ["compact", "komprimierung", "checkpoint"],
    kategorie: "KI & Modelle",
    kurz: "Fasst ein langes Gespräch zu einem kompakten Checkpoint zusammen und startet ab dort eine frische Sitzung. Spätere Kontext-Brücken übernehmen nur noch diese Zusammenfassung und alle neuen Aufträge danach.",
    beispiel: "Im Gespräch oben auf „Komprimieren“ klicken oder /compact im Eingabefeld eingeben."
  },
  {
    begriff: "Lokale Server",
    aliase: ["ollama", "llama.cpp", "local-servers", "lokal"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Laufende lokale Modellserver (Ollama, llama.cpp, LM Studio) werden automatisch erkannt und unter Einstellungen → Lokale Server verwaltet (inklusive Hardware/VRAM-Ansicht, Optimierung und Durchsatzmessung).",
    beispiel: "Jede Änderung an local-servers.json landet im Reiter Verlauf und lässt sich dort wieder zurücknehmen."
  },
  {
    begriff: "Entwicklungsstandards",
    aliase: ["standards", "standards.v1.json", "ui-profile"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Globale Vorgaben in ~/.config/kalnor/standards.v1.json (pflegbar unter Einstellungen → Standards), die von einer Projektdatei .kalnor/standards.json gezielt überschrieben werden können.",
    beispiel: "Dort kannst du auch ein .kalnor/ui-profile.json für automatische UI-Prüfungen erzeugen."
  },
  {
    begriff: "Desktop-Bedienung",
    aliase: ["desktop", "app-steuerung", "erweiterter zugriff"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Unter Einstellungen → Bedienung findest du drei standardmäßig ausgeschaltete Funktionen mit erweitertem Zugriff: Terminal in der App, Recherche-Browser ohne Projekt und Desktop-Bedienung (mit Sperr-/Erlaubnisliste).",
    beispiel: "Passwortfelder bleiben bei der Desktop-Bedienung immer gesperrt."
  },
  {
    begriff: "Warteschlange",
    aliase: ["queue", "einreihen"],
    kategorie: "Einrichtung & Hilfe",
    kurz: "Während ein Auftrag läuft, kannst du Folgeaufträge mit „Einreihen“ vormerken oder mit „Sofort“ direkt dazwischengehen.",
    beispiel: "Eingereihte Aufträge lassen sich in der Warteschlange bearbeiten, verschieben oder entfernen."
  },
  {
    begriff: "Backend",
    aliase: ["backends", "anbieter"],
    kategorie: "Grundlagen",
    kurz: "Der KI-Dienst oder das Programm, das deine Anfrage ausführt (z. B. Claude, Codex, Antigravity oder ein lokales Modell).",
    beispiel: "Wenn ein Dienst sein Kontingent erreicht, kannst du im selben Gespräch auf ein anderes Backend wechseln."
  },
  {
    begriff: "Arbeitskopie",
    aliase: ["arbeitskopien", "working copy"],
    kategorie: "Sicherheit & Dateien",
    kurz: "Ein geschützter Zwischenbereich für Dateiänderungen. Die KI schreibt zuerst hier hinein, nicht direkt in deinen Projektordner.",
    beispiel: "Erst wenn du auf „Übernehmen“ klickst, landen die Änderungen im echten Ordner; mit „Verwerfen“ bleibt alles beim Alten."
  },
  {
    begriff: "Sandbox",
    aliase: ["huelle", "hülle"],
    kategorie: "Sicherheit & Dateien",
    kurz: "Eine abgeschottete Umgebung, in der Befehle der KI laufen. Sie begrenzt, welche Ordner, Programme und Netzwerke erreichbar sind.",
    beispiel: "Im Modus „Lesen“ darf die KI Dateien ansehen, aber nichts verändern oder ins Netz senden."
  },
  {
    begriff: "Git",
    aliase: ["versionsverwaltung"],
    kategorie: "Git",
    kurz: "Ein System, das alle Änderungen an Dateien wie ein lückenloses Tagebuch speichert. Du kannst jederzeit sehen, was geändert wurde, und zu früheren Ständen zurückkehren.",
    beispiel: "Wenn in Kalnor oben ein „Branch“ steht, liegt dein Projektordner in einem Git-Repository."
  },
  {
    begriff: "Repository",
    aliase: ["repo", "repos", "projekt-repo"],
    kategorie: "Git",
    kurz: "Ein Projektordner, den Git überwacht. Darin stecken deine Dateien und (unsichtbar im Unterordner .git) die gesamte Änderungshistorie.",
    beispiel: "Jedes Projekt auf GitHub oder Gitea ist ein eigenes Repository."
  },
  {
    begriff: "Branch",
    aliase: ["branches", "zweig", "task-branch", "main", "development"],
    kategorie: "Git",
    kurz: "Ein eigener Arbeitszweig neben dem Hauptstand (meist „main“). So kannst du neue Dinge ausprobieren, ohne den funktionierenden Stand kaputtzumachen.",
    beispiel: "Erst wenn alles fertig und getestet ist, übernimmt man die Änderungen aus dem Branch zurück in main."
  },
  {
    begriff: "Commit",
    aliase: ["commits", "committen"],
    kategorie: "Git",
    kurz: "Ein bewusst gespeicherter Zwischenstand mit kurzer Beschreibung. Wie ein Speicherpunkt im Spiel, zu dem du später zurückspringen kannst.",
    beispiel: "Statt alles auf einmal zu speichern, macht man nach jedem abgeschlossenen Schritt einen kleinen Commit."
  },
  {
    begriff: "Merge",
    aliase: ["mergen", "zusammenführen", "fast-forward"],
    kategorie: "Git",
    kurz: "Das Zusammenführen eines Branches zurück in einen anderen Zweig (z. B. von deinem Arbeitszweig in main).",
    beispiel: "„Branch übernehmen“ in Kalnor macht genau so einen Merge in deinen Ziel-Branch."
  },
  {
    begriff: "Push",
    aliase: ["pushen", "hochladen"],
    kategorie: "Git",
    kurz: "Sendet deine lokal gespeicherten Commits auf den Server (z. B. GitHub oder Gitea), damit sie gesichert und für andere sichtbar sind.",
    beispiel: "Solange du noch nicht gepusht hast, liegen deine Commits nur auf deinem eigenen Rechner."
  },
  {
    begriff: "Pull",
    aliase: ["pullen", "herunterladen", "fetch"],
    kategorie: "Git",
    kurz: "Holt neue Änderungen vom Server in deinen lokalen Projektordner herunter und führt sie mit deinem Stand zusammen.",
    beispiel: "Vor neuer Arbeit lohnt sich ein Pull, damit du auf dem aktuellsten Stand startest."
  },
  {
    begriff: "Pull Request",
    aliase: ["pr", "merge request", "mr"],
    kategorie: "Git",
    kurz: "Ein Vorschlag auf GitHub/Gitea, einen fertigen Branch zu prüfen und in den Haupt-Branch zu übernehmen.",
    beispiel: "So können andere (oder du selbst in Ruhe) alle Änderungen ansehen, bevor sie endgültig zusammengeführt werden."
  },
  {
    begriff: "Worktree",
    aliase: ["git-worktree", "worktrees"],
    kategorie: "Git",
    kurz: "Ein eigener, paralleler Git-Arbeitsordner auf einem eigenen Branch für einen Auftrag.",
    beispiel: "Mehrere Aufgaben können gleichzeitig in getrennten Worktrees arbeiten, ohne sich gegenseitig zu überschreiben."
  },
  {
    begriff: "Diff",
    aliase: ["diffs", "changes"],
    kategorie: "Git",
    kurz: "Der zeilenweise Vergleich zwischen altem und neuem Stand einer Datei (grün = neu, rot = entfernt).",
    beispiel: "Im Reiter „Änderungen“ siehst du vor dem Übernehmen genau, welche Zeilen angepasst wurden."
  },
  {
    begriff: "Konflikt",
    aliase: ["konflikte", "conflict", "apply-branch"],
    kategorie: "Git",
    kurz: "Zwei Änderungen berühren dieselbe Datei im Projektordner und in der Arbeitskopie. Beim Übernehmen bietet Kalnor 3 Wege: in einen neuen Git-Branch sichern (kalnor/apply-…), nur konfliktfreie Dateien übernehmen oder alle nach Bestätigung überschreiben.",
    beispiel: "Mit „In neuen Git-Branch sichern“ bleibt dein Arbeitsordner komplett unberührt und du kannst später sauber per `git merge` zusammenführen."
  },
  {
    begriff: "MCP",
    aliase: ["mcp-server", "model context protocol"],
    kategorie: "Werkzeuge",
    kurz: "Eine standardisierte Schnittstelle, über die eine KI Werkzeuge und externe Programme (z. B. Browser, Datenbank oder Editor) nutzen kann.",
    beispiel: "In den Einstellungen legst du fest, welche MCP-Werkzeuge ein Auftrag verwenden darf."
  },
  {
    begriff: "Skills",
    aliase: ["skill", "fähigkeiten"],
    kategorie: "Werkzeuge",
    kurz: "Wiederverwendbare Anleitungen und Hilfsskripte für wiederkehrende Aufgaben, die bei Bedarf geladen werden.",
    beispiel: "Ein Skill beschreibt z. B., wie ein bestimmtes Projekt getestet oder gebaut wird."
  },
  {
    begriff: "Token",
    aliase: ["tokens"],
    kategorie: "KI & Modelle",
    kurz: "Die kleine Texteinheit, in der KI-Modelle Text lesen, zählen und abrechnen (im Schnitt etwa ein halbes bis dreiviertel Wort).",
    beispiel: "Lange Eingaben und lange Antworten verbrauchen mehr Tokens und damit mehr Kontingent."
  },
  {
    begriff: "Cache",
    aliase: ["cache-read", "cache-write", "zwischenspeicher"],
    kategorie: "KI & Modelle",
    kurz: "Ein schneller Zwischenspeicher für wiederkehrende Gesprächsteile, damit das Modell sie nicht jedes Mal neu verarbeiten muss.",
    beispiel: "Hohe Cache-Treffer senken Wartezeit und Kosten bei längeren Gesprächen deutlich."
  },
  {
    begriff: "Kontingent",
    aliase: ["kontingente", "quota", "limit"],
    kategorie: "KI & Modelle",
    kurz: "Das verfügbare Nutzungs- oder Zeitfenster-Limit eines Anbieters, bevor eine Pause bis zum nächsten Reset nötig ist.",
    beispiel: "Die Ringe unten links zeigen, wie viel vom aktuellen Stunden- oder Wochenkontingent noch frei ist."
  },
  {
    begriff: "Kette",
    aliase: ["auftragskette", "chain"],
    kategorie: "Grundlagen",
    kurz: "Ein mehrstufiger Ablauf aus Planer, Umsetzer und Prüfer (Reviewer), bei dem Ergebnisse automatisch geprüft werden.",
    beispiel: "Wenn der Prüfer Fehler findet, startet automatisch eine Reparatur-Runde."
  },
  {
    begriff: "Router",
    aliase: ["routing"],
    kategorie: "KI & Modelle",
    kurz: "Die automatische Auswahl des passenden Backends und Modells für einen Kettenschritt anhand der Aufgabe und bisherigen Erfahrung.",
    beispiel: "Einfache Aufgaben bekommen ein günstiges Modell; nach einem Fehlversuch eskaliert der Router eine Stufe höher."
  },
  {
    begriff: "Reasoning",
    aliase: ["thinking", "denktiefe"],
    kategorie: "KI & Modelle",
    kurz: "Wie gründlich ein Modell vor der Antwort Zwischenschritte durchdenkt.",
    beispiel: "Höheres Reasoning hilft bei kniffligen Bugs, dauert aber etwas länger."
  },
  {
    begriff: "Effort",
    aliase: ["aufwand"],
    kategorie: "KI & Modelle",
    kurz: "Einstellung für den Rechen- und Denkaufwand, den ein Modell pro Anfrage einsetzen soll.",
    beispiel: "Für schnelle Routinefragen reicht ein niedriger Wert, für Architektur oder Reviews ein hoher."
  },
  {
    begriff: "Sitzung",
    aliase: ["session", "session-id"],
    kategorie: "Grundlagen",
    kurz: "Der laufende Gesprächskontext bei einem Anbieter, damit Folgeaufträge auf früheren Antworten aufbauen.",
    beispiel: "Beim Löschen aus dem Papierkorb wird die Sitzungsdatei entfernt."
  },
  {
    begriff: "Lauf",
    aliase: ["läufe", "run", "auftrag"],
    kategorie: "Grundlagen",
    kurz: "Eine einzelne ausgeführte Anfrage mit eigenem Status, Zeitbedarf, Werkzeugaufrufen und Ergebnis.",
    beispiel: "Ein Gespräch kann aus einem ersten Lauf und mehreren Folgeläufen bestehen."
  },
  {
    begriff: "Verlaufsprotokoll",
    aliase: ["protokoll", "ledger"],
    kategorie: "Grundlagen",
    kurz: "Das unveränderliche Protokoll aller Ereignisse, Antworten und Kosten in Kalnor.",
    beispiel: "Auch wenn ein Gespräch endgültig aus dem Papierkorb gelöscht wird, bleiben die Kostenstatistik und Ereignisspuren hier erhalten."
  },
  {
    begriff: "API",
    aliase: ["rest-api", "schnittstelle"],
    kategorie: "Werkzeuge",
    kurz: "Eine Programmierschnittstelle, über die Dienste oder Anwendungen direkt Daten und Anfragen austauschen.",
    beispiel: "API-Backends rechnen meist direkt nach verbrauchten Tokens ab statt über ein Monatsabo."
  },
  {
    begriff: "CLI",
    aliase: ["kommandozeile", "command line"],
    kategorie: "Werkzeuge",
    kurz: "Ein Programm, das über Textbefehle im Terminal statt über Fenster und Knöpfe gesteuert wird.",
    beispiel: "Kalnor lässt sich sowohl über die Weboberfläche als auch über die CLI bedienen."
  },
  {
    begriff: "JSON",
    aliase: ["json-schema"],
    kategorie: "Werkzeuge",
    kurz: "Ein kompaktes, lesbares Textformat für strukturierte Daten mit Schlüsseln und Werten.",
    beispiel: "Einstellungen und Konfigurationsdateien werden oft als JSON gespeichert."
  },
  {
    begriff: "Proxy",
    aliase: ["egress-proxy"],
    kategorie: "Sicherheit & Dateien",
    kurz: "Ein Vermittler für Netzwerkverbindungen, der Anfragen kontrolliert, protokolliert oder nach Regeln blockiert.",
    beispiel: "So lässt sich prüfen oder einschränken, welche Adressen ein Werkzeug aufrufen darf."
  },
  {
    begriff: "Terminal",
    aliase: ["shell", "konsole", "bash", "fish"],
    kategorie: "Werkzeuge",
    kurz: "Das Eingabefenster für Textbefehle direkt auf dem System.",
    beispiel: "In den Einstellungen kannst du einen Terminal-Reiter im Arbeitsbereich aktivieren."
  }
];

export const GLOSSAR_KATEGORIEN = ["", "Einrichtung & Hilfe", "Grundlagen", "Git", "Sicherheit & Dateien", "KI & Modelle", "Werkzeuge"];
export const GLOSSAR_KATEGORIEN_EN = ["", "Setup & Help", "Basics", "Git", "Security & Files", "AI & Models", "Tools"];
export const GLOSSAR_EN = [
  {
    begriff: "Getting Started",
    aliase: ["setup", "first steps", "configuration", "start"],
    kategorie: "Setup & Help",
    kurz: "Only one backend under Settings → Backends is required (subscription CLI like Claude/Codex/Antigravity, API key, or local server). Everything else (Knowledge, multi-machine sync, Terminal, Desktop automation, Standards) is optional.",
    beispiel: "Use \"Check sign-in\" or \"Check key\" to verify immediately that a backend is ready."
  },
  {
    begriff: "Usage Sync",
    aliase: ["usage_sync", "multi-machine", "machines", "sync"],
    kategorie: "Setup & Help",
    kurz: "Optional synchronization of costs and usage across multiple machines (e.g. Linux and Windows) via any folder or repo configured in ~/.config/kalnor/sources.json (\"usage_sync\" block with path, machine_id, and git_sync).",
    beispiel: "Running `kalnor usage sync` writes one monthly file per machine without merge conflicts; Costs & Usage then shows \"By Machine\"."
  },
  {
    begriff: "Knowledge Repo",
    aliase: ["wissen", "sources.json", "knowledge", "scopes"],
    kategorie: "Setup & Help",
    kurz: "Optional Markdown repository for notes with protection scopes public, work, and private. Connect an existing folder or create a fresh one under Settings → Configuration.",
    beispiel: "Private notes under private/ are automatically withheld from external API backends."
  },
  {
    begriff: "Secrets",
    aliase: ["keys.env", "mcp.env", "api key", "credentials"],
    kategorie: "Setup & Help",
    kurz: "API keys and MCP credentials live locally in ~/.config/kalnor/secrets/keys.env and mcp.env with 0600 file permissions (your user account only, not additionally encrypted). They are never shown in plaintext again, hidden from tool sandboxes, and automatically redacted before reaching the model.",
    beispiel: "Manage keys for DeepSeek, Kimi, Anthropic API, OpenRouter, or MCP servers under Settings → Configuration."
  },
  {
    begriff: "Privacy Badge",
    aliase: ["privacy", "local", "online", "local_only"],
    kategorie: "Security & Files",
    kurz: "The header badge shows whether a conversation runs locally (Local), via a subscription (Online · Subscription), or via an external API (Online · API)—and flags local conversations that were previously online.",
    beispiel: "Switching a purely local conversation to an online backend opens a 3-way prompt: Cancel, Send online without history, or Send online with history."
  },
  {
    begriff: "Compact (/compact)",
    aliase: ["compact", "checkpoint", "summary"],
    kategorie: "AI & Models",
    kurz: "Summarizes a long conversation into a compact checkpoint and starts a fresh session from there. Later context bridges start from the latest compact summary plus newer turns only.",
    beispiel: "Click \"Compact\" in the conversation header or type /compact in the input box."
  },
  {
    begriff: "Conflict Merge",
    aliase: ["conflict", "apply-branch", "merge"],
    kategorie: "Git",
    kurz: "When files changed in your real project folder since the working copy was created, Apply offers 3 safe choices: save all working-copy changes to a new Git branch (kalnor/apply-…), apply only conflict-free files, or overwrite all after explicit confirmation.",
    beispiel: "Saving to a new Git branch leaves your working folder untouched so you can review and run `git merge` at your own pace."
  },
  {
    begriff: "Local Servers",
    aliase: ["ollama", "llama.cpp", "local-servers", "local"],
    kategorie: "Setup & Help",
    kurz: "Running local model servers (Ollama, llama.cpp, LM Studio) are auto-detected and managed under Settings → Local Servers (including Hardware/VRAM view, optimization, and benchmarking).",
    beispiel: "Every change to local-servers.json is recorded in History and can be undone."
  },
  {
    begriff: "Development Standards",
    aliase: ["standards", "standards.v1.json", "ui-profile"],
    kategorie: "Setup & Help",
    kurz: "Global defaults in ~/.config/kalnor/standards.v1.json (editable under Settings → Standards) that can be selectively overridden per project in .kalnor/standards.json.",
    beispiel: "You can also generate .kalnor/ui-profile.json for automated UI checks there."
  },
  {
    begriff: "Desktop Automation",
    aliase: ["desktop", "extended access", "terminal"],
    kategorie: "Setup & Help",
    kurz: "Under Settings → Interface you will find three extended-access features that are off by default: in-app Terminal, project-free Research Browser, and Desktop automation (with block list or allow list).",
    beispiel: "Password fields always remain blocked during desktop automation."
  },
  {
    begriff: "Queue",
    aliase: ["enqueue", "follow-up"],
    kategorie: "Setup & Help",
    kurz: "While a run is active, you can queue follow-up prompts or interrupt immediately with \"Send now\".",
    beispiel: "Queued prompts can be edited, reordered, or removed before execution."
  },
  {
    begriff: "Working Copy",
    aliase: ["working copy", "changes", "diff"],
    kategorie: "Security & Files",
    kurz: "A protected staging area for file edits. The AI writes here first instead of modifying your project folder directly.",
    beispiel: "Changes only land in your real folder when you click \"Apply\"; \"Discard\" leaves everything untouched."
  },
  {
    begriff: "Sandbox",
    aliase: ["isolation"],
    kategorie: "Security & Files",
    kurz: "An isolated environment where AI commands run, restricting accessible folders, programs, and network access.",
    beispiel: "In \"Read\" mode the AI can inspect files without modifying anything or reaching the network."
  },
  {
    begriff: "Worktree",
    aliase: ["git-worktree", "branch"],
    kategorie: "Git",
    kurz: "A parallel Git working directory on its own branch dedicated to a single run.",
    beispiel: "Multiple tasks can run concurrently in separate worktrees without overwriting each other."
  },
  {
    begriff: "MCP",
    aliase: ["mcp-server", "model context protocol"],
    kategorie: "Tools",
    kurz: "A standardized protocol allowing an AI to invoke external tools and applications.",
    beispiel: "Configure which MCP tools a run may use and approve write operations explicitly."
  },
  {
    begriff: "Task Chain",
    aliase: ["chain", "router"],
    kategorie: "Basics",
    kurz: "A multi-step workflow (Plan → Implement → Verify → Review) where outputs are automatically checked and repaired.",
    beispiel: "In Router mode, Kalnor picks the best model per step based on task, budget, and quotas."
  }
];

function activeLang() {
  return typeof window !== "undefined" && window.KalnorI18n ? window.KalnorI18n.lang() : "en";
}

function activeGlossaryList() {
  return activeLang() === "en" ? GLOSSAR_EN : GLOSSAR;
}

function activeGlossaryCategories() {
  return activeLang() === "en" ? GLOSSAR_KATEGORIEN_EN : GLOSSAR_KATEGORIEN;
}

/**
 * Normalize selected text for glossary lookup; returns empty string for invalid inputs.
 */
export function glossarNormalisiere(text) {
  if (typeof text !== "string") return "";
  let s = text.replace(/[\u0000-\u001F\u007F]/g, " ").trim();
  s = s.replace(/^[.,:;!?()[\]{}"„“'`*<>]+|[.,:;!?()[\]{}"„“'`*<>]+$/g, "").trim();
  s = s.replace(/\s+/g, " ");
  if (s.length < 2 || s.length > 40) return "";
  if (s.split(" ").length > 3) return "";
  return s;
}

/**
 * Find a glossary entry matching an exact term, alias, or unambiguous prefix (>= 3 chars).
 */
export function glossarFindeBegriff(wort) {
  const liste = activeGlossaryList();
  const sauber = glossarNormalisiere(wort).toLowerCase();
  if (!sauber) return null;
  for (let i = 0; i < liste.length; i += 1) {
    const e = liste[i];
    if (e.begriff.toLowerCase() === sauber) return e;
    if (e.aliase.some((a) => a.toLowerCase() === sauber)) return e;
  }
  if (sauber.length < 3) return null;
  const treffer = liste.filter(
    (e) =>
      e.begriff.toLowerCase().indexOf(sauber) === 0 ||
      e.aliase.some((a) => a.toLowerCase().indexOf(sauber) === 0)
  );
  return treffer.length === 1 ? treffer[0] : null;
}

/**
 * Filter and rank glossary entries by query string and optional category.
 */
export function glossarSuche(abfrage, kategorie) {
  const liste = activeGlossaryList();
  const q = typeof abfrage === "string" ? abfrage.trim().toLowerCase() : "";
  const kat = typeof kategorie === "string" ? kategorie : "";
  const basis = kat ? liste.filter((e) => e.kategorie === kat) : liste;
  if (!q) return basis.slice();
  const exakt = [];
  const rest = [];
  basis.forEach((e) => {
    const name = e.begriff.toLowerCase();
    const alias = e.aliase.some((a) => a.toLowerCase() === q);
    if (name === q || alias) {
      exakt.push(e);
    } else if (
      name.indexOf(q) !== -1 ||
      e.aliase.some((a) => a.toLowerCase().indexOf(q) !== -1) ||
      e.kategorie.toLowerCase().indexOf(q) !== -1 ||
      e.kurz.toLowerCase().indexOf(q) !== -1 ||
      (e.beispiel && e.beispiel.toLowerCase().indexOf(q) !== -1)
    ) {
      rest.push(e);
    }
  });
  return exakt.concat(rest);
}

/**
 * Wire glossary dialog, category filters, word-selection bar, user guide loader, and AI explain handoff.
 */
export function createGlossaryController(deps) {
  const {
    $,
    leeren,
    el,
    tr,
    mdBauen,
    baueCodeblock,
    melde,
    toast,
    getState,
    hasActiveRun,
    isChainRunning,
    navigateTo,
    updateFollowUp,
    updateComposer,
    hideSelectionBar,
  } = deps;

  const state = { currentWord: "", category: "", mode: "glossar", guideCache: Object.create(null) };

  function showWordExplanation(word) {
    const box = $("wort-erklaeren-leiste");
    if (!box) return;
    const entry = glossarFindeBegriff(word);
    state.currentWord = entry ? entry.begriff : word;
    if (entry) {
      $("wort-erklaeren-titel").textContent = entry.begriff;
      $("wort-erklaeren-kat").textContent = entry.kategorie;
      $("wort-erklaeren-kat").hidden = false;
      $("wort-erklaeren-text").textContent = entry.kurz + (entry.beispiel ? " " + entry.beispiel : "");
      $("wort-erklaeren-ki").hidden = true;
    } else {
      $("wort-erklaeren-titel").textContent = "„" + word + "“";
      $("wort-erklaeren-kat").textContent = tr("app.p2_e7b6da0253", "Not in glossary");
      $("wort-erklaeren-kat").hidden = false;
      $("wort-erklaeren-text").textContent = tr(
        "app.s_b1fcd8c26c",
        "This term is not in the glossary yet. You can ask the AI to explain it directly."
      );
      $("wort-erklaeren-ki").hidden = false;
    }
    box.hidden = false;
  }

  function checkWordSelection() {
    if (document.querySelector("dialog[open]")) return;
    const sel = window.getSelection ? window.getSelection() : null;
    if (!sel || sel.isCollapsed) {
      hideSelectionBar();
      return;
    }
    const anchor =
      sel.anchorNode && (sel.anchorNode.nodeType === 1 ? sel.anchorNode : sel.anchorNode.parentElement);
    if (
      anchor &&
      (anchor.closest("input, textarea, select, #dlg-glossar, #wort-erklaeren-leiste") ||
        anchor.isContentEditable)
    ) {
      return;
    }
    const word = glossarNormalisiere(sel.toString());
    if (!word) {
      hideSelectionBar();
      return;
    }
    if (glossarFindeBegriff(word)) {
      showWordExplanation(word);
      return;
    }
    const words = word.split(" ");
    if (words.length <= 2 && word.length >= 3 && /[a-zA-ZäöüÄÖÜß]/.test(word)) {
      showWordExplanation(word);
    } else {
      hideSelectionBar();
    }
  }

  function renderCategories() {
    const box = $("glossar-kategorien");
    if (!box) return;
    leeren(box);
    const allLabel = activeLang() === "en" ? "All" : "Alle";
    activeGlossaryCategories().forEach((cat) => {
      const btn = el("button", "chip", cat || allLabel);
      btn.type = "button";
      btn.ariaPressed = state.category === cat ? "true" : "false";
      btn.addEventListener("click", () => {
        state.category = cat;
        renderCategories();
        render($("glossar-suche") ? $("glossar-suche").value : "");
      });
      box.appendChild(btn);
    });
  }

  function render(query) {
    const list = $("glossar-liste");
    const unknown = $("glossar-unbekannt");
    if (!list || !unknown) return;
    renderCategories();
    leeren(list);
    const q = typeof query === "string" ? query.trim() : "";
    const hits = glossarSuche(q, state.category);
    const exact = q ? glossarFindeBegriff(q) : null;
    state.currentWord = q;
    if (q && (!exact || !hits.length)) {
      $("glossar-unbekannt-text").textContent = tr(
        "glossar.not_found",
        "\"{word}\" does not have a dedicated glossary entry yet.",
        { word: q }
      );
      unknown.hidden = false;
    } else {
      unknown.hidden = true;
    }
    hits.forEach((e) => {
      const item = el("div", "glossar-eintrag");
      const head = el("div", "glossar-eintrag-kopf");
      head.appendChild(el("dt", "glossar-begriff", e.begriff));
      head.appendChild(el("span", "glossar-kat", e.kategorie));
      item.appendChild(head);
      item.appendChild(el("dd", "glossar-kurz", e.kurz));
      if (e.beispiel) {
        item.appendChild(el("p", "glossar-beispiel", e.beispiel));
      }
      list.appendChild(item);
    });
  }

  function open(prefill, category) {
    const menu = $("menue");
    if (menu && typeof menu.hidePopover === "function" && menu.matches(":popover-open")) {
      menu.hidePopover();
    }
    hideSelectionBar();
    const search = $("glossar-suche");
    const q = typeof prefill === "string" ? prefill.trim() : "";
    state.category = q ? "" : typeof category === "string" ? category : "";
    if (search) search.value = q;
    render(q);
    const dlg = $("dlg-glossar");
    if (dlg && !dlg.open) {
      dlg.showModal();
    }
    if (search) search.focus();
  }

  function askAi(word) {
    const clean =
      glossarNormalisiere(word) || String(word || "").replace(/[\r\n]+/g, " ").trim().slice(0, 40);
    if (!clean) return;
    const dlg = $("dlg-glossar");
    if (dlg && dlg.open) dlg.close();
    hideSelectionBar();
    const prompt =
      tr("app.s_c0369f178f", "Explain the term \"") +
      clean +
      tr(
        "app.s_1ac0e52d2f",
        "\" briefly and clearly (without unnecessary jargon), ideally in the context of software and AI."
      );
    const appState = getState();
    if (appState.view === "detail" && hasActiveRun() && !isChainRunning() && $("folge-prompt")) {
      $("folge-prompt").value = prompt;
      updateFollowUp();
      $("folge-prompt").focus();
    } else {
      if (appState.view !== "start") {
        navigateTo("#/");
      }
      $("c-prompt").value = prompt;
      updateComposer();
      $("c-prompt").focus();
    }
    const hint = tr("app.s_871201d14c", "Explanation prompt prepared in the composer — press Enter to send.");
    melde(hint);
    toast(hint);
  }

  async function loadGuide() {
    const box = $("glossar-handbuch");
    if (!box) return;
    const lang = activeLang();
    if (state.guideCache[lang]) {
      leeren(box);
      mdBauen(box, state.guideCache[lang], (language, content, index) =>
        baueCodeblock(language, content, null, index)
      );
      return;
    }
    leeren(box);
    box.appendChild(el("p", "feld-info", tr("glossar.guide_loading", "Loading user guide …")));
    try {
      const res = await fetch("/i18n/guide/" + encodeURIComponent(lang), {
        credentials: "same-origin",
      });
      if (!res.ok) throw new Error("HTTP " + res.status);
      const text = await res.text();
      state.guideCache[lang] = text;
      if (state.mode === "handbuch") {
        leeren(box);
        mdBauen(box, text, (language, content, index) => baueCodeblock(language, content, null, index));
      }
    } catch (_) {
      leeren(box);
      box.appendChild(el("p", "feld-fehler", tr("glossar.guide_error", "Could not load user guide.")));
    }
  }

  function setMode(mode) {
    state.mode = mode === "handbuch" ? "handbuch" : "glossar";
    const panel = $("glossar-panel");
    const guide = $("glossar-handbuch");
    const tabG = $("glossar-tab-glossar");
    const tabH = $("glossar-tab-handbuch");
    if (panel) panel.hidden = state.mode !== "glossar";
    if (guide) guide.hidden = state.mode !== "handbuch";
    if (tabG) {
      tabG.classList.toggle("aktiv", state.mode === "glossar");
      tabG.ariaSelected = state.mode === "glossar" ? "true" : "false";
    }
    if (tabH) {
      tabH.classList.toggle("aktiv", state.mode === "handbuch");
      tabH.ariaSelected = state.mode === "handbuch" ? "true" : "false";
    }
    if (state.mode === "handbuch") {
      loadGuide();
    }
  }

  function onLanguageChanged() {
    if ($("dlg-glossar") && $("dlg-glossar").open) {
      state.category = "";
      render($("glossar-suche") ? $("glossar-suche").value : "");
      if (state.mode === "handbuch") {
        loadGuide();
      }
    }
  }

  function handleAction(action) {
    if (action === "open-search") {
      open(state.currentWord);
    } else if (action === "ask-word") {
      askAi(state.currentWord);
    } else if (action === "ask-dialog") {
      askAi(state.currentWord || ($("glossar-suche") ? $("glossar-suche").value : ""));
    }
  }

  function onSearchInput(value) {
    if (typeof value === "string" && value.trim()) {
      state.category = "";
    }
    render(value);
  }

  return {
    open,
    render,
    onSearchInput,
    setMode,
    askAi,
    loadGuide,
    checkWordSelection,
    onLanguageChanged,
    handleAction,
  };
}
