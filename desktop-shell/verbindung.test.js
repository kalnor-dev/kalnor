"use strict";

// Der Test lädt die echte Shell in Electron. Nur das lokale Verbindungsformular
// wird bedient; beide HTTP-Server und alle Anmeldedaten gehören dieser Fixture.
// `KALNOR_TEST_SHELL` kann auf den bereits installierten Shell-Ordner zeigen.
const assert = require("node:assert/strict");
const { once } = require("node:events");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { setTimeout: delay } = require("node:timers/promises");
const { pathToFileURL } = require("node:url");

async function warten(bezeichnung, pruefung) {
  const ende = Date.now() + 6000;
  do {
    const ergebnis = await pruefung();
    if (ergebnis) return ergebnis;
    await delay(30);
  } while (Date.now() < ende);
  throw new Error("Zeitüberschreitung: " + bezeichnung);
}

async function server(handler) {
  const dienst = http.createServer(handler);
  dienst.listen(0, "127.0.0.1");
  await once(dienst, "listening");
  return dienst;
}

/* Use Chromium's virtual microphone and camera. No physical devices or
   recordings are needed for these full-process permission checks. */
const medienSeite = `<!doctype html><title>Arbeitsfläche der Fixture</title>
<button data-sprache-feld="c-prompt">Diktieren</button>
<iframe title="Test-Unterrahmen" srcdoc="<p>Unterrahmen</p>"></iframe>
<script>
window.geraet = async (auswahl, kontext = window) => {
  try {
    const stream = await kontext.navigator.mediaDevices.getUserMedia(auswahl);
    const arten = stream.getTracks().map(t => t.kind).join();
    stream.getTracks().forEach(t => t.stop());
    return arten;
  } catch (e) { return e.name; }
};
window.auswahl = { audio:true };
document.querySelector("button").onclick = async () => { window.klicks = (window.klicks || 0) + 1; window.befund = await geraet(window.auswahl, window.rahmen ? frames[0] : window); };
</script>`;

async function pruefeMikrofon(wc, basis, warten) {
  const { BaseWindow, BrowserWindow } = require("electron");
  const lese = js => wc.executeJavaScript(js);
  const verweigert = "NotAllowedError";
  await warten("Arbeitsfläche sichtbar", () => lese("window.innerWidth > 0 && window.innerHeight > 0"));
  await lese("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))");
  assert.equal(await lese("geraet({audio:true})"), verweigert);
  await lese('document.querySelector("button").click()');
  assert.equal(await warten("Programmklick", () => lese("window.befund")), verweigert);
  async function klicke(typ, kind = false, taste = false) {
    await lese("window.befund = ''; window.auswahl = " + JSON.stringify(typ) + "; window.rahmen = " + Boolean(kind));
    BaseWindow.getAllWindows().find(w => w.contentView.children.some(v => v.webContents === wc))?.focus();
    wc.focus();
    await warten("Diktierknopf fokussiert", () => lese('document.querySelector("button").focus(); document.hasFocus() && document.activeElement === document.querySelector("button")'));
    if (taste) {
      wc.sendInputEvent({ type: "keyDown", keyCode: "Enter" });
      wc.sendInputEvent({ type: "char", keyCode: "\r" });
      wc.sendInputEvent({ type: "keyUp", keyCode: "Enter" });
    } else {
      const punkt = await lese('(() => { const r = document.querySelector("button").getBoundingClientRect(); return {x:Math.floor(r.x + r.width/2), y:Math.floor(r.y + r.height/2)}; })()');
      wc.sendInputEvent({ type: "mouseMove", ...punkt });
      wc.sendInputEvent({ type: "mouseDown", ...punkt, button: "left", clickCount: 1 });
      wc.sendInputEvent({ type: "mouseUp", ...punkt, button: "left", clickCount: 1 });
    }
    try {
      return await warten("Virtuelles Aufnahmegerät", () => lese("window.befund"));
    } catch (error) {
      const diag = await lese("({ w: window.innerWidth, h: window.innerHeight, focus: document.hasFocus(), klicks: window.klicks || 0, befund: window.befund })");
      throw new Error(`${error.message} ${JSON.stringify(diag)}`);
    }
  }
  assert.equal(await klicke({ video: true }), verweigert, "Kamera im Hauptfenster");
  assert.equal(await lese("geraet({audio:true})"), verweigert, "Abgelehnte Anforderung hinterlässt keine Freigabe");
  assert.equal(await klicke({ audio: true, video: true }), verweigert, "Gemischter Medienzugriff");
  assert.equal(await klicke({ audio: true }, true), verweigert, "Unterrahmen derselben Herkunft");
  await lese('document.querySelector("button").setAttribute("aria-pressed","true")');
  assert.equal(await klicke({ audio: true }), verweigert, "Stopp erteilt keine neue Aufnahmefreigabe");
  await lese('document.querySelector("button").setAttribute("aria-pressed","false")');
  assert.equal(await klicke({ audio: true }), "audio", "Mikrofon nach Mausklick");
  assert.equal(await lese("geraet({audio:true})"), verweigert, "Die einmalige Aktion wurde verbraucht");
  assert.equal(await klicke({ audio: true }, false, true), "audio", "Tastatur aktiviert die Diktieraktion");
  const fremd = new BrowserWindow({ show: false, webPreferences: { partition: "persist:kalnor-browser", sandbox: true } });
  try {
    await fremd.loadURL(basis + "/testmedien");
    assert.equal(await fremd.webContents.executeJavaScript("geraet({audio:true})", true), verweigert, "Eigener Browser-Tab derselben Herkunft");
  } finally { fremd.destroy(); }
}

