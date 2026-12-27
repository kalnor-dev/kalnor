"use strict";

const crypto = require("node:crypto");
const { execFile, spawn } = require("node:child_process");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { app, BaseWindow, dialog, ipcMain, Menu, session, shell, Tray, WebContentsView } = require("electron");

const { pathToFileURL } = require("node:url");
const { net } = require("electron");
const { parseLoginUrl, redeemLogin, openWorkspaceRoot } = require("./verbindung");
const { installTray } = require("./tray");
const { detectLang, normalizeLang, t } = require("./i18n");

const TOP_BAR_HEIGHT = 44;
const NAV_BAR_HEIGHT = 38;
const SPLIT_WIDTH = 6;
const DEFAULT_SPLIT_RATIO = 0.48;

let mainWindow = null;
let chromeView = null;
let kalnorView = null;
let desktopTray = null;
let loginQueue = Promise.resolve();
let loginMode = "";
let loginHint = "";
let submitting = false;
let usingTunnel = false;
let controlServer = null;
let controlPort = 0;
let controlToken = "";
let kalnorOrigin = "";
let previewPort = 8742;

let browserOpen = false;
let splitRatio = DEFAULT_SPLIT_RATIO;
let kalnorConnected = false;
let workspaceAppearance = null;
let diktatKlick = null;
let currentLang = detectLang(process.env);
let statusKey = "status.starting";
let statusParams = null;
let loginHintKey = "";
let downloadCount = 0;
let agentActive = false;
let agentLabel = "";

function tr(key, params) {
  return key ? t(currentLang, key, params) : "";
}

function setStatus(key, params = null) {
  statusKey = key;
  statusParams = params;
}
let agentRunId = "";
let agentCssKey = null;
let agentCssTabId = null;

const DEFAULT_BG_COLOR = "#0f131a";
const viewLayoutCache = new WeakMap();
let lastBroadcastLeftWidth = null;
let resizeTimer = null;
let lastResizeAt = 0;

function applyViewVisible(view, visible) {
  if (!view || view.webContents?.isDestroyed()) return;
  const cached = viewLayoutCache.get(view) || { visible: null, bounds: null };
  if (cached.visible === visible) return;
  cached.visible = visible;
  viewLayoutCache.set(view, cached);
  view.setVisible(visible);
}

function applyViewBounds(view, bounds) {
  if (!view || view.webContents?.isDestroyed()) return;
  const next = {
    x: Math.max(0, Math.round(bounds.x)),
    y: Math.max(0, Math.round(bounds.y)),
    width: Math.max(0, Math.round(bounds.width)),
    height: Math.max(0, Math.round(bounds.height))
  };
  const cached = viewLayoutCache.get(view) || { visible: null, bounds: null };
  const prev = cached.bounds;
  if (prev && prev.x === next.x && prev.y === next.y && prev.width === next.width && prev.height === next.height) {
    return;
  }
  cached.bounds = next;
  viewLayoutCache.set(view, cached);
  view.setBounds(next);
}

function applyViewBackground(color) {
  const bg = typeof color === "string" && /^#[0-9a-f]{6}$/i.test(color) ? color : DEFAULT_BG_COLOR;
  if (kalnorView && !kalnorView.webContents.isDestroyed() && typeof kalnorView.setBackgroundColor === "function") {
    kalnorView.setBackgroundColor(bg);
  }
  if (chromeView && !chromeView.webContents.isDestroyed() && typeof chromeView.setBackgroundColor === "function") {
    chromeView.setBackgroundColor(bg);
  }
}

let nextTabId = 1;
let activeTabId = null;
const browserTabs = [];

function getDataDir() {
  if (process.env.KALNOR_DATA && process.env.KALNOR_DATA.trim()) {
    return path.resolve(process.env.KALNOR_DATA.trim());
  }
  return path.join(os.homedir(), ".local", "state", "kalnor");
}

function getWebDir() {
  return path.join(getDataDir(), "web");
}

function getDownloadsDir() {
  return path.join(getDataDir(), "browser-downloads");
}

/** Read bounded identifiers from one opened regular file, without publishing defaults.
 * Unix opens reject final symlinks and never block on a substituted FIFO. Windows
 * retains the lstat/fstat and byte bounds; this is not a full reparse-point guarantee.
 */
function getAppearance() {
  const fallback = { theme: "dark", palette_light: "kalnor-lime-light", palette_dark: "kalnor-lime-dark" };
  let descriptor;
  try {
    const file = path.join(getDataDir(), "appearance.json");
    const metadata = fs.lstatSync(file);
    if (!metadata.isFile() || metadata.size > 4096) return fallback;
    descriptor = fs.openSync(file, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0) | (fs.constants.O_NONBLOCK || 0));
    const opened = fs.fstatSync(descriptor);
    if (!opened.isFile() || opened.size > 4096) return fallback;
    const bytes = Buffer.alloc(4097);
    let length = 0;
    while (length < bytes.length) {
      const count = fs.readSync(descriptor, bytes, length, bytes.length - length, length);
      if (!count) break;
      length += count;
    }
    if (length > 4096) return fallback;
    const raw = JSON.parse(bytes.subarray(0, length).toString("utf8"));
    if (!raw || !["system", "light", "dark"].includes(raw.theme) ||
        ![raw.palette_light, raw.palette_dark].every(id => typeof id === "string" && id.length <= 48 && /^[a-z][a-z0-9-]{0,47}$/.test(id))) return fallback;
    return { theme: raw.theme, palette_light: raw.palette_light, palette_dark: raw.palette_dark };
  } catch {
    return fallback;
  } finally {
    if (descriptor !== undefined) {
      try { fs.closeSync(descriptor); } catch { /* No descriptor is kept for later use. */ }
    }
  }
}

/** Only this bounded color projection may cross from a workspace into native chrome.
 * The sender check is separate: even valid colors from a browser tab or subframe
 * are not accepted. No CSS names, selectors, URLs, resources or code are supplied.
 */
