"use strict";

const $ = (id) => document.getElementById(id);

let currentState = null;
let currentLang = "en";
let appliedLang = "";
let draggingSplit = false;

function tr(key, params) {
  return window.KalnorDesktopI18n ? window.KalnorDesktopI18n.t(currentLang, key, params) : key;
}

function applyChromeI18n(lang) {
  const i18n = window.KalnorDesktopI18n;
  const next = i18n ? i18n.normalizeLang(lang) : "en";
  currentLang = next;
  if (appliedLang === next) return;
  appliedLang = next;
  document.documentElement.lang = next;
  document.querySelectorAll("[data-i18n]").forEach((node) => {
    node.textContent = tr(node.dataset.i18n);
  });
  document.querySelectorAll("[data-i18n-title]").forEach((node) => {
    node.title = tr(node.dataset.i18nTitle);
  });
  document.querySelectorAll("[data-i18n-aria-label]").forEach((node) => {
    node.setAttribute("aria-label", tr(node.dataset.i18nAriaLabel));
  });
  document.querySelectorAll("[data-i18n-placeholder]").forEach((node) => {
    node.placeholder = tr(node.dataset.i18nPlaceholder);
  });
}

let nativeAppearanceRule = null;

/** Apply only opaque color values to a rule in the existing self-hosted stylesheet.
 * No inline style element, style attribute, selector, layout or resource comes from IPC.
 */
function applyAppearanceColors(colors) {
  const names = ["bg", "surface", "surface-2", "hover", "border", "border-strong", "text", "text-2", "text-3", "accent", "ok", "err", "err-hover"];
  const root = document.documentElement;
  const valid = colors && typeof colors === "object" && !Array.isArray(colors) &&
    Object.keys(colors).length === names.length && names.every(name =>
      Object.hasOwn(colors, name) && typeof colors[name] === "string" && /^#[0-9a-f]{6}$/.test(colors[name]));
  if (!valid) {
    delete root.dataset.nativeThemeColors;
    return;
  }
  if (!nativeAppearanceRule) {
    const sheet = Array.from(document.styleSheets || []).find(candidate =>
      typeof candidate.href === "string" && candidate.href.endsWith("/chrome.css"));
    if (!sheet) return;
    try {
      const index = sheet.insertRule(":root[data-native-theme-colors][data-resolved-theme] {}", sheet.cssRules.length);
      nativeAppearanceRule = sheet.cssRules[index];
    } catch { return; }
  }
  for (const name of names) nativeAppearanceRule.style.setProperty("--" + name, colors[name]);
  root.dataset.nativeThemeColors = "1";
}

function applyAppearance(value) {
  const root = document.documentElement;
  const appearance = value || {};
  const theme = ["system", "light", "dark"].includes(appearance.theme) ? appearance.theme : "dark";
  const dark = theme === "dark" || (theme === "system" &&
    window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches);
  if (theme === "system") delete root.dataset.theme;
  else root.dataset.theme = theme;
  root.dataset.resolvedTheme = dark ? "dark" : "light";
  const paletteLight = appearance.palette_light || "kalnor-lime-light";
  if (paletteLight !== "werkbuch") root.dataset.paletteLight = paletteLight;
  else delete root.dataset.paletteLight;
  const paletteDark = appearance.palette_dark || "kalnor-lime-dark";
  if (paletteDark !== "slate") root.dataset.paletteDark = paletteDark;
  else delete root.dataset.paletteDark;
  applyAppearanceColors(appearance.colors);
}

function renderTabs(state) {
  const list = $("tabs-list");
  list.replaceChildren();
  for (const tab of state.tabs || []) {
    const chip = document.createElement("div");
    chip.className = "tab-chip";
    chip.role = "tab";
    chip.tabIndex = 0;
    chip.ariaSelected = tab.id === state.activeTabId ? "true" : "false";
    chip.title = tab.url || tab.title || "Tab";

    const title = document.createElement("span");
    title.className = "tab-title";
    title.textContent = tab.title || tab.url || tr("tabs.default_title");
    chip.appendChild(title);

    if (tab.isMuted) {
      const muted = document.createElement("span");
      muted.className = "tab-mute";
      muted.textContent = tr("tabs.muted_badge");
      chip.appendChild(muted);
    }

    const close = document.createElement("button");
    close.className = "tab-close";
    close.type = "button";
    close.title = tr("action.close_tab");
    close.textContent = "×";
    close.addEventListener("click", (ev) => {
      ev.stopPropagation();
      window.kalnorShell.closeTab(tab.id);
    });
    chip.appendChild(close);

    chip.addEventListener("click", () => window.kalnorShell.selectTab(tab.id));
    chip.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        window.kalnorShell.selectTab(tab.id);
      }
    });
    list.appendChild(chip);
  }
}

