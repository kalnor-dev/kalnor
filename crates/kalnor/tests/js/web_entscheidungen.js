// Die komplette app.js laden, ohne die restliche Oberflaeche zu starten.
// Echte Ereignisbehandlung und JSON-Serialisierung, kein Netzwerk.
"use strict";
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");
const quelle = readFileSync(join(__dirname, "../../src/web/app.js"), "utf8");

function umgebung() {
  const dom = new Map();
  class Knoten {
    constructor(id) {
      this.id = id;
      this.open = false;
      this.children = [];
      const klassen = new Set();
      this.classList = {
        add: (...ks) => ks.forEach((k) => klassen.add(k)),
        remove: (...ks) => ks.forEach((k) => klassen.delete(k)),
        toggle: (k, f) => (f === undefined ? (klassen.has(k) ? klassen.delete(k) : klassen.add(k)) : (f ? klassen.add(k) : klassen.delete(k))),
        contains: (k) => klassen.has(k)
      };
    }
    addEventListener(art, fn) { this[art] = fn; }
    cloneNode() { return new Knoten(this.id); }
    replaceWith(neu) { dom.set(this.id, neu); }
    replaceChildren() { this.children = []; }
    appendChild(kind) { this.children.push(kind); }
    querySelectorAll() { return []; }
    showModal() { this.open = true; }
    close() { this.open = false; }
    focus() {}
    scrollTo() {}
  }
  function feld(id) {
    if (!dom.has(id)) dom.set(id, new Knoten(id));
    return dom.get(id);
  }
  const posts = [];
  const app = {
    window: { location: {} },
    document: {
      readyState: "loading",
      addEventListener() {},
      getElementById: feld,
      createElement: () => new Knoten()
    },
    fetch(pfad, optionen) {
      posts.push({ pfad, body: JSON.parse(optionen.body) });
      return app.antwort();
    },
    antwort: () => antwort(200)
  };
  vm.runInNewContext(quelle + "\nglobalThis.daten = { D, S };", app);
  app.tick = app.ladeKette = () => {};
  const { D, S } = app.daten;
  D.id = "wurzel";
  return { app, D, S, feld, posts };
}

function antwort(status) {
  return { status, ok: status < 400, json: async () => ({ run_id: "neu", error: "Fehler" }) };
}

function angefragt(id, ziel) {
  return {
    type: "approval_requested",
    payload: {
      approval_id: id, server: "test", tool: "write",
      input: { text: "<script>\n\u202e" + "\u{1f642}".repeat(2200), ziel }
    }
  };
}

function poll({ app, D }, run, events, state = "waiting_input") {
  D.letzter = run;
  D.runs.set(run, { id: run, state, daten: { events } });
  app.aktualisiereFreigabe();
}

test("Freigabewechsel im Poll schliesst den alten Dialog und entwertet beide Klickziele", async () => {
  const ui = umgebung();
  const { app, feld, posts } = ui;
  const a = angefragt("a", "erstes Ziel");
  const b = angefragt("b", "zweites Ziel");
  poll(ui, "run1", [a]);
  const inline = feld("fr-inline-ja");
  app.zeigeFreigabeDialog();
  const modal = feld("fr-ja");
  assert.ok(!feld("fr-args").textContent.includes("\u202e"));
  assert.deepEqual(JSON.parse(feld("fr-args").textContent), a.payload.input);
  poll(ui, "run1", [a]);
  assert.equal(feld("fr-ja"), modal);
  assert.equal(feld("dlg-freigabe").open, true);
  poll(ui, "run1", [a, { type: "approval_decided", payload: { approval_id: "a" } }, b]);
  assert.equal(feld("dlg-freigabe").open, false);
  assert.equal(feld("fr-args").textContent, "");
  assert.deepEqual(JSON.parse(feld("fr-inline-args").textContent), b.payload.input);
  await inline.click();
  await modal.click();
  app.zeigeFreigabeDialog();
  await modal.click();
  assert.equal(posts.length, 0);
  assert.deepEqual(JSON.parse(feld("fr-args").textContent), b.payload.input);
  await feld("fr-nein").click();
  assert.deepEqual(posts, [{ pfad: "/api/runs/run1/approvals/b", body: { decision: "deny" } }]);
  assert.equal(feld("d-freigabe-karte").hidden, true);
});

