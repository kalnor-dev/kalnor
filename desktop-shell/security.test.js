"use strict";

// Run in an isolated X display with a fake Kalnor login and a disposable profile.
const assert = require("node:assert/strict");
const { spawn } = require("node:child_process");
const { once } = require("node:events");
const fs = require("node:fs");
const http = require("node:http");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const { setTimeout: delay } = require("node:timers/promises");

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}

test("workspace has no CDP endpoint and browser commands require a bearer", { timeout: 20000 }, async (t) => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-shell-"));
  const web = path.join(home, "web");
  fs.mkdirSync(web);
  let loggedIn = false;
  let browserOpened = false;
  const fake = http.createServer((req, res) => {
    if (req.url === "/login?token=synthetic") loggedIn = true;
    if (req.url === "/browser") browserOpened = true;
    res.end("<title>Fixture</title>");
  });
  const port = await listen(fake);
  fs.writeFileSync(path.join(web, "port"), String(port));
  const binary = path.join(home, "fake-kalnor");
  fs.writeFileSync(binary, `#!${process.execPath}\nconsole.log("http://kalnor.localhost:${port}/login?token=synthetic");\n`, { mode: 0o700 });
  const probe = net.createServer();
  const cdp = await listen(probe);
  await new Promise(resolve => probe.close(resolve));

  const child = spawn(process.env.ELECTRON_BIN || "electron", [
    "--ozone-platform=x11", "--disable-gpu", "--disable-background-networking",
    `--remote-debugging-port=${cdp}`, __dirname
  ], {
    env: {
      PATH: process.env.PATH, DISPLAY: process.env.DISPLAY, XAUTHORITY: process.env.XAUTHORITY,
      HOME: home, XDG_RUNTIME_DIR: home, KALNOR_DATA: home, KALNOR_BIN: binary,
      KALNOR_CDP_PORT: String(cdp), DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent/kalnor-test"
    },
    stdio: ["ignore", "ignore", "pipe"]
  });
  let diagnostics = "";
  let spawnError = null;
  child.on("error", err => { spawnError = err; });
  child.stderr.on("data", chunk => { diagnostics += chunk; });
  const exit = once(child, "exit").catch(err => [null, err]);
  t.after(async () => {
    if (spawnError === null && child.exitCode === null) child.kill();
    await exit;
    fake.closeAllConnections();
    fake.close();
    fs.rmSync(home, { recursive: true, force: true });
  });
  async function until(condition) {
    for (let i = 0; i < 100; i++) {
      if (spawnError !== null) assert.fail(`Failed to spawn Electron: ${spawnError.message}`);
      if (condition()) return;
      if (child.exitCode !== null) break;
      await delay(100);
    }
    assert.fail(`Shell did not reach expected state: ${diagnostics}`);
  }
  await until(() => loggedIn);
  const info = JSON.parse(fs.readFileSync(path.join(web, "inline-browser.json"), "utf8"));
  assert.equal(Object.hasOwn(info, "cdp_port"), false);
  assert.doesNotMatch(diagnostics, /DevTools listening/);
  const socket = net.createConnection(cdp, "127.0.0.1");
  await assert.rejects(once(socket, "connect"), { code: "ECONNREFUSED" });
  const base = `http://127.0.0.1:${info.control_port}`;
  const url = `http://127.0.0.1:${port}/browser`;
  const open = { method: "POST", body: JSON.stringify({ url }) };
  assert.equal((await fetch(base + "/targets")).status, 401);
  assert.equal((await fetch(base + "/open", open)).status, 401);
  const headers = { Authorization: "Bearer " + info.token };
  const targets = async () => (await fetch(base + "/targets", { headers })).json();
  assert.deepEqual(await targets(), { tabs: [] });
  assert.equal(browserOpened, false);
  assert.equal((await fetch(base + "/open", { ...open, headers })).status, 200);
  await until(() => browserOpened);
  const { tabs } = await targets();
  assert.equal(tabs.length, 1);
  assert.equal(tabs[0].url, url);
});

