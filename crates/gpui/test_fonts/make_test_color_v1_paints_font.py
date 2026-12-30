"""Writes GpuiTestColorV1Paints.ttf, a COLR version 1 font for the tests of gpui_renderer_wgpu's
color_glyph.rs, beside this script. Needs fontTools."""
from pathlib import Path

from fontTools.colorLib.builder import buildCOLR, buildCPAL
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables import otTables as ot


def box(x0, y0, x1, y1):
    pen = TTGlyphPen(None)
    pen.moveTo((x0, y0)), pen.lineTo((x0, y1)), pen.lineTo((x1, y1)), pen.lineTo((x1, y0)), pen.closePath()
    return pen.glyph()


empty = TTGlyphPen(None).glyph()
parts = {"whole": box(0, 0, 1000, 1000), "left": box(0, 0, 500, 1000), "low": box(0, 0, 1000, 500)}
glyphs = {".notdef": empty, "solid": empty, "linear": empty, "radial": empty, "within": empty, **parts}
P, F = ot.PaintFormat, "Format"
solid = lambda i, alpha=1: {F: P.PaintSolid, "PaletteIndex": i, "Alpha": alpha}
glyph = lambda name, paint: {F: P.PaintGlyph, "Glyph": name, "Paint": paint}
line = lambda *stops: {"Extend": "pad", "ColorStop": [{"StopOffset": o, "PaletteIndex": i, "Alpha": 1} for o, i in stops]}
colr = {
    # Red on the left, half a green over the lower half, moved up by 500.
    "solid": {F: P.PaintColrLayers, "Layers": [glyph("left", solid(0)), {F: P.PaintTranslate, "dx": 0, "dy": 500, "Paint": glyph("low", solid(1, 0.5))}]},
    # Red at the left to blue at the right.
    "linear": glyph("whole", {F: P.PaintLinearGradient, "ColorLine": line((0, 0), (1, 2)), "x0": 0, "y0": 0, "x1": 1000, "y1": 0, "x2": 0, "y2": 1000}),
    # Red to half way out, blue from there: its first stop is not at the centre.
    "radial": glyph("whole", {F: P.PaintRadialGradient, "ColorLine": line((0.5, 0), (0.5, 2)), "x0": 500, "y0": 500, "r0": 0, "x1": 500, "y1": 500, "r1": 500}),
    # Blue only where the left half is.
    "within": {F: P.PaintComposite, "SourcePaint": glyph("whole", solid(2)), "CompositeMode": "src_in", "BackdropPaint": glyph("left", solid(0))},
}
font = FontBuilder(1000)
font.setupGlyphOrder(list(glyphs))
font.setupCharacterMap({0x1F600 + i: name for i, name in enumerate(colr)})
font.setupGlyf(glyphs)
font.setupHorizontalMetrics({name: (1000, 0) for name in glyphs})
font.setupHorizontalHeader(ascent=1000, descent=0)
font.setupNameTable({"familyName": "GpuiTestColorV1Paints", "styleName": "Regular", "psName": "GpuiTestColorV1Paints-Regular"})
font.setupOS2(sTypoAscender=1000, usWinAscent=1000)
font.setupPost()
font.font["COLR"] = buildCOLR(colr, version=1, glyphMap=font.font.getReverseGlyphMap(), clipBoxes={name: (0, 0, 1000, 1000) for name in colr if name != "linear"})
font.font["CPAL"] = buildCPAL([[(1, 0, 0, 1), (0, 1, 0, 1), (0, 0, 1, 1)]])
font.font["head"].created = font.font["head"].modified = 0
font.font.recalcTimestamp = False
font.save(Path(__file__).with_name("GpuiTestColorV1Paints.ttf"))
