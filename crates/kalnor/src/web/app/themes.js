// Theme packages are data: only validated colors, paths, and fixed same-origin routes reach the DOM.
// This module never executes package code or accepts arbitrary SVG, HTML, CSS, or resource URLs.

export const THEME_PACKAGE_MAX_BYTES = 64 * 1024;
const ID = /^[a-z][a-z0-9-]{0,47}$/;
const HEX = /^#[0-9a-f]{6}$/i;
const REVISION = /^[0-9a-f]{64}$/;
const PATH = /^[Mm][MmLlHhVvCcSsQqTtAaZz0-9.,+\-\s]*$/;
const SVG_NS = "http://www.w3.org/2000/svg";
const COLOR_ROLES = ["background", "surface", "surface_alt", "hover", "border", "border_strong", "text", "text_muted", "text_subtle", "accent", "accent_hover", "accent_text", "selection", "selection_text", "selection_border", "info", "info_surface", "info_text", "success", "error", "error_surface", "warning", "warning_surface", "diff_add", "diff_add_surface", "diff_remove", "diff_remove_surface"];
const DEFAULT_IDS = new Set(["kalnor-lime-light", "kalnor-lime-dark"]);
const SELECTS = {
  light: ["ein-palette-light", "am-palette-light"],
  dark: ["ein-palette-dark", "am-palette-dark"]
};

function element(tag, className, value) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (value !== undefined) node.textContent = String(value);
  return node;
}

function pathsValid(value) {
  return Array.isArray(value) && value.length > 0 && value.length <= 8 &&
    value.every(path => typeof path === "string" && path.length <= 4096 && PATH.test(path));
}

function iconsValid(icons) {
  return icons && typeof icons === "object" && !Array.isArray(icons) &&
    Object.keys(icons).length <= 80 && Object.entries(icons).every(([id, paths]) => ID.test(id) && pathsValid(paths));
}

/** Checks the catalog shape defensively; the server remains the canonical package validator. */
export function themeCatalogValid(catalog) {
  if (!catalog || !Array.isArray(catalog.themes) || catalog.themes.length > 128 ||
      !Array.isArray(catalog.builtin_ids) || !catalog.builtin_ids.every(id => typeof id === "string" && ID.test(id)) ||
      !iconsValid(catalog.icons || {})) return false;
  const seen = new Set();
  return catalog.themes.every(pack => {
    if (!pack || typeof pack !== "object" || pack.version !== 1 || typeof pack.id !== "string" || !ID.test(pack.id) || typeof pack.name !== "string" ||
        typeof pack.revision !== "string" || !REVISION.test(pack.revision) ||
        !pack.name.length || new TextEncoder().encode(pack.name).length > 80 || /[\u0000-\u001f\u007f]/.test(pack.name) ||
        !["light", "dark"].includes(pack.mode) || seen.has(pack.id) || !pack.colors || typeof pack.colors !== "object" ||
        Array.isArray(pack.colors) || Object.keys(pack.colors).length !== COLOR_ROLES.length || !COLOR_ROLES.every(role => Object.hasOwn(pack.colors, role)) || !Object.values(pack.colors).every(color => typeof color === "string" && HEX.test(color)) ||
        (pack.icons !== undefined && !iconsValid(pack.icons))) return false;
    seen.add(pack.id);
    return true;
  });
}

/** Parses one bounded UTF-8 JSON package. No archive, script, or style content is processed. */
export async function readThemePackage(file) {
  if (!file || !/\.json$/i.test(file.name || "")) throw new Error("Bitte eine Theme-Datei mit der Endung .json auswählen.");
  if (file.size > THEME_PACKAGE_MAX_BYTES) throw new Error("Die Theme-Datei darf höchstens 64 KiB groß sein.");
  const text = await file.text();
  if (new TextEncoder().encode(text).length > THEME_PACKAGE_MAX_BYTES) throw new Error("Die Theme-Datei darf höchstens 64 KiB groß sein.");
  let pack;
  try { pack = JSON.parse(text); } catch { throw new Error("Die Theme-Datei enthält kein gültiges JSON."); }
  if (!pack || typeof pack !== "object" || Array.isArray(pack)) throw new Error("Ein einzelnes Theme-Paket als JSON-Objekt ist erforderlich.");
  return pack;
}

