// Ausfuehrbarer Test des Browser-Chips (app.js, Abschnitt „Browser-Chip: Logik“).
// Der Rust-Test setzt den Originalcode aus app.js vor dieses Skript.
const assert = require("assert");

const katalog = (privat, extra) => ({
  servers: [
    { name: "playwrightIsolated", classification: { provides_private: false, provides_untrusted: true, can_send: true } },
    { name: "playwright", classification: privat === undefined ? { provides_private: true, provides_untrusted: true, can_send: true } : privat },
    { name: "harmlos", classification: { provides_private: false, provides_untrusted: false, can_send: false } },
    { name: "mail", classification: { provides_private: true, provides_untrusted: true, can_send: false } },
    { name: "roh" }
  ].concat(extra || [])
});
const frei = (extra) => Object.assign({ hatWerkzeuge: true, access: "write", katalog: katalog(), katalogFehler: "", extern: false, gewaehlt: [] }, extra);
const opt = (z, wert) => browserOptionen(z).optionen.find((o) => o.wert === wert);

// ---------- Wert und MCP-Auswahl: dieselbe Auswahl wie im Dialog ----------
assert.strictEqual(browserWert([]), "aus");
assert.strictEqual(browserWert(["harmlos"]), "aus");
assert.strictEqual(browserWert(["playwrightIsolated"]), "isoliert");
assert.strictEqual(browserWert(["playwright"]), "profil");
assert.strictEqual(browserWert(["playwrightIsolated", "playwright"]), "profil", "Profil gewinnt");
assert.deepStrictEqual(browserAuswahl([], "isoliert"), ["playwrightIsolated"], "eigener Browser = playwrightIsolated");
assert.deepStrictEqual(browserAuswahl([], "profil"), ["playwright"], "mit Anmeldungen = playwright");
assert.deepStrictEqual(browserAuswahl(["harmlos", "playwright"], "isoliert"), ["harmlos", "playwrightIsolated"], "andere Server bleiben, nie beide Browser");
assert.deepStrictEqual(browserAuswahl(["harmlos", "playwrightIsolated"], "aus"), ["harmlos"], "aus nimmt nur den Browser weg");
assert.deepStrictEqual(browserAuswahl(undefined, "aus"), []);
// Schreibende Werkzeuge (navigate, click ...) nur zusammen mit dem Server, Freigabe je Schritt
assert.deepStrictEqual(browserSchreiben([], "isoliert"), ["playwrightIsolated"]);
assert.deepStrictEqual(browserSchreiben(["harmlos", "playwrightIsolated"], "profil"), ["harmlos", "playwright"]);
assert.deepStrictEqual(browserSchreiben(["harmlos", "playwright"], "aus"), ["harmlos"]);
assert.deepStrictEqual(browserSchreiben(undefined, "aus"), []);

// ---------- Freie Lage: alle drei Werte, Vorgabe aus ----------
let o = browserOptionen(frei());
assert.strictEqual(o.grund, "");
assert.deepStrictEqual(o.optionen.map((x) => x.wert), ["aus", "isoliert", "profil"]);
assert.strictEqual(opt(frei(), "isoliert").grund, "", "eigener Browser frei (Trifecta nur mit privatem Server)");
assert.strictEqual(opt(frei(), "isoliert").bestaetigen, false);
assert.strictEqual(opt(frei(), "profil").bestaetigen, true, "mit Anmeldungen braucht die Bestaetigung");

// ---------- Trifecta greift: der echte Server playwright ist privat + fremd + sendend ----------
assert.match(opt(frei(), "profil").grund, /Trifecta/, "Einstufung wie in der Registry: gesperrt");
// Ohne Abfluss liefert er die Bestaetigung statt der Sperre
const ohneSenden = frei({ katalog: katalog({ provides_private: true, provides_untrusted: true, can_send: false }) });
assert.strictEqual(opt(ohneSenden, "profil").grund, "");
// Zusammen mit einem anderen gewaehlten Server zaehlt die Summe wie im Kern
const mitMail = frei({ gewaehlt: ["mail"] });
assert.match(opt(mitMail, "isoliert").grund, /Trifecta/, "mail privat+fremd plus Browser sendend");
assert.strictEqual(opt(frei({ gewaehlt: ["harmlos"] }), "isoliert").grund, "");

