// Ausfuehrbarer Test des Desktop-Chips (app.js, Abschnitte „Browser-Chip: Logik“ und „Desktop-Chip: Logik“).
// Der Rust-Test setzt den Originalcode aus app.js vor dieses Skript.
const assert = require("assert");

const frei0 = { hatWerkzeuge: true, backend: "claude", access: "write", katalogFehler: "", extern: false, gewaehlt: [], desktop: { an: true, erlaubt: ["org.kde.kcalc", "org.kde.kate"], modus: "allowlist", apps: [] } };
const katalogMit = (desktop, extra) => ({ servers: [{ name: "desktop" }].concat([]).map((s) => (desktop === undefined ? s : { name: "desktop", classification: desktop })).concat(extra || []) });
const frei = (extra) => Object.assign({}, frei0, { katalog: katalogMit() }, extra);

// ---------- Wert und MCP-Auswahl ----------
assert.strictEqual(desktopWert([], ""), "aus");
assert.strictEqual(desktopWert(["harmlos"], "org.kde.kcalc"), "aus", "App allein ohne Server heisst aus");
assert.strictEqual(desktopWert(["desktop"], "org.kde.kcalc"), "org.kde.kcalc");
assert.strictEqual(desktopWert(["desktop"], ""), "an", "im Dialog gewaehlt, App offen");
assert.deepStrictEqual(desktopAuswahl(["harmlos"], "org.kde.kcalc"), ["harmlos", "desktop"]);
assert.deepStrictEqual(desktopAuswahl(["harmlos", "desktop"], "aus"), ["harmlos"]);
assert.deepStrictEqual(desktopAuswahl(["desktop"], "org.kde.kate"), ["desktop"], "nie doppelt");
assert.deepStrictEqual(desktopAuswahl(undefined, "aus"), []);
// Alle Desktop-Werkzeuge sind schreibend: Server und mcp_write nur zusammen
assert.deepStrictEqual(desktopSchreiben(["harmlos"], "org.kde.kcalc"), ["harmlos", "desktop"]);
assert.deepStrictEqual(desktopSchreiben(["desktop", "harmlos"], "aus"), ["harmlos"]);
assert.deepStrictEqual(desktopSchreiben(undefined, "aus"), []);

// ---------- Optionen: aus plus je erlaubte App der Tabelle (Modus allowlist, nichts laeuft) ----------
let o = desktopOptionen(frei());
assert.strictEqual(o.grund, "");
assert.deepStrictEqual(o.optionen.map((x) => x.wert), ["aus", "org.kde.kcalc", "org.kde.kate"]);
assert.strictEqual(o.optionen[0].bestaetigen, false);
assert.ok(o.optionen.slice(1).every((x) => x.bestaetigen === true && x.grund === ""), "jede App braucht die Bestaetigung");
assert.deepStrictEqual(desktopOptionen(frei({ desktop: { an: true, erlaubt: [], modus: "allowlist", apps: [] } })).optionen.map((x) => x.wert), ["aus"]);

// ---------- Sperren mit Grund ----------
const grund = (extra) => desktopOptionen(frei(extra)).grund;
assert.match(grund({ backend: "deepseek", extern: true }), /nur mit claude und codex/);
assert.match(grund({ backend: "kimi" }), /nur mit claude und codex/);
assert.match(grund({ backend: "local" }), /nur mit claude und codex/);
assert.strictEqual(grund({ backend: "codex" }), "");
assert.match(grund({ access: "none" }), /Kein Zugriff/);
assert.match(grund({ access: "read" }), /Schreiben/);
assert.strictEqual(grund({ access: "exec" }), "");
assert.match(grund({ hatWerkzeuge: false }), /keine MCP-Server/);
assert.match(grund({ katalog: null, katalogFehler: "Keine Verbindung" }), /^Katalog nicht verfügbar: Keine/);
assert.match(grund({ katalog: null }), /geladen/);
assert.match(grund({ katalog: { servers: [{ name: "harmlos" }] } }), /fehlt im Katalog/);
assert.match(grund({ desktop: { an: false, erlaubt: ["org.kde.kcalc"] } }), /ausgeschaltet/);
assert.match(grund({ desktop: { an: true, erlaubt: [], modus: "allowlist", apps: [] } }), /als erlaubt eingetragen/);
assert.match(grund({ desktop: undefined }), /ausgeschaltet/, "ohne Konfiguration aus");
// Alle Optionen ausser "aus" tragen den Grund
assert.ok(desktopOptionen(frei({ access: "read" })).optionen.slice(1).every((x) => /Schreiben/.test(x.grund)));