function normalizeWorkspaceAppearance(value) {
  const names = ["bg", "surface", "surface-2", "hover", "border", "border-strong", "text", "text-2", "text-3", "accent", "ok", "err", "err-hover"];
  if (!value || typeof value !== "object" || Array.isArray(value) ||
      Object.keys(value).length !== 4 || !["light", "dark"].includes(value.theme) ||
      ![value.palette_light, value.palette_dark].every(id => typeof id === "string" &&
        id.length <= 48 && /^[a-z][a-z0-9-]{0,47}$/.test(id)) ||
      !value.colors || typeof value.colors !== "object" || Array.isArray(value.colors) ||
      Object.keys(value.colors).length !== names.length ||
      !names.every(name => Object.hasOwn(value.colors, name) && typeof value.colors[name] === "string" &&
        /^#[0-9a-f]{6}$/.test(value.colors[name]))) return null;
  return {
    theme: value.theme, palette_light: value.palette_light, palette_dark: value.palette_dark,
    colors: Object.fromEntries(names.map(name => [name, value.colors[name]]))
  };
}

/** A visible, authenticated workspace may update chrome even when served over SSH. */
function receiveWorkspaceAppearance(event, value) {
  const frame = event.senderFrame;
  if (!kalnorView || event.sender !== kalnorView.webContents || !frame ||
      frame !== event.sender.mainFrame || !diktatDokument(event.sender, frame.url)) return;
  const appearance = normalizeWorkspaceAppearance(value);
  if (!appearance || JSON.stringify(appearance) === JSON.stringify(workspaceAppearance)) return;
  workspaceAppearance = appearance;
  if (typeof applyViewBackground === "function") applyViewBackground(appearance.colors.bg);
  broadcastState();
}

/** Request the computed theme after login, activation or re-opening a tray window. */
function requestWorkspaceAppearance() {
  if (kalnorConnected && kalnorView && !kalnorView.webContents.isDestroyed()) {
    kalnorView.webContents.send("workspace:appearance-request");
  }
}

function getInlineBrowserJsonPath() {
  return path.join(getWebDir(), "inline-browser.json");
}

function findKalnorBinary() {
  const candidates = [];
  if (process.env.KALNOR_BIN && process.env.KALNOR_BIN.trim()) {
    candidates.push(process.env.KALNOR_BIN.trim());
  }
  if (process.resourcesPath) {
    const ext = process.platform === "win32" ? ".exe" : "";
    candidates.push(path.join(process.resourcesPath, "bin", `kalnor${ext}`));
  }
  candidates.push(path.join(os.homedir(), ".local", "bin", "kalnor"));
  for (const candidate of candidates) {
    try {
      fs.accessSync(candidate, fs.constants.X_OK);
      return candidate;
    } catch {
      // nächster Kandidat
    }
  }
  return "kalnor";
}

function execFilePromise(bin, args) {
  return new Promise((resolve, reject) => {
    execFile(bin, args, { timeout: 10000, windowsHide: true, env: { ...process.env, KALNOR_DATA: getDataDir() } }, (err, stdout, stderr) => {
      if (err) {
        reject(new Error(stderr ? stderr.trim() : err.message));
      } else {
        resolve(stdout.trim());
      }
    });
  });
}

async function ensureKalnorLoginUrl() {
  const kalnorBin = findKalnorBinary();
  const portFile = path.join(getWebDir(), "port");

  if (fs.existsSync(portFile)) {
    try {
      const out = await execFilePromise(kalnorBin, ["web", "login"]);
      const parsed = parseLoginUrl(out);
      if (parsed) {
        return parsed;
      }
    } catch {
      // Server evtl. tot -> unten neu starten
    }
  }

  // The backend owns terminal sessions and follow-up queues. It can outlive every desktop window.
  const child = spawn(kalnorBin, ["web"], {
    detached: true, stdio: "ignore", windowsHide: true,
    env: { ...process.env, KALNOR_DATA: getDataDir() }
  });
  let failure;
  child.once("error", error => { failure = error; });
  child.unref();
  const deadline = Date.now() + 15000;
  do {
    if (failure) throw failure;
    if (child.exitCode !== null || child.signalCode !== null) {
      throw new Error(tr("error.service_exited_on_start") || "The local Kalnor web service exited during startup.");
    }
    if (fs.existsSync(portFile)) {
      try {
        const login = parseLoginUrl(await execFilePromise(kalnorBin, ["web", "login"]));
        if (login) return login;
      } catch {
        // The socket may not yet be ready or the port file may still describe an earlier server.
      }
    }
    await new Promise(resolve => setTimeout(resolve, 100));
  } while (Date.now() < deadline);
  throw new Error(tr("status.unreachable") || "Local Kalnor web service is not reachable.");
}

/** Each fresh login replaces the previous one-time token. Serialize launch and handoff. */
function withKalnorLogin(consume) {
  const request = loginQueue.then(async () => consume(await ensureKalnorLoginUrl()));
  loginQueue = request.catch(() => {});
  return request;
}

function getShellState() {
  const contentBounds = mainWindow ? mainWindow.getContentBounds() : { width: 1280, height: 800 };
  const leftWidth = browserOpen
    ? Math.max(260, Math.min(contentBounds.width - 260, Math.round(contentBounds.width * splitRatio)))
    : contentBounds.width;
  return {
    lang: currentLang,
    kalnorConnected,
    loginMode,
    loginHint: tr(loginHintKey),
    statusText: tr(statusKey, statusParams),
    browserOpen,
    splitRatio,
    leftWidth,
    activeTabId,
    downloadCount,
    agentActive,
    agentLabel,
    appearance: workspaceAppearance || getAppearance(),
    tabs: browserTabs.map((t) => ({
      id: t.id,
      title: t.title,
      url: t.url,
      isMuted: t.isMuted
    }))
  };
}

function broadcastShellState() {
  if (chromeView && !chromeView.webContents.isDestroyed()) {
    chromeView.webContents.send("shell:state", getShellState());
  }
}

function broadcastState() {
  if (kalnorView && !kalnorView.webContents.isDestroyed()) {
    kalnorView.webContents.send("workspace:browser-state", browserOpen);
  }
  broadcastShellState();
}

function layoutViews(options = {}) {
  const { broadcast = true } = options;
  if (!mainWindow || !chromeView || !kalnorView) return;
  const [width, height] = mainWindow.getContentSize();
  applyViewVisible(kalnorView, !loginMode);
  if (loginMode) {
    applyViewVisible(chromeView, true);
    applyViewBounds(chromeView, { x: 0, y: 0, width, height });
    for (const tab of browserTabs) applyViewVisible(tab.view, false);
    if (broadcast) broadcastState();
    return;
  }
  const barHeight = TOP_BAR_HEIGHT + NAV_BAR_HEIGHT;
  if (!browserOpen) {
    const statusHeight = kalnorConnected ? 0 : TOP_BAR_HEIGHT;
    if (statusHeight === 0) {
      applyViewVisible(chromeView, false);
    } else {
      applyViewVisible(chromeView, true);
      applyViewBounds(chromeView, { x: 0, y: 0, width, height: statusHeight });
    }
    applyViewBounds(kalnorView, { x: 0, y: statusHeight, width, height: Math.max(0, height - statusHeight) });
    for (const tab of browserTabs) {
      applyViewVisible(tab.view, false);
    }
    if (broadcast) broadcastState();
    return;
  }

  const leftWidth = Math.max(260, Math.min(width - 260, Math.round(width * splitRatio)));
  const rightX = leftWidth + SPLIT_WIDTH;
  const rightWidth = Math.max(200, width - rightX);

  applyViewVisible(chromeView, true);
  applyViewBounds(chromeView, { x: leftWidth, y: 0, width: width - leftWidth, height: barHeight });
  applyViewBounds(kalnorView, { x: 0, y: 0, width: leftWidth, height });

  for (const tab of browserTabs) {
    const isActive = tab.id === activeTabId;
    applyViewVisible(tab.view, isActive);
    if (isActive) {
      applyViewBounds(tab.view, { x: rightX, y: barHeight, width: rightWidth, height: Math.max(0, height - barHeight) });
    }
  }
  if (broadcast) {
    lastBroadcastLeftWidth = leftWidth;
    broadcastState();
  } else if (leftWidth !== lastBroadcastLeftWidth) {
    lastBroadcastLeftWidth = leftWidth;
    broadcastShellState();
  }
}

function isAllowedKalnorUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol !== "http:") return false;
    if (parsed.origin === kalnorOrigin) return true;
    if (
      parsed.hostname.endsWith(".preview.localhost") &&
      Number(parsed.port) === previewPort
    ) {
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

function isAllowedExternalHttpUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

async function syncAgentOverlayOnActiveTab() {
  if (agentCssKey && agentCssTabId !== null) {
    const oldTab = browserTabs.find((t) => t.id === agentCssTabId);
    if (oldTab && !oldTab.view.webContents.isDestroyed()) {
      try {
        await oldTab.view.webContents.removeInsertedCSS(agentCssKey);
      } catch {
        // ignorieren
      }
    }
    agentCssKey = null;
    agentCssTabId = null;
  }

  if (!agentActive || activeTabId === null) return;
  const tab = browserTabs.find((t) => t.id === activeTabId);
  if (!tab || tab.view.webContents.isDestroyed()) return;
  try {
    agentCssKey = await tab.view.webContents.insertCSS(
      "html { outline: 3px solid #38bdf8 !important; outline-offset: -3px !important; }"
    );
    agentCssTabId = tab.id;
  } catch {
    agentCssKey = null;
    agentCssTabId = null;
  }
}

function attachShortcuts(wc) {
  wc.on("before-input-event", (event, input) => {
    if (
      input.type === "keyDown" &&
      !input.alt &&
      (input.key === "F5" || ((input.control || input.meta) && input.key.toLowerCase() === "r"))
    ) {
      event.preventDefault();
      if (input.shift) {
        wc.reloadIgnoringCache();
      } else {
        wc.reload();
      }
      return;
    }
    if (browserOpen && wc !== kalnorView?.webContents && input.type === "keyDown" &&
        (input.control || input.meta) && !input.shift && !input.alt) {
      switch (input.key.toLowerCase()) {
        case "t":
          event.preventDefault();
          createBrowserTab("about:blank", true);
          chromeView.webContents.focus();
          chromeView.webContents.send("shell:focus-address");
          return;
        case "l":
          event.preventDefault();
          chromeView.webContents.focus();
          chromeView.webContents.send("shell:focus-address");
          return;
        case "w":
          event.preventDefault();
          closeBrowserTab(activeTabId);
          return;
      }
    }
    if (
      input.type === "keyDown" &&
      (input.control || input.meta) &&
      input.shift &&
      input.key.toLowerCase() === "b"
    ) {
      event.preventDefault();
      browserOpen = !browserOpen;
      if (browserOpen && browserTabs.length === 0) {
        createBrowserTab("about:blank");
      }
      layoutViews();
    }
  });
}

function createBrowserTab(initialUrl = "about:blank", activate = true) {
  const id = nextTabId++;
  const view = new WebContentsView({
    webPreferences: {
      partition: "persist:kalnor-browser",
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true
    }
  });
  const tab = {
    id,
    view,
    title: tr("tabs.default_title"),
    url: initialUrl === "about:blank" ? "" : initialUrl,
    isMuted: false
  };
  browserTabs.push(tab);
  mainWindow.contentView.addChildView(view);
  attachShortcuts(view.webContents);

  view.webContents.on("context-menu", (_event, params) => {
    const url = view.webContents.getURL();
    const request = (action) => {
      if (!browserOpen || activeTabId !== id || view.webContents.getURL() !== url || !kalnorConnected) return;
      kalnorView.webContents.send("workspace:browser-selection", action, { tab: id, url, x: params.x, y: params.y });
    };
    Menu.buildFromTemplate([
      { label: tr("action.annotate_in_task"), click: () => request("anchor") },
      { label: tr("action.attach_screenshot"), click: () => request("screenshot") },
      { type: "separator" },
      { role: "copy", enabled: Boolean(params.selectionText) }
    ]).popup({ window: mainWindow });
  });

  view.webContents.setWindowOpenHandler(({ url }) => {
    if (isAllowedExternalHttpUrl(url)) {
      createBrowserTab(url, true);
      if (!browserOpen) {
        browserOpen = true;
      }
      layoutViews();
    }
    return { action: "deny" };
  });

  view.webContents.on("will-navigate", (event, url) => {
    if (url !== "about:blank" && !isAllowedExternalHttpUrl(url)) {
      event.preventDefault();
    }
  });

  view.webContents.on("page-title-updated", (_ev, title) => {
    tab.title = title || tab.url || "Tab";
    broadcastState();
  });

  view.webContents.on("did-navigate", (_ev, url) => {
    tab.url = url === "about:blank" ? "" : url;
    broadcastState();
    syncAgentOverlayOnActiveTab();
  });

  view.webContents.on("did-navigate-in-page", (_ev, url) => {
    tab.url = url === "about:blank" ? "" : url;
    broadcastState();
  });

  if (activate) {
    activeTabId = id;
  }

  if (initialUrl && initialUrl !== "about:blank" && isAllowedExternalHttpUrl(initialUrl)) {
    view.webContents.loadURL(initialUrl);
  } else {
    view.webContents.loadURL("about:blank");
  }

  layoutViews();
  syncAgentOverlayOnActiveTab();
  return tab;
}

function closeBrowserTab(id) {
  const idx = browserTabs.findIndex((t) => t.id === id);
  if (idx === -1) return;
  const [removed] = browserTabs.splice(idx, 1);
  if (mainWindow && !removed.view.webContents.isDestroyed()) {
    mainWindow.contentView.removeChildView(removed.view);
    removed.view.webContents.close();
  }
  if (activeTabId === id) {
    activeTabId = browserTabs.length > 0 ? browserTabs[Math.max(0, idx - 1)].id : null;
  }
  if (browserTabs.length === 0) {
    browserOpen = false;
  }
  layoutViews();
  syncAgentOverlayOnActiveTab();
}

function setupDownloadHandler() {
  const browserSession = session.fromPartition("persist:kalnor-browser");
  medienrechte(browserSession);
  const dlDir = getDownloadsDir();
  fs.mkdirSync(dlDir, { recursive: true, mode: 0o700 });

  browserSession.on("will-download", (_event, item) => {
    const rawName = path.basename(item.getFilename() || "download.bin").replace(/[^a-zA-Z0-9._-]/g, "_");
    let targetPath = path.join(dlDir, rawName || "download.bin");
    if (fs.existsSync(targetPath)) {
      const parsed = path.parse(targetPath);
      targetPath = path.join(dlDir, `${parsed.name}-${Date.now()}${parsed.ext}`);
    }
    item.setSavePath(targetPath);
    item.once("done", (_ev, state) => {
      if (state === "completed") {
        downloadCount += 1;
        broadcastState();
      }
    });
  });
}

function checkBearerAuth(req) {
  const header = req.headers.authorization || "";
  if (!header.startsWith("Bearer ")) return false;
  const candidate = header.slice("Bearer ".length).trim();
  const a = Buffer.from(candidate, "utf8");
  const b = Buffer.from(controlToken, "utf8");
  return a.length === b.length && crypto.timingSafeEqual(a, b);
}

/**
 * Reads a JSON request body from the local control server with a strict 64 KiB byte limit.
 * Aborts the stream immediately when the limit is exceeded to avoid unbounded buffering.
 */
function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let bytes = 0;
    let settled = false;
    const fail = (err) => {
      if (settled) return;
      settled = true;
      reject(err);
    };
    req.on("data", (chunk) => {
      if (settled) return;
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      bytes += buf.byteLength;
      if (bytes > 64 * 1024) {
        fail(new Error("Body too large"));
        req.destroy();
        return;
      }
      chunks.push(buf);
    });
    req.on("end", () => {
      if (settled) return;
      const raw = Buffer.concat(chunks).toString("utf8");
      if (!raw.trim()) {
        settled = true;
        resolve({});
        return;
      }
      try {
        settled = true;
        resolve(JSON.parse(raw));
      } catch {
        fail(new Error("Invalid JSON"));
      }
    });
    req.on("error", fail);
  });
}

