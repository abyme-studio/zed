"""Writes weights.ttf and regular.ttf beside it, made-up fonts for cosmic_text_system.rs's tests: `python3 weights.py` (fontTools).
Weights is one file for every weight from 400 to 700, its letters 500 wide at the one and 600 at the other. Regular has one weight
and letters and a mark Weights lacks, each 800 wide."""
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables.TupleVariation import TupleVariation


def box(right):
    pen = TTGlyphPen(None)
    pen.moveTo((50, 0)), pen.lineTo((50, 500)), pen.lineTo((right, 500)), pen.lineTo((right, 0)), pen.closePath()
    return pen.glyph()


def font(family, letters, width, variable):
    names = [".notdef", "space", *letters.values()]
    glyphs = {".notdef": TTGlyphPen(None).glyph(), "space": TTGlyphPen(None).glyph(), **{n: box(width - 50) for n in letters.values()}}
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder(names)
    fb.setupCharacterMap({0x20: "space", **{ord(c): n for c, n in letters.items()}})
    fb.setupGlyf(glyphs)
    fb.setupHorizontalMetrics({n: (width, 50) for n in names})
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    fb.setupNameTable({"familyName": family, "styleName": "Regular", "psName": f"{family}-Regular"})
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWeightClass=400)
    fb.setupPost()
    if variable:
        fb.setupFvar([("wght", 400, 400, 700, "Weight")], [])
        # The right edge and the advance, 100 more at 700: a box's four points, then the four that stand for its sides.
        fb.setupGvar({n: [TupleVariation({"wght": (0, 1, 1)}, [(0, 0), (0, 0), (100, 0), (100, 0), (0, 0), (100, 0), (0, 0), (0, 0)])] for n in letters.values()})
    fb.save(Path(__file__).with_name(f"{family.lower()}.ttf"))


font("Weights", {"a": "a", "m": "m", "ç": "ccedilla"}, 500, True)
font("Regular", {"m": "m", "é": "eacute", "a": "a", "\u0301": "acute", "ك": "kaf", "ت": "teh", "ا": "alef", "ب": "beh"}, 800, False)