test("Argumente bleiben an den bisherigen Kuerzungsgrenzen vollstaendig, fehlende Eingaben sperren die Karte", () => {
  const ui = umgebung();
  for (const n of [319, 320, 321, 3999, 4000, 4001]) {
    const anfrage = angefragt(String(n), "test");
    anfrage.payload.input = "a".repeat(n - 2);
    poll(ui, "run", [anfrage]);
    ui.app.zeigeFreigabeDialog();
    for (const id of ["fr-args", "fr-inline-args"]) {
      assert.equal(ui.feld(id).textContent, JSON.stringify(anfrage.payload.input));
    }
  }
  const defekt = angefragt("defekt", "test");
  delete defekt.payload.input;
  poll(ui, "run", [defekt]);
  assert.equal(ui.feld("dlg-freigabe").open, false);
  assert.equal(ui.feld("d-freigabe-karte").hidden, true);
});

test("Exakte Ganzzahl aus dem Servertext und keine Freigabe mit fehlender Rohkopie", async () => {
  const ui = umgebung();
  const anfrage = angefragt("a", "Ziel");
  const roh = '{"id":9007199254740993}';
  anfrage.payload.input = JSON.parse(roh);
  ui.D.letzter = "run";
  ui.D.runs.set("run", {id: "run", state: "waiting_input", daten: {events: [anfrage], open_approval_inputs: {a: roh}}});
  ui.app.aktualisiereFreigabe();
  ui.app.zeigeFreigabeDialog();
  assert.equal(ui.feld("fr-args").textContent, roh);
  poll(ui, "run", [angefragt("b", "[geschwärzt:TEST]")]);
  ui.app.zeigeFreigabeDialog();
  assert.equal(ui.feld("fr-ja").disabled, true);
  await ui.feld("fr-ja").click();
  assert.equal(ui.posts.length, 0);
  await ui.feld("fr-nein").click();
  assert.equal(ui.posts[0].body.decision, "deny");
});

test("Wechsel der Lauf-ID, Ende der Freigabe und Abmeldung entwerten alte Aktionen", async () => {
  const ui = umgebung();
  const { app, feld, posts } = ui;
  const a = angefragt("gleich", "A");
  poll(ui, "run1", [a]);
  app.zeigeFreigabeDialog();
  const vorher = feld("fr-nein");
  poll(ui, "run2", [angefragt("gleich", "B")]);
  assert.equal(feld("dlg-freigabe").open, false);
  await vorher.click();
  poll(ui, "run2", [a], "running");
  assert.equal(feld("d-freigabe-karte").hidden, true);
  await feld("fr-inline-ja").click();
  poll(ui, "run3", [a]);
  app.zeigeFreigabeDialog();
  app.sitzungBeendet(false);
  poll(ui, "run3", [a]);
  await feld("fr-inline-ja").click();
  assert.equal(feld("dlg-freigabe").open, false);
  assert.equal(feld("fr-inline-args").textContent, "");
  assert.equal(posts.length, 0);
});

test("Doppelklick und spaete HTTP-Antworten beeinflussen keine neue Freigabe", async () => {
  for (const status of [200, 404, 409, 500]) {
    const ui = umgebung();
    const { app, feld, posts } = ui;
    let abschliessen;
    app.antwort = () => new Promise(resolve => { abschliessen = resolve; });
    poll(ui, "run", [angefragt("a", "A")]);
    const gesendet = feld("fr-inline-ja").click();
    await feld("fr-inline-nein").click();
    assert.deepEqual(posts, [{ pfad: "/api/runs/run/approvals/a", body: { decision: "allow" } }]);
    poll(ui, "run", [angefragt("b", "B")]);
    app.zeigeFreigabeDialog();
    abschliessen(antwort(status));
    await gesendet;
    assert.equal(feld("dlg-freigabe").open, true);
    assert.equal(feld("fr-ja").disabled, false);
    assert.equal(feld("fr-fehler").textContent, "");
    assert.equal(JSON.parse(feld("fr-args").textContent).ziel, "B");
  }
});

