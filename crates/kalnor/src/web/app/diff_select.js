// Selektiver Diff-Viewer (Partial Apply pro Datei & pro Hunk) + Inline-Hunk-Kommentare.
// Backend-Vertrag: POST /api/runs/{id}/changes/apply mit { state_hash, files?, hunks?, force_conflicts? }.
// Regel aus aenderungen.rs: Ein Pfad darf niemals zugleich in files und hunks stehen.

import { byId, el, tr } from "./dom.js";

export function createDiffSelection(entries) {
  const list = Array.isArray(entries) ? entries : [];
  const eligible = new Set();
  const conflictPaths = new Set();
  const hunkCounts = new Map();
  list.forEach((e) => {
    if (!e || typeof e.path !== "string") {
      return;
    }
    if (e.blocked || e.ignored) {
      return;
    }
    eligible.add(e.path);
    if (e.conflict) {
      conflictPaths.add(e.path);
    }
    if (typeof e.hunk_count === "number" && e.hunk_count >= 0) {
      hunkCounts.set(e.path, e.hunk_count);
    }
  });
  return {
    eligible,
    conflictPaths,
    hunkCounts,
    selectedFiles: new Set(eligible),
    selectedHunks: new Map(),
    knownHunks: new Map(),
  };
}

export function registerFileHunks(sel, path, hunks) {
  if (!sel || !sel.eligible.has(path)) {
    return;
  }
  const indices = (Array.isArray(hunks) ? hunks : [])
    .map((h, i) => (h && Number.isInteger(h.index) ? h.index : i))
    .sort((a, b) => a - b);
  sel.knownHunks.set(path, indices);
  sel.hunkCounts.set(path, indices.length);
  if (sel.selectedHunks.has(path)) {
    const valid = new Set(indices);
    const filtered = new Set([...sel.selectedHunks.get(path)].filter((idx) => valid.has(idx)));
    if (filtered.size === 0) {
      sel.selectedHunks.delete(path);
    } else if (indices.length > 0 && filtered.size === indices.length) {
      sel.selectedHunks.delete(path);
      sel.selectedFiles.add(path);
    } else {
      sel.selectedHunks.set(path, filtered);
    }
  }
}

export function getFileCheckState(sel, path) {
  if (!sel || !sel.eligible.has(path)) {
    return { checked: false, indeterminate: false };
  }
  if (sel.selectedFiles.has(path)) {
    return { checked: true, indeterminate: false };
  }
  const partial = sel.selectedHunks.get(path);
  if (partial && partial.size > 0) {
    return { checked: false, indeterminate: true };
  }
  return { checked: false, indeterminate: false };
}

export function isHunkSelected(sel, path, hunkIndex) {
  if (!sel || !sel.eligible.has(path)) {
    return false;
  }
  if (sel.selectedFiles.has(path)) {
    return true;
  }
  const partial = sel.selectedHunks.get(path);
  return Boolean(partial && partial.has(hunkIndex));
}

export function toggleFileSelection(sel, path, checked) {
  if (!sel || !sel.eligible.has(path)) {
    return;
  }
  sel.selectedHunks.delete(path);
  if (checked) {
    sel.selectedFiles.add(path);
  } else {
    sel.selectedFiles.delete(path);
  }
}

export function toggleAllSelection(sel, checked) {
  if (!sel) {
    return;
  }
  sel.selectedHunks.clear();
  sel.selectedFiles.clear();
  if (checked) {
    sel.eligible.forEach((p) => sel.selectedFiles.add(p));
  }
}

export function toggleHunkSelection(sel, path, hunkIndex, checked, allIndices) {
  if (!sel || !sel.eligible.has(path)) {
    return;
  }
  const known = Array.isArray(allIndices) && allIndices.length > 0
    ? allIndices.slice().sort((a, b) => a - b)
    : (sel.knownHunks.get(path) || [hunkIndex]).slice().sort((a, b) => a - b);
  sel.knownHunks.set(path, known);

  let set;
  if (sel.selectedFiles.has(path)) {
    set = new Set(known);
    sel.selectedFiles.delete(path);
  } else {
    set = new Set(sel.selectedHunks.get(path) || []);
  }
  if (checked) {
    set.add(hunkIndex);
  } else {
    set.delete(hunkIndex);
  }
  if (set.size === 0) {
    sel.selectedHunks.delete(path);
    sel.selectedFiles.delete(path);
  } else if (known.length > 0 && set.size >= known.length && known.every((idx) => set.has(idx))) {
    sel.selectedHunks.delete(path);
    sel.selectedFiles.add(path);
  } else {
    sel.selectedHunks.set(path, set);
  }
}

