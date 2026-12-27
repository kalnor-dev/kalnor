// Ausfuehrbarer Test des Markdown-Renderers (app.js, Abschnitt „Markdown: Logik“ bis „Markdown: Ende“).
// Der Rust-Test setzt den Originalcode aus app.js zwischen den Kopf (Attrappe des DOM) und die Szenarien.
// Pruefung: richtige Knoten fuer gutartigen Text, und nichts aus boesartiger Eingabe wird ausfuehrbar:
// nur erlaubte Tags, Links nur http/https mit rel/target, Text bleibt Text (kein Elementbaum aus HTML).
const assert = require("assert");

class Text {
  constructor(t) {
    this.nodeType = 3;
    this.data = t;
  }
  get textContent() {
    return this.data;
  }
}
class Elem {
  constructor(tag) {
    this.nodeType = 1;
    this.tag = tag.toLowerCase();
    this.className = "";
    this.kinder = [];
    this.eigen = {};
    this.classList = { add: (c) => (this.className += " " + c) };
  }
  appendChild(k) {
    this.kinder.push(k);
    return k;
  }
  set textContent(t) {
    this.kinder = [new Text(String(t))];
  }
  get textContent() {
    return this.kinder.map((k) => k.textContent).join("");
  }
}
const document = { createElement: (t) => new Elem(t), createTextNode: (t) => new Text(t) };
function el(tag, klasse, inhalt) {
  const k = document.createElement(tag);
  if (klasse) k.className = klasse;
  if (inhalt !== undefined && inhalt !== null) k.textContent = inhalt;
  return k;
}
const CODE_FALTEN = 25;
const textKnoten = (t) => document.createTextNode(t);

// ---- Szenarien ----
const ERLAUBT = new Set(["p", "h3", "h4", "h5", "h6", "ul", "ol", "li", "blockquote", "hr", "table", "thead", "tbody", "tr", "th", "td", "div", "code", "strong", "em", "a", "br", "pre"]);
const IGNORIERT = new Set(["nodeType", "tag", "className", "kinder", "eigen", "classList"]);

function codeKnoten(sprache, inhalt, index) {
  const k = el("div", "codeblock");
  k.eigen = { sprache, index };
  const pre = el("pre");
  pre.appendChild(el("code", "", inhalt));
  k.appendChild(pre);
  return k;
}

function baue(text) {
  const wurzel = el("div");
  mdBauen(wurzel, text, codeKnoten);
  return wurzel;
}

function alle(k, f) {
  f(k);
  (k.kinder || []).forEach((x) => alle(x, f));
}

