// Run directly with Node; synthetic DOM and package data, no user profile or network.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const source = await readFile(new URL("../../src/web/app/themes.js", import.meta.url), "utf8");
const { setupThemePackages, readThemePackage, themeCatalogValid, THEME_PACKAGE_MAX_BYTES } =
  await import("data:text/javascript;base64," + Buffer.from(source).toString("base64"));
const roles = ["background", "surface", "surface_alt", "hover", "border", "border_strong", "text", "text_muted", "text_subtle", "accent", "accent_hover", "accent_text", "selection", "selection_text", "selection_border", "info", "info_surface", "info_text", "success", "error", "error_surface", "warning", "warning_surface", "diff_add", "diff_add_surface", "diff_remove", "diff_remove_surface"];
const pack = (id = "kalnor-lime-dark", name = "Kalnor Lime Dunkel", mode = "dark") => ({
  version: 1, id, name, mode, colors: Object.fromEntries(roles.map(role => [role, "#123456"]))
});
const REVISION = "a".repeat(64);
const revised = value => ({ ...value, revision: value.revision || REVISION });
const clone = value => JSON.parse(JSON.stringify(value));
const file = (text, name = "theme.json", size = Buffer.byteLength(text)) => ({ name, size, text: async () => text });

class Node {
  constructor(tag, document) {
    this.tagName = tag;
    this.document = document;
    this.children = [];
    this.attributes = {};
    this.handlers = new Map();
    this.disabled = false;
    this.value = "";
    this.className = "";
    this.open = false;
  }
  set id(value) { this.attributes.id = value; this.document.ids.set(value, this); }
  get id() { return this.attributes.id || ""; }
  set textContent(value) { this.text = String(value); this.replaceChildren(); }
  get textContent() { return this.text || this.children.map(node => node.textContent).join(""); }
  get innerHTML() { throw new Error("HTML parsing is forbidden"); }
  set innerHTML(_) { throw new Error("HTML parsing is forbidden"); }
  appendChild(node) { node.parent = this; this.children.push(node); return node; }
  append(...nodes) { nodes.forEach(node => this.appendChild(node)); }
  replaceChildren(...nodes) { this.children.forEach(node => { node.parent = null; }); this.children = []; this.append(...nodes); }
  setAttribute(name, value) { if (name === "id") this.id = value; else this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name] ?? null; }
  addEventListener(type, handler) { const list = this.handlers.get(type) || []; list.push(handler); this.handlers.set(type, list); }
  async fire(type) { if (!this.disabled) for (const handler of this.handlers.get(type) || []) await handler({ target: this, preventDefault() {} }); }
  showModal() { this.open = true; }
  close() { this.open = false; for (const handler of this.handlers.get("close") || []) handler(); }
  click() { return this.fire("click"); }
  remove() { if (this.parent) this.parent.children = this.parent.children.filter(node => node !== this); }
  querySelectorAll(selector) {
    const nodes = this.children.flatMap(node => [node, ...node.querySelectorAll(selector)]);
    return nodes.filter(node => selector === node.tagName.toLowerCase());
  }
  cloneNode(deep) {
    const copy = new Node(this.tagName, this.document);
    copy.attributes = { ...this.attributes }; copy.text = this.text; copy.value = this.value; copy.className = this.className;
    if (deep) copy.append(...this.children.map(node => node.cloneNode(true)));
    return copy;
  }
}
function environment() {
  const document = { ids: new Map(), created: [], getElementById(id) { return this.ids.get(id) || null; } };
  document.createElement = tag => { const node = new Node(tag, document); document.created.push(node); return node; };
  document.createElementNS = (_, tag) => document.createElement(tag);
  document.head = document.createElement("head"); document.body = document.createElement("body");
  const host = document.createElement("section"); host.id = "theme-packages"; document.body.appendChild(host);
  for (const [mode, old] of [["light", "werkbuch"], ["dark", "slate"]]) {
    for (const prefix of ["ein", "am"]) {
      const select = document.createElement("select"); select.id = prefix + "-palette-" + mode;
      const option = document.createElement("option"); option.value = old; option.textContent = old;
      select.appendChild(option); host.appendChild(select);
    }
  }
  // In production the controls are outside the management section.
  for (const select of [...host.children]) { document.body.appendChild(select); }
  host.children = [];
  for (const id of ["i-plus", "s-ok"]) {
    const symbol = document.createElementNS("svg", "symbol"); symbol.id = id; document.body.appendChild(symbol);
  }
  const media = { matches: false, addEventListener(_, handler) { this.handler = handler; } };
  globalThis.document = document; globalThis.window = { matchMedia: () => media };
  return { document, host, media };
}
function catalog(themes = [pack("kalnor-lime-light", "Lime Hell", "light"), pack()]) {
  return { themes: themes.map(revised), builtin_ids: ["kalnor-lime-light", "kalnor-lime-dark"], icons: { "i-plus": ["M4 12H20M12 4V20"], "s-ok": ["M4 12L9 17L20 6"] } };
}
function descendants(root, predicate) { return root.children.flatMap(node => [...(predicate(node) ? [node] : []), ...descendants(node, predicate)]); }
function byText(root, label) { return descendants(root, node => node.tagName === "button" && node.textContent === label); }

