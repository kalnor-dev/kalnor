"use strict";

const { ipcRenderer } = require("electron");

/* The isolated preload arms one microphone request before the normal page
   click or Push-to-Talk pointerdown handler runs. Scripted events and stopping
   a recording never arm it. */
function armDictation(event) {
  const button = event.target?.closest?.("button[data-sprache-feld]");
  if (event.isTrusted && navigator.userActivation.isActive && button && !button.disabled &&
      button.getAttribute("aria-pressed") !== "true" &&
      ["c-prompt", "folge-prompt", "neu-prompt"].includes(button.dataset.spracheFeld)) {
    ipcRenderer.sendSync("workspace:diktat-klick");
  }
}
window.addEventListener("click", armDictation, true);
window.addEventListener("pointerdown", event => {
  if (event.button === 0) armDictation(event);
}, true);
window.addEventListener("kalnor:focus-window", () => ipcRenderer.send("workspace:focus-window"));

/** Convert only opaque computed sRGB colors; package values remain data across IPC. */
function appearanceColor(value) {
  if (typeof value !== "string") return null;
  const color = value.trim().toLowerCase();
  if (/^#[0-9a-f]{6}$/.test(color)) return color;
  const rgb = /^rgb\(\s*(\d{1,3})[ ,]+(\d{1,3})[ ,]+(\d{1,3})\s*\)$/.exec(color);
  if (!rgb || rgb.slice(1).some(value => Number(value) > 255)) return null;
  return "#" + rgb.slice(1).map(value => Number(value).toString(16).padStart(2, "0")).join("");
}

/** Project existing page colors onto fixed chrome roles, including remote harnesses. */
function workspaceAppearance() {
  const root = document.documentElement;
  if (!root || !["light", "dark"].includes(root.dataset.resolvedTheme)) return null;
  const roles = {
    "bg": "bg", "surface": "flaeche", "surface-2": "flaeche_2", "hover": "hover",
    "border": "rand", "border-strong": "rand_bedienelement", "text": "text",
    "text-2": "text_2", "text-3": "text_3", "accent": "akzent", "ok": "ok",
    "err": "fehler", "err-hover": "fehler"
  };
  const computed = window.getComputedStyle(root);
  const colors = {};
  for (const [chrome, web] of Object.entries(roles)) {
    const color = appearanceColor(computed.getPropertyValue("--" + web));
    if (!color) return null;
    colors[chrome] = color;
  }
  return {
    theme: root.dataset.resolvedTheme,
    palette_light: root.dataset.paletteLight || "werkbuch",
    palette_dark: root.dataset.paletteDark || "slate",
    colors
  };
}

let appearanceScheduled = false;
function sendWorkspaceAppearance() {
  if (appearanceScheduled) return;
  appearanceScheduled = true;
  window.requestAnimationFrame(() => {
    appearanceScheduled = false;
    const appearance = workspaceAppearance();
    if (appearance) ipcRenderer.send("workspace:appearance-changed", appearance);
  });
}

window.addEventListener("kalnor:appearance-changed", sendWorkspaceAppearance);
window.addEventListener("focus", sendWorkspaceAppearance);
ipcRenderer.on("workspace:appearance-request", sendWorkspaceAppearance);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) sendWorkspaceAppearance();
});
document.addEventListener("load", event => {
  if (event.target?.id === "theme-pack-styles") sendWorkspaceAppearance();
}, true);
window.addEventListener("DOMContentLoaded", () => {
  const root = document.documentElement;
  if (root) new MutationObserver(sendWorkspaceAppearance).observe(root, {
    attributes: true,
    attributeFilter: ["data-theme", "data-resolved-theme", "data-palette-light", "data-palette-dark"]
  });
  sendWorkspaceAppearance();
});

