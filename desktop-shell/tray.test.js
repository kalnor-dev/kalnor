"use strict";

// Exercise the native event contract on every host. The Linux smoke test also uses real Electron.
const assert = require("node:assert/strict");
const { EventEmitter } = require("node:events");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { installTray } = require("./tray");

for (const [platform, expectedIcon] of [["linux", "icon.png"], ["win32", "tray.ico"], ["darwin", "trayTemplate.png"]]) {
  test(`${platform} tray opens one window, keeps drafts on close, and permits explicit quit`, async () => {
    let tray, win, creations = 0, browser = 0, prevented = 0, restores = 0, focus = 0;
    const app = new EventEmitter();
    const errors = [];
    app.quit = () => app.emit("before-quit");
    class Tray extends EventEmitter {
      constructor(icon) { super(); this.icon = icon; tray = this; }
      setToolTip(text) { this.tip = text; }
      setContextMenu(menu) { this.menu = menu; }
      destroy() { this.destroyed = true; }
    }
    const native = installTray({
      app, Tray, platform, Menu: { buildFromTemplate: items => items },
      getWindow: () => win,
      async createWorkspace() {
        creations++;
        await new Promise(resolve => setImmediate(resolve));
        win = {
          visible: false, draft: "Testentwurf", isDestroyed: () => false, isMinimized: () => true,
          hide() { this.visible = false; }, show() { this.visible = true; },
          focus() { focus++; }, restore() { restores++; }
        };
      },
      async openBrowser() { browser++; },
      reportError: err => errors.push(err)
    });
    assert.equal(tray.tip, "Kalnor");
    assert.equal(path.basename(tray.icon), expectedIcon);
    assert.ok(fs.statSync(tray.icon).size > 0);
    assert.equal(creations, 0);
    assert.equal(tray.listenerCount("click"), platform === "darwin" ? 0 : 1);
    const click = label => tray.menu.find(item => item.label === label).click();
    await click("Open in Browser");
    assert.equal(browser, 1);
    assert.equal(creations, 0);
    await Promise.all([click("Open Desktop App"), native.showWorkspace()]);
    assert.equal(creations, 1);
    assert.equal(win.visible, true);
    assert.equal(restores, focus);
    native.onClose({ preventDefault() { prevented++; } });
    assert.equal(prevented, 1);
    assert.equal(win.visible, false);
    await native.showWorkspace();
    assert.equal(win.visible, true);
    assert.equal(win.draft, "Testentwurf");
    native.setLang("de");
    assert.ok(tray.menu.some(item => item.label === "Desktop-App öffnen"));
    assert.ok(tray.menu.some(item => item.label === "Im Browser öffnen"));
    assert.ok(tray.menu.some(item => item.label === "Desktop beenden"));
    click("Desktop beenden");
    native.onClose({ preventDefault() { assert.fail("Quit was intercepted"); } });
    const lastFocus = focus;
    await native.showWorkspace();
    assert.equal(focus, lastFocus);
    app.emit("will-quit");
    assert.equal(tray.destroyed, true);
    assert.deepEqual(errors, []);
  });
}

test("Retina template, Windows icon resolutions and Linux icon are shipped inside the app", () => {
  const files = require("./package.json").build.files;
  for (const [png, size] of [["trayTemplate.png", 16], ["trayTemplate@2x.png", 32], ["icon.png", 256]]) {
    assert.ok(files.includes(png));
    const bytes = fs.readFileSync(path.join(__dirname, png));
    assert.deepEqual([bytes.readUInt32BE(16), bytes.readUInt32BE(20)], [size, size]);
    assert.equal(bytes[25], 6, "RGBA image");
  }
  assert.ok(files.includes("tray.ico"));
  const win = fs.readFileSync(path.join(__dirname, "tray.ico"));
  assert.equal(win.readUInt16LE(2), 1);
  const sizes = Array.from({ length: win.readUInt16LE(4) }, (_, n) => win[6 + 16 * n] || 256);
  for (const size of [16, 20, 24, 32, 40, 48, 64, 256]) assert.ok(sizes.includes(size));
});
