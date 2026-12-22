// Gemeinsame CSP-sichere DOM-Helfer fuer die modulare Cockpit-UI.
// Strikte CSP: DOM-Knoten ueber createElement und Texte ausschliesslich ueber textContent.

export function byId(id) {
  return typeof document !== "undefined" ? document.getElementById(id) : null;
}

export function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) {
    node.className = className;
  }
  if (text !== undefined && text !== null) {
    node.textContent = String(text);
  }
  return node;
}

export function clear(node) {
  if (node) {
    node.replaceChildren();
  }
}

export function cloneIcon(name) {
  const tpl = byId("t-ikonen");
  if (!tpl || !tpl.content) {
    return el("span", "ico");
  }
  const src = tpl.content.querySelector('[data-ico="' + name + '"]');
  return src ? src.cloneNode(true) : el("span", "ico");
}

export function formatRelativeTime(iso, nowMs) {
  if (typeof iso !== "string" || !iso.trim()) {
    return "";
  }
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) {
    return "";
  }
  const diffSec = Math.max(0, Math.floor(((nowMs === undefined ? Date.now() : nowMs) - ts) / 1000));
  if (diffSec < 60) {
    return "gerade eben";
  }
  const min = Math.floor(diffSec / 60);
  if (min < 60) {
    return "vor " + min + " Min.";
  }
  const std = Math.floor(min / 60);
  if (std < 24) {
    return "vor " + std + " Std.";
  }
  const tage = Math.floor(std / 24);
  return tage === 1 ? "vor 1 Tag" : "vor " + tage + " Tagen";
}
