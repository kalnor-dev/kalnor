// Context & Cache Doctor UI controller (GET /api/runs/{id}/context-doctor).
// Renders prompt cache hit rate and token share of rules, skills, MCP schemas,
// and conversation turns using safe DOM and native <progress> bars.

import { byId, clear, el, tr } from "./dom.js";

export function formatPermillePct(permille) {
  if (typeof permille !== "number" || !Number.isFinite(permille) || permille < 0) {
    return "–";
  }
  const tenths = Math.round(permille);
  const whole = Math.floor(tenths / 10);
  const frac = tenths % 10;
  return whole + "." + frac + "%";
}

export function cacheStatusLabel(status) {
  switch (status) {
    case "good":
      return tr("doctor.status_good", "Good cache reuse");
    case "fair":
      return tr("doctor.status_fair", "Moderate cache reuse");
    case "low":
      return tr("doctor.status_low", "Low cache hit rate");
    default:
      return tr("doctor.status_unknown", "No cache data yet");
  }
}

export function buildDoctorSummary(data) {
  if (!data || typeof data !== "object") {
    return null;
  }
  const conv = data.conversation_cache || {};
  const run = data.run_cache || {};
  const bd = data.breakdown || {};
  const hitPermille =
    typeof conv.hit_permille === "number"
      ? conv.hit_permille
      : typeof run.hit_permille === "number"
        ? run.hit_permille
        : null;
  const status = conv.status && conv.status !== "unknown" ? conv.status : run.status || "unknown";
  const segments = [
    {
      id: "rules",
      label: tr("doctor.seg_rules", "Rules"),
      tokens: Number((bd.rules && bd.rules.tokens) || 0),
      sharePermille: Number((bd.rules && bd.rules.share_permille) || 0),
    },
    {
      id: "skills",
      label: tr("doctor.seg_skills", "Skills"),
      tokens: Number((bd.skills && bd.skills.tokens) || 0),
      sharePermille: Number((bd.skills && bd.skills.share_permille) || 0),
      count: Number((bd.skills && bd.skills.count) || 0),
    },
    {
      id: "mcp",
      label: tr("doctor.seg_mcp", "MCP schemas"),
      tokens: Number((bd.mcp && bd.mcp.tokens) || 0),
      sharePermille: Number((bd.mcp && bd.mcp.share_permille) || 0),
      count: Number((bd.mcp && bd.mcp.server_count) || 0),
    },
    {
      id: "conversation",
      label: tr("doctor.seg_conversation", "Conversation"),
      tokens: Number((bd.conversation && bd.conversation.tokens) || 0),
      sharePermille: Number((bd.conversation && bd.conversation.share_permille) || 0),
    },
  ];
  return {
    hitPermille,
    hitLabel: formatPermillePct(hitPermille),
    status,
    statusLabel: cacheStatusLabel(status),
    cacheRead: Number(conv.cache_read || run.cache_read || 0),
    inputUncached: Number(conv.input_uncached || run.input_uncached || 0),
    cacheWrite: Number(conv.cache_write || run.cache_write || 0),
    requests: Number(conv.requests || run.requests || 0),
    totalEstimated: Number(bd.total_estimated_tokens || 0),
    segments,
    hints: Array.isArray(data.hints) ? data.hints : [],
  };
}

function hintText(code) {
  switch (code) {
    case "low_cache_hit":
      return tr(
        "doctor.hint_low_cache",
        "Low prompt cache hit rate — avoid changing system rules or active MCP servers mid-conversation."
      );
    case "healthy_cache":
      return tr("doctor.hint_healthy_cache", "Prompt cache is reusing prior context efficiently.");
    case "high_mcp_share":
      return tr("doctor.hint_high_mcp", "MCP tool schemas take a large share of context — disable unused servers.");
    case "high_rules_share":
      return tr("doctor.hint_high_rules", "Rules files use a large share of prompt tokens — keep AGENTS.md concise.");
    case "high_skills_share":
      return tr("doctor.hint_high_skills", "Active skills consume a large share of context — select only needed skills.");
    default:
      return "";
  }
}

export function createContextDoctorController(bridge) {
  let lastRunId = null;
  let seq = 0;

  function render(data) {
    const box = byId("d-context-doctor");
    if (!box) {
      return;
    }
    const summary = buildDoctorSummary(data);
    clear(box);
    if (!summary) {
      box.hidden = true;
      return;
    }
    box.hidden = false;

    const head = el("div", "doctor-kopf");
    head.appendChild(el("span", "doctor-titel", tr("doctor.title", "Context & Cache Doctor")));
    const badge = el("span", "doctor-badge doctor-" + summary.status, summary.hitLabel);
    badge.title = summary.statusLabel;
    head.appendChild(badge);
    box.appendChild(head);

    const meta = el(
      "p",
      "doctor-meta",
      tr("doctor.cache_meta", "{status} · Cache read: {read} · Uncached: {uncached}", {
        status: summary.statusLabel,
        read: summary.cacheRead.toLocaleString(),
        uncached: summary.inputUncached.toLocaleString(),
      })
    );
    box.appendChild(meta);

    const list = el("ul", "doctor-liste");
    summary.segments.forEach((seg) => {
      const li = el("li", "doctor-zeile");
      const top = el("div", "doctor-zeile-kopf");
      const name =
        typeof seg.count === "number" && seg.count > 0
          ? seg.label + " (" + seg.count + ")"
          : seg.label;
      top.appendChild(el("span", "doctor-seg-name", name));
      top.appendChild(
        el(
          "span",
          "doctor-seg-wert zahl",
          "~" + seg.tokens.toLocaleString() + " tok · " + formatPermillePct(seg.sharePermille)
        )
      );
      li.appendChild(top);
      const bar = el("progress", "doctor-balken doctor-balken-" + seg.id);
      bar.max = 1000;
      bar.value = Math.max(0, Math.min(1000, seg.sharePermille));
      bar.ariaLabel = seg.label + " " + formatPermillePct(seg.sharePermille);
      li.appendChild(bar);
      list.appendChild(li);
    });
    box.appendChild(list);

    if (summary.hints.length > 0) {
      const hintsUl = el("ul", "doctor-hinweise");
      summary.hints.forEach((code) => {
        const text = hintText(code);
        if (text) {
          hintsUl.appendChild(el("li", "doctor-hinweis", text));
        }
      });
      if (hintsUl.children.length > 0) {
        box.appendChild(hintsUl);
      }
    }
  }

  async function refresh(runId) {
    if (!runId) {
      lastRunId = null;
      render(null);
      return;
    }
    lastRunId = runId;
    const req = ++seq;
    try {
      const data = await bridge.api("/api/runs/" + encodeURIComponent(runId) + "/context-doctor");
      if (req !== seq || lastRunId !== runId) {
        return;
      }
      render(data);
    } catch {
      if (req === seq) {
        render(null);
      }
    }
  }

  return {
    refresh,
    reset() {
      lastRunId = null;
      seq += 1;
      render(null);
    },
  };
}
