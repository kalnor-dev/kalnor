/* Terminal in der App (Modul, wird von app.js erst beim ersten Öffnen geladen).
   Anzeige über xterm.js (eingebettet unter /terminal/, nur lokal, mit eigenem Patch für die CSP).
   Die Verbindung ist ein WebSocket zum eigenen Origin (Cookie, Origin-Prüfung auf dem Server).
   Eingabe geht als Binärrahmen, Größenänderungen als Textrahmen {"resize":[spalten,zeilen]}.
   Ausgabe der Shell wird nur an xterm.js übergeben, nie als HTML gesetzt. */

const T = {
  lib: null,
  term: null,
  fit: null,
  ws: null,
  key: null,
  beob: null,
  farbe: null,
  flaeche: null,
  kopieFn: null,
  kopiePuffer: "",
  kopieTimer: null,
  kopieVorher: null,
  gen: 0
};
const kodierer = new TextEncoder();

function tr(key, fallback) {
  if (typeof window !== "undefined" && window.KalnorI18n && typeof window.KalnorI18n.t === "function") {
    const value = window.KalnorI18n.t(key);
    if (value && value !== key) {
      return value;
    }
  }
  return fallback;
}

function cssWert(name, ersatz) {
  const wert = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return wert || ersatz;
}

function farben() {
  return {
    background: cssWert("--flaeche-2", "#ffffff"),
    foreground: cssWert("--text", "#1d1b1a"),
    cursor: cssWert("--text", "#1d1b1a"),
    selectionBackground: cssWert("--rand_bedienelement", "#b0aca8")
  };
}

async function laden() {
  if (T.lib) {
    return T.lib;
  }
  const [x, f, css] = await Promise.all([
    import("/terminal/xterm.mjs"),
    import("/terminal/addon-fit.mjs"),
    fetch("/terminal/xterm.css", { credentials: "same-origin" }).then((r) => {
      if (!r.ok) {
        throw new Error("xterm.css");
      }
      return r.text();
    })
  ]);
  const blatt = new CSSStyleSheet();
  blatt.replaceSync(css);
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, blatt];
  T.lib = { Terminal: x.Terminal, FitAddon: f.FitAddon };
  return T.lib;
}

export function offen() {
  return Boolean(T.ws && T.ws.readyState <= 1);
}

export function anpassen() {
  if (T.fit && T.term && T.term.element && T.term.element.offsetParent !== null) {
    try {
      T.fit.fit();
    } catch (fehler) {
      /* Fläche gerade nicht messbar */
    }
  }
}

export function fokus() {
  if (T.term) {
    T.term.focus();
  }
}

function kopieMelden(status) {
  if (!status) {
    return;
  }
  const hinweis = tr("apply.conflict_branch_copied", "Copied");
  if (T.kopieTimer !== null) {
    clearTimeout(T.kopieTimer);
  } else {
    T.kopieVorher = status.textContent;
  }
  status.textContent = hinweis;
  T.kopieTimer = setTimeout(() => {
    T.kopieTimer = null;
    if (status.textContent === hinweis && T.kopieVorher !== null) {
      status.textContent = T.kopieVorher;
    }
    T.kopieVorher = null;
  }, 1400);
}

function kopiereText(text, status) {
  if (!text) {
    return;
  }
  const rueckfall = () => {
    let ok = false;
    T.kopiePuffer = text;
    try {
      ok = Boolean(document.execCommand && document.execCommand("copy"));
    } catch (fehler) {
      ok = false;
    } finally {
      T.kopiePuffer = "";
    }
    if (ok) {
      kopieMelden(status);
    }
  };
  if (typeof navigator !== "undefined" && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
    navigator.clipboard.writeText(text).then(() => kopieMelden(status), rueckfall);
  } else {
    rueckfall();
  }
}

/* Tastenkuerzel fuer Kopieren/Einfuegen im Terminal. Gibt `false` zurueck, wenn xterm die
   Taste nicht als PTY-Steuerzeichen senden soll (`Ctrl+C` ohne Auswahl bleibt SIGINT). */
export function terminalTastenkuerzel(ev, term, status) {
  if (!ev || ev.type !== "keydown") {
    return true;
  }
  const taste = typeof ev.key === "string" ? ev.key.toLowerCase() : "";
  if (ev.ctrlKey && ev.shiftKey && !ev.altKey && !ev.metaKey && taste === "c") {
    ev.preventDefault();
    if (term.hasSelection()) {
      kopiereText(term.getSelection(), status);
    }
    return false;
  }
  if ((ev.ctrlKey || ev.metaKey) && !ev.shiftKey && !ev.altKey && taste === "c" && term.hasSelection()) {
    ev.preventDefault();
    kopiereText(term.getSelection(), status);
    term.clearSelection();
    return false;
  }
  if (ev.ctrlKey && !ev.shiftKey && !ev.altKey && !ev.metaKey && ev.key === "Insert" && term.hasSelection()) {
    ev.preventDefault();
    kopiereText(term.getSelection(), status);
    return false;
  }
  if (ev.ctrlKey && ev.shiftKey && !ev.altKey && !ev.metaKey && taste === "v") {
    return false;
  }
  return true;
}

