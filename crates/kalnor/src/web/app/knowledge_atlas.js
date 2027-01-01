// Knowledge Atlas workspace helpers: health metrics, backlinks, filtering,
// focused SVG knowledge map, Markdown editor toolbar, [[wikilink]] query detection,
// and grounded "Ask knowledge" prompt builder.
// Strict CSP: plain DOM nodes and textContent only, no raw markup injection.

const SVG_NS = "http://www.w3.org/2000/svg";

function parseIsoDateMs(iso) {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(iso || "").trim());
  if (!m) return null;
  const y = Number(m[1]);
  const mo = Number(m[2]) - 1;
  const d = Number(m[3]);
  const dt = new Date(Date.UTC(y, mo, d));
  if (dt.getUTCFullYear() !== y || dt.getUTCMonth() !== mo || dt.getUTCDate() !== d) return null;
  return dt.getTime();
}

export function todayIsoUtc() {
  const d = new Date();
  const y = String(d.getUTCFullYear()).padStart(4, "0");
  const m = String(d.getUTCMonth() + 1).padStart(2, "0");
  const day = String(d.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

export function addDaysIso(baseIso, days) {
  const ms = parseIsoDateMs(baseIso);
  if (ms === null) return "";
  const dt = new Date(ms + days * 86400000);
  const y = String(dt.getUTCFullYear()).padStart(4, "0");
  const m = String(dt.getUTCMonth() + 1).padStart(2, "0");
  const day = String(dt.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

export function daysUntil(targetIso, todayIso) {
  const target = parseIsoDateMs(targetIso);
  const today = parseIsoDateMs(todayIso || todayIsoUtc());
  if (target === null || today === null) return null;
  return Math.round((target - today) / 86400000);
}

export function noteHealthKind(note, todayIso) {
  if (!note) return "ok";
  if (note.conflict) return "conflict";
  if (note.outdated) return "outdated";
  const d = daysUntil(note.stale_after, todayIso);
  if (d !== null && d < 0) return "outdated";
  if (d !== null && d <= 14) return "due_soon";
  if (note.state === "entwurf" || note.changed_since_confirmation) return "draft";
  return "ok";
}

export function formatStaleBadge(note, todayIso, trFn) {
  const t = typeof trFn === "function" ? trFn : (_k, fb, p) => {
    let s = fb;
    if (p) {
      Object.keys(p).forEach((k) => { s = s.replaceAll(`{${k}}`, String(p[k])); });
    }
    return s;
  };
  const d = daysUntil(note && note.stale_after, todayIso);
  if (d === null) return null;
  if (d < 0) {
    return {
      kind: "outdated",
      text: t("knowledge.atlas.overdue_days", "Overdue {days}d", { days: Math.abs(d) }),
    };
  }
  if (d === 0) {
    return { kind: "due_soon", text: t("knowledge.atlas.due_today", "Due today") };
  }
  if (d <= 14) {
    return {
      kind: "due_soon",
      text: t("knowledge.atlas.due_in_days", "Due in {days}d", { days: d }),
    };
  }
  return null;
}

export function computeHealth(notes, todayIso) {
  const today = todayIso || todayIsoUtc();
  const weekAgo = addDaysIso(today, -7);
  let total = 0;
  let confirmed = 0;
  let drafts = 0;
  let outdated = 0;
  let dueSoon = 0;
  let conflicts = 0;
  let recentWeek = 0;

  for (const n of Array.isArray(notes) ? notes : []) {
    if (!n || n.kind !== "aktuell") continue;
    total += 1;
    if (n.state === "entwurf") drafts += 1;
    else confirmed += 1;
    const d = daysUntil(n.stale_after, today);
    if (n.outdated || (d !== null && d < 0)) outdated += 1;
    else if (d !== null && d <= 14) dueSoon += 1;
    if (n.conflict) conflicts += 1;
    if (n.updated && n.updated >= weekAgo) recentWeek += 1;
  }

  return {
    total,
    confirmed,
    drafts,
    outdated,
    dueSoon,
    attentionDue: outdated + dueSoon,
    conflicts,
    recentWeek,
    today,
  };
}

export function computeBacklinks(notes, targetNote) {
  if (!targetNote) return [];
  const targetName = String(targetNote.name || "").toLowerCase();
  const targetId = String(targetNote.id || "").toLowerCase();
  const targetNoExt = targetId.replace(/\.md$/, "");
  const out = [];
  for (const n of Array.isArray(notes) ? notes : []) {
    if (!n || n.id === targetNote.id || !Array.isArray(n.links)) continue;
    const hits = n.links.some((raw) => {
      const l = String(raw || "").trim().toLowerCase().replace(/\.md$/, "");
      if (!l) return false;
      const stem = l.includes("/") ? l.split("/").pop() : l;
      return l === targetNoExt || l === targetName || stem === targetName;
    });
    if (hits) out.push(n);
  }
  out.sort((a, b) => String(a.title || "").localeCompare(String(b.title || "")));
  return out;
}

export function filterAndSortNotes(notes, opts) {
  const o = opts || {};
  const today = o.today || todayIsoUtc();
  const weekAgo = addDaysIso(today, -7);
  const healthFilter = o.healthFilter || "all";
  const scopeFilter = o.scopeFilter || "all";
  const recentOnly = Boolean(o.recentOnly);
  const sortBy = o.sortBy || "updated";

  const filtered = (Array.isArray(notes) ? notes : []).filter((n) => {
    if (!n) return false;
    if (scopeFilter !== "all" && n.scope !== scopeFilter) return false;
    if (recentOnly && (!n.updated || n.updated < weekAgo)) return false;
    if (healthFilter === "all") return true;
    if (n.kind !== "aktuell") return false;
    if (healthFilter === "confirmed") return n.state === "bestaetigt";
    if (healthFilter === "drafts") return n.state === "entwurf";
    if (healthFilter === "due") {
      const d = daysUntil(n.stale_after, today);
      return Boolean(n.outdated) || (d !== null && d <= 14);
    }
    if (healthFilter === "conflicts") return Boolean(n.conflict);
    return true;
  });

  return filtered.slice().sort((a, b) => {
    if (sortBy === "title") {
      return String(a.title || "").localeCompare(String(b.title || ""));
    }
    if (sortBy === "due") {
      const da = daysUntil(a.stale_after, today);
      const db = daysUntil(b.stale_after, today);
      const va = da === null ? 999999 : da;
      const vb = db === null ? 999999 : db;
      if (va !== vb) return va - vb;
      return String(a.title || "").localeCompare(String(b.title || ""));
    }
    const cmp = String(b.updated || "").localeCompare(String(a.updated || ""));
    return cmp !== 0 ? cmp : String(a.title || "").localeCompare(String(b.title || ""));
  });
}

function worstStatus(items, today) {
  let rank = 0;
  const map = { ok: 0, draft: 1, due_soon: 2, outdated: 3, conflict: 4 };
  const inv = ["ok", "draft", "due_soon", "outdated", "conflict"];
  for (const n of items) {
    const k = noteHealthKind(n, today);
    if ((map[k] || 0) > rank) rank = map[k];
  }
  return inv[rank];
}

function priorityRank(note, today) {
  const map = { conflict: 0, outdated: 1, due_soon: 2, draft: 3, ok: 4 };
  return map[noteHealthKind(note, today)] ?? 4;
}

function shortLabel(text, max) {
  const s = String(text || "").trim();
  return s.length > max ? `${s.slice(0, max - 1)}…` : s;
}

export function buildMapGraph(notes, focus, todayIso, opts) {
  const today = todayIso || todayIsoUtc();
  const labels = (opts && opts.labels) || {};
  const active = (Array.isArray(notes) ? notes : []).filter((n) => n && n.kind === "aktuell");

  if (focus && focus.kind === "note") {
    const center = active.find((n) => n.id === focus.id) || (notes || []).find((n) => n && n.id === focus.id);
    if (center) {
      const seen = new Set([center.id]);
      const neighbors = [];
      for (const bl of computeBacklinks(active, center)) {
        if (!seen.has(bl.id)) {
          seen.add(bl.id);
          neighbors.push({ note: bl, dir: "in" });
        }
      }
      const links = Array.isArray(center.links) ? center.links : [];
      for (const raw of links) {
        const l = String(raw || "").trim().toLowerCase().replace(/\.md$/, "");
        const stem = l.includes("/") ? l.split("/").pop() : l;
        const target = active.find(
          (n) => n.id.toLowerCase().replace(/\.md$/, "") === l || String(n.name || "").toLowerCase() === stem
        );
        if (target && !seen.has(target.id)) {
          seen.add(target.id);
          neighbors.push({ note: target, dir: "out" });
        }
      }
      return {
        mode: "note",
        center: {
          id: center.id,
          label: shortLabel(center.title, 26),
          sub: `${center.scope || ""} · ${neighbors.length}`,
          status: noteHealthKind(center, today),
          target: { kind: "note", id: center.id },
        },
        nodes: neighbors.slice(0, 12).map(({ note, dir }) => ({
          id: note.id,
          label: shortLabel(note.title, 22),
          sub: dir === "in" ? (labels.backlink || "backlink") : (labels.link || "link"),
          status: noteHealthKind(note, today),
          target: { kind: "note", id: note.id },
        })),
      };
    }
  }

  if (focus && focus.kind === "cluster") {
    const key = focus.key;
    const members = active
      .filter((n) => (n.project || n.scope || "general") === key)
      .sort((a, b) => priorityRank(a, today) - priorityRank(b, today) || String(b.updated || "").localeCompare(String(a.updated || "")));
    return {
      mode: "cluster",
      center: {
        id: `cluster:${key}`,
        label: shortLabel(focus.label || key, 24),
        sub: `${members.length} ${labels.notesWord || "notes"}`,
        status: worstStatus(members, today),
        target: null,
      },
      nodes: members.slice(0, 12).map((n) => ({
        id: n.id,
        label: shortLabel(n.title, 22),
        sub: n.scope || "",
        status: noteHealthKind(n, today),
        target: { kind: "note", id: n.id },
      })),
    };
  }

  const clusters = new Map();
  for (const n of active) {
    const key = n.project || n.scope || "general";
    if (!clusters.has(key)) clusters.set(key, []);
    clusters.get(key).push(n);
  }
  const sorted = Array.from(clusters.entries())
    .sort((a, b) => b[1].length - a[1].length || a[0].localeCompare(b[0]))
    .slice(0, 8);

  return {
    mode: "overview",
    center: {
      id: "root",
      label: shortLabel(labels.root || "Knowledge Base", 24),
      sub: `${active.length} ${labels.notesWord || "notes"}`,
      status: worstStatus(active, today),
      target: null,
    },
    nodes: sorted.map(([key, items]) => ({
      id: `cluster:${key}`,
      label: shortLabel(key, 22),
      sub: `${items.length} ${labels.notesWord || "notes"}`,
      status: worstStatus(items, today),
      target: { kind: "cluster", key, label: key },
    })),
  };
}

function svgEl(tag, attrs, text) {
  const el = document.createElementNS(SVG_NS, tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      el.setAttribute(k, String(v));
    }
  }
  if (text !== undefined && text !== null) el.textContent = String(text);
  return el;
}

export function renderKnowledgeMapSvg(container, graph, onSelectNode) {
  while (container.firstChild) container.removeChild(container.firstChild);
  const W = 760;
  const H = 400;
  const cx = W / 2;
  const cy = H / 2;
  const rx = 232;
  const ry = 132;
  const nodes = Array.isArray(graph && graph.nodes) ? graph.nodes : [];

  const svg = svgEl("svg", {
    viewBox: `0 0 ${W} ${H}`,
    class: "w-map-svg",
    role: "img",
    "aria-label": graph && graph.center ? graph.center.label : "Knowledge map",
  });

  const positions = nodes.map((node, idx) => {
    const angle = (Math.PI * 2 * idx) / Math.max(nodes.length, 1) - Math.PI / 2;
    return {
      node,
      x: cx + Math.cos(angle) * rx,
      y: cy + Math.sin(angle) * ry,
    };
  });

  for (const pos of positions) {
    const mx1 = (cx + pos.x) / 2;
    const my1 = cy;
    const mx2 = (cx + pos.x) / 2;
    const my2 = pos.y;
    svg.appendChild(
      svgEl("path", {
        d: `M ${cx} ${cy} C ${mx1} ${my1}, ${mx2} ${my2}, ${pos.x} ${pos.y}`,
        class: `w-map-edge w-map-edge-${pos.node.status || "ok"}`,
      })
    );
  }

  for (const pos of positions) {
    const cw = 176;
    const ch = 52;
    const g = svgEl("g", {
      class: `w-map-node w-map-status-${pos.node.status || "ok"}`,
      role: "button",
      tabindex: "0",
      "aria-label": `${pos.node.label} (${pos.node.sub || ""})`,
    });
    g.appendChild(
      svgEl("rect", {
        x: pos.x - cw / 2,
        y: pos.y - ch / 2,
        width: cw,
        height: ch,
        rx: 10,
        class: "w-map-card",
      })
    );
    g.appendChild(
      svgEl("circle", {
        cx: pos.x - cw / 2 + 16,
        cy: pos.y - 6,
        r: 4.5,
        class: `w-map-dot w-map-dot-${pos.node.status || "ok"}`,
      })
    );
    g.appendChild(
      svgEl(
        "text",
        { x: pos.x - cw / 2 + 28, y: pos.y - 3, class: "w-map-label" },
        pos.node.label
      )
    );
    g.appendChild(
      svgEl(
        "text",
        { x: pos.x - cw / 2 + 28, y: pos.y + 14, class: "w-map-sub" },
        pos.node.sub || ""
      )
    );
    const activate = () => {
      if (typeof onSelectNode === "function" && pos.node.target) {
        onSelectNode(pos.node.target);
      }
    };
    g.addEventListener("click", activate);
    g.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" || ev.key === " ") {
        ev.preventDefault();
        activate();
      }
    });
    svg.appendChild(g);
  }

  if (graph && graph.center) {
    const cw = 200;
    const ch = 60;
    const cg = svgEl("g", { class: "w-map-center" });
    cg.appendChild(
      svgEl("rect", {
        x: cx - cw / 2,
        y: cy - ch / 2,
        width: cw,
        height: ch,
        rx: 14,
        class: "w-map-center-card",
      })
    );
    cg.appendChild(
      svgEl(
        "text",
        { x: cx, y: cy - 4, "text-anchor": "middle", class: "w-map-center-label" },
        graph.center.label
      )
    );
    cg.appendChild(
      svgEl(
        "text",
        { x: cx, y: cy + 15, "text-anchor": "middle", class: "w-map-center-sub" },
        graph.center.sub || ""
      )
    );
    svg.appendChild(cg);
  }

  container.appendChild(svg);
}

