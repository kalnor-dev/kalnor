/* Die produktive Arbeitsfläche laden, vor der Anmeldung und den Netzwerkaufrufen. */
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const elemente = new Map();
function element() {
  const kinder = [];
  const handler = {};
  return {
    children: kinder, dataset: {}, scrollTop: 0, offsetTop: 0, offsetHeight: 24, clientHeight: 72,
    appendChild(k) { kinder.push(k); k.remove = () => kinder.splice(kinder.indexOf(k), 1); },
    replaceChildren() { kinder.length = 0; },
    append(...neu) { neu.forEach(k => this.appendChild(k)); },
    get firstElementChild() { return kinder[0]; },
    get lastElementChild() { return kinder.at(-1); },
    addEventListener(art, fn) { handler[art] = fn; },
    ausloesen(art, e) { handler[art](e); },
    matches: () => false, closest() { return this; }, focus() { document.activeElement = this; }
  };
}
const document = {
  readyState: "loading",
  addEventListener() {},
  createElement: element,
  getElementById(id) {
    if (!elemente.has(id)) elemente.set(id, element());
    return elemente.get(id);
  }
};
let sichtbarMelden;
class IntersectionObserver {
  constructor(fn) { sichtbarMelden = fn; }
  observe() {}
  unobserve() {}
  disconnect() {}
  takeRecords() { return []; }
}
const kontext = vm.createContext({ document, window: {}, IntersectionObserver });
vm.runInContext(fs.readFileSync(path.join(__dirname, "../../src/web/app.js"), "utf8"), kontext);
const D = vm.runInContext("D", kontext);
const $ = document.getElementById.bind(document);
const falte = { open: false };
function ziel(art, titel, text, gruppe) {
  const klassen = new Set();
  return { art, titel, text, knoten: {
    dataset: {}, top: 350,
    classList: { add: (k) => klassen.add(k), remove: (k) => klassen.delete(k) },
    closest: () => gruppe, querySelector: () => null,
    matches: (selektor) => selektor === "details.ev" && Boolean(gruppe),
    getBoundingClientRect() { return { top: this.top, bottom: this.top + 42, height: 42 }; }
  } };
}
const auftrag = ziel("auftrag", "Auftrag", "Wie lief der Test?", null);
auftrag.lauf = { daten: { last_answer: "<b>Bestanden</b>" } };
const werkzeug = ziel("ereignis", "Befehl", "cargo test", falte);
const antwort = ziel("antwort", "Antwort", "Bestanden", null);
kontext.schrittspurLeeren();
D.runs.set("r", { schrittZiele: [auftrag, werkzeug], id: "r" });
D.runs.set("s", { schrittZiele: [antwort], id: "s" });
$("haupt").getBoundingClientRect = () => ({ top: 50, bottom: 600 });
$("folge-box").hidden = true;
$("haupt").scrollTop = 100;
$("haupt").scrollTo = (opts) => assert.equal(opts.top, 312);
$("d-verlauf-kopf").offsetHeight = 80;
kontext.schrittspurInstallieren();
kontext.schrittnavAufbauen(["r"]);
const marken = $("d-schritt-marken");
assert.equal(marken.children.length, 2);
assert.equal(marken.children[0].dataset.art, "auftrag");
assert.equal(marken.children[0].ariaCurrent, "step");
assert.equal(marken.children[1].dataset.art, "gruppe");
assert.equal(marken.children[1].dataset.offen, "0");
assert.equal(marken.children[1].ariaExpanded, "false");
assert.equal(marken.children[1].children[0].textContent, "1");
marken.ausloesen("pointerover", { target: marken.children[0] });
assert.equal($("d-schritt-titel").textContent, "Wie lief der Test?");
assert.equal($("d-schritt-auszug").textContent, "<b>Bestanden</b>");
assert.equal(D.schrittAuswahl, null);
marken.ausloesen("focusin", { target: marken.children[1] });
assert.equal($("d-schritt-titel").textContent, "Werkzeugschritte aufklappen");
assert.match($("d-schritt-auszug").textContent, /cargo test/);
// Klick auf die Gruppe klappt sie auf
marken.ausloesen("click", { target: marken.children[1] });
assert.equal(marken.children.length, 3);
assert.equal(marken.children[1].ariaExpanded, "true");
assert.equal(marken.children[1].dataset.offen, "1");
assert.equal(marken.children[1].children[0].textContent, "−1");
assert.equal(marken.children[2].dataset.art, "ereignis");
assert.equal($("d-schritt-vorschau").hidden, true);
// Klick auf aufgeklapptes Werkzeug waehlt es aus
const alt = marken.children[2];
marken.ausloesen("click", { target: alt });
assert.equal(D.schrittAuswahl, werkzeug);
assert.equal(falte.open, true);
assert.equal(werkzeug.knoten.open, true);
assert.equal($("d-schritt-vorschau").hidden, true);
kontext.schrittnavAufbauen(["r", "s"]);
assert.equal(marken.children[2].dataset.index, "1");
assert.equal(marken.children[2].ariaCurrent, "step");
const taste = (key, target) => marken.ausloesen("keydown", { key, target, preventDefault() {} });
taste("End", marken.children[2]);
assert.equal(document.activeElement, marken.children[3]);
assert.equal(D.schrittAuswahl, antwort);
assert.equal(werkzeug.knoten.open, false);
taste("ArrowUp", marken.children[3]);
assert.equal(D.schrittAuswahl, werkzeug);
taste("Home", marken.children[2]);
assert.equal(D.schrittAuswahl, auftrag);
taste("ArrowDown", marken.children[0]);
assert.equal(document.activeElement, marken.children[1]);
assert.equal($("d-schritt-titel").textContent, "Werkzeugschritte einklappen");
// Nochmaliger Klick auf Gruppe klappt sie wieder zu
marken.ausloesen("click", { target: marken.children[1] });
assert.equal(marken.children.length, 3);
assert.equal(marken.children[1].ariaExpanded, "false");
taste("End", marken.children[0]);
assert.equal(D.schrittAuswahl, antwort);
kontext.schrittnavLoesen();
assert.equal(D.schrittAuswahl, null);
// Eingeklapptes Werkzeug im Sichtbereich markiert die Gruppen-Kapsel
werkzeug.knoten.top = 142;
antwort.knoten.top = 900;
sichtbarMelden([
  { target: werkzeug.knoten, isIntersecting: true },
  { target: auftrag.knoten, isIntersecting: false },
  { target: antwort.knoten, isIntersecting: false }
]);
assert.equal(marken.children[1].ariaCurrent, "step");
werkzeug.knoten.top = 900;
antwort.knoten.top = 142;
sichtbarMelden([auftrag, antwort].map((z) => ({ target: z.knoten, isIntersecting: true })));
assert.equal(marken.children[2].ariaCurrent, "step");
marken.ausloesen("focusin", { target: marken.children[1] });
taste("Escape", marken.children[1]);
assert.equal($("d-schritt-vorschau").hidden, true);
kontext.schrittnavAufbauen([]);
assert.equal($("d-schrittnav").hidden, true);
assert.equal(marken.children.length, 0);
kontext.schrittspurLeeren();
assert.equal($("d-schritt-status").textContent, "");