// ---------- Sperren mit Grund ----------
assert.match(browserOptionen(frei({ access: "none" })).grund, /Kein Zugriff/, "Kein Zugriff heisst keine Werkzeuge");
assert.match(browserOptionen(frei({ access: "read" })).grund, /Schreiben/, "Lesen ist eine Schreibobergrenze: navigate braucht mcp_write");
assert.strictEqual(browserOptionen(frei({ access: "exec" })).grund, "", "exec reicht wie write");
assert.match(browserOptionen(frei({ hatWerkzeuge: false })).grund, /keine MCP-Server/, "Backend ohne MCP");
assert.match(browserOptionen(frei({ katalog: null, katalogFehler: "Katalog nicht verfügbar: Registry nicht eingerichtet" })).grund, /^Katalog nicht verfügbar/);
assert.match(browserOptionen(frei({ katalog: null, katalogFehler: "Keine Verbindung zum Server" })).grund, /^Katalog nicht verfügbar: Keine/);
assert.match(browserOptionen(frei({ katalog: null })).grund, /geladen/);
const ohneServer = frei({ katalog: { servers: [{ name: "harmlos", classification: { provides_private: false, provides_untrusted: false, can_send: false } }] } });
assert.match(opt(ohneServer, "isoliert").grund, /fehlt im Katalog/, "fehlender Server");
assert.match(opt(ohneServer, "profil").grund, /fehlt im Katalog/);
assert.strictEqual(opt(ohneServer, "aus").grund, "", "aus ist nie gesperrt");
// Ganze Sperre: jede Option nennt denselben Grund, aus bleibt frei
const gesperrt = browserOptionen(frei({ access: "read" }));
assert.ok(gesperrt.optionen.filter((x) => x.wert !== "aus").every((x) => x.grund === gesperrt.grund));
// Klasse external: nichts Privates
const extern = frei({ extern: true, katalog: katalog({ provides_private: true, provides_untrusted: false, can_send: false }) });
assert.match(opt(extern, "profil").grund, /external/);
assert.strictEqual(opt(extern, "isoliert").grund, "", "eigener Browser liefert nichts Privates");
// Nicht eingestuft: nie ueber den Chip waehlbar
const roh = frei({ katalog: { servers: [{ name: "playwright" }, { name: "playwrightIsolated" }] } });
assert.match(opt(roh, "profil").grund, /nicht eingestuft/);
assert.match(opt(roh, "isoliert").grund, /nicht eingestuft/);

// ---------- Gespraech ohne Projekt (Allgemein, Kein Zugriff): Recherche nur mit eingeschalteter Einstellung ----------
const allg = (extra) => Object.assign({ hatWerkzeuge: true, access: "none", allgemein: true, katalog: katalog(), katalogFehler: "", extern: false, gewaehlt: [], rechercheAn: true, rechercheBackend: true, anhaenge: 0 }, extra);
let r = browserOptionen(allg());
assert.strictEqual(r.grund, "");
assert.deepStrictEqual(r.optionen.map((x) => x.wert), ["aus", "recherche"]);
assert.strictEqual(r.optionen[1].grund, "", "Einstellung an, keine Anhaenge: waehlbar");
assert.match(r.optionen[1].titel, /Recherche im eigenen Browser/);
r = browserOptionen(allg({ rechercheAn: false }));
assert.match(r.grund, /ausgeschaltet.*Einstellungen, Bedienung/, "aus: gesperrt mit Grund und Verweis");
assert.match(r.optionen[1].grund, /Einstellungen, Bedienung/);
assert.strictEqual(r.optionen[0].grund, "", "aus ist nie gesperrt");
assert.match(browserOptionen(allg({ rechercheBackend: false })).grund, /claude und codex/);
r = browserOptionen(allg({ anhaenge: 2 }));
assert.strictEqual(r.grund, "", "Anhaenge sperren nur die Option");
assert.match(r.optionen[1].grund, /Anhängen nicht möglich/);
// Mit Projekt gilt weiter die alte Regel: none heisst keine Werkzeuge
assert.match(browserOptionen(frei({ access: "none", allgemein: false, rechercheAn: true })).grund, /Kein Zugriff/);
assert.ok(!browserOptionen(frei({ access: "none" })).optionen.some((x) => x.wert === "recherche"));

