// Strg+K Command-Palette + globale FTS5-Volltextsuche (GET /api/search).
// Reine Logik + CSP-sicherer Dialog-Controller (DOM-Texte nur ueber textContent).

import { byId, clear, cloneIcon, el, formatRelativeTime, tr } from "./dom.js";

const SEARCH_DEBOUNCE_MS = 180;
const SEARCH_LIMIT = 12;

export function buildSearchUrl(query, opts) {
  const q = typeof query === "string" ? query.trim() : "";
  if (!q) {
    return "";
  }
  const params = new URLSearchParams();
  params.set("q", q);
  const limit = opts && Number.isInteger(opts.limit) && opts.limit > 0 ? opts.limit : SEARCH_LIMIT;
  params.set("limit", String(limit));
  if (opts && typeof opts.backend === "string" && opts.backend.trim()) {
    params.set("backend", opts.backend.trim());
  }
  if (opts && typeof opts.project === "string" && opts.project.trim()) {
    params.set("project", opts.project.trim());
  }
  return "/api/search?" + params.toString();
}

export function filterPaletteCommands(commands, query) {
  const list = Array.isArray(commands) ? commands : [];
  const q = typeof query === "string" ? query.trim().toLowerCase() : "";
  if (!q) {
    return list.slice();
  }
  const words = q.split(/\s+/).filter(Boolean);
  return list.filter((cmd) => {
    const haystack = [cmd.title, cmd.subtitle, cmd.keywords]
      .filter(Boolean)
      .join(" ")
      .toLowerCase();
    return words.every((w) => haystack.includes(w));
  });
}

export function buildPaletteItems({ query, searchResults, projects, commands }) {
  const q = typeof query === "string" ? query.trim() : "";
  const items = [];

  const hits = Array.isArray(searchResults) ? searchResults : [];
  if (q && hits.length > 0) {
    hits.forEach((hit) => {
      if (!hit || typeof hit.run_id !== "string") {
        return;
      }
      const meta = [hit.backend, hit.model, hit.cwd, formatRelativeTime(hit.updated_ts || hit.started_ts)]
        .filter((part) => typeof part === "string" && part.trim())
        .join(" · ");
      items.push({
        group: tr("palette.group.conversations", "Conversations"),
        kind: "run",
        id: "run:" + hit.run_id,
        runId: hit.run_id,
        icon: "message",
        title: (hit.task_preview && hit.task_preview.trim()) || tr("inbox.run_fallback", "Run {id}", { id: hit.run_id }),
        subtitle: (hit.snippet && hit.snippet.trim()) || meta,
        meta: meta,
        badge: hit.matched_field === "assistant"
          ? tr("palette.badge.reply", "Reply")
          : hit.matched_field === "task"
            ? tr("palette.badge.prompt", "Prompt")
            : "",
      });
    });
  }

  const projectItems = (Array.isArray(projects) ? projects : []).map((p) => ({
    group: tr("palette.group.projects", "Projects"),
    kind: "project",
    id: "project:" + p.id,
    projectId: p.id,
    project: p,
    icon: p.icon || "folder",
    title: p.name || tr("palette.project_default", "Project"),
    subtitle: p.folder_display || p.folder || tr("palette.no_folder", "No folder"),
    keywords: "project projekt switch wechseln folder ordner " + (p.name || "") + " " + (p.folder_display || p.folder || ""),
  }));
  const matchedProjects = filterPaletteCommands(projectItems, q);
  matchedProjects.forEach((item) => items.push(item));

  const commandItems = filterPaletteCommands(commands, q).map((c) => Object.assign({ group: tr("palette.group.commands", "Commands"), kind: "command" }, c));
  commandItems.forEach((item) => items.push(item));

  return items;
}

export function nextPaletteIndex(current, length, key) {
  if (length <= 0) {
    return -1;
  }
  if (key === "ArrowDown") {
    return current < 0 ? 0 : (current + 1) % length;
  }
  if (key === "ArrowUp") {
    return current <= 0 ? length - 1 : current - 1;
  }
  if (key === "Home") {
    return 0;
  }
  if (key === "End") {
    return length - 1;
  }
  return current;
}

