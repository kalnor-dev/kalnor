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
