// Parallel /btw side-chat, /rubber-duck independent review, /grill-me Q&A mode,
// and Drag & Drop conversation context references.
// Strictly CSP-compliant: textContent only, DOM builder helpers only.

import { byId, clear, el, tr } from "./dom.js";

export const MAX_REF_CONVERSATIONS = 5;

export function parseBoostSlash(prompt) {
  if (typeof prompt !== "string") {
    return null;
  }
  const trimmed = prompt.trim();
  const match = /^\/(btw|rubber-duck|grill-me|interview)(?:\s+([\s\S]+))?$/i.exec(trimmed);
  if (!match) {
    return null;
  }
  const rawCmd = match[1].toLowerCase();
  const cmd = rawCmd === "interview" ? "/grill-me" : "/" + rawCmd;
  const arg = (match[2] || "").trim();
  return { command: cmd, argument: arg };
}

export function buildGrillMePrompt(topic) {
  const clean = String(topic || "").trim();
  const subject = clean || tr("modes.grill_default_subject", "the planned change");
  return [
    "[Grill-Me Design Interview Mode]",
    "Do NOT implement or edit files yet.",
    "Run a concise, high-signal Q&A interview (3 to 5 numbered questions) to lock down open design decisions, trade-offs, edge cases, and acceptance criteria for: " + subject,
    "For each question, propose a concrete recommended default.",
    "After I answer, summarize the locked-in specification before making any edits.",
  ].join("\n");
}

export function serializeDragRunPayload(run) {
  if (!run || typeof run.run_id !== "string" || !run.run_id.trim()) {
    return "";
  }
  return JSON.stringify({
    run_id: run.run_id.trim(),
    conversation_id: typeof run.conversation_id === "string" ? run.conversation_id.trim() : run.run_id.trim(),
    title: typeof run.title === "string" ? run.title.trim().slice(0, 120) : "",
    local_only: Boolean(run.local_only),
  });
}

export function parseDragRunPayload(raw) {
  if (typeof raw !== "string" || !raw.trim()) {
    return null;
  }
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || typeof parsed.run_id !== "string") {
      return null;
    }
    const runId = parsed.run_id.trim();
    if (!/^run_[0-9a-f]{32}$/.test(runId)) {
      return null;
    }
    return {
      run_id: runId,
      conversation_id:
        typeof parsed.conversation_id === "string" && parsed.conversation_id.trim()
          ? parsed.conversation_id.trim()
          : runId,
      title: typeof parsed.title === "string" ? parsed.title.trim().slice(0, 120) : runId,
      local_only: Boolean(parsed.local_only),
    };
  } catch {
    return null;
  }
}

export function mergeRefConversations(existing, item, currentConversationId) {
  const list = Array.isArray(existing) ? existing.slice() : [];
  if (!item || typeof item.run_id !== "string") {
    return { items: list, reason: "invalid" };
  }
  const key = item.conversation_id || item.run_id;
  if (currentConversationId && (key === currentConversationId || item.run_id === currentConversationId)) {
    return { items: list, reason: "self" };
  }
  if (list.some((x) => (x.conversation_id || x.run_id) === key || x.run_id === item.run_id)) {
    return { items: list, reason: "duplicate" };
  }
  if (list.length >= MAX_REF_CONVERSATIONS) {
    return { items: list, reason: "limit" };
  }
  list.push(item);
  return { items: list, reason: "added" };
}