// Tests share only globals for the synthetic DOM; node:test runs this file's tests sequentially.
test("bounded JSON parser rejects active formats, invalid data and UTF-8 bytes over the limit", async () => {
  await assert.rejects(readThemePackage(file("{}", "theme.css")), /\.json/);
  await assert.rejects(readThemePackage(file("[]")), /JSON-Objekt/);
  await assert.rejects(readThemePackage(file("bad")), /gültiges JSON/);
  for (const size of [THEME_PACKAGE_MAX_BYTES - 1, THEME_PACKAGE_MAX_BYTES]) {
    assert.deepEqual(await readThemePackage(file("{}", "theme.JSON", size)), {});
  }
  await assert.rejects(readThemePackage(file("{}", "theme.json", THEME_PACKAGE_MAX_BYTES + 1)), /64 KiB/);
  await assert.rejects(readThemePackage(file('"' + "ä".repeat(THEME_PACKAGE_MAX_BYTES / 2) + '"', "theme.json", 1)), /64 KiB/);
});

test("catalog accepts literal names but rejects script paths, malformed colors, extra roles and duplicate IDs", () => {
  assert.equal(themeCatalogValid(catalog([pack("user-one", "<img src=x onerror=alert(1)>" )])), true);
  for (const change of [
    value => { value.themes[0].icons = { "i-plus": ['M0 0<script>'] }; },
    value => { value.themes[0].colors.background = "url(https://attacker/)"; },
    value => { value.themes[0].colors.extra = "#ffffff"; },
    value => { delete value.themes[0].colors.text; },
    value => { value.themes[0].name = "ä".repeat(41); },
    value => { value.themes[0].name = "line\nbreak"; },
    value => { delete value.themes[0].id; },
    value => { value.themes[0].version = 2; },
    value => { delete value.themes[0].revision; },
    value => { value.themes[0].revision = "A".repeat(64); },
    value => { value.themes[0].revision = "a".repeat(63); },
    value => { value.themes.push(clone(value.themes[0])); }
  ]) {
    const value = catalog(); change(value); assert.equal(themeCatalogValid(value), false);
  }
});

