// Einstellungen, Reiter „Hardware“ (P4): nur lesend, DOM-Texte ausschließlich über textContent.
// Die Antwort von GET /api/settings/hardware enthält nie Pfade; Ablagen erscheinen als Kennung.
// Ausgelagert aus app.js (UI-Strangler); DOM-Helfer kommen über das Bridge-Objekt.

const HW_STATUS = {
  none: "Keine GPU erkannt. Modelle laufen auf der CPU.",
  tool_missing: "NVIDIA-GPU erkannt, aber nvidia-smi fehlt oder läuft nicht. Installiere den Treiber.",
  unsupported: "Nur AMD oder Intel erkannt. Deren VRAM liest Kalnor nicht, Modelle laufen auf der CPU.",
  timeout: "nvidia-smi antwortet nicht rechtzeitig. Versuche es gleich noch einmal."
};

export function hwGib(mib) {
  return typeof mib === "number" ? (mib / 1024).toLocaleString("de-DE", { maximumFractionDigits: 1, minimumFractionDigits: 1 }) + " GiB" : "unbekannt";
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
    kopf.appendChild(el("h3", "", "Hardware"));
    const neu = el("button", "knopf ghost", "Erneut lesen");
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
    if (HW_STATUS[d.gpu_status]) ziel.appendChild(el("p", "feld-info", HW_STATUS[d.gpu_status]));
    const liste = el("ul", "lokal-liste");
    const zeile = (text) => liste.appendChild(el("li", "", text));
    (Array.isArray(d.gpus) ? d.gpus : []).forEach((g) => {
      const ort = typeof g.index === "number" ? "GPU " + g.index : "GPU";
      let text = ort + ": " + (g.name || "Name unbekannt") + " (" + g.vendor + ")";
      if (typeof g.vram_total_mib === "number") {
        text += ", " + hwGib(g.vram_total_mib) + " VRAM, belegt " + hwGib(g.vram_used_mib) + ", frei " + hwGib(g.vram_free_mib);
        if (g.driver) text += ", Treiber " + g.driver;
        if (g.managed_server_running) text += ", verwalteter Server läuft";
      } else {
        text += ", VRAM nicht lesbar";
      }
      zeile(text);
    });
    if (d.ram) zeile("RAM: " + hwGib(d.ram.total_mib) + " gesamt, " + hwGib(d.ram.available_mib) + " verfügbar");
    if (d.cpu) zeile("CPU: " + (d.cpu.name || "Name unbekannt") + " (" + d.cpu.cores + " Kerne, " + d.cpu.threads + " Threads)");
    (Array.isArray(d.storage) ? d.storage : []).forEach((a) => zeile("Platz " + a.store + ": " + hwGib(a.free_bytes / 1048576) + " frei"));
    ziel.appendChild(liste);
    if (d.budget) {
      ziel.appendChild(el("h3", "", "VRAM-Budget für Modelle (GPU " + d.budget.gpu + ")"));
      ziel.appendChild(el("p", "ein-satz", "Etwa " + hwGib(d.budget.vram_for_models_mib) + " (freies VRAM minus " + d.budget.buffer_mib + " MiB Puffer)."));
      (Array.isArray(d.budget.notes) ? d.budget.notes : []).forEach((n) => ziel.appendChild(el("p", "feld-info", n)));
    }
  }

  return { load, render };
}