function sendJson(res, status, data) {
  const payload = JSON.stringify(data);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Cache-Control": "no-store"
  });
  res.end(payload);
}

async function startControlServer() {
  controlToken = crypto.randomBytes(32).toString("hex");
  const dlDir = getDownloadsDir();

  controlServer = http.createServer(async (req, res) => {
    if (!checkBearerAuth(req)) {
      sendJson(res, 401, { error: "unauthorized" });
      return;
    }

    const reqUrl = new URL(req.url || "/", "http://127.0.0.1");
    if (req.method === "GET" && reqUrl.pathname === "/targets") {
      sendJson(res, 200, {
        tabs: browserTabs.map((t) => ({
          id: t.id,
          title: t.title,
          url: t.url,
          active: t.id === activeTabId
        }))
      });
      return;
    }

    if (req.method === "POST" && reqUrl.pathname === "/open") {
      try {
        const body = await readJsonBody(req);
        const url = typeof body.url === "string" ? body.url.trim() : "";
        if (!isAllowedExternalHttpUrl(url)) {
          sendJson(res, 400, { error: "invalid url" });
          return;
        }
        browserOpen = true;
        const existing = browserTabs.find((t) => t.url === url);
        if (existing) {
          activeTabId = existing.id;
          layoutViews();
          syncAgentOverlayOnActiveTab();
          sendJson(res, 200, { tab_id: existing.id, url: existing.url });
          return;
        }
        const tab = createBrowserTab(url, true);
        sendJson(res, 200, { tab_id: tab.id, url });
      } catch (err) {
        sendJson(res, 400, { error: err.message });
      }
      return;
    }

    if (req.method === "POST" && reqUrl.pathname === "/agent") {
      try {
        const body = await readJsonBody(req);
        agentActive = Boolean(body.active);
        agentLabel = typeof body.label === "string" ? body.label.slice(0, 120) : tr("agent.controlling");
        agentRunId = typeof body.run_id === "string" ? body.run_id.slice(0, 80) : "";
        if (agentActive && !browserOpen) {
          browserOpen = true;
          if (browserTabs.length === 0) {
            createBrowserTab("about:blank");
          }
          layoutViews();
        } else {
          broadcastState();
        }
        await syncAgentOverlayOnActiveTab();
        sendJson(res, 200, { active: agentActive });
      } catch (err) {
        sendJson(res, 400, { error: err.message });
      }
      return;
    }

    if (req.method === "GET" && reqUrl.pathname === "/downloads") {
      try {
        const entries = fs.existsSync(dlDir) ? fs.readdirSync(dlDir) : [];
        sendJson(res, 200, { downloads_dir: dlDir, files: entries });
      } catch (err) {
        sendJson(res, 500, { error: err.message });
      }
      return;
    }

    sendJson(res, 404, { error: "not found" });
  });

  await new Promise((resolve, reject) => {
    controlServer.on("error", reject);
    controlServer.listen(0, "127.0.0.1", () => {
      const addr = controlServer.address();
      controlPort = typeof addr === "object" && addr ? addr.port : 0;
      resolve();
    });
  });

  const webDir = getWebDir();
  fs.mkdirSync(webDir, { recursive: true, mode: 0o700 });
  const infoPath = getInlineBrowserJsonPath();
  const payload = JSON.stringify({
    pid: process.pid,
    control_port: controlPort,
    token: controlToken,
    downloads_dir: dlDir
  });
  fs.writeFileSync(infoPath, payload, { mode: 0o600 });
}