export function applyMarkdownToolbar(textarea, action) {
  if (!textarea) return;
  const start = textarea.selectionStart || 0;
  const end = textarea.selectionEnd || 0;
  const val = textarea.value || "";
  const sel = val.slice(start, end);
  let insert = sel;
  let caretStart = start;
  let caretEnd = end;

  if (action === "h2") {
    const text = sel || "Heading";
    insert = `## ${text}`;
    caretStart = start + 3;
    caretEnd = caretStart + text.length;
  } else if (action === "bold") {
    const text = sel || "text";
    insert = `**${text}**`;
    caretStart = start + 2;
    caretEnd = caretStart + text.length;
  } else if (action === "code") {
    if (sel.includes("\n")) {
      insert = "```\n" + sel + "\n```";
      caretStart = start + 4;
      caretEnd = caretStart + sel.length;
    } else {
      const text = sel || "code";
      insert = "`" + text + "`";
      caretStart = start + 1;
      caretEnd = caretStart + text.length;
    }
  } else if (action === "list") {
    const lines = (sel || "Item").split("\n").map((l) => (l.startsWith("- ") ? l : `- ${l}`));
    insert = lines.join("\n");
    caretStart = start;
    caretEnd = start + insert.length;
  } else if (action === "quote") {
    const lines = (sel || "Quote").split("\n").map((l) => (l.startsWith("> ") ? l : `> ${l}`));
    insert = lines.join("\n");
    caretStart = start;
    caretEnd = start + insert.length;
  } else if (action === "wikilink") {
    insert = `[[${sel}`;
    caretStart = start + insert.length;
    caretEnd = caretStart;
  } else {
    return;
  }

  textarea.value = val.slice(0, start) + insert + val.slice(end);
  textarea.selectionStart = caretStart;
  textarea.selectionEnd = caretEnd;
  textarea.focus();
  if (typeof Event === "function") {
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  }
}

export function findWikilinkQuery(value, cursorPos) {
  const text = String(value || "");
  const pos = Math.max(0, Math.min(text.length, Number(cursorPos) || 0));
  const before = text.slice(0, pos);
  const open = before.lastIndexOf("[[");
  if (open < 0) return null;
  const segment = before.slice(open + 2);
  if (segment.includes("]]") || segment.includes("\n") || segment.length > 64) return null;
  return { start: open, end: pos, query: segment };
}

export function buildAskPrompt(question, sources, trFn) {
  const t = typeof trFn === "function" ? trFn : (_k, fb) => fb;
  const q = String(question || "").trim();
  const list = (Array.isArray(sources) ? sources : [])
    .slice(0, 6)
    .map((s) => `- ${s.title || s.name} (${s.id})`)
    .join("\n");
  const header = t(
    "knowledge.atlas.ask_prompt_header",
    "Answer the following question strictly using the attached knowledge base notes. Cite note IDs and short verbatim quotes; state clearly if the notes do not contain the answer."
  );
  return `${header}\n\nQuestion: ${q}${list ? `\n\nSources:\n${list}` : ""}`;
}
