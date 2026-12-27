import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const [, , chromeBin, configPath] = process.argv;
if (!chromeBin || !configPath) {
  console.error("Nutzung: cdp_audit.mjs <chrome-bin> <config-json>");
  process.exit(2);
}

const config = JSON.parse(fs.readFileSync(configPath, "utf8"));
const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "kalnor-ui-cdp-"));
let chromeProc = null;
let ws = null;

function waitForBrowserWs(proc) {
  return new Promise((resolve, reject) => {
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Chrome-Start Timeout (stderr: ${stderrBuf.slice(-400)})`));
    }, 15000);
    proc.stderr.on("data", (chunk) => {
      stderrBuf += chunk.toString("utf8");
      const m = stderrBuf.match(/DevTools listening on (ws:\/\/127\.0\.0\.1:\d+\/devtools\/browser\/[^\s]+)/);
      if (m) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    });
    proc.once("exit", (code, sig) => {
      clearTimeout(timer);
      reject(new Error(`Chrome frühzeitig beendet (code=${code}, sig=${sig}): ${stderrBuf.slice(-400)}`));
    });
  });
}

function createCdpClient(socket) {
  let nextId = 1;
  const pending = new Map();
  const events = [];
  socket.addEventListener("message", (ev) => {
    const msg = JSON.parse(String(ev.data));
    if (typeof msg.id === "number") {
      const entry = pending.get(msg.id);
      if (entry) {
        pending.delete(msg.id);
        if (msg.error) {
          entry.reject(new Error(`CDP ${entry.method}: ${msg.error.message}`));
        } else {
          entry.resolve(msg.result);
        }
      }
    } else if (msg.method) {
      for (let i = events.length - 1; i >= 0; i--) {
        if (events[i].predicate(msg)) {
          const item = events.splice(i, 1)[0];
          item.resolve(msg);
        }
      }
    }
  });

  function send(method, params = {}, sessionId = undefined) {
    const id = nextId++;
    const payload = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`CDP Timeout bei ${method}`));
      }, 15000);
      pending.set(id, {
        method,
        resolve: (v) => {
          clearTimeout(timer);
          resolve(v);
        },
        reject: (e) => {
          clearTimeout(timer);
          reject(e);
        },
      });
      socket.send(JSON.stringify(payload));
    });
  }

  function waitEvent(method, sessionId, timeoutMs = 10000) {
    return new Promise((resolve, reject) => {
      const item = {
        predicate: (msg) => msg.method === method && (!sessionId || msg.sessionId === sessionId),
        resolve: (msg) => {
          clearTimeout(timer);
          resolve(msg);
        },
      };
      const timer = setTimeout(() => {
        const idx = events.indexOf(item);
        if (idx >= 0) events.splice(idx, 1);
        reject(new Error(`Warten auf Event ${method} abgelaufen`));
      }, timeoutMs);
      events.push(item);
    });
  }

  return { send, waitEvent };
}

function buildPageAuditExpression(
  alignmentTolPx,
  minContrastPercent,
  layoutMode,
  minWidthUsagePct,
  maxProseChars
) {
  return `(() => {
    const ALIGN_TOL = ${Number(alignmentTolPx) || 2};
    const MIN_CONTRAST = ${Number(minContrastPercent) || 450};
    const LAYOUT_MODE = ${JSON.stringify(layoutMode || "workspace-full")};
    const MIN_WIDTH_USAGE = ${Number(minWidthUsagePct) || 0};
    const MAX_PROSE_CHARS = ${Number(maxProseChars) || 0};

    function isVisible(el) {
      if (el.classList && el.classList.contains("sr-only")) return false;
      const style = getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") return false;
      const r = el.getBoundingClientRect();
      return r.width > 2 && r.height > 2;
    }

    function selectorOf(el) {
      if (el.id) return "#" + el.id;
      const cls = (typeof el.className === "string" ? el.className.trim() : "")
        .split(/\\s+/).filter(Boolean).slice(0, 2).join(".");
      return cls ? el.tagName.toLowerCase() + "." + cls : el.tagName.toLowerCase();
    }

    function parseColor(str) {
      const m = /rgba?\\(\\s*(\\d+)\\s*,\\s*(\\d+)\\s*,\\s*(\\d+)(?:\\s*,\\s*([\\d.]+))?\\s*\\)/.exec(str || "");
      if (!m) return null;
      return {
        r: Number(m[1]),
        g: Number(m[2]),
        b: Number(m[3]),
        a: m[4] === undefined ? 1 : Number(m[4]),
      };
    }

    function blend(fg, bg) {
      const a = fg.a;
      return {
        r: fg.r * a + bg.r * (1 - a),
        g: fg.g * a + bg.g * (1 - a),
        b: fg.b * a + bg.b * (1 - a),
        a: 1,
      };
    }

    function effectiveBg(el) {
      let chain = [];
      let cur = el;
      while (cur && cur.nodeType === 1) {
        const c = parseColor(getComputedStyle(cur).backgroundColor);
        if (c && c.a > 0) chain.push(c);
        cur = cur.parentElement;
      }
      let bg = { r: 255, g: 255, b: 255, a: 1 };
      for (let i = chain.length - 1; i >= 0; i--) {
        bg = blend(chain[i], bg);
      }
      return bg;
    }

    function relLum(c) {
      const ch = [c.r, c.g, c.b].map((v) => {
        const s = v / 255;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      });
      return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
    }

    function contrastPercent(fg, bg) {
      const effFg = fg.a < 1 ? blend(fg, bg) : fg;
      const l1 = relLum(effFg);
      const l2 = relLum(bg);
      const hi = Math.max(l1, l2);
      const lo = Math.min(l1, l2);
      return Math.round(((hi + 0.05) / (lo + 0.05)) * 100);
    }

    const layoutIssues = [];
    const contrastIssues = [];
    const styleFingerprints = [];
    const visibleTexts = [];
    const seenTexts = new Set();
    function addVisibleText(role, selector, text) {
      const clean = (text || "").replace(/\\s+/g, " ").trim();
      if (!clean) return;
      const key = role + "\\u0000" + selector + "\\u0000" + clean;
      if (seenTexts.has(key)) return;
      seenTexts.add(key);
      visibleTexts.push({ role, selector, text: clean });
    }

    const docEl = document.documentElement;
    if (docEl.scrollWidth > docEl.clientWidth + 1) {
      layoutIssues.push({
        rule: "page_horizontal_overflow",
        severity: "error",
        selector: "html",
        message: "Horizontaler Seiten-Überlauf: scrollWidth=" + docEl.scrollWidth + "px > clientWidth=" + docEl.clientWidth + "px",
      });
    }

    // Raumnutzung auf Desktop-Viewports (>= 1280px) fuer Werkzeug-UIs pruefen
    if (window.innerWidth >= 1280 && LAYOUT_MODE === "workspace-full" && MIN_WIDTH_USAGE > 0) {
      let candidates = Array.from(document.querySelectorAll("main, [role='main'], header, nav, section, article, aside, table, form"))
        .filter((el) => {
          if (!isVisible(el)) return false;
          const r = el.getBoundingClientRect();
          return r.width > 40 && r.height > 20;
        });
      if (candidates.length === 0 && document.body) {
        candidates = Array.from(document.body.children).filter(isVisible);
        if (candidates.length === 1 && candidates[0].getBoundingClientRect().width >= window.innerWidth * 0.95) {
          const inner = Array.from(candidates[0].children).filter(isVisible);
          if (inner.length > 0) candidates = inner;
        }
      }
      if (candidates.length > 0) {
        let minLeft = window.innerWidth;
        let maxRight = 0;
        for (const el of candidates) {
          const r = el.getBoundingClientRect();
          if (r.left < minLeft) minLeft = r.left;
          if (r.right > maxRight) maxRight = r.right;
        }
        const span = Math.max(0, maxRight - minLeft);
        const usagePct = Math.round((span / window.innerWidth) * 100);
        if (
          usagePct < MIN_WIDTH_USAGE &&
          minLeft > window.innerWidth * 0.12 &&
          window.innerWidth - maxRight > window.innerWidth * 0.12
        ) {
          layoutIssues.push({
            rule: "narrow_centered_shell",
            severity: usagePct < 60 ? "error" : "warn",
            selector: "body",
            message: "Desktop-Fläche nur zu " + usagePct + "% genutzt (" + Math.round(span) + "px von " + window.innerWidth + "px, Minimum " + MIN_WIDTH_USAGE + "%); Werkzeug-Layout vollbreit anlegen (Master-Detail, breite Tabellen, Neben-Panels) und nur Fließtext innen auf 60-75ch begrenzen.",
          });
        }
      }
    }

    // Ueberbreite Fliesstext-Spalten (>90 Zeichen pro Zeile) erkennen
    if (MAX_PROSE_CHARS > 0) {
      for (const p of document.querySelectorAll("p")) {
        if (!isVisible(p) || p.closest("table, pre, code")) continue;
        const txt = (p.innerText || "").replace(/\\s+/g, " ").trim();
        if (txt.length < 120) continue;
        const r = p.getBoundingClientRect();
        const fsPx = parseFloat(getComputedStyle(p).fontSize) || 16;
        const approxChars = Math.round((r.width * 100) / (fsPx * 55));
        if (approxChars > MAX_PROSE_CHARS) {
          layoutIssues.push({
            rule: "prose_line_too_wide",
            severity: "warn",
            selector: selectorOf(p),
            message: "Fließtext-Spalte zu breit (ca. " + approxChars + " Zeichen/Zeile, Grenze " + MAX_PROSE_CHARS + "): Lesbarkeit innen auf 60-75ch ('max-width: 65ch') begrenzen.",
          });
        }
      }
    }

    const clipSelectors = "button, a, label, th, td, h1, h2, h3, [role='tab']";
    for (const el of document.querySelectorAll(clipSelectors)) {
      if (!isVisible(el)) continue;
      const st = getComputedStyle(el);
      if (st.textOverflow !== "ellipsis" && el.scrollWidth > el.clientWidth + 2 && el.clientWidth > 10) {
        layoutIssues.push({
          rule: "text_overflow",
          selector: selectorOf(el),
          message: "Text läuft horizontal über Container hinaus (" + el.scrollWidth + "px > " + el.clientWidth + "px): " + (el.innerText || "").trim().slice(0, 60),
        });
      }
    }

    // Ueberlappung sichtbarer interaktiver Geschwister-Elemente pruefen
    const interactive = Array.from(document.querySelectorAll("button, input, select, textarea, a, [role='tab']")).filter(isVisible);
    const parentGroups = new Map();
    for (const el of interactive) {
      if (!el.parentElement) continue;
      if (!parentGroups.has(el.parentElement)) parentGroups.set(el.parentElement, []);
      parentGroups.get(el.parentElement).push(el);
    }
    for (const [, group] of parentGroups) {
      if (group.length < 2) continue;
      const rects = group.map((el) => ({
        el,
        r: el.getBoundingClientRect(),
        abs: ["absolute", "fixed"].includes(getComputedStyle(el).position),
      }));
      for (let i = 0; i < rects.length; i++) {
        for (let j = i + 1; j < rects.length; j++) {
          if (rects[i].abs !== rects[j].abs) {
            const cardRect = rects[i].abs ? rects[j].r : rects[i].r;
            if (cardRect.height >= 56) continue;
          }
          const a = rects[i].r;
          const b = rects[j].r;
          const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
          const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
          if (ox > 2 && oy > 2) {
            layoutIssues.push({
              rule: "element_overlap",
              selector: selectorOf(rects[i].el) + " / " + selectorOf(rects[j].el),
              message: "Sichtbare Kontrollelemente überlappen um " + Math.round(ox) + "x" + Math.round(oy) + "px",
            });
          }
        }
      }
    }

    // Ueberlappung sichtbarer Text-Geschwister in Flex-/Grid-Containern pruefen
    for (const container of document.querySelectorAll("div, li, header, footer, section, article")) {
      if (!isVisible(container) || container.closest("pre, code, .xterm")) continue;
      const cst = getComputedStyle(container);
      if (!cst.display.includes("flex") && !cst.display.includes("grid")) continue;
      const textKids = Array.from(container.children).filter((el) => {
        if (!isVisible(el) || el.classList.contains("sr-only")) return false;
        const st = getComputedStyle(el);
        if (st.position === "absolute" || st.position === "fixed") return false;
        if (!((el.innerText || "").trim())) return false;
        const r = el.getBoundingClientRect();
        return r.width > 4 && r.height > 4;
      });
      if (textKids.length < 2 || textKids.length > 12) continue;
      const rects = textKids.map((el) => {
        const st = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        const effRight = st.overflowX === "visible" && el.scrollWidth > el.clientWidth + 2
          ? r.left + el.scrollWidth
          : r.right;
        return { el, r: { left: r.left, right: effRight, top: r.top, bottom: r.bottom } };
      });
      for (let i = 0; i < rects.length; i++) {
        for (let j = i + 1; j < rects.length; j++) {
          if (rects[i].el.contains(rects[j].el) || rects[j].el.contains(rects[i].el)) continue;
          const a = rects[i].r;
          const b = rects[j].r;
          const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
          const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
          if (ox > 4 && oy > 4) {
            layoutIssues.push({
              rule: "text_overlap",
              severity: "error",
              selector: selectorOf(rects[i].el) + " / " + selectorOf(rects[j].el),
              message: "Sichtbare Textelemente überlappen um " + Math.round(ox) + "x" + Math.round(oy) + "px",
            });
          }
        }
      }
    }

    // Ungewoellte mehrzeilige Umbrueche / verwaiste Einzelcontrols in Desktop-Aktionsleisten
    if (window.innerWidth >= 1280) {
      for (const bar of document.querySelectorAll("[role='toolbar'], .composer-fuss")) {
        if (!isVisible(bar)) continue;
        const bst = getComputedStyle(bar);
        if (!bst.display.includes("flex") || bst.flexDirection === "column") continue;
        const barRect = bar.getBoundingClientRect();
        if (barRect.width < 600) continue;
        const controls = Array.from(bar.children).filter((el) => {
          if (!isVisible(el) || el.classList.contains("sr-only") || el.classList.contains("composer-abstand")) return false;
          const r = el.getBoundingClientRect();
          return r.width > 4 && r.height > 4;
        });
        if (controls.length < 3) continue;
        const rows = [];
        for (const el of controls) {
          const r = el.getBoundingClientRect();
          const cy = (r.top + r.bottom) / 2;
          const row = rows.find((x) => Math.abs(x.cy - cy) <= 16);
          if (row) {
            row.items.push(el);
          } else {
            rows.push({ cy, items: [el] });
          }
        }
        if (rows.length >= 2) {
          const orphan = rows[rows.length - 1].items.length === 1;
          if (orphan || barRect.width >= 780) {
            layoutIssues.push({
              rule: "toolbar_orphan_wrap",
              severity: orphan ? "error" : "warn",
              selector: selectorOf(bar),
              message: "Aktionsleiste (" + Math.round(barRect.width) + "px) bricht in " + rows.length + " Zeilen um" + (orphan ? " (einzelnes Control in letzter Zeile)" : ""),
            });
          }
        }
      }
    }

    // Horizontale Zeilen-Alignment-Pruefung innerhalb von Flex-/Grid-Zeilen mit >=2 Kindern
    for (const container of document.querySelectorAll("header, nav, form, div, section, [role='tablist']")) {
      if (!isVisible(container)) continue;
      const st = getComputedStyle(container);
      if (!st.display.includes("flex") && !st.display.includes("grid")) continue;
      if (st.flexDirection === "column") continue;
      const kids = Array.from(container.children).filter(isVisible);
      if (kids.length < 2 || kids.length > 16) continue;
      const items = kids.map((el) => {
        const r = el.getBoundingClientRect();
        return { el, r, cy: (r.top + r.bottom) / 2 };
      });
      // Nur wenn Elemente wirklich nebeneinander liegen (vertikal gestapelte Grids ausschliessen)
      const first = items[0];
      const sameRow = items.filter((it) => {
        if (it === first) return true;
        const vertNah = Math.abs(it.cy - first.cy) < Math.max(first.r.height, 24);
        const horizGetrennt = Math.max(it.r.left, first.r.left) >= Math.min(it.r.right, first.r.right) - 2;
        return vertNah && horizGetrennt;
      });
      if (sameRow.length >= 2) {
        const cys = sameRow.map((it) => it.cy);
        const span = Math.round(Math.max(...cys) - Math.min(...cys));
        if (span > ALIGN_TOL && span < 40) {
          layoutIssues.push({
            rule: "row_alignment_drift",
            selector: selectorOf(container),
            message: "Vertikaler Mittenversatz in horizontaler Reihe beträgt " + span + "px (Grenze " + ALIGN_TOL + "px)",
          });
        }
      }
    }

    // Tabellen-Alignment (<th> vs erste <td>-Zeile je Spalte)
    for (const table of document.querySelectorAll("table")) {
      if (!isVisible(table)) continue;
      const ths = Array.from(table.querySelectorAll("thead th, tr:first-child th"));
      const firstRow = table.querySelector("tbody tr") || table.querySelector("tr:nth-child(2)");
      if (!ths.length || !firstRow) continue;
      const tds = Array.from(firstRow.querySelectorAll("td"));
      const cols = Math.min(ths.length, tds.length);
      for (let c = 0; c < cols; c++) {
        if (!isVisible(ths[c]) || !isVisible(tds[c])) continue;
        const thAlign = getComputedStyle(ths[c]).textAlign;
        const tdAlign = getComputedStyle(tds[c]).textAlign;
        if (thAlign !== tdAlign && !(thAlign === "start" && tdAlign === "left")) {
          layoutIssues.push({
            rule: "table_alignment_mismatch",
            selector: selectorOf(table) + " col " + (c + 1),
            message: "Tabellen-Spalte " + (c + 1) + ": th (" + thAlign + ") != td (" + tdAlign + ")",
          });
        }
      }
    }

    // Kontrast & Copy & Stil-Fingerabdruecke sammeln
    const textControls = document.querySelectorAll("button, [role='tab'], a, label, th, td, h1, h2, h3, p, input, select");
    for (const el of textControls) {
      if (!isVisible(el)) continue;
      const st = getComputedStyle(el);
      const rect = el.getBoundingClientRect();
      const tag = el.tagName.toLowerCase();
      const clsStr = typeof el.className === "string" ? el.className : "";
      const role = el.getAttribute("role") === "tab" ? "tab"
        : (tag === "button" && /\\b(lauf|start-knopf)\\b/.test(clsStr)) ? "listitem"
        : (tag === "h1" || tag === "h2" || tag === "h3") ? "heading"
        : tag === "a" ? "link"
        : tag === "p" ? "paragraph"
        : tag;

      if (tag === "button" || tag === "input" || tag === "select" || tag === "h1" || tag === "h2") {
        let kind = tag;
        if (tag === "select" && el.closest(".composer-fuss")) {
          kind = "select:compact";
        } else if (tag === "input") {
          const inputType = (el.getAttribute("type") || "text").toLowerCase();
          if (el.getAttribute("role") === "switch") {
            kind = "input:switch";
          } else if (["checkbox", "radio", "range", "color", "file", "hidden"].includes(inputType)) {
            kind = null;
          } else if (st.borderTopStyle === "none" && st.borderBottomStyle === "none") {
            kind = "input:embedded";
          }
        } else if (tag === "button") {
          const cls = clsStr;
          const roleAttr = el.getAttribute("role") || "";
          const hasText = ((el.innerText || "").trim().length > 0);
          if (/\\breiter-knopf\\b/.test(cls)) {
            kind = "button:tab-underline";
          } else if (/\\blauf-mehr\\b/.test(cls)) {
            kind = "button:icon-compact";
          } else if (/\\b(start-knopf|lauf)\\b/.test(cls)) {
            kind = null;
          } else if (/\\bgruppe-knopf\\b/.test(cls)) {
            kind = "button:group-header";
          } else if (roleAttr === "tab" || /\\bsegment-knopf\\b/.test(cls)) {
            kind = "button:tab";
          } else if (el.closest("nav") || /\\brail-knopf\\b/.test(cls)) {
            kind = "button:rail";
          } else if (/\\bchip\\b/.test(cls)) {
            kind = "button:chip";
          } else if (/\\bliste-ansicht-knopf\\b/.test(cls)) {
            kind = "button:segment-compact";
          } else if (/\\bliste-fuss-knopf\\b/.test(cls)) {
            kind = "button:docked";
          } else if (
            /\\b(klein-knopf|kopf-knopf|composer-senden|composer-knopf|arbeit-zu|bereich-schalter|ein-desktop-klapp)\\b/.test(cls) ||
            el.closest(".details-leiste, .w-leiste, .composer-fuss")
          ) {
            kind = (!hasText || /\\bicon\\b/.test(cls)) ? "button:icon-compact" : "button:compact";
          } else if (!hasText || /\\bicon\\b/.test(cls)) {
            kind = "button:icon";
          } else if (/\\bliste\\b/.test(cls) || el.hasAttribute("aria-pressed")) {
            kind = "button:nav";
          } else {
            kind = "button:action";
          }
        }
        if (kind) {
          styleFingerprints.push({
            kind,
            selector: selectorOf(el),
            heightPx: Math.round(rect.height),
            borderRadius: st.borderRadius,
            fontSize: st.fontSize,
            fontFamily: st.fontFamily,
          });
        }
      }

      const rawText = (el.innerText || "").replace(/\\s+/g, " ").trim();
      if (rawText) {
        addVisibleText(role, selectorOf(el), rawText);
        const fg = parseColor(st.color);
        if (fg) {
          const bg = effectiveBg(el);
          const ratio = contrastPercent(fg, bg);
          if (ratio < MIN_CONTRAST) {
            contrastIssues.push({
              rule: "low_contrast",
              selector: selectorOf(el),
              ratioPercent: ratio,
              message: "Kontrast " + (ratio / 100).toFixed(2) + ":1 unter Minimum " + (MIN_CONTRAST / 100).toFixed(2) + ":1 bei '" + rawText.slice(0, 40) + "'",
            });
          }
        }
      }
      const placeholder = (el.getAttribute("placeholder") || "").trim();
      if (placeholder) addVisibleText("placeholder", selectorOf(el), placeholder);
      const aria = (el.getAttribute("aria-label") || "").trim();
      if (aria) addVisibleText("aria-label", selectorOf(el), aria);
    }

    // Semantische klickbare Elemente (kein <div onclick> / <span onclick> ohne Rolle und Tastaturfokus)
    for (const el of document.querySelectorAll("div[onclick], span[onclick]")) {
      if (!isVisible(el)) continue;
      const roleAttr = (el.getAttribute("role") || "").trim().toLowerCase();
      const okRole = ["button", "link", "menuitem", "tab", "option", "checkbox", "switch"].includes(roleAttr);
      const tabIdx = el.getAttribute("tabindex");
      if (!okRole && tabIdx === null) {
        layoutIssues.push({
          rule: "non_semantic_clickable",
          severity: "warn",
          selector: selectorOf(el),
          message: "Klickbares Element ohne Semantik: besser natives <button>/<a> statt <" + el.tagName.toLowerCase() + " onclick> verwenden.",
        });
      }
    }

    // Echte Formular-Labels (Placeholder allein zaehlt nicht als Label)
    for (const el of document.querySelectorAll("input, textarea, select")) {
      if (!isVisible(el)) continue;
      const tag = el.tagName.toLowerCase();
      const inputType = tag === "input" ? (el.getAttribute("type") || "text").toLowerCase() : "";
      if (tag === "input" && ["hidden", "submit", "button", "reset", "image"].includes(inputType)) continue;
      const ariaLabel = (el.getAttribute("aria-label") || "").trim();
      const labelledBy = (el.getAttribute("aria-labelledby") || "").trim();
      const inLabel = Boolean(el.closest("label"));
      const id = el.getAttribute("id");
      const hasFor = Boolean(id && document.querySelector('label[for="' + CSS.escape(id) + '"]'));
      if (!ariaLabel && !labelledBy && !inLabel && !hasFor) {
        layoutIssues.push({
          rule: "unlabeled_input",
          severity: "warn",
          selector: selectorOf(el),
          message: "Formularfeld ohne echtes <label>, aria-label oder aria-labelledby (Placeholder ersetzt kein Label).",
        });
      }
    }

    // Tabellenkoepfe/-zellen ohne Worttrennung mitten im Wort (z. B. durch overflow-wrap: anywhere)
    let tableBreakCount = 0;
    for (const cell of document.querySelectorAll("table th, table td")) {
      if (!isVisible(cell)) continue;
      const txt = (cell.textContent || "").replace(/\\s+/g, " ").trim();
      if (txt.length < 3 || txt.length > 24 || !/^[A-Za-zÄÖÜäöüß0-9]+$/.test(txt)) continue;
      const range = document.createRange();
      range.selectNodeContents(cell);
      const bands = new Set();
      for (const rect of range.getClientRects()) {
        if (rect.width > 1 && rect.height > 1) {
          bands.add(Math.round(rect.top / 4));
        }
      }
      if (bands.size > 1) {
        tableBreakCount += 1;
        if (tableBreakCount <= 3) {
          layoutIssues.push({
            rule: "table_midword_break",
            severity: "warn",
            selector: selectorOf(cell),
            message: "Tabellenzelle bricht kurzes Einzelwort '" + txt + "' mitten im Wort um (overflow-wrap: normal / horizontal scrollen pruefen).",
          });
        }
      }
    }

    return { layoutIssues, contrastIssues, styleFingerprints, visibleTexts };
  })()`;
}

function buildDarkAuditExpression(minContrastPercent) {
  return `(() => {
    const MIN_CONTRAST = ${Number(minContrastPercent) || 450};

    function isVisible(el) {
      if (el.classList && el.classList.contains("sr-only")) return false;
      const style = getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") return false;
      const r = el.getBoundingClientRect();
      return r.width > 2 && r.height > 2;
    }

    function selectorOf(el) {
      if (el.id) return "#" + el.id;
      const cls = (typeof el.className === "string" ? el.className.trim() : "")
        .split(/\\s+/).filter(Boolean).slice(0, 2).join(".");
      return cls ? el.tagName.toLowerCase() + "." + cls : el.tagName.toLowerCase();
    }

    function parseColor(str) {
      const m = /rgba?\\(\\s*(\\d+)\\s*,\\s*(\\d+)\\s*,\\s*(\\d+)(?:\\s*,\\s*([\\d.]+))?\\s*\\)/.exec(str || "");
      if (!m) return null;
      return {
        r: Number(m[1]),
        g: Number(m[2]),
        b: Number(m[3]),
        a: m[4] === undefined ? 1 : Number(m[4]),
      };
    }

    function blend(fg, bg) {
      const a = fg.a;
      return {
        r: fg.r * a + bg.r * (1 - a),
        g: fg.g * a + bg.g * (1 - a),
        b: fg.b * a + bg.b * (1 - a),
        a: 1,
      };
    }

    function relLum(c) {
      const ch = [c.r, c.g, c.b].map((v) => {
        const s = v / 255;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
      });
      return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
    }

    function effectiveBg(el, fallbackCanvas) {
      let chain = [];
      let cur = el;
      while (cur && cur.nodeType === 1) {
        const c = parseColor(getComputedStyle(cur).backgroundColor);
        if (c && c.a > 0) chain.push(c);
        cur = cur.parentElement;
      }
      let bg = fallbackCanvas;
      for (let i = chain.length - 1; i >= 0; i--) {
        bg = blend(chain[i], bg);
      }
      return bg;
    }

    function contrastPercent(fg, bg) {
      const effFg = fg.a < 1 ? blend(fg, bg) : fg;
      const l1 = relLum(effFg);
      const l2 = relLum(bg);
      const hi = Math.max(l1, l2);
      const lo = Math.min(l1, l2);
      return Math.round(((hi + 0.05) / (lo + 0.05)) * 100);
    }

    const rawBody = parseColor(getComputedStyle(document.body).backgroundColor);
    const rawHtml = parseColor(getComputedStyle(document.documentElement).backgroundColor);
    const canvas = (rawBody && rawBody.a > 0) ? rawBody : (rawHtml && rawHtml.a > 0) ? rawHtml : null;
    if (!canvas || relLum(canvas) >= 0.2) {
      return { darkChecked: false, layoutIssues: [], contrastIssues: [] };
    }

    const layoutIssues = [];
    const contrastIssues = [];
    if (canvas.r === 0 && canvas.g === 0 && canvas.b === 0) {
      layoutIssues.push({
        rule: "dark_pure_black_canvas",
        severity: "warn",
        selector: "body",
        message: "Dark Mode nutzt reines Schwarz (#000000) als Hintergrund; besser kühles Schiefergrau (z. B. #0f131a) gegen Überstrahlung/Halation.",
      });
    }

    let glareGemeldet = false;
    for (const el of document.querySelectorAll("*")) {
      if (!isVisible(el)) continue;
      let directText = "";
      for (const n of el.childNodes) {
        if (n.nodeType === 3) directText += n.textContent || "";
      }
      directText = directText.replace(/\\s+/g, " ").trim();
      if (!directText) continue;

      const st = getComputedStyle(el);
      const fg = parseColor(st.color);
      if (!fg) continue;
      const bg = effectiveBg(el, canvas);
      if (!glareGemeldet && el.tagName.toLowerCase() === "p") {
        const fullText = (el.innerText || "").replace(/\\s+/g, " ").trim();
        if (fullText.length >= 20 && fg.r === 255 && fg.g === 255 && fg.b === 255 && relLum(bg) < 0.05) {
          glareGemeldet = true;
          layoutIssues.push({
            rule: "dark_pure_white_glare",
            severity: "warn",
            selector: selectorOf(el),
            message: "Fließtext im Dark Mode nutzt reines #ffffff auf sehr dunklem Grund; besser weiches Off-White (z. B. #e6ebf5) nutzen.",
          });
        }
      }
      const ratio = contrastPercent(fg, bg);
      if (ratio < MIN_CONTRAST) {
        contrastIssues.push({
          rule: "dark_low_contrast",
          selector: selectorOf(el),
          ratioPercent: ratio,
          message: "Dark-Mode-Kontrast " + (ratio / 100).toFixed(2) + ":1 unter Minimum " + (MIN_CONTRAST / 100).toFixed(2) + ":1 bei '" + directText.slice(0, 40) + "'",
        });
      }
    }

    return { darkChecked: true, layoutIssues, contrastIssues };
  })()`;
}

async function run() {
  try {
    chromeProc = spawn(
      chromeBin,
      [
        "--headless=new",
        "--no-sandbox",
        "--disable-setuid-sandbox",
        "--disable-dev-shm-usage",
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-gpu",
        "--disable-background-networking",
        `--user-data-dir=${userDataDir}`,
        "about:blank",
      ],
      { stdio: ["ignore", "ignore", "pipe"] }
    );

    const browserWsUrl = await waitForBrowserWs(chromeProc);
    ws = new WebSocket(browserWsUrl);
    await new Promise((resolve, reject) => {
      ws.addEventListener("open", resolve, { once: true });
      ws.addEventListener("error", (e) => reject(new Error(`WebSocket-Fehler: ${e.message || "unbekannt"}`)), { once: true });
    });

    const cdp = createCdpClient(ws);
    const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank" });
    const { sessionId } = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
    await cdp.send("Page.enable", {}, sessionId);
    await cdp.send("Runtime.enable", {}, sessionId);

    const results = [];
    for (const vp of config.viewports) {
      await cdp.send(
        "Emulation.setDeviceMetricsOverride",
        {
          width: vp.width,
          height: vp.height,
          deviceScaleFactor: 1,
          mobile: vp.width < 768,
        },
        sessionId
      );

      let lastUrl = null;
      for (const route of config.routes) {
        const targetUrl = new URL(route.path, config.baseUrl).toString();
        if (!(targetUrl === lastUrl && route.clickSelector)) {
          const loadPromise = cdp.waitEvent("Page.loadEventFired", sessionId, 5000).catch(() => null);
          await cdp.send("Page.navigate", { url: targetUrl }, sessionId);
          await loadPromise;
          await new Promise((r) => setTimeout(r, 150));
          lastUrl = targetUrl;
        }

        if (route.clickSelector) {
          await cdp.send(
            "Runtime.evaluate",
            {
              expression: `document.querySelector(${JSON.stringify(route.clickSelector)})?.click()`,
              returnByValue: true,
            },
            sessionId
          );
          await new Promise((r) => setTimeout(r, 200));
        }

        if (route.waitSelector) {
          await cdp.send(
            "Runtime.evaluate",
            {
              expression: `new Promise((resolve) => {
                const start = Date.now();
                const check = () => {
                  if (document.querySelector(${JSON.stringify(route.waitSelector)}) || Date.now() - start > 3000) resolve(true);
                  else setTimeout(check, 50);
                };
                check();
              })`,
              awaitPromise: true,
              returnByValue: true,
            },
            sessionId
          );
        }

        const evalRes = await cdp.send(
          "Runtime.evaluate",
          {
            expression: buildPageAuditExpression(
              config.alignmentTolerancePx,
              config.minContrastPercent,
              config.layoutMode,
              config.minWidthUsagePercent,
              config.maxProseCharsPerLine
            ),
            returnByValue: true,
          },
          sessionId
        );
        const data = evalRes?.result?.value || {
          layoutIssues: [],
          contrastIssues: [],
          styleFingerprints: [],
          visibleTexts: [],
        };

        if (vp.width >= 1024) {
          await cdp.send(
            "Emulation.setEmulatedMedia",
            { features: [{ name: "prefers-color-scheme", value: "dark" }] },
            sessionId
          );
          await new Promise((r) => setTimeout(r, 250));
          const darkRes = await cdp.send(
            "Runtime.evaluate",
            {
              expression: buildDarkAuditExpression(config.minContrastPercent),
              returnByValue: true,
            },
            sessionId
          );
          const darkData = darkRes?.result?.value;
          if (darkData && darkData.darkChecked) {
            for (const issue of darkData.layoutIssues || []) {
              data.layoutIssues.push(issue);
            }
            for (const issue of darkData.contrastIssues || []) {
              data.contrastIssues.push(issue);
            }
          }
          await cdp.send(
            "Emulation.setEmulatedMedia",
            { features: [{ name: "prefers-color-scheme", value: "light" }] },
            sessionId
          );
          await new Promise((r) => setTimeout(r, 250));
        }

        let screenshotPath = null;
        if (config.screenshotsDir) {
          fs.mkdirSync(config.screenshotsDir, { recursive: true });
          const safeRoute = route.name.replace(/[^a-zA-Z0-9_-]/g, "_");
          const safeVp = vp.name.replace(/[^a-zA-Z0-9_-]/g, "_");
          screenshotPath = path.join(config.screenshotsDir, `${safeRoute}_${safeVp}.png`);
          const shot = await cdp.send("Page.captureScreenshot", { format: "png" }, sessionId);
          if (shot?.data) {
            fs.writeFileSync(screenshotPath, Buffer.from(shot.data, "base64"));
          }
        }

        results.push({
          route: route.name,
          path: route.path,
          viewport: vp.name,
          width: vp.width,
          height: vp.height,
          screenshotPath,
          ...data,
        });
      }
    }

    const body = JSON.stringify({ ok: true, results });
    if (config.resultPath) {
      fs.writeFileSync(config.resultPath, body, "utf8");
    } else {
      process.stdout.write(body);
    }
  } finally {
    if (ws) {
      try { ws.close(); } catch {}
    }
    if (chromeProc && !chromeProc.killed) {
      try { chromeProc.kill("SIGTERM"); } catch {}
      setTimeout(() => {
        try {
          if (!chromeProc.killed) chromeProc.kill("SIGKILL");
        } catch {}
      }, 400);
    }
    try {
      fs.rmSync(userDataDir, { recursive: true, force: true });
    } catch {}
  }
}

run().catch((err) => {
  console.error(err?.stack || String(err));
  process.exit(1);
});