function render(state) {
  if (!state) return;
  currentState = state;
  applyChromeI18n(state.lang);
  applyAppearance(state.appearance);

  const dialog = $("verbindung");
  const newlyVisible = dialog.hidden && Boolean(state.loginMode);
  dialog.hidden = !state.loginMode;
  document.body.classList.toggle("verbindung-aktiv", Boolean(state.loginMode));
  $("verbindung-submit").textContent = state.loginMode === "browser" ? tr("action.open_in_browser") : tr("action.connect");
  $("verbindung-zurueck").hidden = !state.kalnorConnected;
  $("verbindung-hinweis").textContent = state.loginHint || "";
  if (newlyVisible) $("verbindung-url").focus();

  const dot = $("status-dot");
  dot.dataset.connected = state.kalnorConnected ? "1" : "0";
  const statusLabel = state.statusText || (state.kalnorConnected ? tr("status.connected") : tr("status.disconnected"));
  $("status-text").textContent = statusLabel;
  $("status-text").title = statusLabel;
  $("reconnect-btn").hidden = Boolean(state.kalnorConnected);

  $("browser-tabs-wrap").hidden = !state.browserOpen;
  $("browser-nav-bar").hidden = !state.browserOpen;
  $("split-handle").hidden = !state.browserOpen;

  document.body.classList.toggle("browser-open", state.browserOpen && state.kalnorConnected);
  renderTabs(state);

  const active = (state.tabs || []).find((t) => t.id === state.activeTabId);
  const urlInput = $("url-input");
  if (active && document.activeElement !== urlInput) {
    urlInput.value = active.url || "";
  }

  const muteBtn = $("mute-btn");
  muteBtn.textContent = active && active.isMuted ? tr("action.unmute") : tr("action.mute");

  const dlBtn = $("downloads-btn");
  dlBtn.textContent = state.downloadCount > 0 ? tr("action.downloads_count", { count: state.downloadCount }) : tr("action.downloads");

  const banner = $("agent-banner");
  banner.hidden = !state.agentActive;
  if (state.agentActive) {
    $("agent-label").textContent = state.agentLabel || tr("agent.controlling");
  }
}

$("verbindung-form").addEventListener("submit", async event => {
  event.preventDefault();
  const field = $("verbindung-url");
  const submission = window.kalnorShell.connectLogin(field.value);
  field.value = "";
  $("verbindung-submit").disabled = true;
  try { await submission; } finally {
    $("verbindung-submit").disabled = false;
    if (!$("verbindung").hidden) field.focus();
  }
});
$("verbindung-zurueck").addEventListener("click", () => window.kalnorShell.cancelLogin());
$("reconnect-btn").addEventListener("click", () => window.kalnorShell.reconnectKalnor());
$("new-tab-btn").addEventListener("click", () => window.kalnorShell.newTab());
$("nav-back").addEventListener("click", () => window.kalnorShell.back());
$("nav-forward").addEventListener("click", () => window.kalnorShell.forward());
$("nav-reload").addEventListener("click", () => window.kalnorShell.reload());
$("mute-btn").addEventListener("click", () => {
  if (currentState && currentState.activeTabId) {
    window.kalnorShell.toggleMute(currentState.activeTabId);
  }
});
$("downloads-btn").addEventListener("click", () => window.kalnorShell.openDownloads());
$("stop-agent").addEventListener("click", () => window.kalnorShell.stopAgent());

$("url-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const raw = $("url-input").value.trim();
  if (!raw) return;
  const target = /^https?:\/\//i.test(raw) ? raw : `https://${raw}`;
  window.kalnorShell.navigate(target);
});

$("split-handle").addEventListener("pointerdown", (ev) => {
  draggingSplit = true;
  ev.target.setPointerCapture(ev.pointerId);
});

window.addEventListener("pointermove", (ev) => {
  if (!draggingSplit || !window.innerWidth) return;
  const ratio = Math.min(0.8, Math.max(0.25, (currentState.leftWidth + ev.clientX) / (currentState.leftWidth + window.innerWidth)));
  window.kalnorShell.setSplitRatio(ratio);
});

window.addEventListener("pointerup", () => {
  draggingSplit = false;
});

window.kalnorShell.onFocusAddress(() => {
  $("url-input").focus();
  $("url-input").select();
});
window.kalnorShell.onState(render);
window.kalnorShell.getState().then(render);
if (window.matchMedia) {
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener?.("change", () => {
    if (currentState) applyAppearance(currentState.appearance);
  });
}
