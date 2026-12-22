#!/usr/bin/env python3
"""Patcht @xterm/xterm 6.0.0 lib/xterm.mjs fuer die Kalnor-CSP (style-src 'self').

Aufruf: python3 -I patch-xterm.py ORIGINAL PATCHED

Die CSP verbietet <style>-Elemente mit Inhalt und style-Attribute per setAttribute. Erlaubt
sind CSSOM-Zugriffe (el.style.x, el.style.cssText, Constructable Stylesheets mit
adoptedStyleSheets). Ersetzt werden:
  1-3  drei <style>-Elemente (Scrollbar-Farben, Zellhoehe, Farbschema) durch ein Objekt mit
       textContent-Setter, das ein Constructable Stylesheet fuellt und am document anhaengt;
  4    _addStyle (setAttribute("style")) durch el.style.cssText (Truecolor, Breitzeichen).
Jede Ersetzung muss genau einmal treffen, sonst Abbruch."""
import sys

HELPER = (
    "var __xtSheet=function(d){d=d||document;const s=new (d.defaultView||window).CSSStyleSheet();"
    "d.adoptedStyleSheets=[...d.adoptedStyleSheets,s];"
    "return{sheet:s,set textContent(v){s.replaceSync(v)},"
    "remove(){d.adoptedStyleSheets=d.adoptedStyleSheets.filter(x=>x!==s)}}};\n"
)
ERSATZ = [
    ('this._styleElement=n.mainDocument.createElement("style"),i.appendChild(this._styleElement),',
     'this._styleElement=__xtSheet(n.mainDocument),'),
    ('this._dimensionsStyleElement=this._document.createElement("style"),this._screenElement.appendChild(this._dimensionsStyleElement)',
     'this._dimensionsStyleElement=__xtSheet(this._document)'),
    ('this._themeStyleElement=this._document.createElement("style"),this._screenElement.appendChild(this._themeStyleElement)',
     'this._themeStyleElement=__xtSheet(this._document)'),
    ('_addStyle(t,e){t.setAttribute("style",`${t.getAttribute("style")||""}${e};`)}',
     '_addStyle(t,e){t.style.cssText=`${t.style.cssText||""}${e};`}'),
]
quelle, ziel = sys.argv[1], sys.argv[2]
text = open(quelle, encoding="utf-8").read()
for alt, neu in ERSATZ:
    if text.count(alt) != 1:
        sys.exit("Ersetzung trifft nicht genau einmal: " + alt[:60])
    text = text.replace(alt, neu)
open(ziel, "w", encoding="utf-8").write(HELPER + text)
