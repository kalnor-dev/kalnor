// Ausfuehrbarer Test fuer das Nachladen der Kettenauswertung (app.js, ketteBerichtLaden).
// Der Rust-Test setzt Stubs, den Originalcode aus app.js (const KB bis kbZahl) und dieses Skript zusammen.
const assert = require("assert");
const knoten = {};
const $ = (id) => (knoten[id] ||= { open: false, textContent: "" });
const leeren = () => {};
const D = { id: "A" };
const K = { status: null };
const anfragen = [];
function api(pfad) {
  return new Promise((ok, fail) => anfragen.push({ pfad, ok, fail }));
}
const gerendert = [];
function renderKetteBericht() {
  gerendert.push({ id: KB.id, daten: KB.daten, fehler: KB.fehler });
}
const tick = () => new Promise((r) => setImmediate(r));
const status = (id, schritte) => ({
  run_id: id,
  state: "done",
  disposition: null,
  steps: schritte.map((s) => ({ step: s, attempt: 1, outcome: "pass" }))
});
const bericht = (id, n) => ({ chains: [{ run_id: id, n }] });
function oeffne(id, schritte) {
  D.id = id;
  K.status = status(id, schritte);
  $("k-auswertung").open = true;
  ketteBerichtPruefen(K.status);
}

(async () => {
  // Kettenwechsel bei laufender Anfrage: B darf nicht blockiert werden, A wird verworfen.
  oeffne("A", ["s1"]);
  assert.equal(anfragen.length, 1);
  assert.ok(anfragen[0].pfad.includes("/api/chains/A/report"));
  D.id = "B";
  K.status = status("B", ["s1"]);
  ketteBerichtZuruecksetzen();
  $("k-auswertung").open = true;
  ketteBerichtPruefen(K.status);
  assert.equal(anfragen.length, 2, "B wird trotz laufender Anfrage fuer A geladen");
  assert.ok(anfragen[1].pfad.includes("/api/chains/B/report"));
  anfragen[0].ok(bericht("A", 1));
  await tick();
  assert.equal(KB.daten, null, "Antwort fuer A darf nicht uebernommen werden");
  assert.equal(anfragen.length, 2, "kein Dauerladen nach der verworfenen Antwort");
  anfragen[1].ok(bericht("B", 1));
  await tick();
  assert.equal(KB.daten.chains[0].run_id, "B");
  assert.equal(KB.sig, KB.gewollt);
  assert.equal(KB.laedt, "");

  // Zurueck zu A, waehrend die erste Anfrage fuer A noch laeuft: keine zweite noetig, Antwort zaehlt.
  ketteBerichtZuruecksetzen();
  oeffne("A", ["s1"]);
  const vorher = anfragen.length;
  ketteBerichtZuruecksetzen();
  oeffne("A", ["s1"]);
  assert.equal(anfragen.length, vorher, "keine doppelte Anfrage fuer dieselbe Kette");
  anfragen[vorher - 1].ok(bericht("A", 2));
  await tick();
  assert.equal(KB.daten.chains[0].n, 2);

  // Gescheitertes Nachladen mit vorhandenen Daten: Daten bleiben, Fehler ist gesetzt, kein Dauerladen.
  ketteBerichtZuruecksetzen();
  oeffne("C", ["s1"]);
  anfragen[anfragen.length - 1].ok(bericht("C", 1));
  await tick();
  assert.equal(KB.fehler, "");
  K.status = status("C", ["s1", "s2"]);
  ketteBerichtPruefen(K.status);
  const n = anfragen.length;
  anfragen[n - 1].fail(new Error("Server nicht erreichbar"));
  await tick();
  assert.equal(KB.fehler, "Server nicht erreichbar");
  assert.equal(KB.daten.chains[0].n, 1, "alter Stand bleibt fuer die Anzeige erhalten");
  assert.equal(anfragen.length, n, "kein erneutes Laden nach dem Fehler");
  assert.equal(gerendert[gerendert.length - 1].fehler, "Server nicht erreichbar");
  // Erneut versuchen setzt die Signatur zurueck
  KB.sig = "";
  ketteBerichtPruefen(K.status);
  assert.equal(anfragen.length, n + 1);
  anfragen[n].ok(bericht("C", 2));
  await tick();
  assert.equal(KB.fehler, "");
  assert.equal(KB.daten.chains[0].n, 2);
  console.log("ok");
})().catch((fehler) => {
  console.error(fehler);
  process.exit(1);
});
