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

export function tr(key, fallback, params) {
  const win = typeof globalThis !== "undefined" ? globalThis.window : undefined;
  if (win && win.KalnorI18n && typeof win.KalnorI18n.t === "function") {
    const res = win.KalnorI18n.t(key, params);
    if (res && res !== key) {
      return res;
    }
  }
  if (typeof fallback === "string" && params && typeof params === "object") {
    let text = fallback;
    Object.keys(params).forEach((k) => {
      text = text.split("{" + k + "}").join(String(params[k]));
    });
    return text;
  }
  return fallback !== undefined ? fallback : key;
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
    return tr("time.just_now", "just now");
  }
  const min = Math.floor(diffSec / 60);
  if (min < 60) {
    return tr("time.minutes_ago", "{n} min ago", { n: min });
  }
  const std = Math.floor(min / 60);
  if (std < 24) {
    return tr("time.hours_ago", "{n} h ago", { n: std });
  }
  const days = Math.floor(std / 24);
  return days === 1
    ? tr("time.one_day_ago", "1 day ago")
    : tr("time.days_ago", "{n} days ago", { n: days });
}
