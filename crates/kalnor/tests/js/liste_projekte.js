// Ausfuehrbarer Test der Listenlogik (app.js, „Liste nach Projekt: Logik“): Gruppierung nach
// Projekt, jedes Gespraech genau einmal, Allgemein zuletzt, Namensgleichheit, Normalisierung der
// gemerkten Werte und Fenstertitel. Der Rust-Test setzt den Originalcode vor dieses Skript.
const assert = require("assert");

const e = (id, cwd, zeit, optionen) => {
  const lauf = Object.assign({ run_id: id, cwd_display: cwd, started_at: zeit, state: "succeeded" }, optionen || {});
  return { id: id, root: lauf, letzter: lauf, laeufe: [lauf], anzahl: 1 };
};

// ---------- Projektname ----------
assert.deepStrictEqual(projektVon(e("a", "~/dev/kalnor", "2026-11-22T10:00:00Z")), {
  schluessel: "~/dev/kalnor",
  name: "kalnor",
  voll: "~/dev/kalnor",
  allgemein: false
});
assert.strictEqual(projektVon(e("a", "~/dev/kalnor/", "x")).name, "kalnor", "Schrägstrich am Ende");
assert.strictEqual(projektVon(e("a", "Allgemein", "x", { general: true })).allgemein, true);
assert.strictEqual(projektVon(e("a", null, "x")).name, "Allgemein", "ohne Ordner");
assert.strictEqual(projektVon(e("a", "unknown", "x")).name, "Allgemein");
assert.strictEqual(projektVon({}).allgemein, true, "kaputter Eintrag stürzt nicht");

// ---------- Gruppierung: jedes Gespräch genau einmal ----------
{
  const liste = [
    e("1", "~/p/beta", "2026-11-22T12:00:00Z"),
    e("2", "~/p/alpha", "2026-11-22T11:00:00Z"),
    e("3", "Allgemein", "2026-11-22T13:00:00Z", { general: true }),
    e("4", "~/p/alpha", "2026-11-22T14:00:00Z"),
    e("5", "~/p/beta", "2026-11-21T09:00:00Z")
  ];
  const g = gruppiereNachProjekt(liste);
  assert.deepStrictEqual(g.map((x) => x.name), ["alpha", "beta", "Allgemein"], "jüngste Aktivität zuerst, Allgemein zuletzt");
  assert.deepStrictEqual(g[0].eintraege.map((x) => x.id), ["2", "4"], "Reihenfolge im Projekt bleibt wie geliefert");
  const alle = g.flatMap((x) => x.eintraege.map((y) => y.id)).sort();
  assert.deepStrictEqual(alle, ["1", "2", "3", "4", "5"], "jedes Gespräch genau einmal");
  assert.strictEqual(g.reduce((s, x) => s + x.eintraege.length, 0), liste.length);
  assert.strictEqual(g[0].anzeige, "alpha");
  assert.deepStrictEqual(gruppiereNachProjekt([]), []);
}

// ---------- gleicher Name in verschiedenen Ordnern ----------
{
  const g = gruppiereNachProjekt([e("1", "~/a/app", "2026-11-22T10:00:00Z"), e("2", "~/b/app", "2026-11-22T11:00:00Z")]);
  assert.strictEqual(g.length, 2);
  assert.deepStrictEqual(g.map((x) => x.anzeige).sort(), ["~/a/app", "~/b/app"]);
}

// ---------- gemerkte Werte ----------
assert.strictEqual(listeAnsichtNormal("zuletzt"), "zuletzt");
assert.strictEqual(listeAnsichtNormal("projekte"), "projekte");
assert.strictEqual(listeAnsichtNormal("quatsch"), "status");
assert.strictEqual(listeAnsichtNormal(undefined), "status");
assert.strictEqual(listeSortNormal("erstellt"), "erstellt");
assert.strictEqual(listeSortNormal("titel"), "titel");
assert.strictEqual(listeSortNormal("quatsch"), "zuletzt");
assert.deepStrictEqual(listeZuNormal(["a", 3, null, "b"]), ["a", "b"]);
assert.deepStrictEqual(listeZuNormal("x"), []);

