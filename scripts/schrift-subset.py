#!/usr/bin/env python3
"""Generate the bundled workspace fonts from IBM Plex (OFL-1.1).

Source: TTF files from the system package ttf-ibm-plex (Arch: 6.4.0), default
path /usr/share/fonts/TTF. Output: woff2 files under
crates/kalnor/src/web/schrift/.

Why renamed: IBM Plex is licensed under OFL-1.1 with Reserved Font Name "Plex".
Under OFL-FAQ 2.6 and 3.1, a subset is a Modified Version and must not carry
the RFN. The families are therefore named "Kalnor Sans" and "Kalnor Mono";
copyright (nameID 0), trademark (7), and license entries (13, 14) stay unchanged.

Usage (from the repository root, requires fontTools and brotli):
    python3 scripts/schrift-subset.py [source_dir]
"""

import pathlib
import sys

from fontTools import subset
from fontTools.ttLib import TTFont

QUELLE = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "/usr/share/fonts/TTF")
ZIEL = pathlib.Path(__file__).resolve().parent.parent / "crates/kalnor/src/web/schrift"

# Latin-1 plus Latin Extended-A, UI punctuation (dashes, German quotation
# marks, ellipsis, middle dot), arrows, minus, and comparison operators.
UNICODES = (
    "U+0020-007E,U+00A0-017F,U+0192,U+02C6,U+02DA,U+02DC,U+03A3,"
    "U+2000-200B,U+2010-2027,U+2030,U+2032-2033,U+2039-203A,U+2044,"
    "U+20AC,U+2122,U+2190-2195,U+2212,U+2215,U+2248,U+2260,U+2264-2265,"
    "U+25B2,U+25B6,U+25BC,U+2713"
)

# Default pyftsubset features plus numeral variants (tabular only in number columns).
MERKMALE = ["*"]

SCHNITTE = [
    ("IBMPlexSans-Regular.ttf", "kalnor-sans-400.woff2", "Kalnor Sans", "Regular", 400),
    ("IBMPlexSans-Medium.ttf", "kalnor-sans-500.woff2", "Kalnor Sans", "Medium", 500),
    ("IBMPlexSans-SemiBold.ttf", "kalnor-sans-600.woff2", "Kalnor Sans", "SemiBold", 600),
    ("IBMPlexMono-Regular.ttf", "kalnor-mono-400.woff2", "Kalnor Mono", "Regular", 400),
]

UNVERAENDERT = {0, 7, 8, 9, 11, 12, 13, 14}


def umbenennen(schrift, familie, stil):
    """Replace every name entry containing the RFN except copyright, trademark, and license."""
    ps_name = familie.replace(" ", "") + "-" + stil
    voll = familie if stil == "Regular" else familie + " " + stil
    for eintrag in schrift["name"].names:
        if eintrag.nameID in UNVERAENDERT:
            continue
        text = eintrag.toUnicode()
        if "Plex" not in text:
            continue
        if eintrag.nameID in (1, 16, 21):
            neu = familie
        elif eintrag.nameID == 4:
            neu = voll
        elif eintrag.nameID == 6:
            neu = ps_name
        elif eintrag.nameID == 3:
            neu = ps_name + ";subset-ofl"
        else:
            neu = text.replace("IBM Plex", "Kalnor").replace("IBMPlex", "Kalnor").replace("Plex", "Kalnor")
        eintrag.string = neu
    schrift["name"].setName(
        "Subset of IBM Plex (Latin), renamed according to the Reserved Font Name rule of OFL-1.1.",
        10, 3, 1, 0x409,
    )


def main():
    ZIEL.mkdir(parents=True, exist_ok=True)
    for quelle, ziel, familie, stil, gewicht in SCHNITTE:
        optionen = subset.Options()
        optionen.flavor = "woff2"
        optionen.layout_features = MERKMALE
        optionen.name_IDs = ["*"]
        optionen.name_languages = ["*"]
        optionen.notdef_outline = True
        optionen.recalc_bounds = True
        schrift = TTFont(QUELLE / quelle)
        sub = subset.Subsetter(optionen)
        sub.populate(unicodes=subset.parse_unicodes(UNICODES))
        sub.subset(schrift)
        umbenennen(schrift, familie, stil)
        schrift["OS/2"].usWeightClass = gewicht
        schrift.flavor = "woff2"
        schrift.save(ZIEL / ziel)
        print(ziel, (ZIEL / ziel).stat().st_size, "Byte")


if __name__ == "__main__":
    main()