export function kopieEreignisBehandeln(ev, term) {
  const text = T.kopiePuffer || (term.hasSelection() ? term.getSelection() : "");
  if (!text || !ev.clipboardData) {
    return;
  }
  ev.clipboardData.setData("text/plain", text);
  ev.preventDefault();
}

export function schliessen() {
  T.gen += 1;
  if (T.kopieTimer !== null) {
    clearTimeout(T.kopieTimer);
    T.kopieTimer = null;
    T.kopieVorher = null;
  }
  if (T.flaeche && T.kopieFn) {
    T.flaeche.removeEventListener("copy", T.kopieFn);
  }
  T.flaeche = null;
  T.kopieFn = null;
  T.kopiePuffer = "";
  if (T.beob) {
    T.beob.disconnect();
    T.beob = null;
  }
  if (T.farbe) {
    T.farbe.removeEventListener("change", T.farbeFn);
    T.farbe = null;
  }
  if (T.ws) {
    T.ws.close();
    T.ws = null;
  }
  if (T.term) {
    T.term.dispose();
    T.term = null;
    T.fit = null;
  }
  T.key = null;
}

/* Öffnet (oder zeigt wieder) das Terminal für `schluessel` (Lauf-ID oder ""). `flaeche` ist
   das leere Element, `status` bekommt Statustexte, `beiEnde` wird aufgerufen, wenn die
   Verbindung endet (Shell beendet, Server lehnt ab, Sitzung abgelaufen). */
export async function oeffnen(flaeche, status, schluessel, beiEnde) {
  if (T.ws && T.key === schluessel && T.ws.readyState <= 1) {
    anpassen();
    fokus();
    return;
  }
  schliessen();
  const gen = T.gen;
  status.textContent = tr("terminal.starting", "Starting ...");
  let lib;
  try {
    lib = await laden();
    await document.fonts.load('13px "Kalnor Mono"');
  } catch (fehler) {
    if (!lib) {
      status.textContent = tr("terminal.load_failed", "Could not load terminal view.");
      beiEnde();
      return;
    }
  }
  if (gen !== T.gen) {
    return;
  }
  const term = new lib.Terminal({
    fontFamily: cssWert("--mono", "monospace"),
    fontSize: 13,
    cursorBlink: true,
    scrollback: 5000,
    theme: farben()
  });
  const fit = new lib.FitAddon();
  term.loadAddon(fit);
  flaeche.replaceChildren();
  term.open(flaeche);
  T.flaeche = flaeche;
  T.kopieFn = (ev) => kopieEreignisBehandeln(ev, term);
  flaeche.addEventListener("copy", T.kopieFn);
  term.attachCustomKeyEventHandler((ev) => terminalTastenkuerzel(ev, term, status));
  try {
    fit.fit();
  } catch (fehler) {
    /* Fläche nicht sichtbar: der Beobachter passt später an */
  }
  T.term = term;
  T.fit = fit;
  T.key = schluessel;
  const adresse =
    "ws://" + window.location.host + "/api/terminal?cols=" + term.cols + "&rows=" + term.rows +
    (schluessel ? "&run=" + encodeURIComponent(schluessel) : "");
  const ws = new WebSocket(adresse);
  ws.binaryType = "arraybuffer";
  T.ws = ws;
  let verbunden = false;
  ws.addEventListener("open", () => {
    verbunden = true;
    status.textContent = tr("terminal.connected", "Connected");
    term.focus();
  });
  ws.addEventListener("message", (ereignis) => {
    if (ereignis.data instanceof ArrayBuffer) {
      term.write(new Uint8Array(ereignis.data));
    }
  });
  ws.addEventListener("close", () => {
    if (gen !== T.gen) {
      return;
    }
    status.textContent = verbunden
      ? tr("terminal.ended", "Ended")
      : tr("terminal.disconnected", "Not connected: terminal disabled or rejected");
    if (verbunden) {
      term.write("\r\n" + tr("terminal.connection_closed", "[Connection closed]") + "\r\n");
    }
    beiEnde();
  });
  term.onData((text) => {
    if (ws.readyState === 1) {
      ws.send(kodierer.encode(text));
    }
  });
  term.onResize((groesse) => {
    if (ws.readyState === 1) {
      ws.send(JSON.stringify({ resize: [groesse.cols, groesse.rows] }));
    }
  });
  T.beob = new ResizeObserver(() => anpassen());
  T.beob.observe(flaeche);
  T.farbe = window.matchMedia("(prefers-color-scheme: dark)");
  T.farbeFn = () => {
    if (T.term) {
      T.term.options.theme = farben();
    }
  };
  T.farbe.addEventListener("change", T.farbeFn);
}