export function createPaletteController(bridge) {
  const dlg = byId("dlg-palette");
  const trigger = byId("palette-knopf");
  const input = byId("palette-eingabe");
  const backendSel = byId("palette-backend");
  const statusEl = byId("palette-status");
  const listEl = byId("palette-liste");

  let activeIndex = 0;
  let currentItems = [];
  let searchResults = [];
  let searchSeq = 0;
  let debounceTimer = null;
  let loading = false;
  let searchError = "";

  function baseCommands() {
    return [
      {
        id: "cmd:new-run",
        icon: "plus",
        title: tr("palette.cmd.new_run", "New run"),
        subtitle: tr("palette.cmd.new_run_sub", "Start a new prompt or chain"),
        keywords: "new neu prompt auftrag start chain kette",
        run: () => bridge.newRun(),
      },
      {
        id: "cmd:terminal",
        icon: "terminal",
        title: tr("palette.cmd.terminal", "Open terminal"),
        subtitle: tr("palette.cmd.terminal_sub", "Show embedded terminal in workspace"),
        keywords: "shell konsole bash fish terminal",
        run: () => bridge.openTerminal(),
      },
      {
        id: "cmd:knowledge",
        icon: "wissen",
        title: tr("palette.cmd.knowledge", "Open knowledge"),
        subtitle: tr("palette.cmd.knowledge_sub", "Search and manage notes"),
        keywords: "notes notizen kalnor knowledge wissen",
        run: () => bridge.navigate("#/wissen"),
      },
      {
        id: "cmd:costs",
        icon: "chart",
        title: tr("palette.cmd.costs", "Costs & quotas"),
        subtitle: tr("palette.cmd.costs_sub", "View usage, tokens, and breakdown"),
        keywords: "costs kosten usage verbrauch quota kontingent money geld usd",
        run: () => bridge.navigate("#/verbrauch"),
      },
      {
        id: "cmd:settings",
        icon: "gear",
        title: tr("palette.cmd.settings", "Open settings"),
        subtitle: tr("palette.cmd.settings_sub", "Backends, tools, standards, and display"),
        keywords: "settings einstellungen config konfig model modell backend",
        run: () => bridge.navigate("#/einstellungen"),
      },
      {
        id: "cmd:theme-light",
        icon: "eye",
        title: tr("palette.cmd.theme_light", "Theme: Light"),
        subtitle: tr("palette.cmd.theme_light_sub", "Switch to the light theme"),
        keywords: "theme design hell light werkbuch",
        run: () => bridge.setTheme("light"),
      },
      {
        id: "cmd:theme-dark",
        icon: "eye",
        title: tr("palette.cmd.theme_dark", "Theme: Dark"),
        subtitle: tr("palette.cmd.theme_dark_sub", "Switch to the dark theme"),
        keywords: "theme design dunkel dark anthrazit slate",
        run: () => bridge.setTheme("dark"),
      },
      {
        id: "cmd:theme-system",
        icon: "eye",
        title: tr("palette.cmd.theme_system", "Theme: System"),
        subtitle: tr("palette.cmd.theme_system_sub", "Follow system light/dark setting"),
        keywords: "theme design system auto automatisch",
        run: () => bridge.setTheme("system"),
      },
    ];
  }

  function render() {
    if (!listEl || !statusEl || !input) {
      return;
    }
    const query = input.value.trim();
    currentItems = buildPaletteItems({
      query,
      searchResults,
      projects: bridge.getProjects(),
      commands: baseCommands(),
    });
    if (activeIndex >= currentItems.length) {
      activeIndex = currentItems.length > 0 ? 0 : -1;
    }
    if (activeIndex < 0 && currentItems.length > 0) {
      activeIndex = 0;
    }

    if (loading && query) {
      statusEl.textContent = tr("palette.searching", "Searching conversations …");
    } else if (searchError) {
      statusEl.textContent = tr("palette.search_failed", "Search failed: {error}", { error: searchError });
    } else if (query) {
      const hitCount = searchResults.length;
      statusEl.textContent =
        hitCount === 0
          ? tr("palette.no_hits", "No conversation hits for \"{query}\"", { query })
          : hitCount === 1
            ? tr("palette.one_hit", "1 conversation hit")
            : tr("palette.many_hits", "{count} conversation hits", { count: hitCount });
    } else {
      statusEl.textContent = tr("palette.hint", "Full-text search across all conversations, projects, and commands");
    }

    clear(listEl);
    if (currentItems.length === 0) {
      listEl.appendChild(el("li", "palette-leer", tr("palette.empty", "No matching entries found.")));
      return;
    }

    let lastGroup = "";
    currentItems.forEach((item, idx) => {
      if (item.group !== lastGroup) {
        lastGroup = item.group;
        const header = el("li", "palette-gruppe", item.group);
        header.role = "presentation";
        listEl.appendChild(header);
      }
      const li = el("li", "palette-eintrag");
      li.role = "presentation";
      const btn = el("button", "palette-zeile" + (idx === activeIndex ? " aktiv" : ""));
      btn.type = "button";
      btn.role = "option";
      btn.ariaSelected = idx === activeIndex ? "true" : "false";
      btn.dataset.index = String(idx);

      const icoSlot = el("span", "palette-ikone");
      icoSlot.appendChild(cloneIcon(item.icon || "search"));
      btn.appendChild(icoSlot);

      const body = el("span", "palette-text");
      const head = el("span", "palette-kopfzeile");
      head.appendChild(el("span", "palette-titel", item.title));
      if (item.badge) {
        head.appendChild(el("span", "palette-marke", item.badge));
      }
      body.appendChild(head);
      if (item.subtitle) {
        body.appendChild(el("span", "palette-untertitel", item.subtitle));
      }
      if (item.kind === "run" && item.meta && item.meta !== item.subtitle) {
        body.appendChild(el("span", "palette-meta", item.meta));
      }
      btn.appendChild(body);

      btn.addEventListener("mouseenter", () => {
        if (activeIndex !== idx) {
          activeIndex = idx;
          syncActiveRow();
        }
      });
      btn.addEventListener("click", () => executeItem(item));
      li.appendChild(btn);
      listEl.appendChild(li);
    });
  }

  function syncActiveRow() {
    if (!listEl) {
      return;
    }
    listEl.querySelectorAll(".palette-zeile").forEach((btn) => {
      const isAkt = Number(btn.dataset.index) === activeIndex;
      btn.classList.toggle("aktiv", isAkt);
      btn.ariaSelected = isAkt ? "true" : "false";
      if (isAkt) {
        btn.scrollIntoView({ block: "nearest" });
      }
    });
  }

  function executeItem(item) {
    if (!item) {
      return;
    }
    close();
    if (item.kind === "run") {
      bridge.openRun(item.runId);
    } else if (item.kind === "project") {
      bridge.selectProject(item.project);
    } else if (item.kind === "command" && typeof item.run === "function") {
      item.run();
    }
  }

  async function runSearch() {
    if (!input) {
      return;
    }
    const q = input.value.trim();
    const backend = backendSel ? backendSel.value : "";
    const url = buildSearchUrl(q, { limit: SEARCH_LIMIT, backend });
    searchSeq += 1;
    const seq = searchSeq;
    if (!url) {
      loading = false;
      searchError = "";
      searchResults = [];
      render();
      return;
    }
    loading = true;
    searchError = "";
    render();
    try {
      const res = await bridge.api(url);
      if (seq !== searchSeq) {
        return;
      }
      searchResults = res && Array.isArray(res.results) ? res.results : [];
      loading = false;
      activeIndex = 0;
      render();
    } catch (err) {
      if (seq !== searchSeq) {
        return;
      }
      loading = false;
      searchResults = [];
      searchError = err && err.message ? err.message : tr("palette.request_failed", "Request failed");
      render();
    }
  }

  function scheduleSearch() {
    window.clearTimeout(debounceTimer);
    if (!input || !input.value.trim()) {
      searchSeq += 1;
      loading = false;
      searchError = "";
      searchResults = [];
      activeIndex = 0;
      render();
      return;
    }
    debounceTimer = window.setTimeout(runSearch, SEARCH_DEBOUNCE_MS);
    render();
  }

  function open() {
    if (!dlg || bridge.isSessionEnded()) {
      return;
    }
    if (dlg.open) {
      close();
      return;
    }
    const otherModal = document.querySelector("dialog[open]");
    if (otherModal && otherModal !== dlg) {
      return;
    }
    activeIndex = 0;
    searchError = "";
    if (input) {
      input.value = "";
    }
    searchResults = [];
    loading = false;
    dlg.showModal();
    render();
    if (input) {
      input.focus();
    }
  }

  function close() {
    window.clearTimeout(debounceTimer);
    if (dlg && dlg.open) {
      dlg.close();
    }
  }

  if (trigger) {
    trigger.addEventListener("click", open);
  }
  if (input) {
    input.addEventListener("input", scheduleSearch);
  }
  if (backendSel) {
    backendSel.addEventListener("change", () => {
      if (input && input.value.trim()) {
        runSearch();
      }
    });
  }
  if (dlg) {
    dlg.addEventListener("keydown", (ev) => {
      if (ev.key === "ArrowDown" || ev.key === "ArrowUp" || ev.key === "Home" || ev.key === "End") {
        if (currentItems.length > 0) {
          ev.preventDefault();
          activeIndex = nextPaletteIndex(activeIndex, currentItems.length, ev.key);
          syncActiveRow();
        }
      } else if (ev.key === "Enter") {
        if (currentItems.length > 0 && activeIndex >= 0 && currentItems[activeIndex]) {
          ev.preventDefault();
          executeItem(currentItems[activeIndex]);
        }
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        close();
      }
    });
    dlg.addEventListener("click", (ev) => {
      if (ev.target === dlg) {
        close();
      }
    });
  }

  document.addEventListener("keydown", (ev) => {
    if (ev.defaultPrevented || bridge.isSessionEnded()) {
      return;
    }
    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && !ev.shiftKey && (ev.key === "k" || ev.key === "K")) {
      ev.preventDefault();
      open();
    }
  });

  return { open, close };
}
