# UI-Konsistenz-, Anti-AI-Slop- & Copy-Quality-Gate (`kalnor ui-check`)

## Ziel

Verhindert bereits im ersten Entwurf und vor jeder Abnahme die typischen UI-Fehler KI-erzeugter Oberflaechen:

1. **Inkonsistentes Look & Feel und Alignment-Drift:** Unterschiedliche Control-Hoehen, Radien oder Schriften zwischen Seiten, horizontale Ueberlaeufe und schief ausgerichtete Toolbars/Tabellen.
2. **Visueller Einheitsbrei („AI Slop“):** Verbotene Standard-Fonts (`Inter`, `Roboto`, `Arial`), generische Verlaeufe oder Inline-Stile statt zentraler Design-Tokens.
3. **KI-Sprachklischees & Implementierungs-Leaks:** Textbausteine wie *„nahtlos“*, *„leistungsstark“*, *„Hier kannst du ganz einfach…“* sowie interne Kuerzel (`R21`, `Phase 2`, `MVP`, `Fallback`) oder Design-Rechtfertigungen (*„bewusst schlicht gehalten…“*) in sichtbaren UI-Texten.

## Projektvertrag (`.kalnor/ui-profile.json`)

Schema: [`schemas/ui_profile.schema.json`](../schemas/ui_profile.schema.json) (JSON Schema Draft 2020-12).

Liegt `.kalnor/ui-profile.json` im Repo (regulaere Datei, kein Symlink, max. 64 KiB):

- **`kalnor ui-check`** validiert das Projekt anhand dieses Vertrags (ohne Profil greift das waehlbare Preset `--preset tool-dense|business-clean|game-diegetic`; `adapter` waehlt `auto`, `web`, `flutter` oder `wpf`, mit optionalem `--native-test` fuer `flutter test --no-pub` bzw. `dotnet test --nologo`).
- **Provider-Loop (`crates/provider`)** und **Auftragskette (`plan`, `implement`, `review`)** laden die Datei automatisch als abgegrenzten Kontextblock, damit Tokens, Primitives, Anredeform und Verbotslisten schon vor dem ersten Edit gelten.
- Über **Einstellungen → Standards** („Eigenes Projektprofil (.kalnor/ui-profile.json) erstellen & anpassen“) lässt sich ein Projektprofil auch interaktiv in der Web-UI zusammenstellen und direkt als `ui-profile.json` zur Ablage im Projektordner herunterladen.

### Beispiel fuer Spiele / diegetische UIs

```json
{
  "version": 1,
  "domain": "game-diegetic",
  "language": "de",
  "address_form": "du",
  "design": {
    "token_files": ["assets/styles/tokens.css"],
    "style_files": [],
    "banned_fonts": ["Inter", "Roboto", "Arial", "Helvetica"],
    "ban_generic_gradients": true,
    "ban_inline_styles": true,
    "control_height_tolerance_px": 2,
    "alignment_tolerance_px": 2,
    "min_contrast_percent": 450,
    "layout_mode": "auto",
    "min_desktop_width_usage_percent": 75,
    "max_prose_chars_per_line": 90
  },
  "copy": {
    "source_files": [],
    "max_button_chars": 28,
    "max_button_words": 4,
    "ban_emojis_in_controls": true,
    "ban_ai_cliches": true,
    "ban_dev_leakage": true,
    "allow_terms": [],
    "forbidden_terms": ["Seed", "Tick", "Balanced", "Balancing", "Spieler-UX"]
  }
}
```

## Sensoren (`kalnor ui-check`)

- **Statischer Style-Linter (`style.rs`):** Prueft je nach Adapter Web-CSS/HTML (rohe Hex-/RGB-/HSL-Farben ausserhalb `token_files`, `banned_fonts`, generische KI-Verlaeufe, Inline-Styles), Flutter-Dart-Dateien (rohe `Color(0x...)`/`Colors.*`, harte Schriften, fehlende Theme-/Token-Referenzen; ignoriert `*_test.dart`/`*.g.dart`/`*.freezed.dart`) sowie C#/WPF-XAML (rohe `#hex`-Brushes, `FontFamily`, Inline-Styles; ignoriert `bin/`/`obj/` und `{StaticResource}`/`{DynamicResource}`).
- **Statischer & Live-Copy-Linter (`copy.rs`):** Extrahiert sichtbare Texte je Adapter aus HTML/JSON, Dart/ARB (ohne `@`-Metadaten) oder XAML/RESX (ohne `{Binding}`/`{StaticResource}`, optional live aus dem DOM) und prueft gegen AI-Klischees, Entwickler-/Phasen-Kuerzel, Design-Rechtfertigungen, projektlokale `forbidden_terms`, `du`/`sie`-Mix, Button-Laenge und Control-Emojis. Mit `--copy-dump <FILE>` werden alle Texte isoliert fuer ein Copy-Review ausgegeben.
- **Native UI-Tests (`--native-test`):** Fuehrt bei Flutter- bzw. C#/WPF-Repos shell-frei `flutter test --no-pub` bzw. `dotnet test --nologo` mit 120s-Zeitlimit aus.
- **Headless-Browser-Audit (`browser.rs` + `cdp_audit.mjs`):** Nur gegen explizite Loopback-URLs (`http://127.0.0.1`, `http://localhost`, `http://[::1]`). Prueft über Chrome DevTools Protocol (Node >=22) seitenweisen Überlauf, Text-Clipping, Element- und Text-Überlappung (`text_overlap` inkl. horizontal überlaufender Grid-Tracks via `scrollWidth`), einzeln umgebrochene Elemente in Toolbars/Control-Leisten (`toolbar_orphan_wrap`), horizontales Zeilen-Alignment, Tabellen-Alignment, unnötige Wortumbrüche mitten im Wort (`table_midword_break`), WCAG-Kontrast (`min_contrast_percent` im Light- **und** automatischen `prefers-color-scheme: dark`-Durchlauf auf Desktop via `dark_low_contrast`, mit `250 ms` Settle-Pause nach Theme-Umschaltung gegen laufende CSS-Übergänge, plus `dark_pure_black_canvas` gegen `#000000` und `dark_pure_white_glare` gegen blendendes `#ffffff` auf Fließtext), Barrierefreiheit (`non_semantic_clickable` für `<div onclick>`/`<span onclick>` ohne Rolle/`tabindex`, `unlabeled_input` für Formularfelder ohne `<label>`/`aria-label`), Desktop-Vollbreiten-Nutzung (`layout_mode: "workspace-full"`, `narrow_centered_shell` vs. `max_prose_chars_per_line` / `prose_line_too_wide` nach 60–75ch-Leseregel) sowie **seitenübergreifende** Control-Höhen- und Radius-Konsistenz (`button:nav`, `button:icon`, `button:icon-compact`, `button:action`, `select:compact`, Content-Cards ohne Höhen-/Längen-Fehlalarm, Schalter, Toolbar-Chips). Mit `--screenshots <DIR>` entstehen PNGs je Route und Viewport. Die eigene Kalnor-Web-UI ist über `cargo test -p kalnor --test ui_check` auf allen 7 Live-Routen inkl. `detail` (mit Laufdaten) und `kontingente` im Light- und Dark-Mode auf `0` Fehler und `0` Warnungen regressionstestiert.

## Einbindung in `.kalnor/checks.json`

Als hartes Gate in der Auftragskette:

```json
{
  "checks": [
    { "label": "UI Quality Gate", "argv": ["kalnor", "ui-check", "--no-browser"] }
  ]
}
```