export function summarizeSelection(sel) {
  if (!sel) {
    return {
      eligibleCount: 0,
      wholeFilesCount: 0,
      partialFilesCount: 0,
      selectedHunksCount: 0,
      touchedFilesCount: 0,
      selectedConflicts: [],
      anySelected: false,
      allSelected: false,
    };
  }
  const wholeFilesCount = sel.selectedFiles.size;
  let partialFilesCount = 0;
  let selectedHunksCount = 0;
  const selectedConflicts = [];

  sel.selectedFiles.forEach((p) => {
    if (sel.conflictPaths.has(p)) {
      selectedConflicts.push(p);
    }
  });
  sel.selectedHunks.forEach((set, p) => {
    if (set.size > 0) {
      partialFilesCount += 1;
      selectedHunksCount += set.size;
      if (sel.conflictPaths.has(p)) {
        selectedConflicts.push(p);
      }
    }
  });

  const touchedFilesCount = wholeFilesCount + partialFilesCount;
  const eligibleCount = sel.eligible.size;
  const allSelected = eligibleCount > 0 && wholeFilesCount === eligibleCount && partialFilesCount === 0;
  return {
    eligibleCount,
    wholeFilesCount,
    partialFilesCount,
    selectedHunksCount,
    touchedFilesCount,
    selectedConflicts,
    anySelected: touchedFilesCount > 0,
    allSelected,
  };
}

export function buildPartialApplyPayload(stateHash, sel, forceConflicts) {
  const summary = summarizeSelection(sel);
  if (!summary.anySelected) {
    return null;
  }
  const body = {};
  if (typeof stateHash === "string" && stateHash) {
    body.state_hash = stateHash;
  }
  if (forceConflicts) {
    body.force_conflicts = true;
  }
  const files = [...sel.selectedFiles].sort();
  const hunks = {};
  let hasHunks = false;
  sel.selectedHunks.forEach((set, path) => {
    if (sel.selectedFiles.has(path) || set.size === 0) {
      return;
    }
    hunks[path] = [...set].sort((a, b) => a - b);
    hasHunks = true;
  });
  if (files.length > 0) {
    body.files = files;
  }
  if (hasHunks) {
    body.hunks = hunks;
  }
  return body;
}

export function formatSelectionLabel(summary) {
  if (!summary || !summary.anySelected) {
    return tr("diff.apply_selection", "Apply selection");
  }
  const parts = [];
  if (summary.wholeFilesCount > 0) {
    parts.push(
      summary.wholeFilesCount === 1
        ? tr("diff.one_file", "1 file")
        : tr("diff.many_files", "{count} files", { count: summary.wholeFilesCount })
    );
  }
  if (summary.selectedHunksCount > 0) {
    parts.push(
      summary.selectedHunksCount === 1
        ? tr("diff.one_hunk", "1 hunk")
        : tr("diff.many_hunks", "{count} hunks", { count: summary.selectedHunksCount })
    );
  }
  return tr("diff.selection_label", "Selection ({parts})", { parts: parts.join(", ") });
}

export function formatLineRef(path, startLine, endLine, side) {
  const cleanPath = String(path || "").trim();
  const s = Number.isInteger(startLine) && startLine > 0 ? startLine : 1;
  const e = Number.isInteger(endLine) && endLine > 0 ? endLine : s;
  const lo = Math.min(s, e);
  const hi = Math.max(s, e);
  const range = lo === hi ? "L" + lo : "L" + lo + "-L" + hi;
  const suffix = side === "old" ? " (old)" : "";
  return cleanPath + ":" + range + suffix;
}

export function formatLineQuotePrompt(path, startLine, endLine, side, lines) {
  const ref = formatLineRef(path, startLine, endLine, side);
  const snippet = (Array.isArray(lines) ? lines : [])
    .slice(0, 12)
    .map((l) => String(l || ""))
    .join("\n");
  if (!snippet) {
    return "`" + ref + "` ";
  }
  return "`" + ref + "`\n```diff\n" + snippet + "\n```\n";
}

