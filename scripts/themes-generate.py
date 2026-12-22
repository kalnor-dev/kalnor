#!/usr/bin/env python3
"""Generate and validate Kalnor's original, versioned theme catalog.

The recipe is local and deterministic. It uses no theme downloads, editor
themes, fonts, or third-party assets. RGB calculations are build-time only;
the shipped format contains hexadecimal strings and integer version fields.
Run without arguments to regenerate, or with --check to validate the checked-in
catalog and require byte-for-byte agreement with this recipe.
"""

from __future__ import annotations

import argparse
import colorsys
from copy import deepcopy
import json
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "config" / "themes.v1.json"
ROLES = (
    "background", "surface", "surface_alt", "hover", "border", "border_strong",
    "text", "text_muted", "text_subtle", "accent", "accent_hover", "accent_text",
    "selection", "selection_text", "selection_border", "info", "info_surface",
    "info_text", "success", "error", "error_surface", "warning", "warning_surface",
    "diff_add", "diff_add_surface", "diff_remove", "diff_remove_surface",
)

# id, display name, neutral hue/saturation/lightness, accent hue/saturation/lightness.
# Accent lightness is for dark mode. Light mode has its own contrast-fitted tone.
FAMILIES = (
    ("lime", "Lime", 72, 0.075, 0.130, 83, 0.72, 0.60),
    ("ink", "Tinte", 232, 0.22, 0.080, 222, 0.78, 0.76),
    ("coast", "Küste", 202, 0.24, 0.090, 190, 0.68, 0.66),
    ("sand", "Sand", 40, 0.17, 0.110, 39, 0.83, 0.67),
    ("forest", "Wald", 148, 0.20, 0.080, 143, 0.55, 0.67),
    ("copper", "Kupfer", 21, 0.18, 0.100, 24, 0.82, 0.70),
    ("berry", "Beere", 327, 0.18, 0.090, 332, 0.77, 0.76),
    ("lavender", "Lavendel", 258, 0.16, 0.100, 267, 0.77, 0.79),
    ("graphite", "Graphit", 220, 0.035, 0.100, 212, 0.23, 0.78),
    ("cocoa", "Kakao", 22, 0.16, 0.090, 34, 0.50, 0.74),
)


def tone(hue: float, saturation: float, lightness: float) -> str:
    """Return a canonical #rrggbb color from a design-recipe HSL tone."""
    rgb = colorsys.hls_to_rgb(hue / 360, lightness, saturation)
    return "#" + "".join(f"{round(channel * 255):02x}" for channel in rgb)


def luminance(color: str) -> float:
    """Calculate WCAG relative luminance from sRGB hexadecimal channels."""
    values = [int(color[n:n + 2], 16) / 255 for n in (1, 3, 5)]
    linear = [value / 12.92 if value <= 0.04045 else ((value + 0.055) / 1.055) ** 2.4
              for value in values]
    return sum(channel * weight for channel, weight in zip(linear, (0.2126, 0.7152, 0.0722)))


def contrast(first: str, second: str) -> float:
    """Return the unrounded WCAG contrast ratio of two opaque sRGB colors."""
    bright, dark = sorted((luminance(first), luminance(second)), reverse=True)
    return (bright + 0.05) / (dark + 0.05)


def fit_tone(hue: float, saturation: float, lightness: float, backgrounds: list[str],
             minimum: float, *, lighter: bool) -> str:
    """Move a recipe tone toward white or black until every contrast pair passes.

    Failure is explicit: a recipe with no passing opaque color is rejected.
    Validation uses the encoded 8-bit RGB result, not the pre-rounded HSL tone.
    """
    step = 0.002 if lighter else -0.002
    while 0 <= lightness <= 1:
        value = tone(hue, saturation, lightness)
        if all(contrast(value, background) >= minimum for background in backgrounds):
            return value
        lightness += step
    raise ValueError(f"No tone satisfies contrast {minimum}: {hue}, {saturation}")


