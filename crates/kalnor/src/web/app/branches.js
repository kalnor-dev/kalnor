// Gespraechs-Verzweigung: Edit & Fork (POST /api/runs/{id}/fork) + < 1/2 > Zweig-Umschalter.
// Strikte CSP: DOM-Knoten ueber createElement und Texte ausschliesslich ueber textContent.

import { clear, el, tr } from "./dom.js";

export function groupBranchesByParent(branches) {
  const map = new Map();
  if (!Array.isArray(branches)) {
    return map;
  }
  branches.forEach((b) => {
    if (!b || typeof b.parent_run_id !== "string" || typeof b.run_id !== "string") {
      return;
    }
    if (!map.has(b.parent_run_id)) {
      map.set(b.parent_run_id, []);
    }
    map.get(b.parent_run_id).push(b);
  });
  map.forEach((list) => {
    list.sort((a, b) => (a.index || 0) - (b.index || 0));
  });
  return map;
}

export function branchSwitcherForRun(runId, branches) {
  if (!runId || !Array.isArray(branches) || branches.length < 2) {
    return null;
  }
  const hit = branches.find((b) => b && b.run_id === runId);
  if (!hit) {
    return null;
  }
  const siblings = branches
    .filter((b) => b && b.parent_run_id === hit.parent_run_id)
    .sort((a, b) => (a.index || 0) - (b.index || 0));
  if (siblings.length < 2) {
    return null;
  }
  const pos = siblings.findIndex((b) => b.run_id === runId);
  if (pos === -1) {
    return null;
  }
  const total = siblings.length;
  return {
    parentRunId: hit.parent_run_id,
    current: pos + 1,
    total,
    prevRunId: pos > 0 ? siblings[pos - 1].run_id : null,
    nextRunId: pos < total - 1 ? siblings[pos + 1].run_id : null,
    siblings,
  };
}

export function buildForkPayload({ prompt, fromHere, overrides, notes, withheldNotes }) {
  const cleanPrompt = typeof prompt === "string" ? prompt.trim() : "";
  if (!cleanPrompt) {
    return null;
  }
  const body = { prompt: cleanPrompt };
  if (fromHere === true) {
    body.from_here = true;
  }
  if (Array.isArray(notes) && notes.length > 0) {
    const noteIds = notes
      .map((n) => (typeof n === "string" ? n.trim() : n && typeof n.id === "string" ? n.id.trim() : ""))
      .filter(Boolean);
    if (noteIds.length > 0) {
      body.notes = noteIds;
    }
  }
  if (Array.isArray(withheldNotes) && withheldNotes.length > 0) {
    const withheldIds = withheldNotes
      .map((n) => (typeof n === "string" ? n.trim() : n && typeof n.id === "string" ? n.id.trim() : ""))
      .filter(Boolean);
    if (withheldIds.length > 0) {
      body.withheld_notes = withheldIds;
    }
  }
  if (overrides && typeof overrides === "object") {
    ["backend", "model", "effort", "access", "agent", "reasoning"].forEach((key) => {
      const val = overrides[key];
      if (typeof val === "string" && val.trim()) {
        body[key] = val.trim();
      }
    });
  }
  return body;
}

