// Ausfuehrbarer Test der Router-Vorschau (app.js, `const RV` bis `/* ---------- R23: Verbrauch`):
// Die Vorschau gilt nur fuer den Ordner und die Klasse, mit denen sie geladen wurde.
// Der Rust-Test setzt Stubs, den Originalcode aus app.js und dieses Skript zusammen.
const assert = require("assert");
const knoten = {};
const $ = (id) => (knoten[id] ||= { disabled: false, textContent: "" });
const leeren = () => {};
const N = { cwd: "" };
const K = { klasse: "subscription", route: "fixed", rollen: null };
const anfragen = [];
function api(pfad) {
  return new Promise((ok, fail) => anfragen.push({ pfad, ok, fail }));
}
const gerendert = [];
function renderRouterVorschau() {
  gerendert.push(RV.daten);
}
const tick = () => new Promise((r) => setImmediate(r));

(async () => {
  // Vorschau fuer A geladen, dann wechselt der Ordner (Einzelmodus, „Zuletzt“, oeffneNeu): weg damit.
  N.cwd = "/home/x/a";
  routerVorschauLaden();
  anfragen[0].ok({ features: { repo_files: 1 } });
  await tick();
  assert.equal(RV.daten.features.repo_files, 1);
  routerVorschauPruefen();
  assert.ok(RV.daten, "gleicher Ordner und gleiche Klasse: Vorschau bleibt");
  N.cwd = "/home/x/b";
  routerVorschauPruefen();
  assert.equal(RV.daten, null, "anderer Ordner: Vorschau verschwindet");
  assert.equal(gerendert[gerendert.length - 1], null);

  // Klasse geaendert: ebenso.
  routerVorschauLaden();
  anfragen[1].ok({ features: {} });
  await tick();
  K.klasse = "external";
  routerVorschauPruefen();
  assert.equal(RV.daten, null, "andere Klasse: Vorschau verschwindet");

  // Antwort fuer A trifft nach dem Wechsel auf B ein: wird verworfen, der Knopf wieder frei.
  K.klasse = "subscription";
  N.cwd = "/home/x/a";
  routerVorschauLaden();
  N.cwd = "/home/x/b";
  routerVorschauPruefen();
  assert.equal($("nk-router-laden").disabled, false);
  anfragen[2].ok({ features: { repo_files: 99 } });
  await tick();
  assert.equal(RV.daten, null, "Antwort des alten Ordners wird nicht uebernommen");

  // Kein Wechsel waehrend des Ladens: die Antwort gilt.
  routerVorschauLaden();
  routerVorschauPruefen();
  anfragen[3].ok({ features: { repo_files: 7 } });
  await tick();
  assert.equal(RV.daten.features.repo_files, 7);

  // R23 P5: Im Modus fixed gehen nur Ordner und Klasse in die Abfrage, die Angaben des Dialogs nicht.
  $("nk-max-tier").value = "light";
  assert.equal(routerVorschauAbfrage(), "class=subscription&cwd=%2Fhome%2Fx%2Fb");
  routerVorschauPruefen();
  assert.ok(RV.daten, "fixed: Obergrenze gehoert nicht zur Vorschau, sie bleibt");

  // Im Router-Modus stehen feste Rollen, Effort, Zugriff, Obergrenze, Freigaben und Budgets darin.
  K.route = "auto";
  K.rollen = {
    plan: { backend: "claude", model: "claude-sonnet-5-5", effort: "high" },
    implement: { backend: "", model: "", effort: "" },
    review: { backend: "codex", model: "", effort: "" },
  };
  $("nk-zugriff").value = "exec";
  $("nk-allow").value = " claude-fable-5-1 , codex:gpt-6.1-sol ,";
  $("nk-budget").value = "1,5";
  $("nk-budget-equiv").value = "0.25";
  assert.equal(
    routerVorschauAbfrage(),
    [
      "class=subscription",
      "cwd=%2Fhome%2Fx%2Fb",
      "plan=claude%3Aclaude-sonnet-5-5",
      "plan_effort=high",
      "review=codex",
      "access=exec",
      "max_tier=light",
      "allow_escalation=claude-fable-5-1%2Ccodex%3Agpt-6.1-sol",
      "budget_usd=1.5",
      "budget_equiv_usd=0.25",
    ].join("&"),
  );

  // Jede Aenderung einer Angabe macht die geladene Vorschau ungueltig (auch Moduswechsel).
  for (const aendern of [
    () => ($("nk-max-tier").value = "standard"),
    () => ($("nk-allow").value = ""),
    () => ($("nk-budget-equiv").value = ""),
    () => ($("nk-budget").value = ""),
    () => ($("nk-zugriff").value = "write"),
    () => (K.rollen.plan.effort = "low"),
    () => (K.rollen.implement.backend = "claude"),
    () => (K.route = "fixed"),
  ]) {
    routerVorschauLaden();
    anfragen[anfragen.length - 1].ok({ features: {} });
    await tick();
    assert.ok(RV.daten, "geladen");
    routerVorschauPruefen();
    assert.ok(RV.daten, "unveraendert: Vorschau bleibt");
    aendern();
    routerVorschauPruefen();
    assert.equal(RV.daten, null, "geaenderte Angabe: Vorschau verschwindet");
    // Zurueck in den Ausgangszustand fuer den naechsten Fall.
    K.route = "auto";
    K.rollen.implement.backend = "";
    K.rollen.plan.effort = "high";
    $("nk-max-tier").value = "light";
    $("nk-allow").value = "x";
    $("nk-budget-equiv").value = "0.25";
    $("nk-budget").value = "1";
    $("nk-zugriff").value = "exec";
  }
  // Die gesendete Anfrage traegt genau die Abfrage.
  routerVorschauLaden();
  assert.equal(anfragen[anfragen.length - 1].pfad, "/api/chains/route?" + RV.abfrage);
  console.log("ok");
})().catch((f) => {
  console.error(f);
  process.exit(1);
});