def build_theme(family: tuple, mode: str) -> dict:
    """Derive semantic UI roles from one original family and one appearance mode."""
    identifier, name, hue, saturation, base_lightness, accent_hue, accent_sat, accent_lightness = family
    dark = mode == "dark"
    if dark:
        levels = (base_lightness, base_lightness + 0.035,
                  base_lightness + 0.075, base_lightness + 0.115)
    else:
        levels = (0.967, 0.992, 0.938, 0.908)
    neutral_sat = saturation if dark else saturation * 0.85
    colors = dict(zip(("background", "surface", "surface_alt", "hover"),
                      (tone(hue, neutral_sat, level) for level in levels)))
    surfaces = list(colors.values())
    # Text roles remain readable even when controls or rows are hovered.
    for role, lightness in (("text", 0.955 if dark else 0.105),
                            ("text_muted", 0.825 if dark else 0.240),
                            ("text_subtle", 0.700 if dark else 0.325)):
        colors[role] = fit_tone(hue, min(saturation, 0.10), lightness,
                                surfaces, 4.8, lighter=dark)
    colors["border"] = tone(hue, neutral_sat, base_lightness + 0.19 if dark else 0.775)
    colors["border_strong"] = fit_tone(hue, min(saturation, 0.12), 0.55 if dark else 0.50,
                                      surfaces, 3.2, lighter=dark)
    accent_text = tone(hue, 0.08, 0.075 if dark else 0.995)
    colors["accent_text"] = accent_text
    colors["accent"] = fit_tone(accent_hue, accent_sat, accent_lightness if dark else 0.38,
                                [accent_text, *surfaces], 4.8, lighter=dark)
    accent_rgb = [int(colors["accent"][offset:offset + 2], 16) / 255 for offset in (1, 3, 5)]
    fitted_accent_lightness = colorsys.rgb_to_hls(*accent_rgb)[1]
    colors["accent_hover"] = fit_tone(accent_hue, accent_sat,
                                      min(fitted_accent_lightness + 0.055, 0.9) if dark
                                      else fitted_accent_lightness - 0.035,
                                      [accent_text, *surfaces], 4.8, lighter=dark)
    colors["selection"] = tone(accent_hue, 0.22 if dark else 0.34,
                                base_lightness + 0.145 if dark else 0.875)
    colors["selection_text"] = fit_tone(hue, 0.08, 0.955 if dark else 0.105,
                                        [colors["selection"]], 4.8, lighter=dark)
    colors["selection_border"] = colors["accent"]

    # Status hues retain their meanings across all accent families. Each has a
    # separate subdued surface so large status blocks do not become neon panels.
    status_hues = {"info": 193 if identifier == "lime" else 203, "success": 143,
                   "error": 337 if identifier == "lime" else 353,
                   "warning": 50 if identifier == "lime" else 40}
    for role, status_hue in status_hues.items():
        status_surface = tone(status_hue, 0.23 if dark else 0.58,
                              base_lightness + 0.075 if dark else 0.935)
        colors[role] = fit_tone(status_hue, 0.68, 0.70 if dark else 0.35,
                                surfaces + [status_surface], 4.8, lighter=dark)
        if role != "success":
            colors[f"{role}_surface"] = status_surface
    colors["info_text"] = colors["info"]
    colors["diff_add"] = colors["success"]
    colors["diff_add_surface"] = tone(143, 0.23 if dark else 0.58,
                                       base_lightness + 0.075 if dark else 0.935)
    colors["diff_remove"] = colors["error"]
    colors["diff_remove_surface"] = colors["error_surface"]
    return {
        "version": 1,
        "id": f"kalnor-{identifier}-{mode}",
        "name": f"Kalnor {name} · {'Dunkel' if dark else 'Hell'}",
        "mode": mode,
        "colors": {role: colors[role] for role in ROLES},
    }