const ts = "2026-10-15T12:05:08Z";
const call = (seq, name, input) => ({ seq, ts, actor_id: "agy-runner", type: "tool_call", payload: { name, input, call_id: String(seq) } });
const result = (seq, callId, output, error = false) => ({ seq, ts, type: "tool_result", payload: { call_id: String(callId), output, is_error: error } });
const start = { type: "run_started", payload: { session_id: "main" } };
const board = JSON.stringify({ messages: [
  { seq: 1, agent: "Plan", mentions: ["Review"], channel: "ui", text: "@Review Bitte prüfen", time: ts },
  { seq: 2, agent: "Review", all: true, text: "@all Fertig", ts: Date.parse(ts) + 1000 }
] });
const runs = [{ id: "r", daten: { events: [
  start, call(1, "post_message", { text: "@Review Bitte prüfen" }), result(2, 1, '{"seq":1}'),
  call(3, "read_board", {}), result(4, 3, board),
  call(5, "invoke_subagent", { subagents: [{ role: "Builder", conversation_id: "c2" }] }),
  call(6, "send_message", { conversation_id: "c2", message: "Bericht fehlt" }), result(7, 6, "Fehler", true)
] } }, { id: "s", daten: { events: [
  start, call(1, "read_board", {}), result(2, 1, board),
  call(3, "read_board", {}), result(4, 3, "**#3 @Builder** #ui: @Plan Mehrzeilig\n<details>"),
  call(5, "read_board", {}), result(6, 5, "kein Board")
] } }];
const posts = kontext.schwarmNachrichten(runs);
assert.equal(posts.length, 4);
const plan = posts.find((p) => p.von === "Plan");
assert.equal(plan.ziele.join(), "Review");
assert.equal(plan.kanal, "ui");
assert.equal(posts.find((p) => p.von === "Review").ziele.join(), "all");
const versuch = posts.find((p) => p.status);
assert.equal(versuch.status, "Fehlgeschlagen");
assert.equal(versuch.ziele.join(), "Builder");
const beitrag = posts.find((p) => p.von === "Builder");
assert.equal(beitrag.inhalt, "@Plan Mehrzeilig\n<details>");
assert.equal(beitrag.gelesen, ts);
assert.equal(beitrag.zeit, undefined);
D.schwarmPosts = posts;
$("d-schwarm-filter").value = "Plan";
document.createDocumentFragment = () => ({ appendChild() {} });
document.createElement = () => ({ appendChild() {} });
kontext.zeigeSchwarmPosts();
assert.equal($("d-schwarm-anzahl").textContent, "2/4");
assert.equal(kontext.schritteListe({ plan: [{ step: "Planen", status: "in_progress" }] })[0].title, "Planen");
assert.equal(kontext.extrahierenAktivitaet([call(1, "update_steps", { steps: [{ title: "Alt" }] }), call(2, "update_steps", { steps: [] })], true).schritte.length, 0);
// Die bestätigten Kind-Updates kommen aus derselben Leseprojektion wie die
// Laufliste. Ein Empfänger, ein Tool-Erfolg oder beliebiges Befehls-JSON
// belegen allein kein Kind. Item-IDs dürfen sich im Folgeauftrag wiederholen.
function kollaboration(seq, tool, callId, eigenschaften, kinder, ende = false, lauf = "a") {
  const daten = { type: "collab_tool_call", tool, receiver_thread_ids: ["kind"], agents_states: {}, ...eigenschaften };
  const payload = ende
    ? { call_id: callId, output: JSON.stringify(daten), is_error: eigenschaften.status === "failed" }
    : { call_id: callId, name: tool, input: daten };
  return { seq, ts, actor_id: "lease-a", run_id: lauf, type: ende ? "tool_result" : "tool_call", payload,
    codex_collaboration: true, codex_agents: kinder };
}
const spawnbeginn = kollaboration(1, "spawn_agent", "item_0", { prompt: "Prüfe die Liste.", status: "in_progress" }, []);
const spawnende = kollaboration(2, "spawn_agent", "item_0", { prompt: "Prüfe die Liste.", status: "completed", agents_states: { kind: { status: "running" } } }, [{ id: "kind", status: "running" }], true);
const startzustand = kontext.extrahierenAktivitaet([spawnbeginn, spawnende], true);
assert.equal(startzustand.subagenten.length, 1);
assert.equal(startzustand.subAktiv, 1);
assert.equal(startzustand.nachrichten.length, 1);
assert.equal(startzustand.subagenten[0].auftrag, "Prüfe die Liste.");
const unbekanntesZiel = kollaboration(3, "wait", "item_1", { status: "failed", receiver_thread_ids: ["fehlt"], agents_states: { fehlt: { status: "not_found" } } }, [], true);
const fremdeAusgabe = { ...spawnende, codex_collaboration: false, payload: { ...spawnende.payload, call_id: "shell" } };
const aufgegebenerAufruf = { ...spawnbeginn, codex_collaboration: false };
assert.equal(kontext.extrahierenAktivitaet([unbekanntesZiel, fremdeAusgabe, aufgegebenerAufruf], false).subagenten.length, 0);
const ergebnisKind = kollaboration(4, "wait", "item_2", { agents_states: { kind: { status: "completed", message: "Fertig." } } }, [{ id: "kind", status: "completed" }], true);
const fertigGemeldet = kontext.extrahierenAktivitaet([spawnbeginn, spawnende, unbekanntesZiel, ergebnisKind], true);
assert.equal(fertigGemeldet.subAktiv, 0);
assert.equal(fertigGemeldet.subagenten[0].status, "fertig");
assert.equal(fertigGemeldet.subagenten[0].meldung, "Fertig.");
const zweiterLauf = kollaboration(1, "wait", "item_0", { agents_states: { kind: { status: "running" } } }, [{ id: "kind", status: "running" }], false, "b");
const mehrere = kontext.extrahierenAktivitaet([spawnende, zweiterLauf], true, new Set(["b"]));
assert.equal(mehrere.subagenten.length, 2);
assert.equal(mehrere.subAktiv, 1);
assert.equal(mehrere.subagenten[0].status, "zuletzt_aktiv");
assert.equal(kontext.boardEintraege('{"seq":5,"agent":"A","text":"eins"}\n{"seq":6,"agent":"B","text":"zwei"}').length, 2);
assert.equal(kontext.boardEintraege("#7 12:05:08 @A: @B hallo")[0].time, "12:05:08");
assert.equal(kontext.schwarmPost({ Recipient: "c2", Message: "Fertig" }, ts, "").ziele.join(), "c2");

