// Ausfuehrbarer Test der Tastenregel fuer Auftragsfelder (app.js, Abschnitt „Sendetaste: Logik“).
// Der Rust-Test setzt den Originalcode aus app.js vor dieses Skript.
const assert = require("assert");

const taste = (extra) => Object.assign({ key: "Enter", ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, isComposing: false, keyCode: 13 }, extra);
const neu = { alteBelegung: false, laeuft: false, einreihenMoeglich: false };
const alt = { alteBelegung: true, laeuft: false, einreihenMoeglich: false };

// ---------- Neue Belegung ----------
assert.strictEqual(sendeAktion(taste({}), neu), "senden", "Enter sendet");
assert.strictEqual(sendeAktion(taste({ shiftKey: true }), neu), "umbruch", "Umschalt+Enter bricht um");
assert.strictEqual(sendeAktion(taste({ ctrlKey: true }), neu), "senden", "Strg+Enter sendet, wenn nichts laeuft");
assert.strictEqual(sendeAktion(taste({ metaKey: true }), neu), "senden", "Cmd+Enter wie Strg+Enter");
assert.strictEqual(
  sendeAktion(taste({ ctrlKey: true }), { alteBelegung: false, laeuft: true, einreihenMoeglich: true }),
  "einreihen",
  "Strg+Enter reiht waehrend eines Laufs ein"
);
assert.strictEqual(
  sendeAktion(taste({ ctrlKey: true }), { alteBelegung: false, laeuft: true, einreihenMoeglich: false }),
  "senden",
  "ohne Einreih-Funktion sendet Strg+Enter auch waehrend eines Laufs"
);
assert.strictEqual(
  sendeAktion(taste({}), { alteBelegung: false, laeuft: true, einreihenMoeglich: true }),
  "senden",
  "Enter sendet auch waehrend eines Laufs (kein Einreihen ohne Strg)"
);
assert.strictEqual(sendeAktion(taste({ ctrlKey: true, shiftKey: true }), neu), "", "Strg+Umschalt+Enter ist nicht belegt");
assert.strictEqual(sendeAktion(taste({ altKey: true }), neu), "", "Alt+Enter ist nicht belegt");

// ---------- IME-Komposition sendet nie ----------
for (const o of [neu, alt, { alteBelegung: false, laeuft: true, einreihenMoeglich: true }]) {
  assert.strictEqual(sendeAktion(taste({ isComposing: true }), o), "", "Komposition: Enter");
  assert.strictEqual(sendeAktion(taste({ isComposing: true, ctrlKey: true }), o), "", "Komposition: Strg+Enter");
  assert.strictEqual(sendeAktion(taste({ keyCode: 229 }), o), "", "Komposition ueber keyCode 229");
  assert.strictEqual(sendeAktion(taste({ isComposing: true, shiftKey: true }), o), "", "Komposition: Umschalt+Enter");
}

// ---------- Alte Belegung ----------
assert.strictEqual(sendeAktion(taste({}), alt), "umbruch", "alt: Enter bricht um");
assert.strictEqual(sendeAktion(taste({ ctrlKey: true }), alt), "senden", "alt: Strg+Enter sendet");
assert.strictEqual(sendeAktion(taste({ shiftKey: true }), alt), "umbruch", "alt: Umschalt+Enter bricht um");
assert.strictEqual(
  sendeAktion(taste({ ctrlKey: true }), { alteBelegung: true, laeuft: true, einreihenMoeglich: true }),
  "senden",
  "alt: Strg+Enter reiht nicht ein, es sendet"
);

// ---------- Andere Tasten und leere Eingaben ----------
assert.strictEqual(sendeAktion(taste({ key: "a" }), neu), "");
assert.strictEqual(sendeAktion(taste({ key: "Escape" }), neu), "", "Esc sendet nie");
assert.strictEqual(sendeAktion(null, neu), "");
assert.strictEqual(sendeAktion(taste({}), undefined), "senden", "ohne Optionen gilt die neue Belegung");

// ---------- Hinweistexte ----------
assert.strictEqual(sendeHinweis(false), "Enter sendet · Umschalt+Enter neue Zeile");
assert.strictEqual(sendeHinweis(true), "Strg+Enter sendet · Enter neue Zeile");

console.log("sendetaste ok");