export function computeLineRange(anchorIdx, targetIdx, rows) {
  const list = Array.isArray(rows) ? rows : [];
  if (list.length === 0) {
    return null;
  }
  const a = Math.max(0, Math.min(list.length - 1, anchorIdx));
  const b = Math.max(0, Math.min(list.length - 1, targetIdx));
  const from = Math.min(a, b);
  const to = Math.max(a, b);
  const slice = list.slice(from, to + 1);
  const newLines = slice.map((r) => r.newLine).filter((n) => Number.isInteger(n) && n > 0);
  const oldLines = slice.map((r) => r.oldLine).filter((n) => Number.isInteger(n) && n > 0);
  const side = newLines.length > 0 ? "new" : "old";
  const nums = side === "new" ? newLines : oldLines;
  if (nums.length === 0) {
    return null;
  }
  const startLine = Math.min(...nums);
  const endLine = Math.max(...nums);
  const snippetLines = slice.map((r) => (r.kind || " ") + " " + (r.text || ""));
  return { from, to, startLine, endLine, side, snippetLines };
}

export function formatHunkCommentPrompt(path, hunk) {
  const cleanPath = String(path || "").trim();
  const oldStart = hunk && typeof hunk.old_start === "number" ? hunk.old_start : 1;
  const newStart = hunk && typeof hunk.new_start === "number" ? hunk.new_start : 1;
  const lines = hunk && Array.isArray(hunk.lines) ? hunk.lines : [];
  const oldLen = lines.filter((l) => l && l.kind !== "+").length;
  const newLen = lines.filter((l) => l && l.kind !== "-").length;
  const header = "@@ -" + oldStart + "," + oldLen + " +" + newStart + "," + newLen + " @@";
  const excerpt = lines
    .filter((l) => l && (l.kind === "+" || l.kind === "-"))
    .slice(0, 6)
    .map((l) => l.kind + " " + String(l.text || ""))
    .join("\n");
  const linesOut = [
    tr("diff.comment_header", "Comment on `{path}` ({header}):", { path: cleanPath, header }),
  ];
  if (excerpt) {
    linesOut.push("```diff", excerpt, "```");
  }
  linesOut.push("");
  return linesOut.join("\n");
}