test("manager renders names as text, retains legacy choices, and uses only same-origin CSS and safe icon paths", async () => {
  const { document, host, media } = environment();
  const custom = pack("user-one", "<img src=x onerror=alert(1)>");
  custom.icons = { "i-plus": ["M1 1L23 23"] };
  let preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: custom.id };
  const manager = await setupThemePackages({ api: async () => catalog([pack("kalnor-lime-light", "Lime Hell", "light"), pack(), custom]), post: async () => {}, notify: () => {}, registerThemes: () => {}, onChanged: () => {}, getPreference: () => preference });
  assert.equal(document.created.some(node => node.tagName === "img" || node.tagName === "script" || Object.hasOwn(node.attributes, "style")), false);
  assert.ok(host.textContent.includes(custom.name));
  assert.equal(document.getElementById("ein-palette-dark").value, custom.id);
  assert.ok(document.getElementById("ein-palette-dark").querySelectorAll("option").some(node => node.value === "slate"));
  assert.equal(document.getElementById("i-plus").children[0].getAttribute("d"), "M1 1L23 23");
  assert.equal(document.getElementById("s-ok").children[0].getAttribute("d"), "M4 12L9 17L20 6");
  assert.equal(document.getElementById("theme-pack-styles").getAttribute("href"), "/api/settings/themes/style.css?light=kalnor-lime-light&dark=user-one");
  preference = { ...preference, theme: "system" };
  manager.refresh(preference);
  assert.equal(document.getElementById("i-plus").children[0].getAttribute("d"), "M4 12H20M12 4V20");
  media.matches = true; media.handler();
  assert.equal(document.getElementById("i-plus").children[0].getAttribute("d"), "M1 1L23 23");
});

test("superseded catalog responses cannot roll back newer preferences or options", async () => {
  const { document } = environment();
  let preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  const pending = [];
  let loading = false;
  const manager = await setupThemePackages({ api: async () => loading ? new Promise(resolve => pending.push(resolve)) : catalog(), post: async () => {}, notify: () => {}, registerThemes: () => {}, onChanged: () => {}, getPreference: () => preference });
  loading = true;
  const older = manager.reload(); const newer = manager.reload();
  preference = { ...preference, palette_dark: "user-new" };
  manager.refresh(preference);
  pending[1](catalog([pack(), pack("user-new", "Newest")])); await newer;
  pending[0](catalog([pack(), pack("user-old", "Stale")])); await older;
  const select = document.getElementById("ein-palette-dark");
  assert.equal(select.value, "user-new");
  assert.equal(select.querySelectorAll("option").some(node => node.value === "user-old"), false);
});

test("failed import or removal preserves rows and selection; repeated clicks perform one write", async () => {
  const { document, host } = environment();
  const values = catalog([pack(), pack("user-other", "Other")]);
  const preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  const messages = []; const writes = []; let rejectWrite;
  const manager = await setupThemePackages({ api: async () => clone(values), post: (...args) => { writes.push(args); return new Promise((_, reject) => { rejectWrite = reject; }); }, notify: message => messages.push(message), registerThemes: () => {}, onChanged: () => assert.fail("Failed writes must not change preference"), getPreference: () => preference });
  assert.equal(byText(host, "Ausblenden")[0].disabled, true);
  const remove = byText(host, "Paket löschen")[0]; assert.equal(remove.disabled, false);
  await remove.click(); assert.equal(writes.length, 0);
  const confirm = document.getElementById("theme-package-delete-confirm");
  const removed = confirm.click(); await confirm.click();
  assert.equal(writes.length, 1);
  assert.deepEqual(writes[0][1], { id: "user-other", revision: REVISION });
  rejectWrite(new Error("synthetic failure")); await removed;
  assert.ok(host.textContent.includes("Other"));
  assert.equal(document.getElementById("ein-palette-dark").value, preference.palette_dark);
  const input = document.getElementById("theme-package-file"); input.files = [file("<script>")];
  await byText(host, "Importieren")[0].click();
  assert.equal(writes.length, 1);
  assert.ok(messages.some(message => /gültiges JSON/.test(message)));
  manager.refresh(preference);
});

