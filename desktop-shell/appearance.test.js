"use strict";

// Exercise the native appearance boundary with disposable files and a synthetic DOM.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const test = require("node:test");
const main = fs.readFileSync(path.join(__dirname, "main.js"), "utf8");
const chrome = fs.readFileSync(path.join(__dirname, "chrome.js"), "utf8");
const preload = fs.readFileSync(path.join(__dirname, "preload-workspace.js"), "utf8");
const names = ["bg", "surface", "surface-2", "hover", "border", "border-strong", "text", "text-2", "text-3", "accent", "ok", "err", "err-hover"];
const payload = () => ({ theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "user-synthetic-dark",
  colors: Object.fromEntries(names.map((name, index) => [name, `#${index.toString(16).padStart(6, "0")}`])) });

function chromeProbe() {
  const root = { dataset: {} };
  const rules = [];
  const sheet = { href: "file:///synthetic/chrome.css", cssRules: rules, insertRule(selector, index) {
    assert.equal(selector, ":root[data-native-theme-colors][data-resolved-theme] {}");
    rules.splice(index, 0, { style: { setProperty(name, value) { this[name] = value; } } });
    return index;
  } };
  const apply = vm.runInNewContext(
    chrome.slice(chrome.indexOf("let nativeAppearanceRule"), chrome.indexOf("function renderTabs(")) + "\napplyAppearance;",
    { document: { documentElement: root, styleSheets: [sheet] }, window: { matchMedia: () => ({ matches: false }) } }
  );
  return { apply, root, rules };
}

function boundaryProbe() {
  let broadcasts = 0;
  const wc = { mainFrame: { url: "http://kalnor.localhost:8741/" }, isDestroyed: () => false };
  const context = vm.createContext({ URL, kalnorView: { webContents: wc }, kalnorOrigin: "http://kalnor.localhost:8741",
    kalnorConnected: true, loginMode: "", mainWindow: { isVisible: () => true, isMinimized: () => false },
    workspaceAppearance: null, broadcastState: () => broadcasts++ });
  vm.runInContext(main.slice(main.indexOf("function normalizeWorkspaceAppearance("), main.indexOf("function getInlineBrowserJsonPath()")) +
    main.slice(main.indexOf("function arbeitsflaecheDokument("), main.indexOf("/** Install request AND check handlers")), context);
  return { context, wc, event: { sender: wc, senderFrame: wc.mainFrame }, broadcasts: () => broadcasts };
}

test("desktop defaults to Lime, retains explicit optional/custom choices, and never creates a preference on read", (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-appearance-"));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const readPreference = vm.runInNewContext(
    main.slice(main.indexOf("function getAppearance()"), main.indexOf("/** Only this bounded color projection")) + "\ngetAppearance;",
    { fs, path, Buffer, getDataDir: () => directory }
  );
  const { apply, root } = chromeProbe();
  apply(readPreference());
  assert.equal(root.dataset.resolvedTheme, "dark");
  assert.equal(root.dataset.paletteDark, "kalnor-lime-dark");
  assert.equal(fs.existsSync(path.join(directory, "appearance.json")), false);
  for (const [theme, palette, expectedMode] of [["light", "github-light", "light"], ["system", "slate", "light"],
    ["dark", "dracula", "dark"], ["dark", "catppuccin-mocha", "dark"], ["dark", "user-synthetic-dark", "dark"]]) {
    fs.writeFileSync(path.join(directory, "appearance.json"), JSON.stringify({ theme,
      palette_light: theme === "light" ? palette : "kalnor-lime-light",
      palette_dark: theme === "light" ? "kalnor-lime-dark" : palette }));
    apply(readPreference());
    assert.equal(root.dataset.resolvedTheme, expectedMode);
    if (theme === "dark") assert.equal(root.dataset.paletteDark, palette);
  }
  for (const invalid of ["{invalid", JSON.stringify({ theme: "dark", palette_light: "a".repeat(49), palette_dark: "slate" }), " ".repeat(4097)]) {
    fs.writeFileSync(path.join(directory, "appearance.json"), invalid);
    apply(readPreference());
    assert.equal(root.dataset.paletteDark, "kalnor-lime-dark");
  }
});