async function verbindungPruefen() {
  const { app, webContents, shell: osShell, Tray } = require("electron");
  let trayMenu;
  const setMenu = Tray.prototype.setContextMenu;
  Tray.prototype.setContextMenu = function(menu) {
    trayMenu = menu;
    return setMenu.call(this, menu);
  };
  const browserZiele = [];
  osShell.openExternal = async ziel => { browserZiele.push(ziel); };
  const shell = process.env.KALNOR_TEST_SHELL || __dirname;
  require(path.join(shell, "main.js"));
  const token = { abgelaufen: "a".repeat(64), umleitung: "b".repeat(64), gueltig: "c".repeat(64), widerrufen: "d".repeat(64), browser: "9".repeat(64) };
  const fremdeAnfragen = [];
  const fremd = await server((req, res) => {
    fremdeAnfragen.push(req.url);
    res.end("Fremdes Ziel");
  });
  const fremdUrl = `http://127.0.0.1:${fremd.address().port}`;
  const anfragen = [];
  let angemeldeteAufrufe = 0;
  let vorWiderruf = 0;
  const fake = await server((req, res) => {
    anfragen.push(req.url);
    const name = `kalnor_session_${fake.address().port}=`;
    const cookie = name + "e".repeat(64);
    const widerrufen = name + "f".repeat(64);
    const cookies = req.headers.cookie?.split("; ") || [];
    if (req.url === `/login?token=${token.abgelaufen}`) {
      res.writeHead(401).end("Anmeldelink abgelaufen");
    } else if (req.url === `/login?token=${token.umleitung}`) {
      res.writeHead(303, { Location: fremdUrl + "/fremde-umleitung" }).end();
    } else if ([token.gueltig, token.widerrufen].some(t => req.url === `/login?token=${t}`)) {
      const sitzung = req.url.endsWith(token.widerrufen) ? widerrufen : cookie;
      res.writeHead(303, { Location: "/", "Set-Cookie": sitzung + "; HttpOnly; SameSite=Strict; Path=/" }).end();
    } else if (req.url === "/" && cookies.includes(widerrufen)) {
      vorWiderruf++;
      res.writeHead(vorWiderruf === 1 ? 200 : 401).end();
    } else if (req.url === "/" && cookies.includes(cookie)) {
      angemeldeteAufrufe++;
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" }).end(medienSeite);
    } else if (req.url === "/testmedien") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" }).end(medienSeite);
    } else {
      res.writeHead(404).end();
    }
  });
  const basis = `http://kalnor.localhost:${fake.address().port}`;
  try {
    await app.whenReady();
    const chromeUrl = pathToFileURL(path.join(shell, "chrome.html")).href;
    const chrome = await warten("Lokale Bedienoberfläche", () => webContents.getAllWebContents().find(w => w.getURL() === chromeUrl && !w.isLoading()));
    const sichtbar = () => chrome.executeJavaScript(`(() => {
      const form = document.getElementById("verbindung-form");
      return Boolean(form?.getClientRects().length && document.body.innerText.includes("Connect to Kalnor"));
    })()`);
    const zustand = () => chrome.executeJavaScript("window.kalnorShell.getState()");
    const hinweis = () => chrome.executeJavaScript('document.getElementById("verbindung-hinweis").innerText');
    const senden = async link => {
      await warten("Formular ist bedienbar", async () => await sichtbar() && await chrome.executeJavaScript('!document.getElementById("verbindung-submit").disabled'));
      await chrome.executeJavaScript(`(() => {
        const feld = document.getElementById("verbindung-url");
        feld.value = ${JSON.stringify(link)};
        feld.dispatchEvent(new Event("input", {bubbles: true}));
        document.getElementById("verbindung-form").requestSubmit();
      })()`);
    };
    await warten("Verbindungsdialog bei fehlendem Binary", sichtbar);
    assert.equal((await zustand()).kalnorConnected, false);
    await senden(fremdUrl + `/login?token=${token.gueltig}`);
    await warten("Sichtbare Rückmeldung zur falschen Adresse", async () => (await hinweis()).includes("full login address"));
    assert.deepEqual(fremdeAnfragen, []);
    assert.deepEqual(anfragen, []);
    for (const wert of [token.abgelaufen, token.umleitung]) {
      const anfrage = `/login?token=${wert}`;
      await senden(basis + anfrage);
      await warten("Loginversuch am richtigen Port", () => anfragen.includes(anfrage));
      await warten("Dialog nach fehlgeschlagenem Login", async () => {
        const status = await zustand();
        return !status.kalnorConnected && (await hinweis()).includes("Login failed") && await sichtbar() && await chrome.executeJavaScript('!document.getElementById("verbindung-submit").disabled');
      });
      assert.deepEqual(fremdeAnfragen, []);
      assert.equal(angemeldeteAufrufe, 0);
    }
    await senden(basis + `/login?token=${token.widerrufen}`);
    await warten("Sitzung zwischen Vorprüfung und Ansicht widerrufen", () => vorWiderruf >= 2);
    await warten("Erneute Anmeldung nach HTTP 401 der Arbeitsfläche", async () => {
      return !(await zustand()).kalnorConnected && (await hinweis()).includes("Login failed") && await sichtbar() && await chrome.executeJavaScript('!document.getElementById("verbindung-submit").disabled');
    });
    await senden(basis + `/login?token=${token.gueltig}`);
    await warten("Authentifizierte Startseite", async () => angemeldeteAufrufe >= 2 && (await zustand()).kalnorConnected);
    assert.equal(await sichtbar(), false);
    assert.ok(webContents.getAllWebContents().some(w => w.getURL() === basis + "/" && w.getTitle() === "Arbeitsfläche der Fixture"));
    assert.deepEqual(fremdeAnfragen, []);
    const workspace = webContents.getAllWebContents().find(w => w.getURL() === basis + "/");
    const preloadErrors = [];
    const consoleErrors = [];
    workspace.on("preload-error", (_ev, preloadPath, err) => preloadErrors.push(`${preloadPath}: ${err.message || err}`));
    workspace.on("console-message", (evOrDetails, legacyLevel, legacyMessage) => {
      if (evOrDetails && typeof evOrDetails === "object" && "level" in evOrDetails && "message" in evOrDetails) {
        if (evOrDetails.level === "error") consoleErrors.push(evOrDetails.message);
      } else if (legacyLevel === 3) {
        consoleErrors.push(String(legacyMessage));
      }
    });
    await pruefeMikrofon(workspace, basis, warten);
    await workspace.executeJavaScript('document.documentElement.lang = "de"');
    await warten("Tray auf Deutsch synchronisiert", () => trayMenu.items.some(eintrag => eintrag.label === "Im Browser öffnen"));
    await workspace.executeJavaScript('document.documentElement.lang = "en"');
    await warten("Tray auf Englisch zurücksynchronisiert", () => trayMenu.items.some(eintrag => eintrag.label === "Open in Browser"));
    assert.deepEqual(preloadErrors, [], "preload errors in workspace");
    assert.deepEqual(consoleErrors, [], "console errors in workspace");
    const browserEintrag = trayMenu.items.find(eintrag => eintrag.label === "Open in Browser");
    assert.ok(browserEintrag);
    browserEintrag.click();
    await warten("Tray öffnet Browser-Anmeldung", async () => (await zustand()).loginMode === "browser" && await sichtbar());
    await senden(fremdUrl + `/login?token=${token.browser}`);
    await warten("Fremdes Browserziel abgelehnt", async () => (await hinweis()).includes("full login address"));
    assert.deepEqual(browserZiele, []);
    const browserLink = basis + `/login?token=${token.browser}`;
    await senden(browserLink);
    await warten("Browser erhält einmaligen Link", async () => browserZiele.length && !await sichtbar());
    assert.deepEqual(browserZiele, [browserLink]);
    assert.ok((await zustand()).kalnorConnected);
    assert.ok(webContents.getAllWebContents().some(w => w.getURL() === basis + "/" && w.getTitle() === "Arbeitsfläche der Fixture"));
    assert.equal(anfragen.filter(url => url.startsWith("/login?")).length, 4);
    assert.deepEqual(fremdeAnfragen, []);
  } finally {
    for (const dienst of [fake, fremd]) {
      dienst.closeAllConnections();
      dienst.close();
    }
  }
}