document.createElement = element;
// Alle Aufrufe bleiben in Reihenfolge ansprechbar, auch bei gleichem Namen.
const wiederholungen = Array.from({ length: 21 }, (_, i) => {
  const z = ziel("ereignis", "Werkzeugschritt", "Aufruf " + i, falte);
  z.knoten.aufruf = { name: "Bash" };
  const auswahl = element();
  z.knoten.querySelector = selektor => selektor === "summary" ? auswahl :
    { textContent: selektor === '[data-f="ziel"]' ? z.text : "erledigt" };
  return z;
});
const mitWerkzeugen = { id: "aufrufe", tools: wiederholungen.map(z => z.knoten) };
kontext.aktualisiereWerkzeugliste(mitWerkzeugen, false);
const liste = $("d-akt-aufrufe");
assert.equal(liste.children.length, 21);
assert.equal($("d-akt-werkzeuge").textContent, "21 Werkzeuge");
assert.equal(liste.children[12].firstElementChild.firstElementChild.textContent, "Bash · Aufruf 12");
assert.equal($("d-akt-letztes").textContent, "Bash · Aufruf 20");
D.schrittZiele = wiederholungen;
$("haupt").scrollTo = () => {};
liste.children[12].firstElementChild.ausloesen("click");
assert.equal(D.schrittAuswahl, wiederholungen[12]);
assert.equal(document.activeElement, wiederholungen[12].knoten.querySelector("summary"));
kontext.aktualisiereWerkzeugliste({ id: "folge", tools: [] }, false);
assert.equal(liste.children.length, 0);
assert.equal($("d-akt-werkzeugliste").hidden, true);
assert.equal($("d-akt-letztes").hidden, true);
const wurzel = { run_id: "k", backend: "chain", title: "Plan", state: "running", last_event_at: ts };
const pruefen = { run_id: "p", title: "Änderungen prüfen", state: "waiting_input", last_event_at: "2026-10-15T12:06:00Z" };
const bauen = { run_id: "b", title: "Bauen", state: "succeeded", last_event_at: ts };
const kette = { id: "k", root: wurzel, letzter: wurzel, laeufe: [wurzel], schritte: [pruefen, bauen] };
const fertig = { id: "b", root: bauen, letzter: bauen, laeufe: [bauen] };
vm.runInContext("S.entries", kontext).push(kette, fertig);
const verw = vm.runInContext("V", kontext);
verw.meta.k = { title: "Überarbeitung", project: "werkbuch" };
verw.projekte.push({ id: "werkbuch", name: "Werkbuch" });
const karte = $("lauf-auftragskarte");
let offen = false;
let schliessen;
karte.matches = (s) => s === ":popover-open" && offen;
karte.showPopover = ({ source }) => { offen = true; karte.quelle = source; };
karte.hidePopover = () => { offen = false; karte.ausloesen("beforetoggle", { newState: "closed" }); };
kontext.window.clearTimeout = () => { schliessen = null; };
kontext.window.setTimeout = (fn) => { schliessen = fn; };
kontext.auftragskarteInstallieren();
const erster = element();
kontext.auftragskarteZeigen(erster, kette.id);
assert.equal(karte.quelle, erster);
assert.equal(erster.ariaExpanded, "true");
assert.equal($("auftragskarte-titel").textContent, "Überarbeitung");
assert.equal($("auftragskarte-projekt").textContent, "Werkbuch");
assert.equal($("auftragskarte-zeit").textContent, "Aktualisiert " + kontext.zeitKurz(pruefen.last_event_at));
assert.equal($("auftragskarte-summe").textContent, "1 Auftrag wartet auf Eingabe");
assert.equal($("auftragskarte-liste").children[0].textContent, "Änderungen prüfen · Wartet auf Eingabe");
$("auftragskarte-offen").open = true;
bauen.state = "running";
kontext.auftragskarteFuellen(kette);
assert.equal($("auftragskarte-summe").textContent, "2 offene Aufträge");
assert.equal($("auftragskarte-offen").open, true);
bauen.state = "succeeded";
delete bauen.last_event_at;
const zweiter = element();
kontext.auftragskarteZeigen(zweiter, fertig.id);
assert.equal(karte.quelle, zweiter);
assert.equal(erster.ariaExpanded, "false");
assert.equal($("auftragskarte-zeitzeile").hidden, true);
assert.equal($("auftragskarte-offen").hidden, true);
assert.equal($("auftragskarte-ende").hidden, false);
assert.equal($("auftragskarte-zustand").textContent, "Fertig");
karte.ausloesen("pointerleave");
schliessen();
assert.equal(offen, false);
assert.equal(zweiter.ariaExpanded, "false");

