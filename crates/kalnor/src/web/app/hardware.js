// Einstellungen, Reiter „Hardware“ (P4): nur lesend, DOM-Texte ausschließlich über textContent.
// Die Antwort von GET /api/settings/hardware enthält nie Pfade; Ablagen erscheinen als Kennung.
// Ausgelagert aus app.js (UI-Strangler); DOM-Helfer kommen über das Bridge-Objekt.

import { tr } from "./dom.js";

function hwStatusText(status) {
  switch (status) {
    case "none":
      return tr("hardware.status_none", "No GPU detected. Models run on the CPU.");
    case "tool_missing":
      return tr("hardware.status_tool_missing", "NVIDIA GPU detected, but nvidia-smi is missing or not running. Install the driver.");
    case "unsupported":
      return tr("hardware.status_unsupported", "Only AMD or Intel detected. Kalnor does not read their VRAM; models run on the CPU.");
    case "timeout":
      return tr("hardware.status_timeout", "nvidia-smi did not respond in time. Please try again shortly.");
    default:
      return "";
  }
}

function hwLocale() {
  const win = typeof globalThis !== "undefined" ? globalThis.window : undefined;
  return win && win.KalnorI18n && typeof win.KalnorI18n.locale === "function"
    ? win.KalnorI18n.locale()
    : "en-US";
}

export function hwGib(mib) {
  return typeof mib === "number"
    ? (mib / 1024).toLocaleString(hwLocale(), { maximumFractionDigits: 1, minimumFractionDigits: 1 }) + " GiB"
    : tr("hardware.unknown", "unknown");
}

export function createHardwarePanel(bridge) {
  const { api, byId, el, leeren, vorlage } = bridge;
  const HW = { daten: null, fehler: null, laedt: false };

  async function load(refresh) {
    HW.laedt = true;
    render();
    try {
      HW.daten = await api("/api/settings/hardware" + (refresh ? "?refresh=1" : ""));
      HW.fehler = null;
    } catch (fehler) {
      HW.fehler = fehler.message;
    }
    HW.laedt = false;
    render();
  }

  function render() {
    const ziel = byId("ein-hardware-inhalt");
    if (!ziel) return;
    leeren(ziel);
    const kopf = el("div", "kontingente-aktion");
    kopf.appendChild(el("h3", "", tr("hardware.title", "Hardware")));
    const neu = el("button", "knopf ghost", tr("hardware.reread", "Read again"));
    neu.type = "button";
    neu.disabled = HW.laedt;
    neu.addEventListener("click", () => load(true));
    kopf.appendChild(neu);
    ziel.appendChild(kopf);
    if (HW.fehler && !HW.daten) {
      const f = el("p", "feld-fehler", HW.fehler);
      f.role = "alert";
      ziel.appendChild(f);
      return;
    }
    const d = HW.daten;
    if (!d) {
      ziel.appendChild(vorlage("t-skel-detail"));
      return;
    }
    const statusText = hwStatusText(d.gpu_status);
    if (statusText) ziel.appendChild(el("p", "feld-info", statusText));
    const liste = el("ul", "lokal-liste");
    const zeile = (text) => liste.appendChild(el("li", "", text));
    const unknownName = tr("hardware.name_unknown", "Unknown name");
    (Array.isArray(d.gpus) ? d.gpus : []).forEach((g) => {
      const ort = typeof g.index === "number" ? "GPU " + g.index : "GPU";
      let text = ort + ": " + (g.name || unknownName) + " (" + g.vendor + ")";
      if (typeof g.vram_total_mib === "number") {
        text += ", " + tr("hardware.gpu_vram", "{total} VRAM, used {used}, free {free}", {
          total: hwGib(g.vram_total_mib),
          used: hwGib(g.vram_used_mib),
          free: hwGib(g.vram_free_mib),
        });
        if (g.driver) text += ", " + tr("hardware.gpu_driver", "driver {driver}", { driver: g.driver });
        if (g.managed_server_running) text += ", " + tr("hardware.gpu_managed_running", "managed server running");
      } else {
        text += ", " + tr("hardware.gpu_vram_unreadable", "VRAM unreadable");
      }
      zeile(text);
    });
    if (d.ram) {
      zeile(tr("hardware.ram_line", "RAM: {total} total, {available} available", {
        total: hwGib(d.ram.total_mib),
        available: hwGib(d.ram.available_mib),
      }));
    }
    if (d.cpu) {
      zeile(tr("hardware.cpu_line", "CPU: {name} ({cores} cores, {threads} threads)", {
        name: d.cpu.name || unknownName,
        cores: d.cpu.cores,
        threads: d.cpu.threads,
      }));
    }
    (Array.isArray(d.storage) ? d.storage : []).forEach((a) => {
      zeile(tr("hardware.storage_line", "Storage {store}: {free} free", {
        store: a.store,
        free: hwGib(a.free_bytes / 1048576),
      }));
    });
    ziel.appendChild(liste);
    if (d.budget) {
      ziel.appendChild(el("h3", "", tr("hardware.budget_title", "VRAM budget for models (GPU {gpu})", { gpu: d.budget.gpu })));
      ziel.appendChild(el("p", "ein-satz", tr("hardware.budget_summary", "Approx. {vram} (free VRAM minus {buffer} MiB buffer).", {
        vram: hwGib(d.budget.vram_for_models_mib),
        buffer: d.budget.buffer_mib,
      })));
      (Array.isArray(d.budget.notes) ? d.budget.notes : []).forEach((n) => ziel.appendChild(el("p", "feld-info", n)));
      const budgetMib = typeof d.budget.vram_for_models_mib === "number" ? d.budget.vram_for_models_mib : 0;
      if (budgetMib > 0) {
        ziel.appendChild(el("h3", "", tr("hardware.fit_guide_title", "Model fit guide for your GPU")));
        const guide = el("ul", "lokal-liste hw-fit-guide");
        const addTier = (stufe, badgeText, descText) => {
          const li = el("li", "hw-fit-item");
          li.appendChild(el("span", "ampel-badge ampel-" + stufe, badgeText));
          li.appendChild(el("span", "hw-fit-desc", descText));
          guide.appendChild(li);
        };
        addTier(
          "green",
          tr("hardware.fit_green_label", "Green · Full VRAM"),
          tr("hardware.fit_green_desc", "Models up to ~{size} (weights + KV cache) fit completely in VRAM for maximum speed.", { size: hwGib(budgetMib) })
        );
        addTier(
          "yellow",
          tr("hardware.fit_yellow_label", "Yellow · Sparse MoE"),
          tr("hardware.fit_yellow_desc", "Larger MoE models (e.g. 30B-A3B / 35B-A3B) run fast with --n-cpu-moe hybrid RAM offloading when free RAM allows.")
        );
        addTier(
          "red",
          tr("hardware.fit_red_label", "Red · Heavy CPU offload"),
          tr("hardware.fit_red_desc", "Dense models significantly above ~{size} fall back heavily to CPU/RAM and become very slow.", { size: hwGib(budgetMib) })
        );
        ziel.appendChild(guide);
      }
    }
  }

  return { load, render };
}