function pruefeSicher(wurzel, was) {
  alle(wurzel, (k) => {
    if (k.nodeType !== 1) return;
    assert.ok(ERLAUBT.has(k.tag), was + ": unerlaubtes Tag " + k.tag);
    Object.keys(k).forEach((name) => {
      if (IGNORIERT.has(name)) return;
      assert.ok(["href", "target", "rel", "start", "scope", "download", "type"].includes(name), was + ": unerlaubte Eigenschaft " + name);
    });
    if (k.tag === "a") {
      assert.ok(/^https?:\/\//i.test(k.href), was + ": Link " + k.href);
      assert.strictEqual(k.target, "_blank");
      assert.strictEqual(k.rel, "noopener noreferrer");
    }
  });
}

const tags = (w) => {
  const l = [];
  alle(w, (k) => k.nodeType === 1 && l.push(k.tag));
  return l.slice(1);
};
const erste = (w, tag) => {
  let t = null;
  alle(w, (k) => k.tag === tag && !t && (t = k));
  return t;
};
const vorkommen = (w, tag) => {
  const l = [];
  alle(w, (k) => k.tag === tag && l.push(k));
  return l;
};

// ---------- Gutartige Eingaben ----------
{
  const w = baue("# Titel\n\nEin Absatz mit **fett**, *kursiv*, `code` und [Link](https://example.org/a?b=1).\n\n- eins\n- zwei\n  - innen a\n  - innen b\n- drei\n\n1. x\n2. y\n\n> Zitat\n> zweite Zeile\n\n---\n\n| A | B |\n|---|--:|\n| 1 | 2 |\n| `x` | **y** |\n");
  pruefeSicher(w, "gutartig");
  assert.strictEqual(erste(w, "h3").textContent, "Titel", "H1 wird h3 unter der Seitenstruktur");
  assert.strictEqual(vorkommen(w, "strong")[0].textContent, "fett");
  assert.strictEqual(vorkommen(w, "em")[0].textContent, "kursiv");
  assert.strictEqual(vorkommen(w, "code")[0].textContent, "code");
  const links = vorkommen(w, "a");
  assert.strictEqual(links.length, 1);
  assert.strictEqual(links[0].href, "https://example.org/a?b=1");
  const uls = vorkommen(w, "ul");
  assert.strictEqual(uls.length, 2, "verschachtelte Liste");
  assert.strictEqual(uls[0].kinder.length, 3);
  assert.strictEqual(uls[0].kinder[1].kinder.filter((k) => k.tag === "ul").length, 1, "innere Liste steckt im zweiten Punkt");
  assert.strictEqual(vorkommen(w, "ol")[0].kinder.length, 2);
  assert.strictEqual(vorkommen(w, "blockquote").length, 1);
  assert.strictEqual(vorkommen(w, "hr").length, 1);
  assert.strictEqual(vorkommen(w, "th").length, 2);
  assert.strictEqual(vorkommen(w, "td").length, 4);
  assert.ok(vorkommen(w, "th")[1].className.includes("md-r"), "Ausrichtung rechts ueber Klasse");
  assert.strictEqual(vorkommen(w, "tr").length, 3);
}

// ---------- Codeblocks: Zaun am Zeilenanfang, Index wie beim Server ----------
{
  const w = baue("Vorher\n```rust\nfn main() {}\n```\nZwischen\n```\nohne Sprache\n```\n");
  const bloecke = vorkommen(w, "div").slice(1);
  assert.strictEqual(bloecke.length, 2);
  assert.deepStrictEqual([bloecke[0].eigen.sprache, bloecke[0].eigen.index], ["rust", 0]);
  assert.deepStrictEqual([bloecke[1].eigen.sprache, bloecke[1].eigen.index], ["", 1]);
  assert.strictEqual(bloecke[0].textContent, "fn main() {}");
  // Markdown im Code bleibt Text
  const m = baue("```\n**nicht fett** <b>x</b>\n```");
  assert.strictEqual(vorkommen(m, "strong").length, 0);
  assert.strictEqual(m.kinder[0].textContent, "**nicht fett** <b>x</b>");
}

// ---------- Boesartige Eingaben ----------
const boese = [
  "<script>alert(1)</script>",
  "<img src=x onerror=alert(1)>",
  "<a href=\"javascript:alert(1)\">x</a>",
  "[x](javascript:alert(1))",
  "[x]( javascript:alert(1))",
  "[x](JaVaScRiPt:alert(1))",
  "[x](java\tscript:alert(1))",
  "[x](&#106;avascript:alert(1))",
  "[x](data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==)",
  "[x](vbscript:msgbox(1))",
  "[x](//evil.example/x)",
  "[x](/relativ)",
  "[x](file:///etc/passwd)",
  "[x](http://ok.example/\"onmouseover=\"alert(1))",
  "[x](https://ok.example/ onclick=alert(1))",
  "![x](javascript:alert(1))",
  "[[x](javascript:alert(1))](javascript:alert(2))",
  "# <script>alert(1)</script>",
  "| <img src=x onerror=alert(1)> | b |\n|---|---|\n| <svg onload=alert(1)> | `<script>` |",
  "- <iframe src=\"javascript:alert(1)\"></iframe>",
  "> <style>*{display:none}</style>",
  "**<script>alert(1)</script>**",
  "`<script>alert(1)</script>`",
  "```html\n<script>alert(1)</script>\n```",
  "javascript:alert(1)",
  "<javascript:alert(1)>",
  "https://ok.example/<script>alert(1)</script>",
  "\\<script>alert(1)\\</script>",
  "\u0000<script>\u0000alert(1)",
];
boese.forEach((eingabe, nr) => {
  const w = baue(eingabe);
  pruefeSicher(w, "boese " + nr);
  alle(w, (k) => {
    if (k.nodeType === 1 && k.tag === "a") {
      assert.ok(!/^javascript:/i.test(k.href), "boese " + nr + ": javascript-Link");
    }
  });
});
{
  // Konkrete Faelle: Skript und HTML bleiben sichtbarer Text
  const s = baue("<script>alert(1)</script>");
  assert.strictEqual(s.textContent, "<script>alert(1)</script>");
  assert.strictEqual(vorkommen(s, "script").length, 0);
  const j = baue("[klick](javascript:alert(1))");
  assert.strictEqual(vorkommen(j, "a").length, 0, "javascript-Link wird kein Link");
  assert.ok(j.textContent.includes("javascript:alert(1)"), "bleibt als Text sichtbar");
  const d = baue("[klick](data:text/html,<b>x</b>)");
  assert.strictEqual(vorkommen(d, "a").length, 0);
  const ok = baue("[a](http://ok.example) und https://auch.example/x.");
  assert.strictEqual(vorkommen(ok, "a").length, 2);
  assert.strictEqual(vorkommen(ok, "a")[1].href, "https://auch.example/x", "Satzzeichen am Ende gehoert nicht zum Link");
  assert.strictEqual(mdSichereUrl("https://a.example/ b"), "");
  assert.strictEqual(mdSichereUrl("ftp://a.example"), "");
  assert.strictEqual(mdSichereUrl("HTTP://A.example"), "HTTP://A.example");
}

// ---------- Robustheit: unbekannt bleibt Text, keine Endlosschleife, kein Abbruch ----------
{
  [
    "*",
    "**",
    "***",
    "_a",
    "[",
    "[]()",
    "[a](",
    "[a](b",
    "`",
    "``a`",
    "| a |\n|---|",
    "|",
    "> > > > > > > > > > tief",
    "- - - - - - - - - - - tief",
    "1) a\n2) b",
    "snake_case_name und 2 * 3 * 4",
    "~~durch~~ <b>x</b>",
    "",
    "   ",
  ].forEach((eingabe) => {
    pruefeSicher(baue(eingabe), "robust " + JSON.stringify(eingabe));
  });
  assert.strictEqual(baue("snake_case_name").textContent, "snake_case_name", "Unterstrich im Wort bleibt Text");
  assert.strictEqual(vorkommen(baue("2 * 3 * 4"), "em").length, 0, "Sterne mit Leerraum sind kein Kursiv");
  assert.strictEqual(baue("~~durch~~").textContent, "~~durch~~", "Unbekanntes bleibt Text");
  const lang = "*a ".repeat(20000);
  const t0 = Date.now();
  pruefeSicher(baue(lang), "lang");
  assert.ok(Date.now() - t0 < 3000, "pathologische Eingabe bleibt schnell");
  assert.strictEqual(baue("a\nb").textContent, "ab", "Zeilenumbruch im Absatz bleibt als br erhalten");
  assert.strictEqual(vorkommen(baue("a\nb"), "br").length, 1);
}

console.log("markdown_render: ok");
