"use strict";

// Native desktop lifecycle. Only the main process can open local resources or quit.
const path = require("node:path");
const { normalizeLang, t } = require("./i18n");

/** Retains the native tray and the workspace (including drafts) across ordinary window closes. */
function installTray({ app, Tray, Menu, platform, lang = "en", getWindow, createWorkspace, openBrowser, reportError }) {
  const icon = platform === "win32" ? "tray.ico" : platform === "darwin" ? "trayTemplate.png" : "icon.png";
  const tray = new Tray(path.join(__dirname, icon));
  let currentLang = normalizeLang(lang);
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

  function updateMenu() {
    tray.setContextMenu(Menu.buildFromTemplate([
      { label: t(currentLang, "tray.open_desktop"), click: showWorkspace },
      { label: t(currentLang, "tray.open_browser"), click: () => openBrowser().catch(reportError) },
      { type: "separator" },
      { label: t(currentLang, "tray.quit"), click: () => app.quit() }
    ]));
  }

  tray.setToolTip("Kalnor");
  updateMenu();
  // On macOS a click opens the native menu. Windows and SNI hosts can activate directly.
  if (platform !== "darwin") tray.on("click", showWorkspace);
  app.on("before-quit", () => { quitting = true; });
  app.on("will-quit", () => tray.destroy());
  return {
    showWorkspace,
    setLang(nextLang) {
      const normalized = normalizeLang(nextLang);
      if (normalized === currentLang) return;
      currentLang = normalized;
      updateMenu();
    },
    onClose(event) {
      if (!quitting) {
        event.preventDefault();
        getWindow().hide();
      }
    }
  };
}

module.exports = { installTray };
