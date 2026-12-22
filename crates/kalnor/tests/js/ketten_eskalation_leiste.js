// Ausfuehrbarer Test der Schrittleiste (app.js, Abschnitt „R23 P5: Eskalation in der Schrittleiste“
// bis `function ketteUrteilInfo` sowie `renderKetteLeiste`): eskalierte Schritte tragen das Kennzeichen
// „eskaliert“ mit Grund und Ausloeser, Texte aus dem Status gehen nur ueber textContent.
// Der Rust-Test setzt Stubs, den Originalcode aus app.js und dieses Skript zusammen.
const assert = require("assert");

const KETTE_STUFEN = [
  ["plan", "Planen"],
  ["implement", "Umsetzen"],
  ["check", "Prüfen"],
  ["review", "Review"],
  ["repair", "Reparatur"],
];
const KETTE_AUSGANG_KURZ = { check_failed: "rot", error: "Fehler" };
const RV_GRUND = { no_reviewer: "kein zulässiger Reviewer" };
const laeuft = (zustand) => zustand === "running";

// Minimales DOM: nur Knoten mit textContent, title, className und Kindern. innerHTML ist verboten.
function knoten(tag) {
  const k = {
    tag,
    className: "",
    title: "",
    children: [],
    textContent: "",
    listeners: {},
    appendChild(c) {
      this.children.push(c);
      return c;
    },
    addEventListener(name, f) {
      this.listeners[name] = f;
    },
  };
  for (const verboten of ["innerHTML", "outerHTML"]) {
    Object.defineProperty(k, verboten, {
      set() {
        throw new Error(verboten + " gesetzt");
      },
    });
  }
  return k;
}
function el(tag, klasse, inhalt) {
  const k = knoten(tag);
  if (klasse) {
    k.className = klasse;
  }
  if (inhalt !== undefined && inhalt !== null) {
    k.textContent = inhalt;
  }
  return k;
}
function statusKnoten(art) {
  return el("span", "status-" + art);
}
function leeren(k) {
  k.children = [];
}
const liste = knoten("ul");
const $ = (id) => {
  assert.equal(id, "k-leiste");
  return liste;
};
const K = { sig: {}, details: new Map(), offen: new Set() };
const tick = () => new Promise((r) => setImmediate(r));

function status(repair) {
  const schritt = (step, attempt, extra) => Object.assign({ step, attempt, outcome: "ok" }, extra);
  return {
    state: "succeeded",
    steps: [
      schritt("plan", 1),
      schritt("implement", 1),
      schritt("check", 1, { outcome: "check_failed" }),
      schritt("review", 1),
      schritt("repair", 1, repair === undefined ? {} : { escalation: repair }),
      schritt("check", 2),
      schritt("review", 2),
    ],
  };
}