window.addEventListener("DOMContentLoaded", async () => {
  // Sandboxed Electron preload scripts may only require("electron").
  const normalizeWorkspaceLang = (raw) => typeof raw === "string" &&
    (raw.trim().toLowerCase() === "de" || raw.trim().toLowerCase().startsWith("de-") || raw.trim().toLowerCase().startsWith("de_"))
    ? "de" : "en";
  const WORKSPACE_TEXT = {
    en: {
      open_prompt_first: "Open a prompt field first.",
      select_visible_text: "Select visible text in the browser on the right.",
      annotation_prefix: "Browser note",
      annotation_comment: "Comment",
      capture_failed: "Could not capture the browser view."
    },
    de: {
      open_prompt_first: "Öffne zuerst ein Auftragsfeld.",
      select_visible_text: "Markiere sichtbaren Text im rechten Browser.",
      annotation_prefix: "Browser-Anmerkung",
      annotation_comment: "Kommentar",
      capture_failed: "Die Browseransicht konnte nicht übernommen werden."
    }
  };
  const workspaceText = (key) => WORKSPACE_TEXT[normalizeWorkspaceLang(document.documentElement?.lang)][key];
  const sendWorkspaceLang = () => {
    const root = document.documentElement;
    if (!root) return;
    ipcRenderer.send("workspace:lang-changed", normalizeWorkspaceLang(root.lang));
  };
  document.addEventListener("kalnor:lang-changed", sendWorkspaceLang);
  if (document.documentElement) {
    new MutationObserver(sendWorkspaceLang).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["lang"]
    });
  }
  sendWorkspaceLang();
  const button = document.getElementById("desktop-browser-knopf");
  if (!button) return;
  const open = await ipcRenderer.invoke("workspace:browser", "status");
  if (typeof open !== "boolean") return;
  const anchorButton = document.getElementById("browser-anmerken");
  const imageButton = document.getElementById("browser-bild");
  const status = document.getElementById("browser-meldung");
  const update = (value) => {
    button.setAttribute("aria-pressed", String(value));
    if (anchorButton && imageButton && status) {
      anchorButton.hidden = !value;
      imageButton.hidden = !value;
      status.textContent = "";
    }
  };
  async function insert(action, point) {
    if (!status) return;
    const field = ["folge-prompt", "c-prompt"].map(id => document.getElementById(id))
      .find(el => el && !el.disabled && el.getClientRects().length);
    if (!field) {
      status.textContent = workspaceText("open_prompt_first");
      return;
    }
    const original = field.value;
    const location = window.location.href;
    try {
      const material = await ipcRenderer.invoke("workspace:browser", action, point);
      if (field.value !== original || window.location.href !== location || !field.getClientRects().length) return;
      if (!material) {
        status.textContent = workspaceText("select_visible_text");
        return;
      }
      if (action === "anchor") {
        const text = `\n[${workspaceText("annotation_prefix")}] ${JSON.stringify(material)}\n${workspaceText("annotation_comment")}: `;
        field.setRangeText(text, field.selectionStart, field.selectionStart, "end");
        field.dispatchEvent(new Event("input", { bubbles: true }));
      } else {
        const input = document.getElementById(field.id.replace("-prompt", "-datei"));
        const transfer = new DataTransfer();
        transfer.items.add(new File([material], "browser-" + Date.now() + ".png", { type: "image/png" }));
        input.files = transfer.files;
        input.dispatchEvent(new Event("change", { bubbles: true }));
      }
      status.textContent = "";
      field.focus();
    } catch {
      status.textContent = workspaceText("capture_failed");
    }
  }
  ipcRenderer.on("workspace:browser-selection", (_event, action, point) => insert(action, point));
  anchorButton?.addEventListener("click", () => insert("anchor"));
  imageButton?.addEventListener("click", () => insert("screenshot"));
  update(open);
  button.hidden = false;
  ipcRenderer.on("workspace:browser-state", (_event, value) => update(value));
  button.addEventListener("click", () => ipcRenderer.invoke("workspace:browser", "toggle"));
});