// ---------- Weitere Server: der Desktop laeuft allein ----------
const mit = (server, gewaehlt) => frei({ katalog: katalogMit(undefined, [server]), gewaehlt: gewaehlt });
assert.match(grund(mit({ name: "web", classification: { provides_private: false, provides_untrusted: true, can_send: true } }, ["web"])), /nur allein/);
assert.match(grund(mit({ name: "roh" }, ["roh"])), /nur allein/, "nicht eingestufter Fremdserver");
assert.strictEqual(grund(mit({ name: "doku", classification: { provides_private: false, provides_untrusted: false, can_send: false } }, ["doku"])), "");
assert.strictEqual(grund(mit({ name: "web", classification: { provides_private: false, provides_untrusted: true, can_send: true } }, [])), "", "nur gewaehlte zaehlen");

// ---------- Klasse external und eingestufter Server ----------
assert.match(grund({ extern: true }), /external/, "extern bekommt nie einen Server, der Privates liefert (hier: nicht eingestuft)");
const voll = { provides_private: true, provides_untrusted: true, can_send: true };
assert.match(grund({ katalog: katalogMit(voll) }), /Trifecta/, "eingestuft als alles drei: der Kern gibt ihn nie frei");
assert.strictEqual(grund({ katalog: katalogMit({ provides_private: true, provides_untrusted: true, can_send: false }) }), "");

// ---------- Browser und Desktop nie zusammen ----------
const bk = { servers: [{ name: "playwrightIsolated", classification: { provides_private: false, provides_untrusted: true, can_send: true } }, { name: "desktop" }] };
assert.match(browserOptionen({ hatWerkzeuge: true, access: "write", katalog: bk, katalogFehler: "", extern: false, gewaehlt: ["desktop"] }).optionen[1].grund, /Browser und Desktop/);
assert.strictEqual(browserOptionen({ hatWerkzeuge: true, access: "write", katalog: bk, katalogFehler: "", extern: false, gewaehlt: [] }).optionen[1].grund, "");

// ---------- Bestaetigung, Risiko, Frage, Auftrag ----------
assert.strictEqual(desktopBestaetigungNoetig("aus", ""), false);
assert.strictEqual(desktopBestaetigungNoetig("org.kde.kcalc", ""), true);
assert.strictEqual(desktopBestaetigungNoetig("org.kde.kcalc", "org.kde.kate"), true, "andere App: neu bestaetigen");
assert.strictEqual(desktopBestaetigungNoetig("org.kde.kcalc", "org.kde.kcalc"), false);
assert.strictEqual(desktopRisikoUeberChip(katalogMit(), ["desktop"]), true, "nicht eingestuft und allein");
assert.strictEqual(desktopRisikoUeberChip(katalogMit(voll), ["desktop"]), false, "eingestuft: kein Risiko-Haken noetig");
assert.strictEqual(desktopRisikoUeberChip(katalogMit(undefined, [{ name: "roh" }]), ["desktop", "roh"]), false, "ein weiterer nicht eingestufter Server: Haken des Dialogs");
assert.strictEqual(desktopRisikoUeberChip(katalogMit(), []), false);
assert.strictEqual(
  desktopFrage("org.kde.kcalc", 10),
  "Der Lauf darf org.kde.kcalc 10 Minuten bedienen, ohne weitere Freigabe je Schritt. Hat die App keine Barrierefreiheit, fragt KDE zusätzlich. Nur für diesen Auftrag?"
);
assert.match(desktopFrage("org.kde.kcalc", 1), /1 Minute bedienen/);
assert.match(desktopFrage("org.kde.kcalc", 999), /10 Minuten/, "ungueltige Dauer: Standard");
assert.strictEqual(desktopMinuten(1.5), 10);
assert.strictEqual(desktopMinuten(60), 60);
assert.strictEqual(desktopMinuten(61), 10);