export function createBranchController(bridge) {
  let openEditorRunId = null;

  function renderTurnControls(runId, auftragNode, originalPrompt, branches, running, extra) {
    if (!auftragNode || !runId) {
      return;
    }
    const header = auftragNode.querySelector(".nachricht-kopf");
    if (!header) {
      return;
    }

    let bar = header.querySelector(".auftrag-zweig-leiste");
    if (!bar) {
      bar = el("span", "auftrag-zweig-leiste");
      header.appendChild(bar);
    }
    clear(bar);

    const switcher = branchSwitcherForRun(runId, branches);
    if (switcher) {
      const nav = el("span", "zweig-schalter");
      nav.role = "group";
      nav.ariaLabel = tr("branches.aria", "Conversation branches");

      const prevBtn = el("button", "knopf ghost klein-knopf zweig-pfeil", "<");
      prevBtn.type = "button";
      prevBtn.disabled = !switcher.prevRunId || running;
      prevBtn.ariaLabel = tr("branches.prev", "Previous branch");
      prevBtn.title = tr("branches.prev", "Previous branch");
      if (switcher.prevRunId) {
        prevBtn.addEventListener("click", () => bridge.selectBranch(switcher.prevRunId));
      }

      const counter = el("span", "zweig-zaehler zahl", switcher.current + "/" + switcher.total);
      counter.title = tr("branches.counter_title", "Branch {current} of {total}", {
        current: switcher.current,
        total: switcher.total,
      });

      const nextBtn = el("button", "knopf ghost klein-knopf zweig-pfeil", ">");
      nextBtn.type = "button";
      nextBtn.disabled = !switcher.nextRunId || running;
      nextBtn.ariaLabel = tr("branches.next", "Next branch");
      nextBtn.title = tr("branches.next", "Next branch");
      if (switcher.nextRunId) {
        nextBtn.addEventListener("click", () => bridge.selectBranch(switcher.nextRunId));
      }

      nav.appendChild(prevBtn);
      nav.appendChild(counter);
      nav.appendChild(nextBtn);
      bar.appendChild(nav);
    }

    const editBtn = el("button", "knopf ghost klein-knopf auftrag-edit-knopf", tr("branches.edit", "Edit"));
    editBtn.type = "button";
    editBtn.disabled = running;
    editBtn.title = tr("branches.edit_title", "Edit message and send as a new branch");
    editBtn.addEventListener("click", () => {
      openEditor(runId, auftragNode, originalPrompt, extra);
    });
    bar.appendChild(editBtn);

    const existingEditor = auftragNode.querySelector(".auftrag-fork-editor");
    if (existingEditor && openEditorRunId !== runId) {
      existingEditor.remove();
    }
  }

  function closeEditor(auftragNode) {
    openEditorRunId = null;
    if (!auftragNode) {
      return;
    }
    const existing = auftragNode.querySelector(".auftrag-fork-editor");
    if (existing) {
      existing.remove();
    }
  }

  function openEditor(runId, auftragNode, originalPrompt, extra) {
    if (!auftragNode) {
      return;
    }
    const existing = auftragNode.querySelector(".auftrag-fork-editor");
    if (existing) {
      closeEditor(auftragNode);
      return;
    }
    document.querySelectorAll(".auftrag-fork-editor").forEach((n) => n.remove());
    openEditorRunId = runId;

    const form = el("form", "auftrag-fork-editor");
    const label = el("label", "sr-only", tr("branches.editor_label", "Edited prompt for new branch"));
    label.htmlFor = "fork-input-" + runId;
    const area = el("textarea", "eingabe auftrag-fork-feld");
    area.id = "fork-input-" + runId;
    area.rows = 3;
    area.value = String(originalPrompt || "");
    area.placeholder = tr("branches.editor_placeholder", "Enter edited prompt …");

    const err = el("p", "feld-fehler");
    err.role = "alert";

    const actions = el("div", "auftrag-fork-aktionen");
    const sendBtn = el("button", "knopf primaer klein-knopf", tr("branches.send", "Send as branch"));
    sendBtn.type = "submit";
    const cancelBtn = el("button", "knopf ghost klein-knopf", tr("common.cancel", "Cancel"));
    cancelBtn.type = "button";
    cancelBtn.addEventListener("click", () => closeEditor(auftragNode));

    actions.appendChild(sendBtn);
    actions.appendChild(cancelBtn);

    form.appendChild(label);
    form.appendChild(area);
    form.appendChild(err);
    form.appendChild(actions);

    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const payload = buildForkPayload({
        prompt: area.value,
        fromHere: false,
        notes: extra && extra.notes,
        withheldNotes: extra && extra.withheldNotes,
      });
      if (!payload) {
        err.textContent = tr("branches.empty_error", "Please enter a prompt.");
        area.focus();
        return;
      }
      sendBtn.disabled = true;
      cancelBtn.disabled = true;
      sendBtn.textContent = tr("branches.starting", "Starting …");
      err.textContent = "";
      try {
        const res = await bridge.post("/api/runs/" + encodeURIComponent(runId) + "/fork", payload);
        closeEditor(auftragNode);
        bridge.onForkCreated(res);
      } catch (error) {
        err.textContent = error && error.message ? error.message : tr("branches.fork_failed", "Branching failed.");
        sendBtn.disabled = false;
        cancelBtn.disabled = false;
        sendBtn.textContent = tr("branches.send", "Send as branch");
      }
    });

    auftragNode.appendChild(form);
    area.focus();
    area.setSelectionRange(area.value.length, area.value.length);
  }

  return {
    renderTurnControls,
    reset() {
      openEditorRunId = null;
    },
  };
}