test("Spaeter Modellkatalog aktualisiert die bereits fertig geladene Antwort", () => {
  const { app, D, S, feld } = umgebung();
  S.ansicht = "detail";
  S.backends = [];
  D.geladen = true;
  D.ids = ["wurzel"];
  D.runs.set("wurzel", { id: "wurzel", state: "succeeded", daten: { task: "Test" } });
  const knopf = feld("modellwahl");
  const antwort = {
    runId: "wurzel",
    querySelector: (selektor) => selektor === '[data-f="wiederholen-modell"]' ? knopf : null
  };
  feld("zeitleiste").querySelectorAll = () => [antwort];
  app.renderQuotaStatus = app.aktualisiereFolge = () => {};
  app.aktualisiereWiederholen();
  assert.equal(knopf.hidden, true);
  app.merkeModelle([{ backend: "codex", startable: true, models: [{ id: "id-1" }] }]);
  assert.equal(knopf.hidden, false);
  app.merkeModelle([{ backend: "codex", startable: false, models: [] }]);
  assert.equal(knopf.hidden, true);
});

test("Modellwahl verwendet die ID oder den Backend-Standard und verzweigt am gewaehlten Zug", async () => {
  for (const folge of [false, true]) {
    for (const modell of [{ id: "modell-1", name: "Modell Eins", default: true }, { id: "id-2" }, null]) {
      const { app, D, S, feld, posts } = umgebung();
      const id = folge ? "auswahl" : "wurzel";
      D.ids = ["wurzel", "auswahl", "spaeter"];
      D.runs.set(id, {
        id, state: "succeeded",
        daten: { task: "Test", predecessor: folge ? "wurzel" : null, access: "none", events: [] }
      });
      S.backends = [
        { backend: "codex", startable: true, models: modell ? [modell] : [] },
        { backend: "gesperrt", startable: false, models: [] }
      ];
      app.oeffneWiederholenModellMenue(id);
      const gruppen = feld("wiederholen-modell-liste").children;
      assert.equal(gruppen.length, 1);
      const knopf = gruppen[0].children[1];
      assert.equal(knopf.textContent, modell ? modell.name || modell.id : app.backendName("codex"));
      await knopf.click();
      assert.equal(posts.length, 1);
      assert.equal(posts[0].pfad, folge ? "/api/runs/auswahl/fork" : "/api/runs");
      assert.equal(posts[0].body.model, modell?.id);
      assert.equal(posts[0].body.backend, "codex");
      if (folge) assert.equal(D.branch, "neu");
      else assert.equal(app.window.location.hash, "#/lauf/neu");
    }
  }
});

test("Normales Follow-up adressiert das sichtbare Blatt, spaete Antwort wechselt den Zweig nicht", async () => {
  const { app, D, S, feld, posts } = umgebung();
  D.branch = "aelter";
  D.letzter = "blatt";
  D.ids = ["wurzel", "aelter", "blatt"];
  D.folgeKey = "wurzel";
  D.runs.set("blatt", { id: "blatt", state: "succeeded", daten: { events: [] } });
  S.backends = [{ backend: "codex", models: [] }];
  feld("folge-prompt").value = "Weiter";
  app.aktualisiereFolge = app.anhangLeeren = app.notizZeichnen = () => {};
  const senden = app.sendeFolge(false, false);
  assert.equal(posts[0].pfad, "/api/runs/blatt/follow-up");
  app.waehleZweig("juenger");
  await senden;
  assert.equal(D.branch, "juenger");
  assert.equal(D.extra.length, 0);
});

test("Ein fertiger Anhang ohne Text lässt sich als Folgeauftrag einreihen", async () => {
  const { app, D, S, feld, posts } = umgebung();
  D.letzter = "blatt";
  D.ids = ["blatt"];
  D.folgeKey = "blatt";
  D.runs.set("blatt", { id: "blatt", state: "running", daten: { events: [] } });
  S.backends = [{ backend: "codex", models: [] }];
  feld("folge-prompt").value = "";
  app.folgeZ().anh = [{ id: "bild", status: "ok", kind: "image" }];
  app.folgeVisionFehler = () => "";
  app.kettenLaeuft = () => true;
  app.aktualisiereFolge = app.anhangLeeren = app.notizZeichnen = () => {};
  const senden = app.sendeFolge(false, false);
  assert.equal(posts[0].pfad, "/api/runs/blatt/follow-up");
  assert.equal(posts[0].body.prompt, "");
  assert.equal(posts[0].body.attachments[0], "bild");
  assert.equal(posts[0].body.enqueue, true);
  await senden;
});