// ---------- Bestaetigungszeile ----------
assert.strictEqual(browserBestaetigungNoetig("profil", false), true);
assert.strictEqual(browserBestaetigungNoetig("profil", true), false);
assert.strictEqual(browserBestaetigungNoetig("isoliert", false), false);
assert.strictEqual(browserBestaetigungNoetig("aus", false), false);
assert.match(BROWSER_FRAGE, /angemeldeten Konten.*Daten senden.*Nur für diesen Auftrag\?/);

// ---------- Lesbare Zeilen im Verlauf ----------
const zeile = (name, e) => browserSchritt(name, e).text;
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_navigate", { url: "https://example.com/a/b?x=1" }), "Öffnet example.com");
assert.strictEqual(zeile("mcp__kalnor__playwrightIsolated__browser_navigate", { url: "https://example.com" }), "Öffnet example.com");
assert.strictEqual(zeile("playwright__browser_navigate", { url: "http://localhost:8080/x" }), "Öffnet localhost:8080");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_click", { element: "Anmelden-Knopf", ref: "e12" }), "Klickt „Anmelden-Knopf“");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_click", {}), "Klickt ein Element");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_type", { element: "Suchfeld", text: "geheim" }), "Tippt in „Suchfeld“", "getippter Text steht nie in der Zeile");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_press_key", { key: "Enter" }), "Drückt Enter");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_snapshot", {}), "Liest die Seite");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_take_screenshot", {}), "Macht ein Bildschirmfoto");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_fill_form", { fields: [{ value: "x" }] }), "Füllt ein Formular aus");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_etwas_neues", {}), "Browser: etwas neues");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_navigate", { url: "kein url" }), "Öffnet kein url");
assert.strictEqual(zeile("mcp__playwrightIsolated__browser_navigate", null), "Öffnet eine Seite");
assert.strictEqual(browserSchritt("mcp__playwright__browser_click", {}).profil, true);
assert.strictEqual(browserSchritt("mcp__playwrightIsolated__browser_click", {}).profil, false);
for (const fremd of ["execute_command", "mcp__mail__browser_x", "mcp__playwrightIsolated__click", "read_file", "", null, undefined, "mcp__playwrightX__browser_click"]) {
  assert.strictEqual(browserSchritt(fremd, {}), null, String(fremd));
}
const lang = browserSchritt("mcp__playwrightIsolated__browser_click", { element: "x".repeat(300) }).text;
assert.ok(lang.length < 80, "lange Namen gekuerzt");

// ---------- Schritte aus dem Ledger, Ausgang je call_id ----------
const ev = (type, payload, ts) => ({ type, ts: ts || "2026-11-22T10:00:00Z", payload });
const schritte = browserSchritte([
  ev("run_started", {}),
  ev("tool_call", { name: "mcp__playwrightIsolated__browser_navigate", call_id: "a", input: { url: "https://example.com" } }),
  ev("tool_result", { call_id: "a", output: "ok" }),
  ev("tool_call", { name: "read_file", call_id: "b", input: { path: "x" } }),
  ev("tool_call", { name: "mcp__playwrightIsolated__browser_click", call_id: "c", input: { element: "Link" } }),
  ev("tool_result", { call_id: "c", output: "Fehler", is_error: true }),
  ev("tool_call", { name: "mcp__playwrightIsolated__browser_snapshot", call_id: "d", input: {} })
]);
assert.deepStrictEqual(schritte.map((s) => [s.text, s.ok]), [["Öffnet example.com", true], ["Klickt „Link“", false], ["Liest die Seite", null]]);
assert.deepStrictEqual(browserSchritte(null), []);
assert.deepStrictEqual(browserSchritte([{ type: "tool_call" }, null].filter(Boolean)), []);

// ---------- Bilder: nur Nummern aus den Verweisen des Ledgers ----------
const mitBild = browserSchritte([
  ev("tool_call", { name: "mcp__playwrightIsolated__browser_take_screenshot", call_id: "s", input: {} }),
  ev("tool_result", { call_id: "s", output: "x", images: [{ n: 3, path: "bilder/r/3.png" }, { n: "x" }, null, { n: 0 }, { n: 4 }] }),
  ev("tool_call", { name: "mcp__playwrightIsolated__browser_snapshot", call_id: "t", input: {} }),
  ev("tool_result", { call_id: "t", output: "ok" })
], "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
assert.deepStrictEqual(mitBild.map((s) => s.bilder), [[3, 4], []]);
assert.strictEqual(mitBild[0].run, "run_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");

console.log("browser_chip ok");