// ---------- Zustimmung je Auftrag: Feld desktop_session ----------
assert.deepStrictEqual(desktopSitzungBody("org.kde.kcalc", { minuten: 5 }), { app_id: "org.kde.kcalc", minutes: 5 });
assert.deepStrictEqual(desktopSitzungBody("org.kde.kcalc", undefined), { app_id: "org.kde.kcalc", minutes: 10 });
assert.strictEqual(desktopSitzungBody("aus", { minuten: 5 }), null);
assert.strictEqual(desktopSitzungBody("an", { minuten: 5 }), null, "App noch offen: keine Zustimmung");
assert.strictEqual(desktopSitzungBody("", {}), null);

// ---------- Schrittliste ----------
assert.strictEqual(desktopSchritt("mcp__playwright__browser_click", {}), null);
assert.strictEqual(desktopSchritt("execute_command", {}), null);
assert.strictEqual(desktopSchritt("desktop_Gross", {}), null);
assert.strictEqual(desktopSchritt("desktop_fenster_info", {}).text, "Desktop: fenster info");
assert.strictEqual(desktopSchritt("mcp__desktop__desktop_baum", {}).text, "Liest die Oberfläche");
assert.strictEqual(desktopSchritt("desktop_key", { kombination: "ctrl+s" }).text, "Drückt ctrl+s");
assert.match(desktopSchritt("mcp__kalnor__desktop_start", { app_id: "org.kde.kcalc" }).text, /Startet die Sitzung für org.kde.kcalc \(im Hintergrund\)/);
assert.match(desktopSchritt("desktop_start", { app_id: "x", modus: "pixel" }).text, /mit Bild/);
const ev = (type, payload, ts) => ({ type: type, ts: ts || "2026-11-23T10:00:00Z", payload: payload });
const liste = desktopSchritte(
  [
    ev("tool_call", { name: "desktop_aktion", call_id: "a", input: { id: "/org/a11y/atspi/accessible/1" } }),
    ev("tool_result", { call_id: "a", is_error: false, output: JSON.stringify({ ok: true, aktion: "Press", name_untrusted: "7" }) }),
    ev("tool_call", { name: "desktop_baum", call_id: "b", input: {} }),
    ev("tool_result", { call_id: "b", is_error: false, output: JSON.stringify({ knoten: 43, baum_untrusted: {} }) }),
    ev("tool_call", { name: "desktop_text_setzen", call_id: "c", input: {} }),
    ev("tool_result", { call_id: "c", is_error: true, output: "Passwortfeld: nie gelesen oder beschrieben" }),
    ev("tool_call", { name: "desktop_aktion", call_id: "d", input: {} }),
    ev("tool_call", { name: "read_file", call_id: "e", input: {} }),
    ev("tool_result", { call_id: "e", is_error: false, output: "x" })
  ],
  "run_00000000000000000000000000000001"
);
assert.deepStrictEqual(liste.map((x) => [x.text, x.ok]), [
  ["Drückt „7“", true],
  ["Liest die Oberfläche (43 Elemente)", true],
  ["Schreibt in ein Feld", false],
  ["Bedient ein Element", null]
]);
assert.strictEqual(desktopSchritte(undefined, "r").length, 0);
// Ausgabe unlesbar: Zeile bleibt, nichts wird erfunden
assert.strictEqual(desktopSchrittErgebnis({ aktion: "aktion", text: "Bedient ein Element" }, "kein json"), "Bedient ein Element");
assert.strictEqual(desktopRestText(125), "2:05");
assert.strictEqual(desktopRestText(-3), "0:00");
assert.strictEqual(desktopRestText(NaN), "0:00");
assert.strictEqual(desktopAuftrag("Rechne 2+2", "aus"), "Rechne 2+2");
assert.strictEqual(desktopAuftrag("Rechne 2+2", "an"), "Rechne 2+2");
const auftrag = desktopAuftrag("Rechne 2+2", "org.kde.kcalc");
assert.ok(auftrag.startsWith("Rechne 2+2\n\n") && auftrag.includes("desktop_start") && auftrag.includes('app_id "org.kde.kcalc"') && auftrag.includes("desktop_baum"), auftrag);
// ---------- Chip: laufende Apps (Server-Einstufung) plus eingetragene erlaubte Apps, gesperrte ausgegraut mit Grund ----------
const laufend = [
  { app_id: "org.kde.kcalc", name: "Rechner", title: "Rechner", windows: 1, blocked: false },
  { app_id: "firefox", title: "", windows: 2, blocked: true, reason: "Vorgabe-Sperre: Browser", stage: "vorgabe" },
  { app_id: "org.kde.konsole", title: "", windows: 1, blocked: true, reason: "fest gesperrt: Terminals", stage: "fest" }
];
const sp = (extra) => frei({ desktop: Object.assign({ an: true, erlaubt: [], modus: "sperrliste", apps: laufend }, extra) });
let os = desktopOptionen(sp());
assert.strictEqual(os.grund, "");
assert.deepStrictEqual(os.optionen.map((x) => x.wert), ["aus", "org.kde.kcalc", "firefox", "org.kde.konsole"]);
assert.strictEqual(os.optionen[1].titel, "Rechner", "Name statt ID");
assert.strictEqual(os.optionen[1].grund, "");
assert.match(os.optionen[1].text, /Fenster: Rechner/);
assert.match(os.optionen[2].grund, /^Gesperrt: Vorgabe-Sperre/);
assert.strictEqual(os.optionen[2].gesperrtApp, true);
assert.match(os.optionen[3].grund, /^Gesperrt: fest gesperrt/);
assert.match(desktopOptionen(sp({ apps: [laufend[1], laufend[2]] })).grund, /Keine laufende App/);
assert.match(desktopOptionen(sp({ apps: [], appsFehler: "KWin nicht erreichbar" })).grund, /nicht lesbar/);
assert.match(desktopOptionen(sp({ an: false })).grund, /ausgeschaltet/);
// Erlaubte Apps der Tabelle erscheinen auch ohne Fenster; eine laufende wird nicht doppelt gefuehrt
const al = desktopOptionen(frei({ desktop: { an: true, erlaubt: ["org.kde.kate", "org.kde.kcalc"], namen: { "org.kde.kate": "Kate" }, modus: "allowlist", apps: [laufend[0]] } }));
assert.deepStrictEqual(al.optionen.map((x) => x.wert), ["aus", "org.kde.kcalc", "org.kde.kate"]);
assert.strictEqual(al.optionen[2].titel, "Kate");
assert.strictEqual(al.grund, "");
// KWin nicht lesbar, aber eine erlaubte App eingetragen: der Chip bleibt benutzbar
assert.strictEqual(desktopOptionen(frei({ desktop: { an: true, erlaubt: ["org.kde.kate"], modus: "allowlist", apps: [], appsFehler: "KWin nicht erreichbar" } })).grund, "");

