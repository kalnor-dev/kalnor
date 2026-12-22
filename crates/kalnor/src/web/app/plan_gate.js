// Interaktives Plan-Gate (waiting_plan_approval -> POST /api/chains/{id}/proceed)
// sowie pause_after_plan im Ketten-Startformular.

import { byId, clear, el } from "./dom.js";

const MAX_NOTE_CHARS = 4000;

export function isPlanGateActive(status) {
  return Boolean(status && status.state === "waiting_plan_approval");
}

export function buildProceedPayload(noteText) {
  const clean = typeof noteText === "string" ? noteText.replace(/\0/g, "").trim() : "";
  if (!clean) {
    return {};
  }
  return { note: clean.slice(0, MAX_NOTE_CHARS) };
}

function renderPlanDocument(container, doc) {
  if (!doc || typeof doc !== "object") {
    container.appendChild(el("p", "feld-info", "Der Plan liegt vor und wartet auf deine Freigabe."));
    return;
  }
  if (doc.titel) {
    container.appendChild(el("h4", "plan-gate-plantitel", String(doc.titel)));
  }
  if (doc.ziel) {
    container.appendChild(el("p", "plan-gate-ziel", String(doc.ziel)));
  }
  const annahmen = Array.isArray(doc.annahmen) ? doc.annahmen : [];
  if (annahmen.length > 0) {
    const ul = el("ul", "plan-gate-liste");
    annahmen.forEach((a) => ul.appendChild(el("li", "", "Annahme: " + String(a))));
    container.appendChild(ul);
  }
  const tickets = Array.isArray(doc.tickets) ? doc.tickets : [];
  if (tickets.length > 0) {
    const list = el("div", "plan-gate-tickets");
    tickets.forEach((t) => {
      const card = el("article", "plan-gate-ticket");
      card.appendChild(el("h5", "", [t.id, t.titel].filter(Boolean).join(" ")));
      if (t.ziel) {
        card.appendChild(el("p", "", String(t.ziel)));
      }
      const paths = t.execution && Array.isArray(t.execution.write_paths) ? t.execution.write_paths : [];
      if (paths.length > 0) {
        const p = el("p", "plan-gate-pfade");
        p.appendChild(document.createTextNode("Dateien: "));
        p.appendChild(el("span", "mono", paths.join(", ")));
        card.appendChild(p);
      }
      const criteria = Array.isArray(t.kriterien) ? t.kriterien : [];
      if (criteria.length > 0) {
        const ol = el("ol", "plan-gate-kriterien");
        criteria.forEach((c) => ol.appendChild(el("li", "", String(c))));
        card.appendChild(ol);
      }
      list.appendChild(card);
    });
    container.appendChild(list);
  }
}

export function createPlanGateController(bridge) {
  const box = byId("k-plan-gate");
  const planBody = byId("k-plan-inhalt");
  const warnEl = byId("k-plan-warnung");
  const noteInput = byId("k-plan-hinweis");
  const errEl = byId("k-plan-fehler");
  const proceedBtn = byId("k-plan-freigeben");
  const cancelBtn = byId("k-plan-abbrechen");

  let activeChainId = null;
  let lastSig = "";
  let busy = false;

  function render(status) {
    if (!box) {
      return;
    }
    if (!isPlanGateActive(status)) {
      box.hidden = true;
      activeChainId = null;
      lastSig = "";
      return;
    }
    const chainId = status.run_id || bridge.getCurrentRunId();
    const dead = status.supervisor_gone === true;
    const approved = Boolean(status.plan_approval && status.plan_approval.approved);
    const sig = JSON.stringify([chainId, dead, approved, status.plan && status.plan.plan_sha256]);
    box.hidden = false;

    if (activeChainId !== chainId) {
      activeChainId = chainId;
      if (noteInput) {
        noteInput.value = "";
      }
      if (errEl) {
        errEl.textContent = "";
      }
    }
    if (sig !== lastSig) {
      lastSig = sig;
      if (planBody) {
        clear(planBody);
        renderPlanDocument(planBody, status.plan && status.plan.document);
      }
    }
    if (warnEl) {
      if (dead) {
        warnEl.textContent = "Der Kettenprozess läuft nicht mehr. Eine Freigabe ist nicht mehr möglich.";
        warnEl.hidden = false;
      } else if (approved) {
        warnEl.textContent = "Plan wurde bereits freigegeben — Umsetzung startet …";
        warnEl.hidden = false;
      } else {
        warnEl.textContent = "";
        warnEl.hidden = true;
      }
    }
    if (noteInput) {
      noteInput.disabled = busy || dead || approved;
    }
    if (proceedBtn) {
      proceedBtn.disabled = busy || dead || approved;
      proceedBtn.textContent = busy ? "Wird freigegeben …" : "Plan freigeben & umsetzen";
    }
    if (cancelBtn) {
      cancelBtn.disabled = busy || dead || approved;
    }
  }

  async function onProceed() {
    if (busy || !activeChainId) {
      return;
    }
    busy = true;
    if (errEl) {
      errEl.textContent = "";
    }
    if (proceedBtn) {
      proceedBtn.disabled = true;
      proceedBtn.textContent = "Wird freigegeben …";
    }
    try {
      const payload = buildProceedPayload(noteInput ? noteInput.value : "");
      await bridge.post("/api/chains/" + encodeURIComponent(activeChainId) + "/proceed", payload);
      if (noteInput) {
        noteInput.value = "";
      }
      bridge.toast("Plan freigegeben. Umsetzung startet.");
      bridge.refreshChain();
      bridge.refreshInbox();
    } catch (err) {
      if (errEl) {
        errEl.textContent = err && err.message ? err.message : "Freigabe fehlgeschlagen.";
      }
    } finally {
      busy = false;
      if (proceedBtn) {
        proceedBtn.textContent = "Plan freigeben & umsetzen";
      }
      bridge.refreshChain();
    }
  }

  if (proceedBtn) {
    proceedBtn.addEventListener("click", onProceed);
  }
  if (cancelBtn) {
    cancelBtn.addEventListener("click", () => bridge.cancelChain());
  }

  return {
    render,
    reset() {
      activeChainId = null;
      lastSig = "";
      busy = false;
      if (box) {
        box.hidden = true;
      }
      if (errEl) {
        errEl.textContent = "";
      }
      if (noteInput) {
        noteInput.value = "";
      }
    },
  };
}