// ---------- Status-Gruppierung: Wartet -> Läuft -> Fertig ----------
{
  const gemischt = [
    e("done1", "~/a", "2026-11-22T12:00:00Z", { state: "succeeded" }),
    e("run1", "~/a", "2026-11-22T11:00:00Z", { state: "running" }),
    e("wait1", "~/a", "2026-11-22T10:00:00Z", { state: "waiting_input" }),
    e("err1", "~/a", "2026-11-22T09:00:00Z", { state: "failed" })
  ];
  const sg = gruppiereNachStatus(gemischt);
  assert.deepStrictEqual(sg.map((g) => g.schluessel), ["__status_wartet", "__status_laeuft", "__status_fertig"]);
  assert.deepStrictEqual(sg[0].eintraege.map((x) => x.id), ["wait1", "err1"]);
  assert.deepStrictEqual(sg[1].eintraege.map((x) => x.id), ["run1"]);
  assert.deepStrictEqual(sg[2].eintraege.map((x) => x.id), ["done1"]);
  assert.deepStrictEqual(gruppiereNachStatus([]), []);
}

// ---------- Fenstertitel ----------
assert.strictEqual(fensterTitel(0, 0), "Kalnor");
assert.strictEqual(fensterTitel(0, 1), "Kalnor · 1 running");
assert.strictEqual(fensterTitel(0, 2), "Kalnor · 2 laufen");
assert.strictEqual(fensterTitel(1, 0), "Kalnor · 1 waiting");
assert.strictEqual(fensterTitel(1, 1), "Kalnor · 1 running · 1 waiting");

// ---------- Verwaltung: Projekte, Pins, Ablage, Ungelesen (P2a) ----------
{
  const projekte = [
    { id: "p_a", name: "Kalnor", icon: "git", folder_display: "~/dev/kalnor" },
    { id: "p_b", name: "Werkstatt", icon: "gear", folder_display: "~/dev" },
    { id: "p_leer", name: "Leer", icon: "folder", folder_display: null }
  ];
  const verw = { projekte: projekte, meta: {}, baseline: "2026-11-01T00:00:00Z" };
  const eintraege = [
    e("1", "~/dev/kalnor/crates", "2026-11-22T12:00:00Z"),
    e("2", "~/dev/anderes", "2026-11-22T11:00:00Z"),
    e("3", "/tmp/eval-1/arbeit", "2026-11-22T10:00:00Z"),
    e("4", "Allgemein", "2026-11-22T09:00:00Z", { general: true })
  ];

  // Automatik über den Ordner: der längste passende Projektordner gewinnt, Namen statt Pfade
  assert.strictEqual(projektVon(eintraege[0], verw).name, "Kalnor");
  assert.strictEqual(projektVon(eintraege[1], verw).name, "Werkstatt", "Unterordner von ~/dev");
  assert.strictEqual(projektVon(eintraege[2], verw).schluessel, "/tmp/eval-1/arbeit", "ohne Projekt: Ordner-Gruppe wie bisher");
  assert.strictEqual(projektNachOrdner("~/devx/foo", projekte), null, "Präfix nur an Ordnergrenzen");
  assert.strictEqual(projektVon(eintraege[3], verw).allgemein, true, "Allgemein-Gespräche bleiben ohne Projekt");

  // Manuell überschreibt die Automatik; "none" = ausdrücklich ohne Projekt
  verw.meta = { 1: { project: "p_b" }, 2: { project: "none" }, 4: { project: "p_leer" } };
  assert.strictEqual(projektVon(eintraege[0], verw).name, "Werkstatt");
  assert.strictEqual(projektVon(eintraege[1], verw).allgemein, true);
  assert.strictEqual(projektVon(eintraege[3], verw).name, "Leer", "auch Allgemein-Gespräche lassen sich zuordnen");
  verw.meta = { 1: { project: "p_weg" } };
  assert.strictEqual(projektVon(eintraege[0], verw).name, "Kalnor", "gelöschtes Projekt: zurück auf die Ordner-Ableitung");

  // Gruppen: Registry-Reihenfolge, leere Projekte bleiben als Ziel, Ordner nach Aktivität, Allgemein zuletzt
  verw.meta = {};
  const g = gruppiereNachProjekt(eintraege, verw);
  assert.deepStrictEqual(g.map((x) => x.anzeige), ["Kalnor", "Werkstatt", "Leer", "arbeit", "Allgemein"]);
  assert.deepStrictEqual(g.find((x) => x.name === "Leer").eintraege, []);
  assert.deepStrictEqual(g.flatMap((x) => x.eintraege.map((y) => y.id)).sort(), ["1", "2", "3", "4"], "jedes Gespräch genau einmal");
  assert.ok(g[0].projekt && g[0].projekt.icon === "git", "Projektgruppe trägt das Symbol");

  // Ablage: Archiv, Papierkorb, endgültig gelöscht
  verw.meta = { 1: { archived_at: "x" }, 2: { trashed_at: "x" }, 3: { trashed_at: "x", purged_at: "y" } };
  assert.deepStrictEqual(eintraege.map((x) => ablageVon(x, verw)), ["archiv", "papierkorb", "weg", "liste"]);
  assert.strictEqual(ablageVon(eintraege[0], undefined), "liste", "ohne Verwaltungsdaten alles in der Liste");

  // Angeheftete: nur aus der Liste, jüngste zuerst
  verw.meta = { 1: { pinned: true }, 2: { pinned: true, archived_at: "x" }, 3: { pinned: true } };
  assert.deepStrictEqual(angeheftete(eintraege, verw).map((x) => x.id), ["1", "3"]);

  // Titel: eigener Name vor dem Auftragstext
  verw.meta = { 1: { title: "Mein Name" }, 2: { title: "" } };
  assert.strictEqual(titelVon(eintraege[0], verw, "Auftrag"), "Mein Name");
  assert.strictEqual(titelVon(eintraege[1], verw, "Auftrag"), "Auftrag");
  assert.strictEqual(titelVon(eintraege[2], undefined, "Auftrag"), "Auftrag");
}

