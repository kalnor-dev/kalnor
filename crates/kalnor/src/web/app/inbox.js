// Unified Multi-Run-Inbox (GET /api/inbox): speist #braucht-knopf und #braucht-menue
// gegliedert nach Freigabe, Plan pruefen, Offene Aenderungen und Fehler.

import { byId, clear, el, formatRelativeTime, tr } from "./dom.js";

export const INBOX_GROUPS = [
  { kind: "waiting_input", label: "Approval", shortLabel: "Approval" },
  { kind: "waiting_plan_approval", label: "Review plan", shortLabel: "Review plan" },
  { kind: "pending_apply", label: "Pending changes", shortLabel: "Changes" },
  { kind: "failed", label: "Errors", shortLabel: "Errors" },
];

function groupLabel(group) {
  return tr("inbox.group." + group.kind, group.label);
}

export function groupInboxItems(items) {
  const list = Array.isArray(items) ? items : [];
  const buckets = new Map();
  INBOX_GROUPS.forEach((g) => buckets.set(g.kind, []));
  list.forEach((item) => {
    if (!item || typeof item.run_id !== "string") {
      return;
    }
    const bucket = buckets.get(item.kind);
    if (bucket) {
      bucket.push(item);
    }
  });
  return INBOX_GROUPS.map((g) => ({
    kind: g.kind,
    label: groupLabel(g),
    items: buckets.get(g.kind) || [],
  })).filter((g) => g.items.length > 0);
}

export function inboxTargetTab(kind) {
  return kind === "pending_apply" ? "aenderungen" : "verlauf";
}

export function createInboxController(bridge) {
  let latestCount = 0;
  let prevCount = 0;
  let latestItems = [];
  let inFlight = false;
  let lastSig = null;

  function render() {
    const hadItems = prevCount > 0;
    prevCount = latestCount;
    const btn = byId("braucht-knopf");
    const countEl = byId("braucht-n");
    const listEl = byId("braucht-liste");
    const menu = byId("braucht-menue");

    if (btn) {
      btn.hidden = latestCount === 0;
    }
    if (countEl) {
      countEl.textContent = String(latestCount);
    }
    const mobileCountEl = byId("mobil-nav-inbox-n");
    if (mobileCountEl) {
      mobileCountEl.textContent = String(latestCount);
      mobileCountEl.hidden = latestCount === 0;
    }
    bridge.updateWindowTitle(latestCount);

    if (!listEl) {
      return;
    }
    const sig = JSON.stringify(latestItems.map((i) => [i.kind, i.run_id, i.title, i.project, i.detail, i.updated_at]));
    if (sig === lastSig) {
      return;
    }
    lastSig = sig;
    clear(listEl);

    const groups = groupInboxItems(latestItems);
    if (groups.length === 0) {
      const empty = el("li", "braucht-leer", tr("inbox.empty", "Nothing waiting for you right now."));
      listEl.appendChild(empty);
    }
    groups.forEach((group) => {
      const heading = el("li", "inbox-gruppe-kopf");
      heading.role = "presentation";
      heading.appendChild(el("span", "inbox-gruppe-name", group.label));
      heading.appendChild(el("span", "inbox-gruppe-anzahl zahl", String(group.items.length)));
      listEl.appendChild(heading);

      group.items.forEach((item) => {
        const li = el("li", "inbox-eintrag");
        const row = el("button", "braucht-zeile inbox-zeile inbox-art-" + item.kind);
        row.type = "button";

        const top = el("span", "inbox-zeile-kopf");
        top.appendChild(el("span", "braucht-titel", item.title || tr("inbox.run_fallback", "Run {id}", { id: item.run_id })));
        if (item.project) {
          top.appendChild(el("span", "inbox-projekt", item.project));
        }
        row.appendChild(top);

        const metaParts = [];
        if (item.detail) {
          metaParts.push(item.detail);
        }
        const rel = formatRelativeTime(item.updated_at);
        if (rel) {
          metaParts.push(rel);
        }
        row.appendChild(el("span", "braucht-meta", metaParts.join(" · ")));

        row.addEventListener("click", () => {
          if (menu && typeof menu.hidePopover === "function" && menu.matches(":popover-open")) {
            menu.hidePopover();
          }
          bridge.openInboxItem(item.run_id, inboxTargetTab(item.kind));
        });
        li.appendChild(row);
        listEl.appendChild(li);
      });
    });

    if (hadItems && latestCount === 0 && menu && typeof menu.hidePopover === "function" && menu.matches(":popover-open")) {
      menu.hidePopover();
    }
  }

  async function refresh() {
    if (inFlight || bridge.isSessionEnded()) {
      return;
    }
    inFlight = true;
    try {
      const res = await bridge.api("/api/inbox");
      if (res && Array.isArray(res.items)) {
        latestItems = res.items;
        latestCount = typeof res.count === "number" ? res.count : res.items.length;
        render();
      }
    } catch (_err) {
      // Fallback bleibt still beim letzten gueltigen Stand.
    } finally {
      inFlight = false;
    }
  }

  const trigger = byId("braucht-knopf");
  if (trigger) {
    trigger.addEventListener("click", () => {
      refresh();
    });
  }
  const mobileTrigger = byId("mobil-nav-inbox");
  if (mobileTrigger) {
    mobileTrigger.addEventListener("click", () => {
      refresh();
    });
  }
  render();

  return {
    refresh,
    getCount() {
      return latestCount;
    },
    getItems() {
      return latestItems.slice();
    },
  };
}