(async () => {
  // Eskaliert: nur die Stufe der Reparatur traegt die Marke, mit Grund und Ausloeser im Titel.
  const eskaliert = {
    state: "escalated",
    from: "deepseek:deepseek-flash",
    to: "kimi:kimi-k3.1-pro",
    reason: "quality_gate",
    trigger: "check_failed",
  };
  let stufen = ketteStufen(status(eskaliert));
  assert.deepEqual(
    stufen.map((x) => x.key),
    ["plan", "implement", "check", "review", "repair"],
  );
  for (const x of stufen.filter((s) => s.key !== "repair")) {
    assert.equal(x.marke, null, x.key + " ohne Kennzeichen");
  }
  const repair = stufen.find((x) => x.key === "repair");
  assert.equal(repair.marke.text, "eskaliert");
  assert.equal(
    repair.marke.titel,
    "Eskaliert von deepseek:deepseek-flash auf kimi:kimi-k3.1-pro. Grund: Qualitätsgate nicht bestanden. Auslöser: Prüfung rot.",
  );
  assert.equal(
    ketteEskalationText(Object.assign({}, eskaliert, { trigger: "review_findings" })).endsWith("Auslöser: Befunde des Reviews."),
    true,
  );

  // Die Leiste zeigt das Kennzeichen als eigenes Element am Chip der Reparatur.
  renderKetteLeiste(stufen);
  assert.equal(liste.children.length, 5);
  const chip = liste.children[4].children[0];
  const marke = chip.children.find((c) => c.className === "k-chip-marke");
  assert.ok(marke, "Marke am Chip");
  assert.equal(marke.textContent, "eskaliert");
  assert.equal(marke.title, repair.marke.titel);
  assert.equal(chip.title, repair.marke.titel);
  for (const li of liste.children.slice(0, 4)) {
    assert.ok(!li.children[0].children.some((c) => c.className === "k-chip-marke"), "nur die Reparatur ist eskaliert");
  }
  // Gleiche Daten: die Leiste wird nicht neu gebaut.
  const vorher = liste.children;
  renderKetteLeiste(ketteStufen(status(eskaliert)));
  assert.equal(liste.children, vorher);

  // Blockiert (O1): die Reparatur lief auf der Rolle des Umsetzers; der Grund steht im Titel.
  stufen = ketteStufen(status({ state: "blocked", reason: "no_reviewer" }));
  const blockiert = stufen.find((x) => x.key === "repair");
  assert.equal(blockiert.marke.text, "Eskalation blockiert");
  assert.ok(blockiert.marke.titel.includes("kein zulässiger Reviewer"), blockiert.marke.titel);
  renderKetteLeiste(stufen);
  assert.equal(liste.children[4].children[0].children.find((c) => c.className === "k-chip-marke").textContent, "Eskalation blockiert");

  // Ohne Kennzeichnung (Modus fixed oder keine Eskalation): keine Marke, auch kein Rest vom Rendern davor.
  stufen = ketteStufen(status());
  assert.ok(stufen.every((x) => x.marke === null));
  renderKetteLeiste(stufen);
  assert.ok(!liste.children[4].children[0].children.some((c) => c.className === "k-chip-marke"));
  assert.equal(liste.children[4].children[0].title, "");
  assert.equal(ketteEskalationText(undefined), "");
  assert.equal(ketteEskalationText({ state: "unbekannt" }), "");

  // Fremder Text (Modellnamen aus dem Status) bleibt Text: kein innerHTML, keine Interpretation.
  const boese = { state: "escalated", from: "<img src=x onerror=alert(1)>", to: "</b>", reason: "x", trigger: "y" };
  stufen = ketteStufen(status(boese));
  renderKetteLeiste(stufen);
  const m = liste.children[4].children[0].children.find((c) => c.className === "k-chip-marke");
  assert.ok(m.title.includes("<img src=x onerror=alert(1)>"));
  assert.equal(m.textContent, "eskaliert");

  // Ausgewichen: die Stufe traegt „ausgewichen“; Klasse und Rollen stehen im Titel, nur als Text.
  const ausweich = {
    state: "succeeded",
    steps: [
      { step: "plan", attempt: 1, outcome: "error", step_run_id: "run_a", backend: "deepseek", model: "m1", failure_class: "overloaded" },
      {
        step: "plan",
        attempt: 1,
        outcome: "ok",
        step_run_id: "run_b",
        backend: "kimi",
        model: "<b>m2</b>",
        after_failure: { reason: "sidestep", step_run_id: "run_a", class: "overloaded" },
      },
    ],
  };
  stufen = ketteStufen(ausweich);
  assert.equal(stufen[0].marke.text, "ausgewichen");
  assert.equal(
    stufen[0].marke.titel,
    "Ausgewichen von deepseek:m1 auf kimi:<b>m2</b> nach einem Ausfall der Klasse overloaded.",
  );
  assert.equal(stufen[0].text, "ok");
  renderKetteLeiste(stufen);
  const chip0 = liste.children[0].children[0];
  assert.equal(chip0.children.find((c) => c.className === "k-chip-marke").textContent, "ausgewichen");
  // Wiederholung nach Warten ist kein Ausweichen.
  ausweich.steps[1].after_failure.reason = "repeat";
  assert.equal(ketteStufen(ausweich)[0].marke, null);

  // Wartet: die Stufe des Ausfalls zeigt „wartet bis HH:MM“, die Uhrzeit ist lokal, alles Text.
  const bis = new Date(2026, 10, 14, 9, 5, 0).toISOString();
  const wartend = {
    state: "running",
    waiting: { step: "plan", attempt: 1, backend: "deepseek", class: "rate_limited", until: bis },
    steps: [{ step: "plan", attempt: 1, outcome: "error", failure_class: "rate_limited" }],
  };
  stufen = ketteStufen(wartend);
  assert.equal(stufen[0].kind, "wait");
  assert.equal(stufen[0].text, "wartet bis 09:05");
  assert.equal(ketteWartetText(wartend.waiting).startsWith("Wartet bis 09:05 (deepseek, rate_limited)"), true);
  assert.equal(ketteWartetText(null), "");
  // Unlesbare Zeit: der Rohtext steht als Text da.
  assert.equal(ketteUhrzeit("<i>x</i>"), "<i>x</i>");
  // Ohne Warten (oder nach dem Ende) zeigt die Stufe den Fehler wie bisher.
  wartend.waiting = null;
  assert.equal(ketteStufen(wartend)[0].kind, "err");
  await tick();
  console.log("ok");
})().catch((f) => {
  console.error(f);
  process.exit(1);
});