if (process.versions.electron) {
  module.exports = verbindungPruefen;
} else {
  const { spawn } = require("node:child_process");
  const test = require("node:test");
  test("Manuelle Anmeldung verlangt kanonischen Host, Port und genau 64 Hexzeichen", () => {
    const { parseLoginUrl } = require(path.join(process.env.KALNOR_TEST_SHELL || __dirname, "verbindung.js"));
    const synthetisch = "0123456789abcdef".repeat(4);
    const mit = (port, inhalt = synthetisch) => `http://kalnor.localhost:${port}/login?token=${inhalt}`;
    for (const port of [1, 8741, 65535]) {
      assert.deepEqual(parseLoginUrl(mit(port), true), { url: mit(port), origin: `http://kalnor.localhost:${port}`, port });
    }
    for (const eingabe of [
      mit(8741, synthetisch.slice(1)), mit(8741, synthetisch + "a"), mit(8741, "g".repeat(64)),
      mit(0), mit("08741"), mit(65536), mit(8741) + "&weiter=probe", mit(8741) + "#probe",
      mit(8741).replace("://", "://beispiel@"), mit(8741) + "\r\n"
    ]) {
      assert.equal(parseLoginUrl(eingabe, true), null);
    }
  });

  test("Verbindungsdialog im echten Electron mit falschem, abgelaufenem und gültigem Link", { timeout: 40000 }, async t => {
    const home = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-verbindung-"));
    t.after(() => fs.rmSync(home, { recursive: true, force: true }));
    fs.writeFileSync(path.join(home, "package.json"), JSON.stringify({ name: "verbindungsprobe", main: "probe.cjs" }));
    fs.writeFileSync(path.join(home, "probe.cjs"), `const { app } = require('electron');\nrequire(${JSON.stringify(__filename)})().then(() => app.exit(0), error => { console.error(error); app.exit(1); });\n`);
    const executable = process.env.ELECTRON_BIN || process.env.PATH.split(path.delimiter).map(dir => path.join(dir, "electron")).find(fs.existsSync);
    assert.ok(executable, "ELECTRON_BIN oder electron im Suchpfad erforderlich");
    const kind = spawn(executable, ["--use-fake-device-for-media-stream", "--ozone-platform=x11", "--disable-gpu", "--disable-background-networking", home], {
      env: { HOME: home, PATH: home, KALNOR_TEST_SHELL: process.env.KALNOR_TEST_SHELL, XDG_RUNTIME_DIR: home, KALNOR_DATA: home, LANG: "C.UTF-8", DISPLAY: process.env.DISPLAY, XAUTHORITY: process.env.XAUTHORITY, DBUS_SESSION_BUS_ADDRESS: "unix:path=/nonexistent/kalnor-test" },
      stdio: ["ignore", "ignore", "pipe"], timeout: 35000
    });
    t.after(() => { if (kind.exitCode === null) kind.kill(); });
    let diagnose = "";
    kind.stderr.on("data", teil => { diagnose += teil; });
    const [code] = await once(kind, "exit");
    for (const zeichen of ["a", "b", "c", "d", "9"]) {
      assert.equal(diagnose.includes(zeichen.repeat(64)), false, "Einmal-Token in der Fehlerausgabe");
    }
    assert.equal(code, 0, diagnose);
  });
}