test("main.js guards shell IPC senders, aborts oversized bodies, and blocks webviews", () => {
  const source = fs.readFileSync(path.join(__dirname, "main.js"), "utf8");
  const handlers = [...source.matchAll(/ipcMain\.handle\("(shell:[^"]+)",([\s\S]*?)\n  \}\);/g)];
  assert.ok(handlers.length >= 13, `expected at least 13 shell IPC handlers, got ${handlers.length}`);
  for (const [, name, body] of handlers) {
    assert.match(body, /isTrustedChrome\(/, `IPC handler ${name} must check isTrustedChrome`);
  }
  assert.match(source, /Buffer\.byteLength|buf\.byteLength/, "readJsonBody must count UTF-8 bytes");
  assert.match(source, /req\.destroy\(\)/, "readJsonBody must abort oversized requests");
  assert.match(source, /will-attach-webview/, "must block <webview> attachment globally");
});

test("electron fuses policy enables hardening fuses and disables Node/inspect/file vectors", async () => {
  const { pathToFileURL } = require("node:url");
  const fuses = await import(pathToFileURL(require.resolve("@electron/fuses")).href);
  const { buildFuseConfig, resolveExecutablePath, applyElectronFuses } = require("./packaging/fuses.cjs");
  const { FuseVersion, FuseV1Options } = fuses;

  const config = buildFuseConfig(fuses);
  assert.equal(config.version, FuseVersion.V1);
  assert.equal(config.resetAdHocDarwinSignature, false);
  // Disabled attack vectors
  assert.equal(config[FuseV1Options.RunAsNode], false);
  assert.equal(config[FuseV1Options.EnableNodeOptionsEnvironmentVariable], false);
  assert.equal(config[FuseV1Options.EnableNodeCliInspectArguments], false);
  assert.equal(config[FuseV1Options.GrantFileProtocolExtraPrivileges], false);
  // Enabled integrity & confidentiality controls
  assert.equal(config[FuseV1Options.EnableCookieEncryption], true);
  assert.equal(config[FuseV1Options.EnableEmbeddedAsarIntegrityValidation], true);
  assert.equal(config[FuseV1Options.OnlyLoadAppFromAsar], true);

  const manifest = { name: "kalnor-desktop", build: { productName: "Kalnor" } };
  const out = "/tmp/kalnor-out";
  assert.equal(
    resolveExecutablePath({ appOutDir: out, electronPlatformName: "darwin", manifest }),
    path.join(out, "Kalnor.app"),
  );
  assert.equal(
    resolveExecutablePath({ appOutDir: out, electronPlatformName: "win32", manifest }),
    path.join(out, "Kalnor.exe"),
  );
  assert.equal(
    resolveExecutablePath({ appOutDir: out, electronPlatformName: "linux", manifest }),
    path.join(out, "kalnor-desktop"),
  );
  assert.equal(
    resolveExecutablePath({
      appOutDir: out,
      electronPlatformName: "linux",
      manifest,
      packager: { executableName: "kalnor" },
    }),
    path.join(out, "kalnor"),
  );
  assert.throws(
    () => resolveExecutablePath({ appOutDir: out, electronPlatformName: "freebsd", manifest }),
    /Unsupported Electron platform/,
  );

  // Fails closed when target executable does not exist
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-fuses-"));
  try {
    await assert.rejects(
      () => applyElectronFuses({
        projectDir: __dirname,
        appOutDir: tmpDir,
        electronPlatformName: "linux",
        manifest,
        fusesModule: { ...fuses, flipFuses: async () => { assert.fail("should not call flipFuses"); } },
      }),
      /Electron target missing/,
    );

    // Calls flipFuses with the expected path and config when target exists
    const fakeBin = path.join(tmpDir, "kalnor-desktop");
    fs.writeFileSync(fakeBin, "stub");
    let called = null;
    await applyElectronFuses({
      projectDir: __dirname,
      appOutDir: tmpDir,
      electronPlatformName: "linux",
      manifest,
      fusesModule: {
        ...fuses,
        flipFuses: async (target, cfg) => { called = { target, cfg }; },
      },
    });
    assert.ok(called, "flipFuses must be called");
    assert.equal(called.target, fakeBin);
    assert.deepEqual(called.cfg, config);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("after-pack.cjs flips Electron fuses before macOS ad-hoc signing", () => {
  const source = fs.readFileSync(path.join(__dirname, "packaging", "after-pack.cjs"), "utf8");
  const fuseImport = source.indexOf('require("./fuses.cjs")');
  const fuseCall = source.indexOf("await applyElectronFuses(");
  const macSignGuard = source.indexOf('if (!mac || process.platform !== "linux") return;');
  const signCall = source.indexOf("await ausfuehren(werkzeug,");
  assert.ok(fuseImport !== -1, "after-pack.cjs must import packaging/fuses.cjs");
  assert.ok(fuseCall !== -1, "after-pack.cjs must call applyElectronFuses");
  assert.ok(macSignGuard !== -1 && signCall !== -1, "macOS signing block must remain present");
  assert.ok(fuseCall < macSignGuard, "applyElectronFuses must run before macOS signing guard");
  assert.ok(fuseCall < signCall, "applyElectronFuses must run before macOS ad-hoc signing");
});

test("desktop-shell scopes notifications and focus IPC strictly to authenticated workspace and arms PTT", () => {
  const mainSrc = fs.readFileSync(path.join(__dirname, "main.js"), "utf8");
  const preloadSrc = fs.readFileSync(path.join(__dirname, "preload-workspace.js"), "utf8");
  const normalLine = mainSrc.match(/const normal = .*/);
  assert.ok(normalLine, "normal permission helper must exist");
  assert.doesNotMatch(normalLine[0], /notifications/, "notifications must never be granted globally in normal()");
  assert.match(mainSrc, /permission === "notifications"[\s\S]*benachrichtigungErlaubt\(/, "notifications must use workspace-scoped check");
  assert.match(mainSrc, /arbeitsflaecheDokument\(wc,/, "benachrichtigungErlaubt must validate authenticated workspace document");
  assert.match(mainSrc, /ipcMain\.on\("workspace:focus-window"[\s\S]*arbeitsflaecheDokument\(/, "focus-window IPC must validate authenticated workspace document");
  assert.match(preloadSrc, /event\.isTrusted[\s\S]*workspace:diktat-klick/, "dictation arming must require trusted user event");
  assert.match(preloadSrc, /addEventListener\("click", armDictation, true\)/, "click must arm dictation");
  assert.match(preloadSrc, /addEventListener\("pointerdown",[\s\S]*armDictation\(/, "pointerdown must arm PTT dictation");
  assert.match(preloadSrc, /kalnor:focus-window[\s\S]*workspace:focus-window/, "preload must forward focus-window event");
});