// ---------- Einstellungen: Tabelle ----------
const preset = [
  { name: "browser", title: "Browser", count: 3, entries: [{ key: "firefox", prefix: false }, { key: "chromium", prefix: true }, { key: "chrome-", prefix: true }] },
  { name: "ki", title: "KI-Apps", count: 2, entries: [{ key: "chatgpt", prefix: false }, { key: "code", prefix: false }] }
];
assert.strictEqual(desktopAppNormal("  Org.KDE.kcalc "), "org.kde.kcalc");
assert.strictEqual(desktopAppNormal("org.*"), "");
assert.strictEqual(desktopAppNormal(""), "");
assert.strictEqual(desktopAppNormal("a".repeat(129)), "");
const roh = [{ app_id: "B", state: "gesperrt", name: "Beta" }, { app_id: "b", state: "erlaubt" }, { app_id: "x", state: "vielleicht" }, { app_id: "*", state: "erlaubt" }, { app_id: "a", state: "erlaubt" }];
assert.deepStrictEqual(desktopTabelle(roh).map((a) => [a.app_id, a.state]), [["b", "gesperrt"], ["a", "erlaubt"]], "je ID einmal, ungueltiges weg");
assert.deepStrictEqual(desktopTabelleBody([{ app_id: "a", state: "erlaubt", name: "Alpha" }]), [{ app_id: "a", state: "erlaubt" }]);
// Nie Widerspruch: gleiche ID ersetzt den Zustand
let t = desktopMitZustand([{ app_id: "a", state: "erlaubt", name: "" }], "A", "gesperrt");
assert.deepStrictEqual(t.map((a) => [a.app_id, a.state]), [["a", "gesperrt"]]);
assert.deepStrictEqual(desktopMitZustand([], "*", "erlaubt"), []);
assert.deepStrictEqual(desktopMitZustand([], "a", "egal"), []);
assert.deepStrictEqual(desktopOhne([{ app_id: "a" }, { app_id: "b" }], "a"), [{ app_id: "b" }]);
// Eigene Eintraege: ohne Vorgabe-Schluessel, nach Name sortiert
const tab = [{ app_id: "firefox", state: "erlaubt", name: "" }, { app_id: "zz", state: "gesperrt", name: "Zebra" }, { app_id: "aa", state: "erlaubt", name: "" }];
assert.deepStrictEqual(desktopEigene(tab, preset, { aa: "Apfel" }).map((a) => a.app_id), ["aa", "zz"]);
assert.deepStrictEqual(desktopGruppeKeys(preset[0]), ["firefox", "chromium", "chrome-"]);
assert.deepStrictEqual(desktopVorgabeKeys(preset), ["firefox", "chromium", "chrome-", "chatgpt", "code"]);
// Vorgabe: gesperrt (Vorgabe), erlaubt, teils
assert.strictEqual(desktopGruppeZustand([], preset[0]), "gesperrt");
assert.strictEqual(desktopGruppeZustand([{ app_id: "firefox", state: "erlaubt" }], preset[0]), "teils");
assert.strictEqual(desktopGruppeZustand(desktopGruppeSetzen([], preset[0], "erlaubt"), preset[0]), "erlaubt");
assert.deepStrictEqual(desktopGruppeSetzen([{ app_id: "firefox", state: "erlaubt" }, { app_id: "zz", state: "gesperrt" }], preset[0], "gesperrt"), [{ app_id: "zz", state: "gesperrt" }], "zurueck auf Vorgabe, Rest bleibt");
assert.strictEqual(desktopSchluesselZustand([{ app_id: "code", state: "gesperrt" }], "code"), "gesperrt");
assert.deepStrictEqual(desktopSchluesselSetzen([], "code", "erlaubt").map((a) => [a.app_id, a.state]), [["code", "erlaubt"]]);
assert.deepStrictEqual(desktopSchluesselSetzen([{ app_id: "code", state: "erlaubt" }], "code", "gesperrt"), []);
assert.strictEqual(desktopZustandText("gesperrt"), "gesperrt (Vorgabe)");
assert.strictEqual(desktopFreigabeFrage("Browser"), "Browser kann Daten senden oder in deinem Namen handeln. Freigeben?");
assert.strictEqual(desktopAnzeige("a", "", { a: "Alpha" }), "Alpha");
assert.strictEqual(desktopAnzeige("a", "", {}), "a");
// Standardzustand beim Hinzufuegen
assert.strictEqual(desktopStandardZustand("sperrliste", { stage: "" }), "gesperrt");
assert.strictEqual(desktopStandardZustand("allowlist", { stage: "" }), "erlaubt");
assert.strictEqual(desktopStandardZustand("sperrliste", { stage: "vorgabe" }), "erlaubt", "Vorgabe-Sperre kann nur freigegeben werden");
assert.match(desktopModusText("allowlist"), /ohne Eintrag sind gesperrt/);
assert.match(desktopModusText("sperrliste"), /ohne Eintrag sind erlaubt/);
// Hinweis zur alten Datei
assert.strictEqual(desktopHinweis({ conflicts: [], discarded: [] }), "");
assert.match(desktopHinweis({ conflicts: ["a", "b"] }), /widersprach sich bei a, b\. Diese Apps gelten als gesperrt/);
assert.match(desktopHinweis({ discarded: ["firefox"] }), /ohne Wirkung.*firefox/);
// Auswahl: laufend + installiert, einmal je App, nie fest, nie schon in der Tabelle, Suche ueber Name und ID
const inst = [
  { app_id: "org.kde.kate", alias: "", name: "Kate", category: "Utility", blocked: false },
  { app_id: "org.kde.kcalc", alias: "", name: "Rechner", category: "Utility", blocked: false },
  { app_id: "org.mozilla.firefox", alias: "firefox", name: "Firefox", category: "Network", blocked: true, reason: "Vorgabe-Sperre: Browser", stage: "vorgabe" },
  { app_id: "org.kde.konsole", alias: "", name: "Konsole", blocked: true, stage: "fest" },
  { app_id: "org.kde.dolphin", alias: "", name: "Dolphin", blocked: false }
];
let w = desktopAuswahlListe(laufend, inst, [{ app_id: "org.kde.dolphin", state: "gesperrt" }], "");
assert.deepStrictEqual(w.map((a) => a.app_id), ["org.mozilla.firefox", "org.kde.kcalc", "org.kde.kate"], "laufende zuerst (Fenster mit Alias = installierte App), dann installierte nach Name");
assert.ok(!w.some((a) => a.stage === "fest" || a.app_id === "org.kde.konsole"), "feste Sperre nie");
assert.ok(!w.some((a) => a.app_id === "org.kde.dolphin"), "schon in der Tabelle");
assert.strictEqual(w.filter((a) => a.app_id === "org.kde.kcalc").length, 1, "laufend und installiert nur einmal");
const rechner = w.find((a) => a.app_id === "org.kde.kcalc");
assert.strictEqual(rechner.laufend, true);
assert.strictEqual(rechner.name, "Rechner");
assert.strictEqual(w[0].alias, "firefox");
assert.strictEqual(w[0].blocked, true);
assert.strictEqual(w.find((a) => a.app_id === "org.kde.kate").laufend, false);
assert.deepStrictEqual(desktopAuswahlListe(laufend, inst, [], "FIRE").map((a) => a.app_id), ["org.mozilla.firefox"], "Suche ohne Gross/Klein");
assert.ok(desktopAuswahlListe(laufend, inst, [], "fire").every((a) => /fire/i.test(a.app_id + a.name)));
assert.deepStrictEqual(desktopAuswahlListe(laufend, inst, [], "recHn").map((a) => a.app_id), ["org.kde.kcalc"], "Name");
assert.deepStrictEqual(desktopAuswahlListe(undefined, undefined, undefined, ""), []);
// Eintrag mit Alias in der Tabelle: nicht noch einmal anbieten
assert.ok(!desktopAuswahlListe([], inst, [{ app_id: "firefox", state: "erlaubt" }], "").some((a) => a.app_id === "org.mozilla.firefox"));
assert.ok(!desktopAuswahlListe(laufend, inst, [{ app_id: "firefox", state: "erlaubt" }], "").some((a) => a.app_id === "org.mozilla.firefox"), "laufendes Fenster mit Alias in der Tabelle: nicht anbieten");
// Hinzufuegen: App und Alias zusammen, derselbe Zustand
assert.strictEqual(desktopAnzahl(1), "1 Eintrag");
assert.strictEqual(desktopAnzahl(5), "5 Einträge");
const mitApp = desktopMitApp([], { app_id: "org.mozilla.firefox", alias: "firefox" }, "erlaubt");
assert.deepStrictEqual(mitApp.map((a) => [a.app_id, a.state]), [["org.mozilla.firefox", "erlaubt"], ["firefox", "erlaubt"]]);
assert.deepStrictEqual(desktopMitApp([], { app_id: "a", alias: "" }, "gesperrt").map((a) => a.app_id), ["a"]);
console.log("desktop chip ok");