function swatches(pack) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("width", "112");
  svg.setAttribute("height", "20");
  svg.setAttribute("viewBox", "0 0 112 20");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", "Farben für Hintergrund, Text, Akzent und Status");
  ["background", "text", "accent", "success", "error", "warning"].forEach((role, index) => {
    const color = pack.colors[role];
    if (!HEX.test(color || "")) return;
    const rect = document.createElementNS(SVG_NS, "rect");
    rect.setAttribute("x", String(index * 19));
    rect.setAttribute("y", "2");
    rect.setAttribute("width", "16");
    rect.setAttribute("height", "16");
    rect.setAttribute("rx", "3");
    rect.setAttribute("fill", color);
    svg.appendChild(rect);
  });
  return svg;
}

function packageHost() {
  const existing = document.getElementById("theme-packages");
  if (existing) return existing;
  const anchor = document.getElementById("ein-palette-dark");
  const row = anchor && anchor.closest(".ein-zeile");
  if (!row) return null;
  const section = element("section", "ein-gruppe");
  section.id = "theme-packages";
  row.insertAdjacentElement("afterend", section);
  return section;
}

/**
 * Installs theme management using the existing authenticated API wrappers.
 * Stored choices are owned by the caller. A failed operation leaves that choice untouched.
 * reload() ignores superseded responses; refresh() always uses the latest supplied preference.
 */