test("local preference reads enforce byte boundaries and reject symlinks before or during opening", (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-appearance-io-"));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const file = path.join(directory, "appearance.json");
  const target = path.join(directory, "synthetic-target.json");
  const choice = JSON.stringify({ theme: "light", palette_light: "user-local-light", palette_dark: "slate" });
  const source = main.slice(main.indexOf("function getAppearance()"), main.indexOf("/** Only this bounded color projection")) + "\ngetAppearance;";
  const read = (fileSystem = fs) => vm.runInNewContext(source, { fs: fileSystem, path, Buffer, getDataDir: () => directory })();
  fs.writeFileSync(file, choice.padEnd(4096, " "));
  assert.equal(read().palette_light, "user-local-light");
  fs.appendFileSync(file, " ");
  assert.equal(read().palette_light, "kalnor-lime-light");
  fs.writeFileSync(target, choice);
  fs.unlinkSync(file);
  if (process.platform !== "win32") {
    fs.symlinkSync(target, file);
    assert.equal(read().palette_light, "kalnor-lime-light");
    fs.unlinkSync(file);
    fs.writeFileSync(file, choice);
    let opened = false;
    const raced = { ...fs, lstatSync(name) {
      const metadata = fs.lstatSync(name);
      if (name === file && !opened) {
        opened = true;
        fs.unlinkSync(file); fs.symlinkSync(target, file);
      }
      return metadata;
    } };
    assert.equal(read(raced).palette_light, "kalnor-lime-light");
    assert.equal(fs.readFileSync(target, "utf8"), choice);
  }
  let requested = 0;
  const growing = { ...fs, lstatSync: () => ({ isFile: () => true, size: 20 }),
    openSync: () => 99, fstatSync: () => ({ isFile: () => true, size: 20 }),
    readSync: (_fd, bytes, offset, length) => { requested += length; bytes.fill(32, offset, offset + length); return length; },
    closeSync: () => {} };
  assert.equal(read(growing).palette_light, "kalnor-lime-light");
  assert.equal(requested, 4097, "a growing file is never read beyond the bounded buffer");
});

test("workspace projection is bounded data and rejects CSS/URL/unknown-key payloads without changing state", () => {
  const { context } = boundaryProbe();
  assert.ok(context.normalizeWorkspaceAppearance(payload()));
  for (const mutate of [
    value => { value.colors.bg = "url(https://example.invalid/leak)"; },
    value => { value.colors.bg = "#000000;}body{display:none}"; },
    value => { value.colors["font-family"] = "test"; },
    value => { delete value.colors.text; },
    value => { value.colors.text = "#fff"; },
    value => { value.colors.text = "#FFFFFF"; },
    value => { value.palette_dark = "x".repeat(49); },
    value => { value.palette_dark = "x\"]{}"; },
    value => { value.theme = "system"; },
    value => { value.additional = "ignored?"; },
    value => { value.colors = []; }
  ]) {
    const value = payload(); mutate(value);
    assert.equal(context.normalizeWorkspaceAppearance(value), null);
  }
  assert.equal(context.workspaceAppearance, null);
  const edge = payload(); edge.palette_dark = "a".repeat(48);
  assert.ok(context.normalizeWorkspaceAppearance(edge));
});

test("only the visible authenticated workspace main frame can update chrome, and browser/subframe/origin attempts have no effect", () => {
  const { context, wc, event, broadcasts } = boundaryProbe();
  context.receiveWorkspaceAppearance({ sender: {}, senderFrame: wc.mainFrame }, payload());
  context.receiveWorkspaceAppearance({ sender: wc, senderFrame: { url: wc.mainFrame.url } }, payload());
  assert.equal(broadcasts(), 0);
  wc.mainFrame.url = "https://example.invalid/";
  context.receiveWorkspaceAppearance(event, payload());
  assert.equal(broadcasts(), 0);
  wc.mainFrame.url = "http://kalnor.localhost:8741/";
  context.mainWindow.isVisible = () => false;
  context.receiveWorkspaceAppearance(event, payload());
  assert.equal(broadcasts(), 0);
  context.mainWindow.isVisible = () => true;
  context.receiveWorkspaceAppearance(event, payload());
  assert.equal(broadcasts(), 1);
  assert.equal(context.workspaceAppearance.palette_dark, "user-synthetic-dark");
  context.receiveWorkspaceAppearance(event, payload());
  assert.equal(broadcasts(), 1, "identical updates do not cause broadcast loops");
  const invalid = payload(); invalid.colors.bg = "transparent";
  context.receiveWorkspaceAppearance(event, invalid);
  assert.equal(broadcasts(), 1);
  assert.equal(context.workspaceAppearance.colors.bg, payload().colors.bg);
});

test("chrome uses only a fixed rule in the existing self stylesheet and clears the override on fallback", () => {
  const { apply, root, rules } = chromeProbe();
  const value = payload(); apply(value);
  assert.equal(root.dataset.nativeThemeColors, "1");
  assert.equal(rules.length, 1);
  for (const name of names) assert.equal(rules[0].style["--" + name], value.colors[name]);
  apply({ ...value, colors: { ...value.colors, bg: "url(https://example.invalid)" } });
  assert.equal(root.dataset.nativeThemeColors, undefined);
  assert.equal(rules[0].style["--bg"], value.colors.bg);
  apply({ theme: "light", palette_light: "github-light", palette_dark: "slate" });
  assert.equal(root.dataset.resolvedTheme, "light");
  assert.equal(root.dataset.nativeThemeColors, undefined);
  assert.equal(rules.length, 1);
});

