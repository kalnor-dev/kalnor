// Ausfuehrbarer Test der reinen Logik zum Notiz-Mitgeben (app.js, Abschnitt „Wissen mitgeben: Logik“).
// Der Rust-Test setzt den Originalcode aus app.js vor dieses Skript.
const assert = require("assert");

// ---------- notizAtSuche ----------
assert.deepStrictEqual(notizAtSuche("@", 1), { start: 0, ende: 1, query: "" });
assert.deepStrictEqual(notizAtSuche("@logs", 5), { start: 0, ende: 5, query: "logs" });
assert.deepStrictEqual(notizAtSuche("Prüfe @homelab-plan", 19), { start: 6, ende: 19, query: "homelab-plan" });
assert.deepStrictEqual(notizAtSuche("Zeile 1\n@äöü", 12), { start: 8, ende: 12, query: "äöü" });
assert.deepStrictEqual(notizAtSuche("Prüfe @logs bitte", 11), { start: 6, ende: 11, query: "logs" });
assert.strictEqual(notizAtSuche("a@b.de", 6), null, "E-Mail-Adresse mitten im Wort zaehlt nicht");
assert.strictEqual(notizAtSuche("mail a@b.de", 11), null);
assert.strictEqual(notizAtSuche("@logs ", 6), null, "nach Leerzeichen endet die Suche");
assert.strictEqual(notizAtSuche("@logs", 0), null);
assert.strictEqual(notizAtSuche("", 0), null);
assert.strictEqual(notizAtSuche(null, 0), null);

// ---------- notizAtErsetzen ----------
assert.strictEqual(notizAtErsetzen("@logs", 0, 5), "");
assert.strictEqual(notizAtErsetzen("  @logs ", 2, 7), "");
assert.strictEqual(notizAtErsetzen("@logs bitte", 0, 5), "bitte");
assert.strictEqual(notizAtErsetzen("Prüfe @logs", 6, 11), "Prüfe");
assert.strictEqual(notizAtErsetzen("Prüfe @logs bitte", 6, 11), "Prüfe bitte");
assert.strictEqual(notizAtErsetzen("Prüfe  @logs  bitte", 7, 12), "Prüfe bitte");
assert.strictEqual(notizAtErsetzen("Zeile 1\n@logs bitte", 8, 13), "Zeile 1\nbitte");
assert.strictEqual(notizAtErsetzen("Prüfe @logs\nZeile 2", 6, 11), "Prüfe\nZeile 2");

// ---------- notizIstGesperrt ----------
const pub = { id: "public/a.md", title: "Public", visibility: "oeffentlich" };
const firma = { id: "work/b.md", title: "Firma", visibility: "firma" };
const priv = { id: "private/c.md", title: "Privat", visibility: "privat" };

assert.strictEqual(notizIstGesperrt(pub, "external"), false);
assert.strictEqual(notizIstGesperrt(firma, "external"), true);
assert.strictEqual(notizIstGesperrt(priv, "external"), true);
assert.strictEqual(notizIstGesperrt(priv, "subscription"), false);
assert.strictEqual(notizIstGesperrt(firma, "local"), false);
assert.strictEqual(notizIstGesperrt(null, "external"), false);

// ---------- notizSperrLage ----------
let lage = notizSperrLage([pub], "external", "DeepSeek");
assert.deepStrictEqual(lage.blockiert, []);
assert.deepStrictEqual(lage.erlaubt, [pub]);
assert.strictEqual(lage.meldung, "");

lage = notizSperrLage([priv, firma], "subscription", "Claude");
assert.deepStrictEqual(lage.blockiert, []);
assert.strictEqual(lage.erlaubt.length, 2);
assert.strictEqual(lage.meldung, "");

lage = notizSperrLage([priv, pub], "external", "DeepSeek");
assert.deepStrictEqual(lage.blockiert, [priv]);
assert.deepStrictEqual(lage.erlaubt, [pub]);
assert.match(lage.meldung, /^1 note \(privat\) cannot be sent to DeepSeek \(external API\)/);

lage = notizSperrLage([firma], "external", "Kimi");
assert.match(lage.meldung, /^1 note \(Firma\) cannot be sent to Kimi \(external API\)/);

lage = notizSperrLage([priv, { id: "private/d.md", visibility: "privat" }, pub], "external", "DeepSeek");
assert.strictEqual(lage.blockiert.length, 2);
assert.deepStrictEqual(lage.erlaubt, [pub]);
assert.match(lage.meldung, /^2 notes \(privat\) cannot be sent to DeepSeek \(external API\)/);

lage = notizSperrLage([priv, firma], "external", "DeepSeek");
assert.strictEqual(lage.blockiert.length, 2);
assert.match(lage.meldung, /^2 notes \(privat und Firma\) cannot be sent to DeepSeek \(external API\)/);

// ---------- wissenAuswahlBereich ----------
const ids = ["a", "b", "c", "d"];
assert.deepStrictEqual(wissenAuswahlBereich(ids, "b", "d"), ["b", "c", "d"]);
assert.deepStrictEqual(wissenAuswahlBereich(ids, "d", "b"), ["b", "c", "d"]);
assert.deepStrictEqual(wissenAuswahlBereich(ids, "b", "b"), ["b"]);
assert.deepStrictEqual(wissenAuswahlBereich(ids, "", "c"), ["c"]);
assert.deepStrictEqual(wissenAuswahlBereich(ids, "unbekannt", "b"), ["b"]);
assert.deepStrictEqual(wissenAuswahlBereich(ids, "a", "unbekannt"), []);
assert.deepStrictEqual(wissenAuswahlBereich([], "a", "b"), []);