export function createSideChatController(bridge) {
  const refsByTarget = {
    start: [],
    folge: [],
  };
  let activeRunId = null;
  let activeConversationId = null;
  let activeTab = "btw"; // "btw" | "rubber_duck"
  let drawerOpen = false;
  let btwEntries = [];
  let rdEntries = [];
  let pollTimer = null;
  let grillMeActive = false;

  const drawer = byId("side-chat-drawer");
  const tabBtw = byId("sc-tab-btw");
  const tabRd = byId("sc-tab-rd");
  const listEl = byId("sc-liste");
  const emptyEl = byId("sc-leer");
  const formEl = byId("sc-form");
  const inputEl = byId("sc-eingabe");
  const sendBtn = byId("sc-senden");
  const clearBtn = byId("sc-leeren");
  const closeBtn = byId("sc-zu");
  const rdBackendSel = byId("sc-rd-backend");
  const rdRow = byId("sc-rd-steuerung");
  const statusEl = byId("sc-status");
  const grillBanner = byId("grill-me-banner");
  const grillProceedBtn = byId("grill-me-umsetzen");
  const grillCancelBtn = byId("grill-me-abbrechen");

  function stopPolling() {
    if (pollTimer) {
      window.clearTimeout(pollTimer);
      pollTimer = null;
    }
  }

  function schedulePollIfRunning() {
    stopPolling();
    const hasRunning =
      btwEntries.some((e) => e && (e.state === "running" || e.state === "queued")) ||
      rdEntries.some((e) => e && (e.state === "running" || e.state === "queued"));
    if (hasRunning && activeRunId && drawerOpen) {
      pollTimer = window.setTimeout(() => {
        refreshEntries();
      }, 2000);
    }
  }

  function renderDrawer() {
    if (!drawer) {
      return;
    }
    drawer.hidden = !drawerOpen || !activeRunId;
    if (tabBtw) {
      tabBtw.ariaSelected = activeTab === "btw" ? "true" : "false";
      tabBtw.classList.toggle("aktiv", activeTab === "btw");
    }
    if (tabRd) {
      tabRd.ariaSelected = activeTab === "rubber_duck" ? "true" : "false";
      tabRd.classList.toggle("aktiv", activeTab === "rubber_duck");
    }
    if (rdRow) {
      rdRow.hidden = activeTab !== "rubber_duck";
    }
    if (clearBtn) {
      clearBtn.hidden = activeTab !== "btw" || btwEntries.length === 0;
    }
    if (inputEl) {
      inputEl.placeholder =
        activeTab === "rubber_duck"
          ? tr("side_chat.rd_focus_placeholder", "Optional review focus (e.g. security, edge cases) ...")
          : tr("side_chat.btw_placeholder", "Ask a quick side question (/btw) ...");
    }
    if (sendBtn) {
      sendBtn.textContent =
        activeTab === "rubber_duck"
          ? tr("side_chat.rd_start", "Review with 2nd model")
          : tr("side_chat.btw_ask", "Ask /btw");
    }
    if (!listEl || !emptyEl) {
      return;
    }
    const items = activeTab === "rubber_duck" ? rdEntries : btwEntries;
    clear(listEl);
    emptyEl.hidden = items.length > 0;
    emptyEl.textContent =
      activeTab === "rubber_duck"
        ? tr("side_chat.rd_empty", "No independent reviews yet. Run /rubber-duck to let a second model critique the plan or diff.")
        : tr("side_chat.btw_empty", "Ask side questions without blocking or polluting the main conversation.");

    items.forEach((item) => {
      const card = el("li", "sc-eintrag");
      const head = el("div", "sc-eintrag-kopf");
      const meta = [item.backend, item.model].filter(Boolean).join(" / ");
      head.appendChild(el("span", "meta-chip mono", meta || item.backend || "model"));
      const stateLabel =
        item.state === "running" || item.state === "queued"
          ? tr("side_chat.state_running", "Running ...")
          : item.state === "failed"
            ? tr("side_chat.state_failed", "Failed")
            : tr("side_chat.state_done", "Done");
      head.appendChild(el("span", "sc-state", stateLabel));
      card.appendChild(head);

      card.appendChild(el("p", "sc-frage", item.question || ""));
      if (item.answer) {
        const ans = el("pre", "sc-antwort", item.answer);
        card.appendChild(ans);
        const actions = el("div", "sc-eintrag-aktionen");
        const quoteBtn = el(
          "button",
          "knopf ghost klein-knopf",
          tr("side_chat.quote_to_prompt", "Quote into follow-up")
        );
        quoteBtn.type = "button";
        quoteBtn.addEventListener("click", () => {
          const prefix =
            activeTab === "rubber_duck"
              ? tr("side_chat.rd_quote_prefix", "Independent review findings ({model}):", {
                  model: meta || item.backend || "reviewer",
                })
              : tr("side_chat.btw_quote_prefix", "From /btw side chat:");
          bridge.insertFollowUpText(prefix + "\n\n" + item.answer + "\n\n");
        });
        actions.appendChild(quoteBtn);
        card.appendChild(actions);
      } else if (item.state === "running" || item.state === "queued") {
        card.appendChild(
          el("p", "feld-info", tr("side_chat.waiting_answer", "Waiting for isolated response ..."))
        );
      } else if (item.failure && item.failure.message) {
        card.appendChild(el("p", "feld-fehler", item.failure.message));
      }
      listEl.appendChild(card);
    });
  }

  async function refreshEntries() {
    if (!activeRunId) {
      return;
    }
    const id = activeRunId;
    try {
      const [btwRes, rdRes] = await Promise.all([
        bridge.api("/api/runs/" + encodeURIComponent(id) + "/btw").catch(() => null),
        bridge.api("/api/runs/" + encodeURIComponent(id) + "/rubber-duck").catch(() => null),
      ]);
      if (activeRunId !== id) {
        return;
      }
      btwEntries = btwRes && Array.isArray(btwRes.entries) ? btwRes.entries : [];
      rdEntries = rdRes && Array.isArray(rdRes.reviews) ? rdRes.reviews : [];
      renderDrawer();
      schedulePollIfRunning();
    } catch {
      // Keep last known entries on transient poll error.
    }
  }

  async function askBtw(question) {
    if (!activeRunId) {
      bridge.notify(tr("side_chat.need_conversation", "Open a conversation first to use /btw."));
      return;
    }
    const q = String(question || "").trim();
    if (!q) {
      openDrawer("btw");
      if (inputEl) inputEl.focus();
      return;
    }
    openDrawer("btw");
    if (statusEl) statusEl.textContent = tr("side_chat.sending", "Sending side question ...");
    try {
      await bridge.post("/api/runs/" + encodeURIComponent(activeRunId) + "/btw", { question: q });
      if (statusEl) statusEl.textContent = "";
      await refreshEntries();
    } catch (err) {
      if (statusEl) {
        statusEl.textContent = (err && err.message) || tr("side_chat.send_failed", "Could not start side question.");
      }
    }
  }

  async function startRubberDuck(focus, explicitBackend) {
    if (!activeRunId) {
      bridge.notify(tr("side_chat.need_conversation_rd", "Open a conversation first to run /rubber-duck."));
      return;
    }
    openDrawer("rubber_duck");
    if (statusEl) statusEl.textContent = tr("side_chat.rd_starting", "Starting independent 2nd-model review ...");
    const body = { focus: String(focus || "").trim() };
    const chosen = explicitBackend || (rdBackendSel ? rdBackendSel.value : "");
    if (chosen) {
      body.backend = chosen;
    }
    try {
      await bridge.post("/api/runs/" + encodeURIComponent(activeRunId) + "/rubber-duck", body);
      if (statusEl) statusEl.textContent = "";
      await refreshEntries();
    } catch (err) {
      if (statusEl) {
        statusEl.textContent = (err && err.message) || tr("side_chat.rd_failed", "Could not start independent review.");
      }
    }
  }

  function openDrawer(tab) {
    if (tab === "btw" || tab === "rubber_duck") {
      activeTab = tab;
    }
    drawerOpen = true;
    populateRdBackends();
    renderDrawer();
    refreshEntries();
  }

  function closeDrawer() {
    drawerOpen = false;
    stopPolling();
    renderDrawer();
  }

  function populateRdBackends() {
    if (!rdBackendSel || typeof bridge.getBackends !== "function") {
      return;
    }
    const prev = rdBackendSel.value;
    clear(rdBackendSel);
    const autoOpt = el("option", "", tr("side_chat.rd_auto_backend", "Auto (independent 2nd model)"));
    autoOpt.value = "";
    rdBackendSel.appendChild(autoOpt);
    const backends = bridge.getBackends() || [];
    backends.forEach((b) => {
      if (b && b.available && b.id) {
        const opt = el("option", "", b.name || b.id);
        opt.value = b.id;
        rdBackendSel.appendChild(opt);
      }
    });
    rdBackendSel.value = prev;
  }

  function setGrillMe(active) {
    grillMeActive = Boolean(active);
    if (grillBanner) {
      grillBanner.hidden = !grillMeActive;
    }
  }

  // ---------- Drag & Drop Reference Context ----------
  function renderRefChips(target) {
    const listId = target === "folge" ? "folge-kontext-refs" : "c-kontext-refs";
    const ul = byId(listId);
    if (!ul) {
      return;
    }
    const items = refsByTarget[target] || [];
    clear(ul);
    ul.hidden = items.length === 0;
    items.forEach((item) => {
      const li = el("li", "anhang-chip kontext-ref-chip");
      const label = item.title || item.run_id;
      const tok =
        typeof item.estimated_tokens === "number" && item.estimated_tokens > 0
          ? " (~" + item.estimated_tokens + " tok)"
          : "";
      li.appendChild(el("span", "kontext-ref-label", tr("side_chat.ref_prefix", "Context: ") + label + tok));
      const rm = el("button", "anhang-weg", "×");
      rm.type = "button";
      rm.ariaLabel = tr("side_chat.remove_ref_aria", "Remove referenced conversation {title}", { title: label });
      rm.addEventListener("click", () => {
        refsByTarget[target] = refsByTarget[target].filter((x) => x.run_id !== item.run_id);
        renderRefChips(target);
      });
      li.appendChild(rm);
      ul.appendChild(li);
    });
  }

  async function attachDroppedConversation(target, payload) {
    const currentConv = target === "folge" ? bridge.getCurrentConversationId() : null;
    const merged = mergeRefConversations(refsByTarget[target], payload, currentConv);
    if (merged.reason === "self") {
      bridge.notify(tr("side_chat.ref_self", "Cannot attach the currently open conversation to itself."));
      return;
    }
    if (merged.reason === "duplicate") {
      bridge.notify(tr("side_chat.ref_duplicate", "This conversation is already attached as context."));
      return;
    }
    if (merged.reason === "limit") {
      bridge.notify(tr("side_chat.ref_limit", "At most 5 conversations can be attached at once."));
      return;
    }
    try {
      const summary = await bridge.api("/api/runs/" + encodeURIComponent(payload.run_id) + "/summary");
      const enriched = {
        run_id: payload.run_id,
        conversation_id: (summary && summary.conversation_id) || payload.conversation_id || payload.run_id,
        title: (summary && summary.title) || payload.title || payload.run_id,
        local_only: Boolean(summary && summary.local_only),
        estimated_tokens: (summary && summary.estimated_tokens) || 0,
      };
      const finalMerge = mergeRefConversations(refsByTarget[target], enriched, currentConv);
      if (finalMerge.reason === "added") {
        refsByTarget[target] = finalMerge.items;
        renderRefChips(target);
        bridge.notify(
          tr("side_chat.ref_attached", "Attached conversation \"{title}\" as reference context.", {
            title: enriched.title,
          })
        );
      }
    } catch {
      refsByTarget[target] = merged.items;
      renderRefChips(target);
    }
  }

  function wireDropZone(selector, target) {
    const box = document.querySelector(selector);
    if (!box) {
      return;
    }
    let depth = 0;
    const isRunDrag = (ev) => {
      const types = ev.dataTransfer && ev.dataTransfer.types;
      return Boolean(types && Array.from(types).includes("application/x-kalnor-run"));
    };
    box.addEventListener("dragenter", (ev) => {
      if (!isRunDrag(ev)) {
        return;
      }
      ev.preventDefault();
      depth += 1;
      box.classList.add("drop-kontext-ziel");
    });
    box.addEventListener("dragover", (ev) => {
      if (!isRunDrag(ev)) {
        return;
      }
      ev.preventDefault();
      if (ev.dataTransfer) {
        ev.dataTransfer.dropEffect = "copy";
      }
      box.classList.add("drop-kontext-ziel");
    });
    box.addEventListener("dragleave", (ev) => {
      if (!isRunDrag(ev)) {
        return;
      }
      if (depth > 0) {
        depth -= 1;
      }
      if (depth === 0) {
        box.classList.remove("drop-kontext-ziel");
      }
    });
    box.addEventListener("drop", (ev) => {
      if (!isRunDrag(ev)) {
        return;
      }
      ev.preventDefault();
      depth = 0;
      box.classList.remove("drop-kontext-ziel");
      const raw = ev.dataTransfer.getData("application/x-kalnor-run");
      const parsed = parseDragRunPayload(raw);
      if (parsed) {
        attachDroppedConversation(target, parsed);
      }
    });
  }

  wireDropZone("#composer .composer-box", "start");
  wireDropZone("#folge-form .composer-box", "folge");

  if (tabBtw) {
    tabBtw.addEventListener("click", () => {
      activeTab = "btw";
      renderDrawer();
    });
  }
  if (tabRd) {
    tabRd.addEventListener("click", () => {
      activeTab = "rubber_duck";
      populateRdBackends();
      renderDrawer();
    });
  }
  if (closeBtn) {
    closeBtn.addEventListener("click", closeDrawer);
  }
  if (clearBtn) {
    clearBtn.addEventListener("click", async () => {
      if (!activeRunId) {
        return;
      }
      try {
        await bridge.api("/api/runs/" + encodeURIComponent(activeRunId) + "/btw", {
          method: "DELETE",
          headers: { "X-Kalnor": "1" },
        });
        btwEntries = [];
        renderDrawer();
      } catch {
        // Ignore clear error.
      }
    });
  }
  if (formEl) {
    formEl.addEventListener("submit", (ev) => {
      ev.preventDefault();
      const val = inputEl ? inputEl.value.trim() : "";
      if (activeTab === "rubber_duck") {
        if (inputEl) inputEl.value = "";
        startRubberDuck(val);
      } else if (val) {
        if (inputEl) inputEl.value = "";
        askBtw(val);
      }
    });
  }
  if (grillProceedBtn) {
    grillProceedBtn.addEventListener("click", () => {
      setGrillMe(false);
      bridge.insertFollowUpText(
        tr(
          "modes.grill_proceed_prompt",
          "Summarize our locked-in design decisions briefly and proceed with implementation now."
        )
      );
    });
  }
  if (grillCancelBtn) {
    grillCancelBtn.addEventListener("click", () => setGrillMe(false));
  }

  const btwToggle = byId("folge-btw-knopf");
  if (btwToggle) {
    btwToggle.addEventListener("click", () => {
      if (drawerOpen && activeTab === "btw") {
        closeDrawer();
      } else {
        openDrawer("btw");
        if (inputEl) inputEl.focus();
      }
    });
  }
  const rdToggle = byId("folge-rd-knopf");
  if (rdToggle) {
    rdToggle.addEventListener("click", () => {
      if (drawerOpen && activeTab === "rubber_duck") {
        closeDrawer();
      } else {
        openDrawer("rubber_duck");
      }
    });
  }

  return {
    onRunOpened(runId, conversationId) {
      const nextConv = conversationId || runId || null;
      const convChanged = activeConversationId !== nextConv;
      const runChanged = activeRunId !== (runId || null);
      activeRunId = runId || null;
      activeConversationId = nextConv;
      if (convChanged) {
        btwEntries = [];
        rdEntries = [];
        stopPolling();
        setGrillMe(false);
        refsByTarget.folge = [];
        renderRefChips("folge");
        renderDrawer();
        if (activeRunId && drawerOpen) {
          refreshEntries();
        }
      } else if (runChanged) {
        renderDrawer();
      }
    },
    reset() {
      activeRunId = null;
      activeConversationId = null;
      btwEntries = [];
      rdEntries = [];
      drawerOpen = false;
      stopPolling();
      setGrillMe(false);
      refsByTarget.folge = [];
      renderRefChips("folge");
      renderDrawer();
    },
    handleSlash(prompt, target) {
      const parsed = parseBoostSlash(prompt);
      if (!parsed) {
        return { handled: false };
      }
      if (parsed.command === "/btw") {
        askBtw(parsed.argument);
        return { handled: true, clearInput: true };
      }
      if (parsed.command === "/rubber-duck") {
        startRubberDuck(parsed.argument);
        return { handled: true, clearInput: true };
      }
      if (parsed.command === "/grill-me") {
        setGrillMe(true);
        return {
          handled: true,
          clearInput: false,
          rewrittenPrompt: buildGrillMePrompt(parsed.argument),
          target,
        };
      }
      return { handled: false };
    },
    getRefConversationIds(target) {
      return (refsByTarget[target] || []).map((x) => x.run_id);
    },
    clearRefConversations(target) {
      refsByTarget[target] = [];
      renderRefChips(target);
    },
    openDrawer,
    closeDrawer,
  };
}
