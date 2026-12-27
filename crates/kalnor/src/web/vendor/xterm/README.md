# xterm.js (eingebettet)

Terminal-Anzeige des Reiters „Terminal“ (`docs/web.md`, Abschnitt Terminal). Lizenz MIT (`LICENSE`).

| Paket | Version | Quelle | integrity (npm-Registry) |
|---|---|---|---|
| `@xterm/xterm` | 6.0.0 | https://registry.npmjs.org/@xterm/xterm/-/xterm-6.0.0.tgz | `sha512-TQwDdQGtwwDt+2cgKDLn0IRaSxYu1tSUjgKarSDkUM0ZNiSRXFpjxEsvc/Zgc5kq5omJ+V0a8/kIM2WD3sMOYg==` |
| `@xterm/addon-fit` | 0.11.0 | https://registry.npmjs.org/@xterm/addon-fit/-/addon-fit-0.11.0.tgz | `sha512-jYcgT6xtVYhnhgxh3QgYDnnNMYTcf8ElbxxFzX0IZo+vabQqSPAjC3c1wJrKB5E19VwQei89QCiZZP86DCPF7g==` |

Übernommen aus den Tarballs (nach Prüfung der integrity): `package/lib/xterm.mjs`, `package/lib/addon-fit.mjs`,
`package/css/xterm.css`, `package/LICENSE`.

| Datei hier | Herkunft | SHA-256 der Originaldatei |
|---|---|---|
| `xterm.mjs` | gepatcht aus `lib/xterm.mjs` (`patch-xterm.py`) | `b336ec65a086c056d4804b3d4c2347da5663d3f23c3f25be866467bd8857ad59` |
| `addon-fit.mjs` | unverändert | `2d87e1bddc73be9111de8beee5370c3bb7aac9c94e18e6f245f02ca741ef1769` |
| `xterm.css` | unverändert | `854a7c0fb70e8b1a083c16797ab827299fb18744f5ad34f227b48337e33293c6` |
| `LICENSE` | unverändert | `b569f629d00f2626a8100df2a1798210535621e42164dfd426a6fe5aac7b0ccd` |

## Patch und Grund

Die CSP der Arbeitsfläche (`style-src 'self'`, ohne `unsafe-inline`) blockiert `<style>`-Elemente mit
Inhalt und `style`-Attribute per `setAttribute`. xterm.js 6.0.0 setzt beides: drei `<style>`-Elemente
(Scrollbar-Farben, Zellhöhe, Farbschema) und `_addStyle` (Truecolor, Breitzeichen). Erlaubt sind
CSSOM-Zugriffe. `patch-xterm.py` ersetzt deshalb

1. die drei `<style>`-Elemente durch Constructable Stylesheets (`new CSSStyleSheet()`, `replaceSync`,
   `document.adoptedStyleSheets`) hinter einem Objekt mit `textContent`-Setter und `remove()`;
2. `_addStyle` durch `el.style.cssText`.

Der Patch bricht ab, wenn eine Ersetzung nicht genau einmal trifft; er gilt nur für 6.0.0.

## Aktualisieren

```fish
mkdir -p $TMP/xt; and cd $TMP/xt
curl -sO https://registry.npmjs.org/@xterm/xterm/-/xterm-<neu>.tgz
# integrity gegen https://registry.npmjs.org/@xterm/xterm/<neu> pruefen:
openssl dgst -sha512 -binary xterm-<neu>.tgz | base64 -w0
tar xzf xterm-<neu>.tgz; python3 -I <repo>/crates/kalnor/src/web/vendor/xterm/patch-xterm.py package/lib/xterm.mjs <repo>/crates/kalnor/src/web/vendor/xterm/xterm.mjs
```

Danach `package/css/xterm.css`, `LICENSE`, `addon-fit.mjs` aus den Tarballs übernehmen, diese Tabelle und
`docs/lizenzen.md` nachziehen, Test `terminal_struktur_csp_unveraendert_und_xterm_gepatcht` und im Browser
unter der unveränderten CSP prüfen (keine Verletzung in der Konsole, Farben und Zellhöhe wirken). Passt der
Patch nicht mehr, die Stellen im neuen Bundle suchen (`createElement("style")`, `setAttribute("style"`).
