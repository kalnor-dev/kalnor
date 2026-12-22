"use strict";

// Native desktop lifecycle. Only the main process can open local resources or quit.
const path = require("node:path");

/** Retains the native tray and the workspace (including drafts) across ordinary window closes. */
function installTray({ app, Tray, Menu, platform, getWindow, createWorkspace, openBrowser, reportError }) {
  const icon = platform === "win32" ? "tray.ico" : platform === "darwin" ? "trayTemplate.png" : "icon.png";
  const tray = new Tray(path.join(__dirname, icon));
  let opening = null;
  let quitting = false;

  async function showWorkspace() {
    try {
      if (quitting) return;
      if (!getWindow()) {
        opening ??= createWorkspace().finally(() => { opening = null; });
        await opening;
      }
      const win = getWindow();
      if (quitting || !win || win.isDestroyed()) return;
      if (win.isMinimized()) win.restore();
      if (app.dock && !app.dock.isVisible()) await app.dock.show();
      win.show();
      win.focus();
    } catch (error) {
      reportError(error);
    }
  }

  tray.setToolTip("Kalnor");
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: "Desktop-App öffnen", click: showWorkspace },
    { label: "Im Browser öffnen", click: () => openBrowser().catch(reportError) },
    { type: "separator" },
    { label: "Desktop beenden", click: () => app.quit() }
  ]));
  // On macOS a click opens the native menu. Windows and SNI hosts can activate directly.
  if (platform !== "darwin") tray.on("click", showWorkspace);
  app.on("before-quit", () => { quitting = true; });
  app.on("will-quit", () => tray.destroy());
  return {
    showWorkspace,
    onClose(event) {
      if (!quitting) {
        event.preventDefault();
        getWindow().hide();
      }
    }
  };
}

module.exports = { installTray };