function cleanupOnExit() {
  if (controlServer) {
    try {
      fs.rmSync(getInlineBrowserJsonPath(), { force: true });
    } catch {
      // Continue closing the listener if the control file has already disappeared.
    }
    controlServer.close();
    controlServer = null;
  }
}

/** Local CLI logins retain the native backend and its existing workspace profile. */
async function connectKalnor() {
  if (submitting) return;
  setStatus("status.connecting");
  kalnorConnected = false;
  workspaceAppearance = null;
  layoutViews();
  try {
    await withKalnorLogin(async login => {
      if (usingTunnel) createWorkspaceView();
      usingTunnel = false;
      kalnorOrigin = login.origin;
      previewPort = login.port + 1;
      await kalnorView.webContents.loadURL(login.url);
      kalnorConnected = true;
      setStatus("status.connected_port", { port: login.port });
      if (loginMode !== "browser") loginMode = "";
    });
  } catch (error) {
    // Never reflect CLI output or Electron errors containing a one-time URL.
    if (error.code === "ENOENT") {
      loginMode ||= "desktop";
      setStatus("status.connect_service");
    } else {
      setStatus("status.unreachable");
    }
  }
  layoutViews();
  requestWorkspaceAppearance();
}

/** Only a local, main-frame Shell document may supply a one-time login. */
function isTrustedChrome(event) {
  const wc = chromeView?.webContents;
  return wc && event.sender === wc && event.senderFrame === wc.mainFrame &&
    event.senderFrame?.url === pathToFileURL(path.join(__dirname, "chrome.html")).href;
}