def validate(catalog: list[dict]) -> dict[str, float]:
    """Validate the complete shipped contract and all documented contrast pairs.

    These checks apply to this original catalog. They do not certify every
    element, focus treatment, or interaction in the consuming user interfaces.
    """
    if len(catalog) != 20 or sorted(theme["mode"] for theme in catalog) != ["dark"] * 10 + ["light"] * 10:
        raise ValueError("Exactly ten dark and ten light themes required")
    ids = set()
    minima = {"text": 21.0, "accent": 21.0, "selection": 21.0,
              "info": 21.0, "control_border": 21.0, "status": 21.0}

    def check(group: str, foreground: str, background: str, minimum: float, identifier: str) -> None:
        ratio = contrast(foreground, background)
        minima[group] = min(minima[group], ratio)
        if ratio < minimum:
            raise ValueError(f"{identifier}: {group} {foreground}/{background}: {ratio:.4f} < {minimum}")

    for theme in catalog:
        if (set(theme) != {"version", "id", "name", "mode", "colors"}
                or type(theme["version"]) is not int or theme["version"] != 1):
            raise ValueError("Unexpected theme contract fields or version")
        identifier = theme["id"]
        if not re.fullmatch(r"kalnor-[a-z]+-(?:light|dark)", identifier) or identifier in ids:
            raise ValueError(f"Invalid or duplicate ID: {identifier}")
        ids.add(identifier)
        if not isinstance(theme["name"], str) or not 1 <= len(theme["name"].encode("utf-8")) <= 80:
            raise ValueError(f"Invalid display name in {identifier}")
        if any(ord(character) < 32 or ord(character) == 127 for character in theme["name"]):
            raise ValueError(f"Control character in display name: {identifier}")
        colors = theme["colors"]
        if set(colors) != set(ROLES) or not all(re.fullmatch(r"#[0-9a-f]{6}", color) for color in colors.values()):
            raise ValueError(f"Invalid colors in {identifier}")
        surfaces = [colors[role] for role in ("background", "surface", "surface_alt", "hover")]
        for background in surfaces:
            for role in ("text", "text_muted", "text_subtle"):
                check("text", colors[role], background, 4.8, identifier)
            check("control_border", colors["border_strong"], background, 3.2, identifier)
            check("control_border", colors["selection_border"], background, 3.2, identifier)
            for role in ("accent", "accent_hover"):
                check("accent", colors[role], background, 4.8, identifier)
            for role in ("info", "success", "error", "warning", "diff_add", "diff_remove"):
                check("status", colors[role], background, 4.8, identifier)
        for background in ("accent", "accent_hover"):
            check("accent", colors["accent_text"], colors[background], 4.8, identifier)
        if colors["accent"] == colors["accent_hover"]:
            raise ValueError(f"Accent hover must have its own tone in {identifier}")
        check("selection", colors["selection_text"], colors["selection"], 4.8, identifier)
        check("control_border", colors["selection_border"], colors["selection"], 3.2, identifier)
        check("info", colors["info_text"], colors["info_surface"], 4.8, identifier)
        for role, background in (("error", "error_surface"), ("warning", "warning_surface"),
                                 ("diff_add", "diff_add_surface"), ("diff_remove", "diff_remove_surface")):
            check("status", colors[role], colors[background], 4.8, identifier)
    return minima


def check_validator(catalog: list[dict]) -> None:
    """Exercise invalid catalogs so --check also catches a disabled validation gate."""
    if contrast("#000000", "#ffffff") != 21 or contrast("#818181", "#818181") != 1:
        raise ValueError("Contrast reference cases failed")

    def rejected(change) -> None:
        invalid = deepcopy(catalog)
        change(invalid)
        try:
            validate(invalid)
        except ValueError:
            return
        raise ValueError("Invalid catalog was accepted by validator")

    rejected(lambda items: items[0]["colors"].update(text=items[0]["colors"]["background"]))
    rejected(lambda items: items[0]["colors"].update(text="url(https://invalid.example/image)"))
    rejected(lambda items: items[0]["colors"].update(script="#000000"))
    rejected(lambda items: items[0]["colors"].update(accent=items[0]["colors"]["hover"]))
    rejected(lambda items: items[0]["colors"].update(accent_hover=items[0]["colors"]["surface_alt"]))
    rejected(lambda items: items[0]["colors"].update(selection_border=items[0]["colors"]["selection"]))
    rejected(lambda items: items[0]["colors"].update(error=items[0]["colors"]["error_surface"]))
    rejected(lambda items: items[0].update(version=True))
    rejected(lambda items: items[1].update(id=items[0]["id"]))
    rejected(lambda items: items[0].update(mode="dark"))
    rejected(lambda items: items[0].update(name="Theme\nControl"))


def main() -> None:
    """Regenerate the catalog or verify that the checked-in file is canonical."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="validate without writing")
    arguments = parser.parse_args()
    catalog = [build_theme(family, mode) for mode in ("light", "dark") for family in FAMILIES]
    minima = validate(catalog)
    encoded = json.dumps(catalog, ensure_ascii=False, indent=2) + "\n"
    if arguments.check:
        stored = CATALOG.read_text(encoding="utf-8")
        validate(json.loads(stored))
        check_validator(catalog)
        if stored != encoded:
            raise SystemExit("Catalog differs from recipe; run scripts/themes-generate.py")
    else:
        CATALOG.write_text(encoded, encoding="utf-8")
    print("20 original Kalnor themes: 10 light, 10 dark")
    print("Minimum measured contrast: " + ", ".join(f"{name}={value:.3f}:1" for name, value in minima.items()))


if __name__ == "__main__":
    main()
