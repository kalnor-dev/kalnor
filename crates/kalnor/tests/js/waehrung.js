// Ausfuehrbarer Test der zentralen Geldformatierung (app.js, Abschnitt „Waehrung: Logik“).
// Der Rust-Test setzt den Originalcode aus app.js vor dieses Skript.
const assert = require("assert");

const kurs = (extra) => waehrungUebernehmen(Object.assign({
  currency: "EUR", rate_usd_eur: 1 / 1.1632, date: "2026-11-21", rates: { USD: 1.1632, CNY: 8.2744, JPY: 181.2 }
}, extra), { anzeige: "EUR", usdEur: null, datum: null, raten: {} });

const eur = kurs({});
const usd = kurs({ currency: "USD" });
const ohne = kurs({ rate_usd_eur: null, date: null, rates: {} });

// Immer genau zwei Nachkommastellen, deutsche Schreibweise, auch im Titel.
let g = geldFormat(19.99, "USD", eur);
assert.strictEqual(g.text, "≈ 17,19 €");
assert.strictEqual(g.title, "19,99 USD, Kurs EZB 21.11.2026");
g = geldFormat(21.2815, "USD", eur);
assert.strictEqual(g.text, "≈ 18,30 €");
assert.strictEqual(g.title, "21,28 USD, Kurs EZB 21.11.2026", "Original ebenfalls mit zwei Stellen");
assert.strictEqual(geldFormat(1234.5, "USD", usd).text, "1.234,50 $");
assert.strictEqual(geldFormat(1234.5, "USD", usd).title, "");

// Gleiche Waehrung: ohne ≈ und ohne Titel.
assert.strictEqual(geldFormat(5, "EUR", eur).text, "5,00 €");
assert.strictEqual(geldFormat(5, "EUR", eur).title, "");

// Anzeige USD, Original EUR und CNY (Kreuzkurs ueber EUR).
g = geldFormat(10, "EUR", usd);
assert.strictEqual(g.text, "≈ 11,63 $");
assert.strictEqual(g.title, "10,00 EUR, Kurs EZB 21.11.2026");
g = geldFormat(82.744, "CNY", usd);
assert.strictEqual(g.text, "≈ 11,63 $");
g = geldFormat(82.744, "CNY", eur);
assert.strictEqual(g.text, "≈ 10,00 €");
assert.strictEqual(g.title, "82,74 CNY, Kurs EZB 21.11.2026");

// Unbekannte Waehrung oder kein Kurs: Original, Hinweis im Titel.
g = geldFormat(3, "XYZ", eur);
assert.strictEqual(g.text, "3,00 XYZ");
assert.strictEqual(g.title, "Exchange rate unavailable");
g = geldFormat(19.99, "USD", ohne);
assert.strictEqual(g.text, "19,99 $");
assert.strictEqual(g.title, "Exchange rate unavailable");

// Kleinstbetraege nie als 0,00.
assert.strictEqual(geldFormat(0.001, "USD", usd).text, "< 0,01 $");
assert.strictEqual(geldFormat(0, "USD", usd).text, "0,00 $");

// Mikro-Einheiten und die Kostenfunktion (Standard-Zustand: EUR ohne Kurs -> USD-Originalbetrag).
assert.strictEqual(geldMikro(21281500, "USD", eur).text, "≈ 18,30 €");
assert.strictEqual(usdMicro(1500000), "1,50 $");
assert.strictEqual(usdMicro(1000), "< 0,01 $");
waehrungUebernehmen({ currency: "EUR", rate_usd_eur: 0.5, date: "2026-11-21", rates: {} });
assert.strictEqual(usdMicro(2000000), "≈ 1,00 €");
assert.ok(GELD_TITEL.get("≈ 1,00 €").has("2,00 USD, Kurs EZB 21.11.2026"));

// Ungueltige Server-Antworten fallen auf EUR ohne Kurs zurueck.
const k = waehrungUebernehmen({ currency: "GBP", rate_usd_eur: -1, rates: { USD: "x", CNY: 0 } }, { anzeige: "USD", usdEur: 1, datum: "x", raten: {} });
assert.deepStrictEqual(k, { anzeige: "EUR", usdEur: null, datum: null, raten: {} });