async function manualLogin(event, raw) {
  if (!isTrustedChrome(event) || !loginMode || submitting) return;
  const login = parseLoginUrl(raw, true);
  if (!login) {
    loginHintKey = "connect.hint_invalid_url";
    broadcastState();
    return;
  }
  submitting = true;
  try {
    if (loginMode === "browser") {
      await shell.openExternal(login.url);
      loginMode = kalnorConnected ? "" : "desktop";
      loginHintKey = "connect.hint_opened_browser";
    } else {
      const isolated = session.fromPartition("kalnor-verbindung", { cache: false });
      await isolated.clearStorageData();
      await redeemLogin(net, isolated, login, currentLang);
      createWorkspaceView(isolated);
      usingTunnel = true;
      kalnorOrigin = login.origin;
      previewPort = login.port + 1;
      await openWorkspaceRoot(kalnorView.webContents, login.origin, currentLang);
      kalnorConnected = true;
      setStatus("status.connected_port", { port: login.port });
      loginHintKey = loginMode = "";
    }
  } catch {
    if (loginMode === "desktop" && usingTunnel && !kalnorConnected) {
      // A refused document must leave its session before a subsequent login can set cookies.
      createWorkspaceView();
      usingTunnel = false;
      kalnorOrigin = "";
    }
    loginHintKey = "connect.hint_failed";
  } finally {
    submitting = false;
    layoutViews();
    requestWorkspaceAppearance();
  }
}