async function pruefeWarteschlange() {
  const ui = vm.runInContext("WARTESCHLANGE", kontext);
  const ul = $("folge-queue-liste");
  const knoepfe = (k) => k.children.flatMap((c) => (c.tagName === "button" ? [c] : []).concat(knoepfe(c)));
  ul.querySelectorAll = () => knoepfe(ul);
  ul.contains = (ziel) => knoepfe(ul).includes(ziel);
  document.createElement = (tagName) => Object.assign(element(), { tagName });
  kontext.aktualisiereFolge = () => {};
  kontext.tick = () => {};
  const fehler = [];
  kontext.toast = (text) => fehler.push(text);
  D.wurzel = "warteschlange";
  D.queued = [{ id: 1, prompt_preview: "Erster" }, { id: 2, prompt_preview: "Zweiter" }];
  kontext.aktualisiereWarteschlange();
  const knopf = (id, aktion) => knoepfe(ul).find((k) => k.dataset.eintrag === String(id) && k.dataset.aktion === aktion);
  assert.equal(knopf(1, "hoch").disabled, true);
  assert.equal(knopf(2, "runter").disabled, true);
  const ersteZeile = ul.children[0];
  kontext.aktualisiereWarteschlange();
  assert.equal(ul.children[0], ersteZeile);
  const anfragen = [];
  const original = "Auftrag vollständig\n" + "Details ".repeat(50);
  kontext.fetch = async (pfad, opts) => {
    const body = opts.body ? JSON.parse(opts.body) : null;
    anfragen.push({ pfad, body });
    return { ok: true, status: 200, json: async () => {
      if (pfad.endsWith("/move")) return { queued: [D.queued[1], D.queued[0]] };
      if (opts.method === "POST") return { queued: [{ id: 2, prompt_preview: body.prompt }, D.queued[1]] };
      return { prompt: original, revision: 3, redacted: false };
    } };
  };
  knopf(2, "hoch").focus();
  await kontext.verschiebeWarteschlangenEintrag(2, -1);
  assert.equal(D.queued[0].id, 2);
  assert.equal(anfragen[0].body.anchor_id, 1);
  assert.equal(anfragen[0].body.after, false);
  assert.equal(document.activeElement.dataset.eintrag, "2");
  assert.equal(document.activeElement.disabled, false);
  const dialog = $("dlg-queue-bearbeiten");
  dialog.showModal = () => { dialog.open = true; };
  dialog.close = () => { dialog.open = false; ui.editor = null; };
  $("folge-prompt").value = "Eigener Entwurf";
  await kontext.bearbeiteWarteschlangenEintrag(2);
  assert.equal($("queue-bearbeiten-prompt").value, original);
  $("queue-bearbeiten-prompt").value = "Überarbeiteter Auftrag";
  await kontext.speichereWarteschlangenEintrag({ preventDefault() {} });
  assert.equal(anfragen.at(-1).body.revision, 3);
  assert.equal(anfragen.at(-1).body.prompt, "Überarbeiteter Auftrag");
  assert.equal(dialog.open, false);
  assert.equal($("folge-prompt").value, "Eigener Entwurf");
  assert.equal(D.queued[0].prompt_preview, "Überarbeiteter Auftrag");
  await kontext.bearbeiteWarteschlangenEintrag(2);
  $("queue-bearbeiten-prompt").value = "Text bei Konflikt behalten";
  kontext.fetch = async () => ({ ok: false, status: 409, json: async () => ({ error: "Inzwischen bearbeitet" }) });
  await kontext.speichereWarteschlangenEintrag({ preventDefault() {} });
  assert.equal(dialog.open, true);
  assert.equal($("queue-bearbeiten-prompt").value, "Text bei Konflikt behalten");
  assert.equal($("queue-bearbeiten-fehler").textContent, "Inzwischen bearbeitet");
  assert.equal($("queue-bearbeiten-speichern").disabled, false);
  D.wurzel = "anderes-gespraech";
  kontext.fetch = async () => {
    D.wurzel = "neues-gespraech";
    D.queued = [{ id: 99, prompt_preview: "Anderer Auftrag" }];
    return { ok: true, status: 200, json: async () => ({ queued: [] }) };
  };
  await kontext.verschiebeWarteschlangenEintrag(1, -1);
  assert.equal(D.queued[0].id, 99);
  assert.equal(fehler.length, 0);
}
pruefeWarteschlange().catch((f) => { console.error(f); process.exitCode = 1; });