export async function setupThemePackages({ api, post, notify, registerThemes, onChanged, getPreference }) {
  const host = packageHost();
  const media = typeof window !== "undefined" && typeof window.matchMedia === "function"
    ? window.matchMedia("(prefers-color-scheme: dark)") : null;
  const legacy = new Map();
  for (const ids of Object.values(SELECTS)) {
    for (const id of ids) {
      const select = document.getElementById(id);
      if (select) legacy.set(id, Array.from(select.querySelectorAll("option"), option => option.cloneNode(true)));
    }
  }
  let catalog = { themes: [], builtin_ids: [], icons: {} };
  let generation = 0;
  let busy = false;
  let current = null;
  let rows = null;
  let input = null;
  let importButton = null;
  let restoreButton = null;
  let summary = null;
  let deleteDialog = null;
  let deleteDescription = null;
  let pendingDeletion = null;
  const removalButtons = new Map();

  function preference() {
    return current || getPreference();
  }
  function errorMessage(error) {
    notify(error && typeof error.message === "string" ? error.message : "Theme-Paket konnte nicht verarbeitet werden.");
  }
  function updateButtons() {
    const blocked = busy || pendingDeletion !== null;
    if (importButton) importButton.disabled = blocked;
    if (restoreButton) restoreButton.disabled = blocked;
    const selected = preference();
    for (const [id, button] of removalButtons) {
      const active = id === selected.palette_light || id === selected.palette_dark;
      const standard = DEFAULT_IDS.has(id);
      button.disabled = blocked || active || standard;
      button.title = standard ? "Das Standardpaar bleibt als Rückfall verfügbar." : active ? "Wähle zuerst ein anderes Theme." : catalog.builtin_ids.includes(id) ? "Ausblenden; mitgelieferte Themes lassen sich jederzeit wieder einblenden." : "Installierte Kopie endgültig löschen; die ursprüngliche JSON-Datei bleibt erhalten.";
    }
  }
  function applyIcons() {
    const selected = preference();
    const mode = selected.theme === "system" ? (media && media.matches ? "dark" : "light") : selected.theme;
    const id = mode === "light" ? selected.palette_light : selected.palette_dark;
    const pack = catalog.themes.find(value => value.id === id && value.mode === mode);
    const icons = { ...catalog.icons, ...(pack && pack.icons || {}) };
    for (const [symbolId, paths] of Object.entries(icons)) {
      if (!ID.test(symbolId) || !pathsValid(paths)) continue;
      const symbol = document.getElementById(symbolId);
      if (!symbol || String(symbol.tagName).toLowerCase() !== "symbol") continue;
      const nodes = paths.map(data => {
        const path = document.createElementNS(SVG_NS, "path");
        path.setAttribute("d", data);
        path.setAttribute("fill", "none");
        path.setAttribute("stroke", "currentColor");
        path.setAttribute("stroke-width", "1.75");
        path.setAttribute("stroke-linecap", "round");
        path.setAttribute("stroke-linejoin", "round");
        return path;
      });
      symbol.setAttribute("viewBox", "0 0 24 24");
      symbol.replaceChildren(...nodes);
    }
  }
  function refresh(value) {
    current = { ...value };
    let sheet = document.getElementById("theme-pack-styles");
    if (!sheet) {
      sheet = element("link");
      sheet.id = "theme-pack-styles";
      sheet.setAttribute("rel", "stylesheet");
      document.head.appendChild(sheet);
    }
    const light = ID.test(current.palette_light || "") ? current.palette_light : "kalnor-lime-light";
    const dark = ID.test(current.palette_dark || "") ? current.palette_dark : "kalnor-lime-dark";
    const href = "/api/settings/themes/style.css?light=" + encodeURIComponent(light) + "&dark=" + encodeURIComponent(dark);
    if (sheet.getAttribute("href") !== href) sheet.setAttribute("href", href);
    for (const [mode, ids] of Object.entries(SELECTS)) {
      for (const id of ids) {
        const select = document.getElementById(id);
        if (select) select.value = mode === "light" ? current.palette_light : current.palette_dark;
      }
    }
    applyIcons();
    updateButtons();
  }
  function fillSelects() {
    const builtin = new Set(catalog.builtin_ids);
    for (const [mode, ids] of Object.entries(SELECTS)) {
      for (const id of ids) {
        const select = document.getElementById(id);
        if (!select) continue;
        const groups = [];
        for (const [label, filter] of [["Kalnor", pack => builtin.has(pack.id)], ["Eigene Pakete", pack => !builtin.has(pack.id)]]) {
          const group = element("optgroup");
          group.label = label;
          for (const pack of catalog.themes.filter(pack => pack.mode === mode && filter(pack))) {
            const option = element("option", "", pack.name);
            option.value = pack.id;
            group.appendChild(option);
          }
          if (group.children.length) groups.push(group);
        }
        const older = element("optgroup");
        older.label = "Bisherige Paletten";
        for (const option of legacy.get(id) || []) {
          if (!catalog.themes.some(pack => pack.id === option.value)) older.appendChild(option.cloneNode(true));
        }
        if (older.children.length) groups.push(older);
        select.replaceChildren(...groups);
      }
    }
  }
  async function mutate(action, message) {
    if (busy || pendingDeletion !== null) return;
    busy = true;
    updateButtons();
    try {
      await action();
      await reload();
      await onChanged();
      notify(message);
    } catch (error) {
      // A server-side write may already have completed before an I/O or transport error.
      // Reload the authoritative catalog without changing the user's selected palette.
      try { await reload(); } catch { /* Keep the last complete catalog if it is unavailable. */ }
      errorMessage(error);
    } finally { busy = false; updateButtons(); }
  }
  function removalAllowed(id) {
    const selected = preference();
    return !DEFAULT_IDS.has(id) && id !== selected.palette_light && id !== selected.palette_dark;
  }
  function closeDeleteDialog() {
    pendingDeletion = null;
    if (deleteDialog && deleteDialog.open) deleteDialog.close();
    updateButtons();
  }
  function requestDeletion(pack) {
    if (typeof pack.revision !== "string" || !REVISION.test(pack.revision)) {
      notify("Der Paketstand ist unbekannt. Bitte lade die Theme-Liste neu. Das Paket wurde nicht gelöscht.");
      return;
    }
    if (busy || pendingDeletion !== null || !removalAllowed(pack.id)) return;
    if (!deleteDialog || typeof deleteDialog.showModal !== "function") {
      notify("Dieser Browser kann den Löschdialog nicht öffnen. Das Paket wurde nicht gelöscht.");
      return;
    }
    pendingDeletion = pack;
    deleteDescription.textContent = "Die in Kalnor installierte Kopie von „" + pack.name + "“ wird gelöscht. Deine ursprüngliche JSON-Datei bleibt erhalten. Du kannst das Paket vorher exportieren und später erneut importieren.";
    try {
      deleteDialog.showModal();
      updateButtons();
    } catch (error) {
      pendingDeletion = null;
      updateButtons();
      errorMessage(error);
    }
  }
  function createDeleteDialog() {
    const dialog = element("dialog", "dialog dialog-mittel-klein");
    dialog.id = "theme-package-delete-dialog";
    dialog.setAttribute("aria-labelledby", "theme-package-delete-title");
    dialog.setAttribute("aria-describedby", "theme-package-delete-description");
    const header = element("header", "dialog-kopf");
    const title = element("h2", "", "Theme-Paket löschen?");
    title.id = "theme-package-delete-title";
    header.appendChild(title);
    const body = element("div", "dialog-koerper");
    deleteDescription = element("p");
    deleteDescription.id = "theme-package-delete-description";
    body.appendChild(deleteDescription);
    const footer = element("footer", "dialog-fuss");
    const actions = element("div", "dialog-knoepfe");
    const cancel = element("button", "knopf", "Abbrechen");
    cancel.type = "button";
    cancel.autofocus = true;
    cancel.addEventListener("click", closeDeleteDialog);
    const confirm = element("button", "knopf gefahr", "Paket löschen");
    confirm.id = "theme-package-delete-confirm";
    confirm.type = "button";
    confirm.addEventListener("click", async () => {
      const pack = pendingDeletion;
      if (!pack || busy) return;
      if (!removalAllowed(pack.id)) {
        closeDeleteDialog();
        notify("Wähle zuerst ein anderes Theme. Das Paket wurde nicht gelöscht.");
        return;
      }
      closeDeleteDialog();
      await mutate(() => post("/api/settings/themes/remove", { id: pack.id, revision: pack.revision }), "Installiertes Theme-Paket gelöscht.");
    });
    actions.append(cancel, confirm);
    footer.appendChild(actions);
    const content = element("div", "dialog-form");
    content.append(header, body, footer);
    dialog.appendChild(content);
    dialog.addEventListener("cancel", event => { event.preventDefault(); closeDeleteDialog(); });
    dialog.addEventListener("close", () => { pendingDeletion = null; updateButtons(); });
    document.body.appendChild(dialog);
    return dialog;
  }
  async function exportPackage(pack) {
    try {
      const exported = await api("/api/settings/themes/" + encodeURIComponent(pack.id) + "/export");
      const blob = new Blob([JSON.stringify(exported, null, 2) + "\n"], { type: "application/json" });
      const url = URL.createObjectURL(blob);
      const link = element("a");
      link.href = url;
      link.download = pack.id + ".kalnor-theme.json";
      document.body.appendChild(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch (error) { errorMessage(error); }
  }
  function renderRows() {
    if (!rows) return;
    const children = [];
    removalButtons.clear();
    if (summary) summary.textContent = "Verfügbare Pakete (" + catalog.themes.length + ")";
    const builtin = new Set(catalog.builtin_ids);
    for (const pack of catalog.themes) {
      const row = element("div", "ein-zeile");
      const description = element("div", "ein-text");
      description.appendChild(element("strong", "ein-name", pack.name));
      description.appendChild(element("p", "ein-hilfe", (pack.mode === "light" ? "Hell" : "Dunkel") + " · " + (builtin.has(pack.id) ? "Mitgeliefert" : "Importiert")));
      description.appendChild(swatches(pack));
      const actions = element("div", "ein-steuer theme-package-actions");
      const download = element("button", "knopf", "Exportieren");
      download.type = "button";
      download.addEventListener("click", () => exportPackage(pack));
      const isBuiltin = builtin.has(pack.id);
      const remove = element("button", "knopf", isBuiltin ? "Ausblenden" : "Paket löschen");
      remove.type = "button";
      remove.addEventListener("click", () => {
        if (!removalAllowed(pack.id)) return;
        if (typeof pack.revision !== "string" || !REVISION.test(pack.revision)) {
          notify("Der Paketstand ist unbekannt. Bitte lade die Theme-Liste neu.");
          return;
        }
        return isBuiltin
          ? mutate(() => post("/api/settings/themes/remove", { id: pack.id, revision: pack.revision }), "Theme ausgeblendet.")
          : requestDeletion(pack);
      });
      removalButtons.set(pack.id, remove);
      actions.append(download, remove);
      row.append(description, actions);
      children.push(row);
    }
    rows.replaceChildren(...children);
    updateButtons();
  }
  async function reload() {
    const request = ++generation;
    const next = await api("/api/settings/themes");
    if (request !== generation) return;
    if (!themeCatalogValid(next)) throw new Error("Der Theme-Katalog ist ungültig.");
    catalog = next;
    registerThemes(catalog.themes);
    fillSelects();
    current = { ...getPreference() };
    renderRows();
    refresh(current);
  }

  if (host) {
    const heading = element("h3", "ein-gruppe-titel", "Theme-Pakete");
    const help = element("p", "ein-hilfe", "Eigene Farben und Symbole als JSON-Paket importieren oder exportieren. Mitgelieferte Themes kannst du ausblenden und jederzeit wieder einblenden. Bei eigenen Paketen wird die installierte Kopie nach Rückfrage gelöscht. Ein Export dient als Vorlage: Vergib dafür eine eigene ID mit dem Präfix user-. VS-Code-Themes und CSS-Dateien werden nicht importiert.");
    const controls = element("div", "theme-package-controls");
    input = element("input", "eingabe");
    input.id = "theme-package-file";
    input.type = "file";
    input.accept = ".json,application/json";
    input.setAttribute("aria-label", "Theme-Paket als JSON auswählen");
    importButton = element("button", "knopf", "Importieren");
    importButton.type = "button";
    importButton.addEventListener("click", () => mutate(async () => {
      const pack = await readThemePackage(input.files && input.files[0]);
      if (typeof pack.id !== "string" || !pack.id.startsWith("user-") || !ID.test(pack.id)) {
        throw new Error("Eigene Theme-Pakete benötigen eine ID mit dem Präfix user-, zum Beispiel user-mein-theme.");
      }
      await post("/api/settings/themes/import", pack);
      input.value = "";
    }, "Theme-Paket importiert."));
    restoreButton = element("button", "knopf", "Mitgelieferte Themes wieder einblenden");
    restoreButton.type = "button";
    restoreButton.addEventListener("click", () => mutate(() => post("/api/settings/themes/restore", {}), "Mitgelieferte Themes wieder eingeblendet."));
    controls.append(input, importButton, restoreButton);
    rows = element("div");
    rows.id = "theme-package-list";
    const details = element("details");
    summary = element("summary", "ein-name", "Verfügbare Pakete");
    details.append(summary, rows);
    host.replaceChildren(heading, help, controls, details);
    deleteDialog = createDeleteDialog();
  }
  if (media && typeof media.addEventListener === "function") media.addEventListener("change", applyIcons);
  const manager = { refresh, reload };
  await reload();
  return manager;
}