export function createDiffSelectController(bridge) {
  let stateSig = "";
  let selection = createDiffSelection([]);
  let currentPath = null;
  let currentHunks = [];
  let lineAnchorIdx = -1;
  let lineRange = null;

  function syncToolbar() {
    const bar = byId("a-auswahl-leiste");
    const countEl = byId("a-auswahl-zaehler");
    const applySelBtn = byId("a-auswahl-uebernehmen");
    const toggleAllBtn = byId("a-auswahl-alle");
    const summary = summarizeSelection(selection);
    const active = bridge.isChainRunning() || bridge.isApplyBusy();

    if (bar) {
      bar.hidden = summary.eligibleCount === 0;
    }
    if (countEl) {
      if (summary.allSelected) {
        countEl.textContent =
          summary.eligibleCount === 1
            ? tr("diff.all_one_selected", "1 of 1 file selected")
            : tr("diff.all_many_selected", "{count} of {count} files selected", { count: summary.eligibleCount });
      } else if (!summary.anySelected) {
        countEl.textContent = tr("diff.none_selected", "No changes selected");
      } else {
        const teile = [];
        if (summary.wholeFilesCount > 0) {
          teile.push(
            summary.wholeFilesCount === 1
              ? tr("diff.one_file", "1 file")
              : tr("diff.many_files", "{count} files", { count: summary.wholeFilesCount })
          );
        }
        if (summary.selectedHunksCount > 0) {
          teile.push(
            summary.selectedHunksCount === 1
              ? tr("diff.one_hunk", "1 hunk")
              : tr("diff.many_hunks", "{count} hunks", { count: summary.selectedHunksCount })
          );
        }
        countEl.textContent = tr("diff.selected_prefix", "Selected: {parts}", { parts: teile.join(" + ") });
      }
    }
    if (toggleAllBtn) {
      toggleAllBtn.textContent = summary.allSelected
        ? tr("diff.select_none", "Select none")
        : tr("diff.select_all", "Select all");
      toggleAllBtn.disabled = active || summary.eligibleCount === 0;
    }
    if (applySelBtn) {
      applySelBtn.hidden = summary.eligibleCount === 0;
      applySelBtn.textContent = formatSelectionLabel(summary);
      applySelBtn.disabled = active || !summary.anySelected;
    }
  }

  function syncFileCheckboxes() {
    document.querySelectorAll("#a-inhalt .datei-check").forEach((cb) => {
      const p = cb.dataset.path;
      const st = getFileCheckState(selection, p);
      cb.checked = st.checked;
      cb.indeterminate = st.indeterminate;
    });
  }

  function syncHunkCheckboxes() {
    if (!currentPath) {
      return;
    }
    document.querySelectorAll("#a-diff .hunk-check").forEach((cb) => {
      const idx = Number(cb.dataset.hunkIndex);
      cb.checked = isHunkSelected(selection, currentPath, idx);
    });
  }

  function onChangesRendered(data) {
    const entries = data && Array.isArray(data.entries) ? data.entries : [];
    const sig = String((data && data.state_hash) || "") + ":" + entries.map((e) => e.path + "|" + e.kind + "|" + Boolean(e.conflict)).join(",");
    if (sig !== stateSig) {
      stateSig = sig;
      selection = createDiffSelection(entries);
    }

    ["a-konflikte-liste", "a-bereit-liste"].forEach((listId) => {
      const ul = byId(listId);
      if (!ul) {
        return;
      }
      ul.querySelectorAll("li.datei-li").forEach((li) => {
        const rowBtn = li.querySelector(".datei-zeile");
        if (!rowBtn) {
          return;
        }
        const path = rowBtn.dataset.path;
        if (!path || !selection.eligible.has(path)) {
          return;
        }
        if (li.querySelector(".datei-check")) {
          return;
        }
        const wrap = el("label", "datei-check-wrap");
        const cb = el("input", "datei-check");
        cb.type = "checkbox";
        cb.dataset.path = path;
        cb.ariaLabel = tr("diff.select_file_aria", "Select file {path} to apply", { path });
        const st = getFileCheckState(selection, path);
        cb.checked = st.checked;
        cb.indeterminate = st.indeterminate;
        cb.addEventListener("change", () => {
          toggleFileSelection(selection, path, cb.checked);
          syncFileCheckboxes();
          syncHunkCheckboxes();
          syncToolbar();
        });
        wrap.appendChild(cb);
        li.classList.add("mit-auswahl");
        li.prepend(wrap);
      });
    });

    syncFileCheckboxes();
    syncToolbar();
  }

  function onDiffRendered(entry, diffData) {
    const path = (entry && entry.path) || (diffData && diffData.path) || "";
    const hunks = diffData && Array.isArray(diffData.hunks) ? diffData.hunks : [];
    currentPath = path;
    currentHunks = hunks;
    if (!path || hunks.length === 0) {
      return;
    }
    const eligible = selection.eligible.has(path);
    if (eligible) {
      registerFileHunks(selection, path, hunks);
    }
    const allIndices = hunks.map((h, i) => (Number.isInteger(h.index) ? h.index : i));
    const hunkRows = document.querySelectorAll("#a-diff .dz-kopf");
    hunkRows.forEach((row, pos) => {
      const hunk = hunks[pos];
      if (!hunk || row.querySelector(".dz-hunk-aktionen")) {
        return;
      }
      const hunkIndex = Number.isInteger(hunk.index) ? hunk.index : pos;
      const controls = el("span", "dz-hunk-aktionen");
      if (eligible) {
        const lbl = el("label", "hunk-check-label");
        const cb = el("input", "hunk-check");
        cb.type = "checkbox";
        cb.dataset.hunkIndex = String(hunkIndex);
        cb.checked = isHunkSelected(selection, path, hunkIndex);
        cb.ariaLabel = tr("diff.select_hunk_aria", "Select hunk {index}", { index: hunkIndex + 1 });
        cb.addEventListener("change", () => {
          toggleHunkSelection(selection, path, hunkIndex, cb.checked, allIndices);
          syncFileCheckboxes();
          syncHunkCheckboxes();
          syncToolbar();
        });
        lbl.appendChild(cb);
        lbl.appendChild(el("span", "", tr("diff.select_short", "Select")));
        controls.appendChild(lbl);
      }
      const commentBtn = el("button", "knopf ghost klein-knopf hunk-kommentar-knopf", tr("diff.comment", "Comment"));
      commentBtn.type = "button";
      commentBtn.title = tr("diff.comment_title", "Comment on this diff section directly in the follow-up prompt");
      commentBtn.addEventListener("click", () => {
        bridge.insertFollowUpComment(formatHunkCommentPrompt(path, hunk));
      });
      controls.appendChild(commentBtn);
      row.appendChild(controls);
    });
    wireLineSelection(path);
    syncFileCheckboxes();
    syncToolbar();
  }

  function wireLineSelection(path) {
    const diffRoot = document.querySelector("#a-diff .diff");
    const box = byId("a-diff");
    if (!diffRoot || !box) {
      const existingBar = byId("diff-zeilen-leiste");
      if (existingBar) existingBar.hidden = true;
      return;
    }
    const isSameFile = diffRoot.dataset.linePath === path;
    diffRoot.dataset.linePath = path;
    if (!isSameFile) {
      lineAnchorIdx = -1;
      lineRange = null;
    }
    let bar = byId("diff-zeilen-leiste");
    if (!bar) {
      bar = el("div", "diff-zeilen-leiste");
      bar.id = "diff-zeilen-leiste";
      bar.hidden = true;
      const refBadge = el("code", "mono diff-zeilen-ref");
      refBadge.id = "diff-zeilen-ref";
      const refBtn = el("button", "knopf primaer klein-knopf", tr("diff.quote_ref", "Quote ref"));
      refBtn.id = "diff-zeilen-ref-btn";
      refBtn.type = "button";
      const codeBtn = el("button", "knopf ghost klein-knopf", tr("diff.quote_with_code", "Quote with code"));
      codeBtn.id = "diff-zeilen-code-btn";
      codeBtn.type = "button";
      const clearBtn = el("button", "knopf ghost klein-knopf", tr("diff.clear_line_sel", "Clear"));
      clearBtn.id = "diff-zeilen-clear-btn";
      clearBtn.type = "button";
      bar.append(refBadge, refBtn, codeBtn, clearBtn);
      const scroll = box.querySelector(".diff-scroll");
      if (scroll) {
        box.insertBefore(bar, scroll);
      } else {
        box.appendChild(bar);
      }
    }

    const readRows = () => {
      const rowEls = Array.from(diffRoot.querySelectorAll(".dz:not(.dz-kopf)"));
      const rowsMeta = rowEls.map((row) => ({
        oldLine: row.dataset.oldLine ? Number.parseInt(row.dataset.oldLine, 10) : null,
        newLine: row.dataset.newLine ? Number.parseInt(row.dataset.newLine, 10) : null,
        kind: row.dataset.lineKind || " ",
        text: row.dataset.lineText || "",
      }));
      return { rowEls, rowsMeta };
    };

    const syncLineBar = () => {
      const refBadge = byId("diff-zeilen-ref");
      const { rowEls } = readRows();
      rowEls.forEach((row, idx) => {
        const selected = Boolean(lineRange && idx >= lineRange.from && idx <= lineRange.to);
        row.classList.toggle("dz-zeile-aktiv", selected);
      });
      if (!lineRange) {
        bar.hidden = true;
        return;
      }
      bar.hidden = false;
      if (refBadge) {
        refBadge.textContent = formatLineRef(
          diffRoot.dataset.linePath || path,
          lineRange.startLine,
          lineRange.endLine,
          lineRange.side
        );
      }
    };

    const refBtn = byId("diff-zeilen-ref-btn");
    const codeBtn = byId("diff-zeilen-code-btn");
    const clearBtn = byId("diff-zeilen-clear-btn");
    if (refBtn && !refBtn.dataset.wired) {
      refBtn.dataset.wired = "1";
      refBtn.addEventListener("click", () => {
        if (!lineRange || !currentPath) return;
        const ref = formatLineRef(currentPath, lineRange.startLine, lineRange.endLine, lineRange.side);
        bridge.insertFollowUpComment("`" + ref + "` ");
      });
    }
    if (codeBtn && !codeBtn.dataset.wired) {
      codeBtn.dataset.wired = "1";
      codeBtn.addEventListener("click", () => {
        if (!lineRange || !currentPath) return;
        bridge.insertFollowUpComment(
          formatLineQuotePrompt(
            currentPath,
            lineRange.startLine,
            lineRange.endLine,
            lineRange.side,
            lineRange.snippetLines
          )
        );
      });
    }
    if (clearBtn && !clearBtn.dataset.wired) {
      clearBtn.dataset.wired = "1";
      clearBtn.addEventListener("click", () => {
        lineAnchorIdx = -1;
        lineRange = null;
        document.querySelectorAll("#a-diff .dz-zeile-aktiv").forEach((n) => n.classList.remove("dz-zeile-aktiv"));
        const b = byId("diff-zeilen-leiste");
        if (b) b.hidden = true;
      });
    }

    // Mark newly rendered rows (including after "Show more lines").
    const hint = tr("diff.line_click_hint", "Click to select line, Shift+Click for range, double-click to quote into prompt");
    diffRoot.querySelectorAll(".dz:not(.dz-kopf)").forEach((row) => {
      if (!row.classList.contains("dz-klickbar")) {
        row.classList.add("dz-klickbar");
        row.title = hint;
      }
    });

    // Event delegation on diffRoot avoids stale closures after "Show more lines".
    if (!diffRoot.dataset.lineDelegated) {
      diffRoot.dataset.lineDelegated = "1";
      diffRoot.addEventListener("click", (ev) => {
        const row = ev.target && ev.target.closest ? ev.target.closest(".dz:not(.dz-kopf)") : null;
        if (!row || !diffRoot.contains(row)) return;
        if (!ev.shiftKey && window.getSelection && String(window.getSelection()).length > 0) {
          return;
        }
        if (ev.shiftKey) {
          ev.preventDefault();
        }
        const { rowEls, rowsMeta } = readRows();
        const idx = rowEls.indexOf(row);
        if (idx < 0) return;
        const anchor = ev.shiftKey && lineAnchorIdx >= 0 ? lineAnchorIdx : idx;
        if (!ev.shiftKey) {
          lineAnchorIdx = idx;
        }
        lineRange = computeLineRange(anchor, idx, rowsMeta);
        syncLineBar();
      });
      diffRoot.addEventListener("dblclick", (ev) => {
        const row = ev.target && ev.target.closest ? ev.target.closest(".dz:not(.dz-kopf)") : null;
        if (!row || !diffRoot.contains(row)) return;
        const { rowEls, rowsMeta } = readRows();
        const idx = rowEls.indexOf(row);
        if (idx < 0) return;
        const range = computeLineRange(idx, idx, rowsMeta);
        if (!range) return;
        const activePath = diffRoot.dataset.linePath || currentPath || path;
        const ref = formatLineRef(activePath, range.startLine, range.endLine, range.side);
        bridge.insertFollowUpComment("`" + ref + "` ");
      });
    }

    syncLineBar();
  }

  function applySelected() {
    const summary = summarizeSelection(selection);
    if (!summary.anySelected || bridge.isChainRunning() || bridge.isApplyBusy()) {
      return;
    }
    const payload = buildPartialApplyPayload(bridge.getStateHash(), selection, false);
    if (!payload) {
      return;
    }
    if (summary.selectedConflicts.length > 0) {
      bridge.openPartialConflictDialog(payload, summary);
      return;
    }
    bridge.executeApplyPayload(payload, false);
  }

  const toggleAllBtn = byId("a-auswahl-alle");
  if (toggleAllBtn) {
    toggleAllBtn.addEventListener("click", () => {
      const summary = summarizeSelection(selection);
      toggleAllSelection(selection, !summary.allSelected);
      syncFileCheckboxes();
      syncHunkCheckboxes();
      syncToolbar();
    });
  }
  const applySelBtn = byId("a-auswahl-uebernehmen");
  if (applySelBtn) {
    applySelBtn.addEventListener("click", applySelected);
  }

  return {
    onChangesRendered,
    onDiffRendered,
    syncToolbar,
    reset() {
      stateSig = "";
      selection = createDiffSelection([]);
      currentPath = null;
      currentHunks = [];
      lineAnchorIdx = -1;
      lineRange = null;
      const bar = byId("diff-zeilen-leiste");
      if (bar) bar.hidden = true;
      syncToolbar();
    },
  };
}