test("Ein neuer Geschwisterzweig behält eigene Laufkarte und eigenen Status", () => {
  const { app, S } = umgebung();
  const wurzel = { run_id: "wurzel", started_at: "2026-12-10T10:00:00Z", state: "succeeded" };
  const zuerst = { run_id: "zuerst", predecessor: "wurzel", started_at: "2026-12-10T10:01:00Z", state: "succeeded" };
  const anderer = { run_id: "anderer", predecessor: "wurzel", started_at: "2026-12-10T10:02:00Z", state: "running" };
  const identitaet = (id) => S.entries.find((e) => e.id === id)?.letzter.run_id;

  S.laeufe = [zuerst, wurzel];
  app.gruppiere();
  assert.equal(identitaet("wurzel"), "zuerst");

  S.laeufe = [anderer, zuerst, wurzel];
  app.gruppiere();
  assert.equal(identitaet("wurzel"), "zuerst");
  assert.equal(identitaet("anderer"), "anderer");
  assert.equal(S.entries.find((e) => e.id === "wurzel").letzter.state, "succeeded");
  assert.equal(S.entries.find((e) => e.id === "anderer").letzter.state, "running");
});

test("Ein längerer Geschwisterpfad ersetzt den geöffneten Zweig beim Nachladen nicht", () => {
  const { app, D, S } = umgebung();
  S.laeufe = [
    { run_id: "anderer", predecessor: "wurzel", started_at: "2026-12-10T10:02:00Z" },
    { run_id: "offen", predecessor: "wurzel", started_at: "2026-12-10T10:01:00Z" },
    { run_id: "wurzel", started_at: "2026-12-10T10:00:00Z" }
  ];
  app.gruppiere();
  D.runs.set("wurzel", { daten: { conversation: ["wurzel", "anderer", "laufend"] } });
  assert.deepEqual(Array.from(app.kettenIds()), ["wurzel", "offen"]);

  D.runs.set("offen", { daten: { conversation: ["wurzel", "offen", "folge"] } });
  assert.deepEqual(Array.from(app.kettenIds()), ["wurzel", "offen", "folge"]);

  D.branch = "anderer";
  D.ids = ["wurzel", "anderer", "laufend"];
  D.wurzel = "anderer";
  assert.deepEqual(Array.from(app.kettenIds()), D.ids);
  assert.equal(app.ketteWurzelId(), "wurzel");
});

test("Sofort senden behält den Entwurf bis zum Laden des angenommenen Auftrags", async () => {
  const { app, D, S, feld, posts } = umgebung();
  D.letzter = "alt";
  D.ids = ["wurzel", "alt"];
  D.folgeKey = "wurzel";
  D.runs.set("alt", { id: "alt", state: "running", daten: { events: [] } });
  S.backends = [{ backend: "codex", models: [] }];
  app.folgeZ().imVersand = { runId: "ersatz", text: "Erste Ergänzung" };
  feld("folge-prompt").value = "Zweite Ergänzung";
  app.aktualisiereFolge = app.anhangLeeren = app.notizZeichnen = () => {};

  await app.sendeFolge(false, true);
  assert.equal(posts.length, 0);
  assert.equal(feld("folge-prompt").value, "Zweite Ergänzung");

  D.letzter = "ersatz";
  D.ids.push("ersatz");
  D.runs.set("ersatz", { id: "ersatz", state: "running", daten: { events: [] } });
  await app.sendeFolge(false, true);
  assert.equal(posts[0].pfad, "/api/runs/ersatz/follow-up");
  assert.equal(posts[0].body.prompt, "Zweite Ergänzung");
  assert.equal(posts[0].body.interrupt, true);
});
