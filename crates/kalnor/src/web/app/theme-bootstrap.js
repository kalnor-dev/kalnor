"use strict";
// The server supplies the validated global selection. Resolve system mode before the first paint.
const appearanceRoot = document.documentElement;
const appearanceMode = appearanceRoot.dataset.theme;
appearanceRoot.dataset.resolvedTheme = appearanceMode === "light" ||
  (appearanceMode === "system" && !window.matchMedia("(prefers-color-scheme: dark)").matches)
  ? "light" : "dark";
// A configured global choice takes precedence over an outdated browser cache.
if (appearanceRoot.dataset.appearanceConfigured === "true") {
  try {
    const stored = JSON.parse(window.localStorage.getItem("kalnor.ui.v1") || "{}");
    const next = stored && typeof stored === "object" && !Array.isArray(stored) ? stored : {};
    next.theme = appearanceMode;
    next.paletteLight = appearanceRoot.dataset.paletteLight;
    next.paletteDark = appearanceRoot.dataset.paletteDark;
    if (appearanceRoot.dataset.seasonalEffect) {
      next.seasonalEffect = appearanceRoot.dataset.seasonalEffect;
    }
    window.localStorage.setItem("kalnor.ui.v1", JSON.stringify(next));
  } catch { /* The global appearance remains applied when browser storage is unavailable. */ }
}
