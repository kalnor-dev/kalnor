// Zwei zeitversetzte Poll-Antworten und Verwaltungsaktionen ohne Netzwerk.
// Die echte app.js läuft ohne UI-Start wie in einem gerade ladenden Dokument.
"use strict";
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

function oberflaeche() {
  const app = {
    window: { location: {} },
    document: { readyState: "loading", addEventListener() {} }
  };
  vm.runInNewContext(readFileSync(join(__dirname, "../../src/web/app.js"), "utf8") + "\nglobalThis.zustand = { S, V };", app);
  for (const fn of ["renderStart", "verwAutoHinweis", "verwLesenPruefen", "aktualisiereKopfStatus", "meldeLaufWechsel"]) app[fn] = () => {};
  app.renderListe = app.gruppiere;
  return app;
}

const zweig = [
  { run_id: "d", predecessor: "c", conversation_id: "c", started_at: "4" },
  { run_id: "c", predecessor: "a", conversation_id: "c", started_at: "3" },
  { run_id: "b", predecessor: "a", conversation_id: "a", started_at: "2" },
  { run_id: "a", conversation_id: "a", started_at: "1" }
];

test("Ein alter Poll kann die verschwundene Karte oder Auswahl nicht zurückholen", async () => {
  const app = oberflaeche();
  const { S, V } = app.zustand;
  const alt = {};
  app.api = (pfad) => new Promise((ok) => { alt[pfad] = ok; });
  const vorAktion = app.ladeListe();
  app.api = async (pfad) => pfad === "/api/runs" ? zweig : { conversations: { c: { trashed_at: "heute" } } };
  await app.ladeListe();
  alt["/api/runs"]([zweig[3]]);
  alt["/api/verwaltung"]({ conversations: {} });
  await vorAktion;
  assert.equal(V.meta.c.trashed_at, "heute");
  assert.deepEqual(Array.from(S.entries, (e) => [e.id, e.letzter.run_id]), [["c", "d"], ["a", "b"]]);
  assert.deepEqual(Array.from(app.eintraegeListe(), (e) => e.id), ["a"]);
});

test("Bereits entfernter Eintrag wird nur nach erfolgreicher Neuladung bestätigt", async () => {
  const app = oberflaeche();
  const meldungen = [];
  app.toast = (text, fehler) => meldungen.push([text, Boolean(fehler)]);
  app.post = async () => { throw Object.assign(new Error("Gespräch nicht gefunden"), { status: 404 }); };
  app.api = async (pfad) => pfad === "/api/runs" ? [zweig[3]] : { conversations: {} };
  await app.verwPapierkorb({ id: "c" });
  assert.deepEqual(meldungen.pop(), ["Gespräch bereits entfernt. Liste aktualisiert.", false]);
  app.api = async () => { throw new Error("offline"); };
  await app.verwPapierkorb({ id: "c" });
  assert.deepEqual(meldungen.pop(), ["Gespräch nicht gefunden", true]);
});