test("preload projects opaque computed colors and sends after styles/attributes update without unbounded loops", () => {
  const windowEvents = new Map(), documentEvents = new Map(), ipcEvents = new Map(), sent = [], frames = [];
  let observerCallback = null;
  const root = { dataset: { resolvedTheme: "dark", paletteDark: "user-synthetic-dark", paletteLight: "kalnor-lime-light" } };
  const context = vm.createContext({
    require: () => ({ ipcRenderer: { send: (...args) => sent.push(args), on: (name, handler) => ipcEvents.set(name, handler) } }),
    window: { addEventListener: (name, handler) => windowEvents.set(name, handler), requestAnimationFrame: callback => frames.push(callback),
      getComputedStyle: () => ({ getPropertyValue: () => " rgb(12, 34, 56) " }) },
    document: { documentElement: root, hidden: false, addEventListener: (name, handler) => documentEvents.set(name, handler) },
    MutationObserver: class { constructor(callback) { observerCallback = callback; } observe(node, options) {
      assert.equal(node, root); assert.deepEqual(Array.from(options.attributeFilter), ["data-theme", "data-resolved-theme", "data-palette-light", "data-palette-dark"]);
    } }
  });
  vm.runInContext(preload.slice(0, preload.indexOf('window.addEventListener("DOMContentLoaded", async')), context);
  for (const value of ["transparent", "rgba(1,2,3,0.5)", "url(x)", "rgb(256,0,0)", "#123"]) assert.equal(context.appearanceColor(value), null);
  assert.equal(context.appearanceColor("#A6E22E"), "#a6e22e");
  assert.equal(context.appearanceColor("rgb(0 128 255)"), "#0080ff");
  windowEvents.get("DOMContentLoaded")();
  assert.ok(observerCallback);
  observerCallback(); windowEvents.get("kalnor:appearance-changed")();
  assert.equal(frames.length, 1, "attribute bursts are coalesced");
  frames.shift()();
  assert.equal(sent.length, 1);
  assert.equal(sent[0][0], "workspace:appearance-changed");
  assert.equal(sent[0][1].colors.bg, "#0c2238");
  documentEvents.get("load")({ target: { id: "theme-pack-styles" } });
  frames.shift()();
  assert.equal(sent.length, 2);
  ipcEvents.get("workspace:appearance-request")(); frames.shift()();
  assert.equal(sent.length, 3);
});


test("real Electron applies workspace colors under the unchanged CSP without inline styles", {
  skip: !process.env.ELECTRON_BIN, timeout: 10000
}, async (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-native-colors-"));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const fixture = path.join(directory, "main.js");
  const state = { kalnorConnected: true, loginMode: "", tabs: [], browserOpen: false, appearance: payload() };
  fs.writeFileSync(fixture, `"use strict";
const { app, BrowserWindow, ipcMain } = require("electron");
const state = ${JSON.stringify(state)};
ipcMain.handle("shell:get-state", () => state);
app.whenReady().then(async () => {
  const win = new BrowserWindow({ show: false, webPreferences: {
    preload: ${JSON.stringify(path.join(__dirname, "preload-chrome.js"))},
    contextIsolation: true, nodeIntegration: false, sandbox: true
  }});
  await win.loadFile(${JSON.stringify(path.join(__dirname, "chrome.html"))});
  await new Promise(resolve => setTimeout(resolve, 25));
  const read = () => win.webContents.executeJavaScript("JSON.stringify({color:getComputedStyle(document.documentElement).getPropertyValue('--bg').trim(),inline:document.querySelectorAll('style,[style]').length,override:document.documentElement.dataset.nativeThemeColors})");
  const valid = JSON.parse(await read());
  state.appearance.colors.bg = "url(https://example.invalid/leak)";
  win.webContents.send("shell:state", state);
  await new Promise(resolve => setTimeout(resolve, 25));
  const invalid = JSON.parse(await read());
  process.stdout.write("APPEARANCE_RESULT:" + JSON.stringify({valid,invalid}) + "\\n");
  win.destroy(); app.quit();
}).catch(error => { console.error(error.message); app.exit(1); });
`);
  new vm.Script(fs.readFileSync(fixture, "utf8"));
  const child = spawn(process.env.ELECTRON_BIN, ["--ozone-platform=x11", "--disable-gpu", "--disable-background-networking", fixture], {
    cwd: directory, env: { PATH: process.env.PATH, DISPLAY: process.env.DISPLAY, XAUTHORITY: process.env.XAUTHORITY,
      HOME: directory, XDG_CONFIG_HOME: directory, XDG_CACHE_HOME: directory }
  });
  t.after(() => { if (child.exitCode === null) child.kill(); });
  let output = "", errors = "";
  child.stdout.on("data", bytes => { output += bytes; });
  child.stderr.on("data", bytes => { errors += bytes; });
  const [code] = await once(child, "exit");
  assert.equal(code, 0, errors);
  const resultLine = output.split("\n").find(line => line.startsWith("APPEARANCE_RESULT:"));
  assert.ok(resultLine, errors);
  const result = JSON.parse(resultLine.slice("APPEARANCE_RESULT:".length));
  assert.equal(result.valid.color, payload().colors.bg);
  assert.equal(result.valid.inline, 0);
  assert.equal(result.valid.override, "1");
  assert.equal(result.invalid.inline, 0);
  assert.equal(result.invalid.override, undefined);
  assert.notEqual(result.invalid.color, payload().colors.bg);
});