test("successful import and removal reload the catalog without silently selecting the new package", async () => {
  const { document, host } = environment();
  const values = catalog(); const changed = [];
  const preference = { theme: "light", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  const custom = pack("user-new", "New");
  await setupThemePackages({ api: async () => clone(values), post: async (route, payload) => {
    if (route.endsWith("/import")) values.themes.push(revised(payload));
    if (route.endsWith("/remove")) values.themes = values.themes.filter(pack => pack.id !== payload.id);
  }, notify: () => {}, registerThemes: () => {}, onChanged: () => { changed.push(true); }, getPreference: () => preference });
  document.getElementById("theme-package-file").files = [file(JSON.stringify(custom))];
  await byText(host, "Importieren")[0].click();
  assert.equal(document.getElementById("ein-palette-dark").value, "kalnor-lime-dark");
  assert.ok(host.textContent.includes("New")); assert.equal(changed.length, 1);
  const row = descendants(host, node => node.className === "ein-zeile" && node.textContent.includes("New"))[0];
  await byText(row, "Paket löschen")[0].click();
  assert.ok(host.textContent.includes("New"));
  await document.getElementById("theme-package-delete-confirm").click();
  assert.equal(host.textContent.includes("New"), false); assert.equal(changed.length, 2);
});

test("import namespace is explicit and uncertain server failures refresh committed state", async () => {
  const { document, host } = environment();
  const values = catalog(); const errors = []; let writes = 0;
  const preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  await setupThemePackages({ api: async () => clone(values), post: async (_route, payload) => {
    writes++; values.themes.push(revised(payload)); throw new Error("synthetic response failure after commit");
  }, notify: message => errors.push(message), registerThemes: () => {}, onChanged: () => assert.fail("An uncertain write must not select the new package"), getPreference: () => preference });
  const input = document.getElementById("theme-package-file");
  input.files = [file(JSON.stringify(pack("kalnor-new", "Wrong namespace")))];
  await byText(host, "Importieren")[0].click();
  assert.equal(writes, 0); assert.ok(errors.some(message => message.includes("user-")));
  input.files = [file(JSON.stringify(pack("user-new", "Committed despite response error")))];
  await byText(host, "Importieren")[0].click();
  assert.equal(writes, 1);
  assert.ok(host.textContent.includes("Committed despite response error"));
  assert.equal(document.getElementById("ein-palette-dark").value, preference.palette_dark);
  assert.ok(errors.some(message => message.includes("after commit")));
});

test("catalog name and ID boundaries use UTF-8 bytes and bounded ASCII identifiers", () => {
  for (const name of ["a".repeat(79), "a".repeat(80), "ä".repeat(40)]) {
    assert.equal(themeCatalogValid(catalog([pack("user-name", name)])), true);
  }
  assert.equal(themeCatalogValid(catalog([pack("user-name", "a".repeat(81))])), false);
  assert.equal(themeCatalogValid(catalog([pack("u".repeat(48))])), true);
  assert.equal(themeCatalogValid(catalog([pack("u".repeat(49))])), false);
  assert.equal(themeCatalogValid(catalog([pack("../escape")])), false);
  assert.equal(themeCatalogValid(catalog([pack("user-ä")])), false);
});

test("custom package deletion requires explicit confirmation, cancel and selection changes preserve it", async () => {
  const { document, host } = environment();
  const custom = pack("user-dialog", "<img src=x onerror=alert(1)>");
  const values = catalog([pack(), custom]); const writes = []; const messages = [];
  let preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  const manager = await setupThemePackages({ api: async () => clone(values), post: async (...args) => { writes.push(args); }, notify: message => messages.push(message), registerThemes: () => {}, onChanged: () => {}, getPreference: () => preference });
  await byText(host, "Paket löschen")[0].click();
  const dialog = document.getElementById("theme-package-delete-dialog");
  assert.equal(dialog.open, true); assert.equal(writes.length, 0);
  assert.ok(dialog.textContent.includes(custom.name));
  assert.ok(dialog.textContent.includes("ursprüngliche JSON-Datei bleibt erhalten"));
  assert.equal(document.created.some(node => node.tagName === "img" || node.tagName === "script"), false);
  document.getElementById("theme-package-file").files = [file(JSON.stringify(pack("user-import")))];
  await byText(host, "Importieren")[0].click(); assert.equal(writes.length, 0);
  await byText(dialog, "Abbrechen")[0].click();
  assert.equal(dialog.open, false); assert.equal(writes.length, 0); assert.ok(host.textContent.includes(custom.name));
  await byText(host, "Paket löschen")[0].click(); await dialog.fire("cancel");
  assert.equal(dialog.open, false); assert.equal(writes.length, 0);
  await byText(host, "Paket löschen")[0].click();
  preference = { ...preference, palette_dark: custom.id }; manager.refresh(preference);
  await document.getElementById("theme-package-delete-confirm").click();
  assert.equal(writes.length, 0); assert.equal(dialog.open, false);
  assert.ok(messages.some(message => message.includes("zuerst ein anderes Theme")));
});

test("builtin hiding is explicitly reversible, while missing dialog support safely refuses custom deletion", async () => {
  const { document, host } = environment();
  const builtin = pack("kalnor-forest-dark", "Wald Dunkel"); const custom = pack("user-file", "Custom");
  const values = catalog([pack(), builtin, custom]); values.builtin_ids.push(builtin.id);
  const messages = []; const writes = [];
  const preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  await setupThemePackages({ api: async () => clone(values), post: async (route, payload) => {
    writes.push([route, payload]);
    if (route.endsWith("/remove")) values.themes = values.themes.filter(pack => pack.id !== payload.id);
    if (route.endsWith("/restore")) values.themes.push(revised(builtin));
  }, notify: message => messages.push(message), registerThemes: () => {}, onChanged: () => {}, getPreference: () => preference });
  const builtinRow = descendants(host, node => node.className === "ein-zeile" && node.textContent.includes("Wald Dunkel"))[0];
  await byText(builtinRow, "Ausblenden")[0].click();
  assert.equal(document.getElementById("theme-package-delete-dialog").open, false);
  assert.equal(host.textContent.includes("Wald Dunkel"), false);
  assert.ok(messages.includes("Theme ausgeblendet."));
  await byText(host, "Mitgelieferte Themes wieder einblenden")[0].click();
  assert.ok(host.textContent.includes("Wald Dunkel"));
  const before = writes.length;
  document.getElementById("theme-package-delete-dialog").showModal = undefined;
  await byText(host, "Paket löschen")[0].click();
  assert.equal(writes.length, before); assert.ok(host.textContent.includes("Custom"));
  assert.ok(messages.some(message => message.includes("nicht gelöscht")));
});

test("deletion confirms the exact displayed revision, so another tab's reimport is preserved", async () => {
  const { document, host } = environment();
  const old = pack("user-race", "Old installed copy");
  const values = catalog([pack(), old]); const writes = []; const messages = [];
  const preference = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  const manager = await setupThemePackages({ api: async () => clone(values), post: async (_route, payload) => {
    writes.push(payload);
    const installed = values.themes.find(value => value.id === payload.id);
    if (!installed || installed.revision !== payload.revision) throw new Error("Paket wurde zwischenzeitlich geändert (409).");
    values.themes = values.themes.filter(value => value.id !== payload.id);
  }, notify: message => messages.push(message), registerThemes: () => {}, onChanged: () => {}, getPreference: () => preference });
  await byText(host, "Paket löschen")[0].click();
  const dialog = document.getElementById("theme-package-delete-dialog");
  assert.ok(dialog.textContent.includes("Old installed copy"));
  values.themes = [revised(pack()), { ...pack("user-race", "New installed copy"), revision: "b".repeat(64) }];
  // Even a background catalog refresh must not silently update what the open dialog confirms.
  await manager.reload();
  assert.ok(dialog.textContent.includes("Old installed copy"));
  await document.getElementById("theme-package-delete-confirm").click();
  assert.deepEqual(writes, [{ id: "user-race", revision: REVISION }]);
  assert.equal(values.themes.find(value => value.id === "user-race").name, "New installed copy");
  assert.ok(host.textContent.includes("New installed copy"));
  assert.ok(messages.some(message => message.includes("409")));
  assert.equal(messages.includes("Installiertes Theme-Paket gelöscht."), false);
  await byText(host, "Paket löschen")[0].click();
  assert.ok(dialog.textContent.includes("New installed copy"));
  await document.getElementById("theme-package-delete-confirm").click();
  assert.deepEqual(writes[1], { id: "user-race", revision: "b".repeat(64) });
  assert.equal(values.themes.some(value => value.id === "user-race"), false);
  assert.ok(messages.includes("Installiertes Theme-Paket gelöscht."));
});