// ---------- Ungelesen ----------
{
  const fertig = (zeit, dauer) => {
    const lauf = { run_id: "1", cwd_display: "~/x", started_at: zeit, duration_ms: dauer, state: "succeeded" };
    return { id: "1", root: lauf, letzter: lauf, laeufe: [lauf], anzahl: 1 };
  };
  const verw = { projekte: [], meta: {}, baseline: "2026-11-22T10:00:00Z" };
  assert.strictEqual(istUngelesen(fertig("2026-11-22T09:00:00Z", 60000), verw), false, "vor der Baseline nie ungelesen");
  assert.strictEqual(istUngelesen(fertig("2026-11-22T11:00:00Z", 60000), verw), true, "neue Antwort nach der Baseline");
  verw.meta = { 1: { read_at: "2026-11-22T12:00:00Z" } };
  assert.strictEqual(istUngelesen(fertig("2026-11-22T11:00:00Z", 60000), verw), false, "nach dem Öffnen gelesen");
  assert.strictEqual(istUngelesen(fertig("2026-11-22T11:59:30Z", 60000), verw), true, "Lauf endet nach dem Öffnen");
  verw.meta = { 1: { read_at: "2026-11-22T12:00:00Z", unread: true } };
  assert.strictEqual(istUngelesen(fertig("2026-11-22T11:00:00Z", 60000), verw), true, "ausdrücklich markiert");
  const laeuft = fertig("2026-11-22T11:00:00Z", undefined);
  laeuft.letzter.duration_ms = null;
  verw.meta = {};
  assert.strictEqual(istUngelesen(laeuft, verw), false, "laufende Gespräche sind nie ungelesen");
  assert.strictEqual(istUngelesen(fertig("2026-11-22T11:00:00Z", 1), undefined), false, "ohne Verwaltungsdaten nie");
}
