// Chain usage aggregation query builders, formatters, and report view controller.
// Strict CSP: zero inline markup, DOM updates exclusively via textContent.

export const KV_MAX = 100;
export const KV_ALTER = 60000;

/**
 * Compute start of the requested reporting period as UTC YYYY-MM-DD (empty for all-time).
 */
export function kettenSeit(zeitraum, now = new Date()) {
  const tag = (d) => d.toISOString().slice(0, 10);
  const heute = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate()));
  if (zeitraum === "today") {
    return tag(heute);
  }
  if (zeitraum === "week") {
    heute.setUTCDate(heute.getUTCDate() - ((heute.getUTCDay() + 6) % 7));
    return tag(heute);
  }
  if (zeitraum === "month") {
    return tag(new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), 1)));
  }
  return "";
}

/**
 * Build URL query string for `/api/chains/report`.
 */
export function kettenAbfrage(gruppe, zeitraum, max = KV_MAX, now = new Date()) {
  const q = new URLSearchParams({ by: gruppe, last: String(max) });
  const seit = kettenSeit(zeitraum, now);
  if (seit) {
    q.set("since", seit);
  }
  return q.toString();
}

/**
 * Format a chain report group key (role, verdict, or backend:model@effort).
 */
export function kettenGruppeName(art, schluessel, deps = {}) {
  const { stufen = [], urteile = {}, rolleText = (r) => [r.backend, r.model, r.effort].filter(Boolean).join(":") } = deps;
  if (art === "role") {
    return (stufen.find((x) => x[0] === schluessel) || [0, schluessel === "unknown" ? "unbekannt" : String(schluessel)])[1];
  }
  if (art === "verdict") {
    return urteile[schluessel] || (schluessel === "unreviewed" ? "nicht reviewt" : schluessel === "unknown" ? "ohne Urteil" : String(schluessel));
  }
  const m = /^([^:]+):(.*?)(?:@([a-z]+))?$/.exec(String(schluessel));
  return m ? rolleText({ backend: m[1], model: m[2] === "?" ? null : m[2], effort: m[3] || null }) : String(schluessel);
}

/**
 * Format an aggregated sum object `{ sum, unknown }` with lower-bound marker when partial.
 */
export function kettenSumme(lage, format, zahlOder = (v, d) => (typeof v === "number" && isFinite(v) ? v : d)) {
  if (!lage || typeof lage.sum !== "number") {
    return "–";
  }
  return (zahlOder(lage.unknown, 0) > 0 ? "≥ " : "") + format(lage.sum);
}

/**
 * Format a numeric metric or return an em-dash placeholder for unknown values.
 */
export function kettenWert(wert, format) {
  return typeof wert === "number" ? format(wert) : "–";
}

/**
 * Format a ratio in [0, 1] as a rounded percentage string or placeholder.
 */
export function kettenQuote(wert) {
  return typeof wert === "number" ? Math.round(wert * 100) + " %" : "–";
}

/**
 * Create the controller that fetches and renders `/api/chains/report` in the Costs view.
 */