/** A browser needs its own one-time login. The desktop session cookie never leaves its partition. */
async function openWorkspaceInBrowser() {
  if (!usingTunnel) {
    try {
      return await withKalnorLogin(login => shell.openExternal(login.url));
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
  }
  await desktopTray.showWorkspace();
  if (submitting) return;
  loginMode = "browser";
  loginHintKey = "connect.hint_browser_new";
  layoutViews();
}

// Runs in Chromium's isolated world for the active tab. Only the user's selection
// and its containing element are transferred to the workspace.
function browserSelection(point) {
  const selection = window.getSelection();
  const range = selection && !selection.isCollapsed && selection.rangeCount ? selection.getRangeAt(0) : null;
  const node = range ? range.commonAncestorContainer : point && document.elementFromPoint(point.x, point.y);
  if (!node) return null;
  const element = node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement;
  if (!element) return null;
  const parts = [];
  for (let e = element; e; e = e.parentElement) {
    if (e.id) {
      parts.unshift("#" + CSS.escape(e.id));
      break;
    }
    let index = 1;
    for (let sibling = e.previousElementSibling; sibling; sibling = sibling.previousElementSibling) index++;
    parts.unshift(CSS.escape(e.localName) + ":nth-child(" + index + ")");
  }
  const rect = (range || element).getBoundingClientRect();
  const x = Math.max(0, Math.floor(rect.left));
  const y = Math.max(0, Math.floor(rect.top));
  return {
    anchor: { url: location.href, selector: parts.join(" > "), textFragment: (range ? range.toString() : element.innerText || element.getAttribute("aria-label") || "").slice(0, 4000),
      context: document.title.slice(0, 256) },
    rect: { x, y, width: Math.min(innerWidth, Math.ceil(rect.right)) - x,
      height: Math.min(innerHeight, Math.ceil(rect.bottom)) - y }
  };
}

async function browserMaterial(action, point) {
  const tab = browserTabs.find(t => t.id === activeTabId);
  if (!browserOpen || !tab) return null;
  const contents = tab.view.webContents;
  const url = contents.getURL();
  if (point && (point.tab !== tab.id || point.url !== url || !Number.isInteger(point.x) || !Number.isInteger(point.y))) return null;
  const coords = point ? { x: point.x, y: point.y } : null;
  const selection = await contents.executeJavaScriptInIsolatedWorld(1001, [{ code: "(" + browserSelection.toString() + ")(" + JSON.stringify(coords) + ")" }]);
  if (contents.getURL() !== url || activeTabId !== tab.id) return null;
  if (action === "anchor") return selection && selection.anchor;
  const rect = selection && selection.rect;
  if (rect && (rect.width <= 0 || rect.height <= 0)) return null;
  const image = rect ? await contents.capturePage(rect) : await contents.capturePage();
  if (contents.getURL() !== url || activeTabId !== tab.id || image.isEmpty()) return null;
  return image.toPNG();
}
/** Authenticated top-level Kalnor workspace root (allowed even when minimized/tray). */
function arbeitsflaecheDokument(wc, url) {
  if (!kalnorConnected || loginMode || !wc || wc !== kalnorView?.webContents || wc.isDestroyed()) return false;
  try {
    const root = new URL(url);
    const actual = new URL(wc.mainFrame.url);
    return root.origin === kalnorOrigin && root.pathname === "/" &&
      actual.origin === kalnorOrigin && actual.pathname === "/";
  } catch {
    return false;
  }
}

/** Only the authenticated top-level workspace may use a dictation gesture.
 * Preview documents and browser tabs can share a host or session. The actual
 * WebContents, its main frame, and the workspace root must all agree. */
function diktatDokument(wc, url) {
  return arbeitsflaecheDokument(wc, url) && Boolean(mainWindow?.isVisible() && !mainWindow.isMinimized());
}

/** Install request AND check handlers for every shell partition. Chromium may
 * issue checks separately from the acquisition request. Only an audio request
 * can consume a fresh dictation click; an OS consent dialog may take longer.
 * Desktop notifications are restricted strictly to the authenticated workspace. */
function medienrechte(ses) {
  const normal = (wc, permission) => Boolean(wc && (permission === "clipboard-sanitized-write" || permission === "fullscreen"));
  const benachrichtigungErlaubt = (wc, origin, details) =>
    Boolean(details?.isMainFrame !== false && origin === kalnorOrigin &&
      arbeitsflaecheDokument(wc, details?.requestingUrl || wc?.mainFrame?.url || ""));
  const erlaubt = (wc, details) => Boolean(details?.isMainFrame && diktatDokument(wc, details.requestingUrl) &&
    diktatKlick?.frame === wc.mainFrame && Date.now() <= diktatKlick.bis);
  ses.setPermissionCheckHandler((wc, permission, origin, details) => {
    if (permission === "notifications") return benachrichtigungErlaubt(wc, origin, details);
    if (permission === "media") return details?.mediaType === "audio" && origin === kalnorOrigin && erlaubt(wc, details);
    return normal(wc, permission);
  });
  ses.setPermissionRequestHandler((wc, permission, antwort, details) => {
    if (permission === "notifications") {
      let origin = kalnorOrigin;
      if (details?.requestingUrl) {
        try {
          origin = new URL(details.requestingUrl).origin;
        } catch {
          return antwort(false);
        }
      }
      return antwort(benachrichtigungErlaubt(wc, origin, details));
    }
    if (permission !== "media") return antwort(normal(wc, permission));
    const frame = erlaubt(wc, details) ? diktatKlick.frame : null;
    if (wc === kalnorView?.webContents) diktatKlick = null;
    if (!frame || details.mediaTypes?.length !== 1 || details.mediaTypes[0] !== "audio") return antwort(false);
    if (process.platform !== "darwin") return antwort(true);
    require("electron").systemPreferences.askForMediaAccess("microphone").then(
      ok => antwort(ok && diktatDokument(wc, details.requestingUrl) && wc.mainFrame === frame),
      () => antwort(false)
    );
  });
}

function registerIpc() {
  ipcMain.on("workspace:diktat-klick", event => {
    const frame = event.senderFrame;
    if (frame && event.sender.mainFrame === frame && diktatDokument(event.sender, frame.url)) {
      diktatKlick = { frame, bis: Date.now() + 5000 };
    }
    event.returnValue = null;
  });
  ipcMain.on("workspace:focus-window", event => {
    const frame = event.senderFrame;
    if (!frame || event.sender.mainFrame !== frame || !arbeitsflaecheDokument(event.sender, frame.url) ||
        !mainWindow || mainWindow.isDestroyed()) return;
    if (mainWindow.isMinimized()) mainWindow.restore();
    mainWindow.show();
    mainWindow.focus();
  });
  ipcMain.on("workspace:appearance-changed", receiveWorkspaceAppearance);
  ipcMain.on("workspace:lang-changed", (event, rawLang) => {
    const frame = event.senderFrame;
    if (!kalnorView || event.sender !== kalnorView.webContents || !frame || frame !== event.sender.mainFrame) return;
    const next = normalizeLang(rawLang);
    if (next === currentLang) return;
    currentLang = next;
    desktopTray?.setLang(currentLang);
    broadcastShellState();
  });
  ipcMain.handle("shell:connect-login", manualLogin);
  ipcMain.handle("shell:cancel-login", event => {
    if (!isTrustedChrome(event) || submitting || !kalnorConnected) return;
    loginMode = loginHintKey = "";
    layoutViews();
  });
  ipcMain.handle("shell:get-state", event => {
    if (!isTrustedChrome(event)) return null;
    return getShellState();
  });
  ipcMain.handle("workspace:browser", (event, action, point) => {
    const frame = event.senderFrame;
    if (!kalnorView || event.sender !== kalnorView.webContents ||
        !frame || frame !== event.sender.mainFrame || new URL(frame.url).origin !== kalnorOrigin) return null;
    if (action === "anchor" || action === "screenshot") return browserMaterial(action, point);
    if (action === "toggle") {
      browserOpen = !browserOpen;
      if (browserOpen && !browserTabs.length) createBrowserTab("about:blank");
      layoutViews();
    }
    return browserOpen;
  });
  ipcMain.handle("shell:set-split-ratio", (event, ratio) => {
    if (!isTrustedChrome(event)) return;
    if (typeof ratio === "number" && Number.isFinite(ratio)) {
      splitRatio = Math.min(0.8, Math.max(0.25, ratio));
      layoutViews();
    }
  });
  ipcMain.handle("shell:new-tab", (event, url) => {
    if (!isTrustedChrome(event)) return;
    browserOpen = true;
    createBrowserTab(typeof url === "string" && url ? url : "about:blank", true);
  });
  ipcMain.handle("shell:close-tab", (event, id) => {
    if (!isTrustedChrome(event)) return;
    closeBrowserTab(Number(id));
  });
  ipcMain.handle("shell:select-tab", (event, id) => {
    if (!isTrustedChrome(event)) return;
    if (browserTabs.some((t) => t.id === Number(id))) {
      activeTabId = Number(id);
      layoutViews();
      syncAgentOverlayOnActiveTab();
    }
  });
  ipcMain.handle("shell:navigate", (event, url) => {
    if (!isTrustedChrome(event)) return;
    const tab = browserTabs.find((t) => t.id === activeTabId);
    if (tab && isAllowedExternalHttpUrl(url)) {
      tab.view.webContents.loadURL(url);
    }
  });
  ipcMain.handle("shell:back", (event) => {
    if (!isTrustedChrome(event)) return;
    const tab = browserTabs.find((t) => t.id === activeTabId);
    if (tab && tab.view.webContents.navigationHistory.canGoBack()) {
      tab.view.webContents.navigationHistory.goBack();
    }
  });
  ipcMain.handle("shell:forward", (event) => {
    if (!isTrustedChrome(event)) return;
    const tab = browserTabs.find((t) => t.id === activeTabId);
    if (tab && tab.view.webContents.navigationHistory.canGoForward()) {
      tab.view.webContents.navigationHistory.goForward();
    }
  });
  ipcMain.handle("shell:reload", (event) => {
    if (!isTrustedChrome(event)) return;
    const tab = browserTabs.find((t) => t.id === activeTabId);
    if (tab) tab.view.webContents.reload();
  });
  ipcMain.handle("shell:toggle-mute", (event, id) => {
    if (!isTrustedChrome(event)) return;
    const tab = browserTabs.find((t) => t.id === Number(id));
    if (tab) {
      tab.isMuted = !tab.isMuted;
      tab.view.webContents.setAudioMuted(tab.isMuted);
      broadcastState();
    }
  });
  ipcMain.handle("shell:stop-agent", async (event) => {
    if (!isTrustedChrome(event)) return;
    const runId = agentRunId;
    agentActive = false;
    agentLabel = "";
    agentRunId = "";
    broadcastState();
    await syncAgentOverlayOnActiveTab();
    if (runId && /^[a-zA-Z0-9_-]+$/.test(runId)) {
      const kalnorBin = findKalnorBinary();
      execFile(kalnorBin, ["kill", runId], { timeout: 5000 }, () => {});
    }
  });
  ipcMain.handle("shell:reconnect-kalnor", (event) => {
    if (!isTrustedChrome(event)) return;
    return connectKalnor();
  });
  ipcMain.handle("shell:open-downloads", (event) => {
    if (!isTrustedChrome(event)) return;
    const dlDir = getDownloadsDir();
    fs.mkdirSync(dlDir, { recursive: true, mode: 0o700 });
    shell.openPath(dlDir);
  });
}

/** Switches only the workspace when a tunnel supplies an isolated session. */
function createWorkspaceView(isolated) {
  diktatKlick = null;
  workspaceAppearance = null;
  if (kalnorView) {
    mainWindow.contentView.removeChildView(kalnorView);
    kalnorView.webContents.close();
  }
  kalnorView = new WebContentsView({
    webPreferences: {
      preload: path.join(__dirname, "preload-workspace.js"),
      ...(isolated ? { session: isolated } : { partition: "persist:kalnor-ui" }),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true
    }
  });
  medienrechte(kalnorView.webContents.session);
  applyViewBackground(workspaceAppearance?.colors?.bg || getAppearance().colors?.bg);
  kalnorView.webContents.on("did-navigate", () => { diktatKlick = null; });
  mainWindow.contentView.addChildView(kalnorView);
  attachShortcuts(kalnorView.webContents);

  kalnorView.webContents.setWindowOpenHandler(({ url }) => {
    if (isAllowedKalnorUrl(url)) {
      return { action: "allow" };
    }
    if (isAllowedExternalHttpUrl(url)) {
      browserOpen = true;
      createBrowserTab(url, true);
    }
    return { action: "deny" };
  });

  kalnorView.webContents.on("will-navigate", (event, url) => {
    if (isAllowedKalnorUrl(url)) return;
    event.preventDefault();
    if (isAllowedExternalHttpUrl(url)) {
      browserOpen = true;
      createBrowserTab(url, true);
    }
  });

  kalnorView.webContents.on("will-redirect", (event, url) => {
    if (isolated && !isAllowedKalnorUrl(url)) event.preventDefault();
  });
  const contents = kalnorView.webContents;
  contents.on("did-fail-load", (_ev, code, _description, _url, isMainFrame) => {
    if (!isMainFrame || contents !== kalnorView?.webContents || code === -3) return; // Abbruch durch Redirect ignorieren
    kalnorConnected = false;
    setStatus("status.load_failed");
    if (isolated) loginMode = "desktop";
    layoutViews();
  });
}

async function createAppWindow() {
  mainWindow = new BaseWindow({
    show: false,
    width: 1480,
    height: 920,
    minWidth: 800,
    minHeight: 600,
    title: "Kalnor",
    icon: path.join(__dirname, "icon.png"),
    autoHideMenuBar: true,
    backgroundColor: "#0f131a"
  });

  mainWindow.on("close", desktopTray.onClose);
  chromeView = new WebContentsView({
    webPreferences: {
      preload: path.join(__dirname, "preload-chrome.js"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true
    }
  });
  medienrechte(chromeView.webContents.session);
  applyViewBackground(workspaceAppearance?.colors?.bg || getAppearance().colors?.bg);
  mainWindow.contentView.addChildView(chromeView);
  chromeView.webContents.on("will-navigate", event => event.preventDefault());
  chromeView.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
  await chromeView.webContents.loadFile(path.join(__dirname, "chrome.html"));

  createWorkspaceView();
  attachShortcuts(chromeView.webContents);

  const flushResizeLayout = () => {
    if (resizeTimer) {
      clearTimeout(resizeTimer);
      resizeTimer = null;
    }
    lastResizeAt = Date.now();
    layoutViews({ broadcast: false });
  };
  const scheduleResizeLayout = () => {
    const now = Date.now();
    if (now - lastResizeAt >= 16) {
      flushResizeLayout();
      return;
    }
    if (!resizeTimer) {
      resizeTimer = setTimeout(flushResizeLayout, Math.max(1, 16 - (now - lastResizeAt)));
    }
  };

  mainWindow.on("resize", scheduleResizeLayout);
  mainWindow.on("resized", flushResizeLayout);
  mainWindow.on("maximize", flushResizeLayout);
  mainWindow.on("unmaximize", flushResizeLayout);
  mainWindow.on("enter-full-screen", flushResizeLayout);
  mainWindow.on("leave-full-screen", flushResizeLayout);
  mainWindow.on("show", requestWorkspaceAppearance);
  mainWindow.on("focus", requestWorkspaceAppearance);
  mainWindow.on("closed", () => {
    if (resizeTimer) {
      clearTimeout(resizeTimer);
      resizeTimer = null;
    }
    mainWindow = null;
  });

  layoutViews();
  void connectKalnor();
}

// CDP would expose the authenticated workspace as well as browser tabs.
// Only the bearer-protected control server may handle external commands.
for (const name of ["remote-debugging-port", "remote-debugging-pipe", "remote-debugging-address"]) {
  app.commandLine.removeSwitch(name);
}
app.on("web-contents-created", (_event, contents) => {
  contents.on("will-attach-webview", (event) => {
    event.preventDefault();
  });
});
const trayOnly = process.argv.includes("--tray");
if (!app.requestSingleInstanceLock({ trayOnly })) {
  app.quit();
} else {
  let openOnReady = !trayOnly;
  const showWorkspace = () => {
    openOnReady = true;
    if (desktopTray) void desktopTray.showWorkspace();
  };
  app.on("second-instance", (_event, _args, _cwd, request) => {
    if (!request?.trayOnly) showWorkspace();
  });
  // On macOS Finder can reopen the running process without spawning a second instance.
  app.on("activate", () => {
    if (desktopTray || openOnReady) showWorkspace();
  });
  app.setName("Kalnor");
  if (typeof app.setDesktopName === "function") app.setDesktopName("kalnor.desktop");
  app.commandLine.appendSwitch("class", "kalnor");

  app.whenReady().then(() => {
    if (process.platform === "darwin") {
      if (!openOnReady) app.dock.hide();
      Menu.setApplicationMenu(Menu.buildFromTemplate([{ role: "appMenu" }, { role: "editMenu" }, { role: "windowMenu" }]));
    } else {
      Menu.setApplicationMenu(null);
    }
    desktopTray = installTray({
      app, Tray, Menu, platform: process.platform, lang: currentLang, getWindow: () => mainWindow,
      async createWorkspace() {
        if (!controlServer) {
          await startControlServer();
          setupDownloadHandler();
        }
        await createAppWindow();
      },
      openBrowser: openWorkspaceInBrowser,
      reportError: () => dialog.showErrorBox("Kalnor", tr("error.workspace_open_failed"))
    });
    registerIpc();
    if (openOnReady) showWorkspace();
  }).catch((err) => {
    process.stderr.write(`${tr("error.startup_prefix")}: ${err.message}\n`);
    cleanupOnExit();
    app.exit(1);
  });
  // A passive tray intentionally owns no window until the user opens the workspace.
  app.on("window-all-closed", () => {});
  app.on("will-quit", cleanupOnExit);
}