export function createChainUsageController(deps) {
  const {
    $,
    api,
    leeren,
    vorlage,
    el,
    tr,
    zahlOder,
    usdMicro,
    kbZahl,
    kbDauer,
    kbZelle,
    kbMitBalken,
    ketteDatenFeld,
    zustandKarte,
    stufen,
    urteile,
    rolleText,
    kv,
    getState,
    renderKosten,
  } = deps;

  async function loadReport(force) {
    const appState = getState();
    const query = kettenAbfrage(kv.gruppe, appState.berichtZeitraum, KV_MAX);
    if (!force && kv.daten && kv.schluessel === query && Date.now() - kv.zeit < KV_ALTER) {
      return;
    }
    kv.gen += 1;
    const gen = kv.gen;
    try {
      const data = await api("/api/chains/report?" + query);
      if (gen !== kv.gen) {
        return;
      }
      kv.daten = data;
      kv.schluessel = query;
      kv.fehler = null;
      kv.zeit = Date.now();
    } catch (error) {
      if (gen !== kv.gen) {
        return;
      }
      kv.fehler = error.message;
    }
    if (getState().ansicht === "kosten") {
      renderKosten();
    }
  }

  function render() {
    const head = $("k-ketten-kopf");
    const target = $("k-ketten-tabelle");
    const foot = $("k-ketten-fussnote");
    foot.textContent = "";
    leeren(head);
    const appState = getState();
    const data = kv.daten && kv.schluessel === kettenAbfrage(kv.gruppe, appState.berichtZeitraum, KV_MAX) ? kv.daten : null;
    if (!data) {
      if (kv.fehler) {
        zustandKarte(target, {
          ikone: "alert",
          title: tr("app.p2_653cc97462", "Could not load evaluation"),
          text: kv.fehler,
          error: true,
          action: "Erneut versuchen",
          beiAktion: () => loadReport(true),
        });
      } else {
        target.replaceChildren(vorlage("t-skel-detail"));
      }
      return;
    }
    const chains = Array.isArray(data.chains) ? data.chains : [];
    if (!chains.length) {
      zustandKarte(target, {
        ikone: "chart",
        title: tr("app.p2_77fc0a8769", "No chains in this period"),
        text: tr("app.s_af95d25580", "Choose a longer period or start a chain."),
      });
      return;
    }
    const t = data.totals || {};
    const dl = el("dl", "k-daten");
    ketteDatenFeld(dl, tr("costs.source_chains", "Chains"), kbZahl(t.n_chains, true));
    ketteDatenFeld(
      dl,
      "Dauer",
      typeof t.wall_ms === "number"
        ? kbDauer(t.wall_ms)
        : typeof t.wall_ms_known === "number"
          ? "≥ " + kbDauer(t.wall_ms_known)
          : "–"
    );
    ketteDatenFeld(
      dl,
      tr("costs.title", "Costs"),
      typeof t.cost_micro_usd === "number"
        ? usdMicro(t.cost_micro_usd)
        : typeof t.cost_micro_usd_known === "number"
          ? "≥ " + usdMicro(t.cost_micro_usd_known)
          : "–"
    );
    ketteDatenFeld(dl, "Reparaturen", kbZahl(t.repairs, true));
    ketteDatenFeld(dl, "Kriterien", kbZahl(t.criteria, true));
    head.appendChild(dl);

    const groups = Array.isArray(data.groups) ? data.groups : [];
    const colNames = { role: "Rolle", model: tr("html.common.model", "Model"), verdict: "Urteil" };
    const table = el("table", "k-tabelle a-tabelle");
    const thead = el("thead");
    const headerRow = el("tr");
    [
      colNames[kv.gruppe] || "Gruppe",
      tr("costs.source_chains", "Chains"),
      tr("app.p2_4ca5384a22", "Steps"),
      "Dauer Σ",
      "Dauer Median",
      "Dauer p80",
      tr("app.p2_8a146ef5e0", "Total cost"),
      tr("app.p2_0a03071630", "Median cost"),
      tr("app.p2_067354b545", "Cost p80"),
      "Erfolgsquote",
      "Reparaturquote",
      tr("app.p2_c374c4b701", "Cost per criterion"),
    ].forEach((name) => {
      const th = el("th", "", name);
      th.scope = "col";
      headerRow.appendChild(th);
    });
    thead.appendChild(headerRow);
    table.appendChild(thead);
    const totalTime = groups.reduce((a, g) => a + (g.duration_ms ? zahlOder(g.duration_ms.sum, 0) : 0), 0);
    const totalCost = groups.reduce((a, g) => a + (g.cost_micro_usd ? zahlOder(g.cost_micro_usd.sum, 0) : 0), 0);
    const tbody = el("tbody");
    groups.forEach((g) => {
      const row = el("tr");
      const th = el("th", "", kettenGruppeName(kv.gruppe, g.key, { stufen, urteile, rolleText }));
      th.scope = "row";
      th.dataset.label = colNames[kv.gruppe] || "Gruppe";
      row.appendChild(th);
      const num = (label, text) => {
        kbZelle(row, label, "num").textContent = text;
      };
      num(tr("costs.source_chains", "Chains"), kbZahl(g.n_chains, true));
      num(tr("app.p2_4ca5384a22", "Steps"), kbZahl(g.n_steps, true));
      const dur = g.duration_ms || {};
      kbMitBalken(
        kbZelle(row, "Dauer Σ", "num"),
        kettenSumme(dur, kbDauer, zahlOder),
        typeof dur.sum === "number" && totalTime > 0 ? dur.sum / totalTime : null,
        "Zeitanteil"
      );
      num("Dauer Median", kettenWert(dur.median, kbDauer));
      num("Dauer p80", kettenWert(dur.p80, kbDauer));
      const cost = g.cost_micro_usd || {};
      kbMitBalken(
        kbZelle(row, tr("app.p2_8a146ef5e0", "Total cost"), "num"),
        kettenSumme(cost, usdMicro, zahlOder),
        typeof cost.sum === "number" && totalCost > 0 ? cost.sum / totalCost : null,
        "Kostenanteil"
      );
      num(tr("app.p2_0a03071630", "Median cost"), kettenWert(cost.median, usdMicro));
      num(tr("app.p2_067354b545", "Cost p80"), kettenWert(cost.p80, usdMicro));
      num("Erfolgsquote", kettenQuote(g.ok_rate));
      num("Reparaturquote", kettenQuote(g.repair_rate));
      num(tr("app.p2_c374c4b701", "Cost per criterion"), kettenWert(g.cost_per_criterion_micro_usd, usdMicro));
      tbody.appendChild(row);
    });
    table.appendChild(tbody);
    const box = el("div", "a-tabelle-box");
    box.appendChild(table);
    target.replaceChildren(box);
    foot.textContent =
      "Ausgewertet werden die letzten " +
      KV_MAX +
      tr(
        "app.s_c8c587a012",
        " chains from the start of the period (UTC, weeks start Monday). Costs are API-equivalent at list prices; subscriptions cost nothing per token. \"≥\" means at least, because some values are missing. Host steps have no cost and only count toward role and duration. Median and p80 mean little with few chains."
      );
  }

  return { loadReport, render };
}
