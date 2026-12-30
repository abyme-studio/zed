//! Paints `COLR` version 1 glyphs, such as the emoji of Noto and of Android 16. Swash draws version 0
//! layers and bitmaps only (<https://github.com/dfrg/swash/issues/21>), and an emoji's plain outline
//! is often empty. Skrifa reads a glyph's paint graph and tiny-skia fills it.

use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    color::{Brush, Color, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend},
    instance::{LocationRef, NormalizedCoord, Size},
    metrics::BoundingBox,
    outline::{DrawSettings, OutlineGlyphCollection, OutlinePen},
};
use swash::{
    scale::{
        Source,
        image::{Content, Image},
    },
    zeno::Placement,
};
use tiny_skia::{
    BlendMode, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Point, RadialGradient, Rect, Shader, SpreadMode, Transform,
};

/// Draws a glyph at `size` pixels per em, slanted by `skew_degrees`. Returns `None` if face `index` of
/// `data` has no version 1 paint graph for it.
pub(crate) fn render(
    data: &[u8],
    index: u32,
    glyph_id: u16,
    coords: &[i16],
    size: f32,
    skew_degrees: Option<f32>,
) -> Option<Image> {
    let font = FontRef::from_index(data, index).ok()?;
    let glyph_id = GlyphId::from(glyph_id);
    let glyph = font
        .color_glyphs()
        .get_with_format(glyph_id, ColorGlyphFormat::ColrV1)?;
    let coords: Vec<NormalizedCoord> = coords
        .iter()
        .map(|coord| NormalizedCoord::from_bits(*coord))
        .collect();
    let location = LocationRef::new(&coords);

    let metrics = font.metrics(Size::unscaled(), location);
    let scale = size / f32::from(metrics.units_per_em);
    let bounds = glyph.bounding_box(location, Size::unscaled()).or_else(|| {
        let advance = font
            .glyph_metrics(Size::unscaled(), location)
            .advance_width(glyph_id)?;
        Some(BoundingBox {
            x_min: 0.,
            y_min: metrics.descent,
            x_max: advance,
            y_max: metrics.ascent,
        })
    })?;
    // Font units, y up, to pixels from the glyph's origin, y down.
    let skew = skew_degrees.map_or(0., |degrees| degrees.to_radians().tan());
    let to_pixels = Transform::from_row(scale, 0., skew * scale, -scale, 0., 0.);
    let bounds = box_path(&bounds)?.transform(to_pixels)?.bounds();
    let (left, top) = (bounds.left().floor(), bounds.top().floor());
    let width = (bounds.right().ceil() - left) as u32;
    let height = (bounds.bottom().ceil() - top) as u32;

    let palettes = font.color_palettes();
    let palette = palettes.get(0);
    let mut painter = Painter {
        outlines: font.outline_glyphs(),
        location,
        palette: palette.as_ref().map_or(&[], |palette| palette.colors()),
        transforms: vec![to_pixels.post_translate(-left, -top)],
        clips: Vec::new(),
        layers: vec![(Pixmap::new(width, height)?, BlendMode::SourceOver)],
    };
    glyph.paint(location, &mut painter).ok()?;

    let (pixmap, _) = painter.layers.into_iter().next()?;
    let data = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect();
    Some(Image {
        source: Source::ColorOutline(0),
        content: Content::Color,
        placement: Placement {
            left: left as i32,
            top: -top as i32,
            width,
            height,
        },
        data,
    })
}

struct Painter<'a> {
    outlines: OutlineGlyphCollection<'a>,
    location: LocationRef<'a>,
    palette: &'a [Color],
    /// Each maps the glyph to pixels; the last one is in force.
    transforms: Vec<Transform>,
    /// Each is the intersection of the clips up to it; the last one is in force. `None` clips
    /// everything.
    clips: Vec<Option<Mask>>,
    layers: Vec<(Pixmap, BlendMode)>,
}

impl Painter<'_> {
    fn transform(&self) -> Transform {
        self.transforms.last().copied().unwrap_or_default()
    }

    fn glyph_path(&self, glyph_id: GlyphId) -> Option<Path> {
        let mut pen = Pen(PathBuilder::new());
        self.outlines
            .get(glyph_id)?
            .draw(
                DrawSettings::unhinted(Size::unscaled(), self.location),
                &mut pen,
            )
            .ok()?;
        pen.0.finish()
    }

    fn push_clip(&mut self, path: Option<Path>) {
        let clip = path.and_then(|path| {
            let (canvas, _) = self.layers.last()?;
            let transform = self.transform();
            match self.clips.last() {
                Some(clip) => {
                    let mut mask = clip.clone()?;
                    mask.intersect_path(&path, FillRule::Winding, true, transform);
                    Some(mask)
                }
                None => {
                    let mut mask = Mask::new(canvas.width(), canvas.height())?;
                    mask.fill_path(&path, FillRule::Winding, true, transform);
                    Some(mask)
                }
            }
        });
        self.clips.push(clip);
    }

    fn color(&self, palette_index: u16, alpha: f32) -> tiny_skia::Color {
        // Index 0xffff means the text color. An emoji's image doesn't know it, so it is black.
        let color = self
            .palette
            .get(usize::from(palette_index))
            .copied()
            .unwrap_or(Color {
                blue: 0,
                green: 0,
                red: 0,
                alpha: 255,
            });
        let alpha = f32::from(color.alpha) / 255. * alpha.clamp(0., 1.);
        let mut color = tiny_skia::Color::from_rgba8(color.red, color.green, color.blue, 255);
        color.set_alpha(alpha);
        color
    }

    fn stops(&self, stops: &[ColorStop], offset: impl Fn(f32) -> f32) -> Vec<GradientStop> {
        stops
            .iter()
            .map(|stop| {
                GradientStop::new(
                    offset(stop.offset),
                    self.color(stop.palette_index, stop.alpha),
                )
            })
            .collect()
    }

    fn shader(&self, brush: &Brush<'_>, transform: Transform) -> Option<Shader<'static>> {
        let (shader, stops) = match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => {
                return Some(Shader::SolidColor(self.color(*palette_index, *alpha)));
            }
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => (
                LinearGradient::new(
                    Point::from_xy(p0.x, p0.y),
                    Point::from_xy(p1.x, p1.y),
                    self.stops(color_stops, |offset| offset),
                    spread(*extend),
                    transform,
                ),
                color_stops,
            ),
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                // Normalized stops can start before the radius reaches zero. tiny-skia takes no
                // negative radius, so such a gradient starts where its radius is zero.
                let zero = if *r0 < 0. && r1 > r0 {
                    -r0 / (r1 - r0)
                } else {
                    0.
                };
                let start =
                    Point::from_xy(c0.x + zero * (c1.x - c0.x), c0.y + zero * (c1.y - c0.y));
                let stops = self.stops(color_stops, |offset| (offset - zero) / (1. - zero));
                (
                    RadialGradient::new(
                        start,
                        r0.max(0.),
                        Point::from_xy(c1.x, c1.y),
                        *r1,
                        stops,
                        spread(*extend),
                        transform,
                    ),
                    color_stops,
                )
            }
            // Noto's emoji have none. It is drawn in its last color.
            Brush::SweepGradient { color_stops, .. } => (None, color_stops),
        };
        shader.or_else(|| {
            let last = stops.last()?;
            Some(Shader::SolidColor(
                self.color(last.palette_index, last.alpha),
            ))
        })
    }

    fn fill_path(&mut self, path: &Path, transform: Transform, shader: Shader<'static>) {
        let clip = match self.clips.last() {
            Some(None) => return,
            Some(Some(clip)) => Some(clip),
            None => None,
        };
        if let Some((canvas, _)) = self.layers.last_mut() {
            let paint = Paint {
                shader,
                ..Paint::default()
            };
            canvas.fill_path(path, &paint, FillRule::Winding, transform, clip);
        }
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, transform: skrifa::color::Transform) {
        self.transforms
            .push(self.transform().pre_concat(row(&transform)));
    }

    fn pop_transform(&mut self) {
        self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        self.push_clip(self.glyph_path(glyph_id));
    }

    fn push_clip_box(&mut self, clip_box: BoundingBox) {
        self.push_clip(box_path(&clip_box));
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        let Some((canvas, _)) = self.layers.last() else {
            return;
        };
        let whole = Rect::from_xywh(0., 0., canvas.width() as f32, canvas.height() as f32);
        // The path is in pixels already, so the shader alone has the transform.
        if let (Some(whole), Some(shader)) = (whole, self.shader(&brush, self.transform())) {
            self.fill_path(
                &PathBuilder::from_rect(whole),
                Transform::identity(),
                shader,
            );
        }
    }

    fn fill_glyph(
        &mut self,
        glyph_id: GlyphId,
        brush_transform: Option<skrifa::color::Transform>,
        brush: Brush<'_>,
    ) {
        let brush_transform = brush_transform.map_or(Transform::identity(), |t| row(&t));
        // `Pixmap::fill_path` puts the path's transform before the shader's own.
        if let (Some(path), Some(shader)) = (
            self.glyph_path(glyph_id),
            self.shader(&brush, brush_transform),
        ) {
            self.fill_path(&path, self.transform(), shader);
        }
    }

    fn push_layer(&mut self, composite_mode: CompositeMode) {
        // The size of the layer below, which was allocated, so this one is too.
        if let Some(layer) = self
            .layers
            .last()
            .and_then(|(below, _)| Pixmap::new(below.width(), below.height()))
        {
            self.layers.push((layer, blend(composite_mode)));
        }
    }

    fn pop_layer(&mut self) {
        if self.layers.len() < 2 {
            return;
        }
        let Some((layer, blend_mode)) = self.layers.pop() else {
            return;
        };
        let clip = match self.clips.last() {
            Some(None) => return,
            Some(Some(clip)) => Some(clip),
            None => None,
        };
        if let Some((below, _)) = self.layers.last_mut() {
            let paint = PixmapPaint {
                blend_mode,
                ..PixmapPaint::default()
            };
            below.draw_pixmap(0, 0, layer.as_ref(), &paint, Transform::identity(), clip);
        }
    }
}

struct Pen(PathBuilder);

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to(cx0, cy0, x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.cubic_to(cx0, cy0, cx1, cy1, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

fn box_path(bounds: &BoundingBox) -> Option<Path> {
    Rect::from_ltrb(bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max)
        .map(PathBuilder::from_rect)
}

fn row(transform: &skrifa::color::Transform) -> Transform {
    Transform::from_row(
        transform.xx,
        transform.yx,
        transform.xy,
        transform.yy,
        transform.dx,
        transform.dy,
    )
}

fn spread(extend: Extend) -> SpreadMode {
    match extend {
        Extend::Repeat => SpreadMode::Repeat,
        Extend::Reflect => SpreadMode::Reflect,
        _ => SpreadMode::Pad,
    }
}

fn blend(mode: CompositeMode) -> BlendMode {
    match mode {
        CompositeMode::Clear => BlendMode::Clear,
        CompositeMode::Src => BlendMode::Source,
        CompositeMode::Dest => BlendMode::Destination,
        CompositeMode::DestOver => BlendMode::DestinationOver,
        CompositeMode::SrcIn => BlendMode::SourceIn,
        CompositeMode::DestIn => BlendMode::DestinationIn,
        CompositeMode::SrcOut => BlendMode::SourceOut,
        CompositeMode::DestOut => BlendMode::DestinationOut,
        CompositeMode::SrcAtop => BlendMode::SourceAtop,
        CompositeMode::DestAtop => BlendMode::DestinationAtop,
        CompositeMode::Xor => BlendMode::Xor,
        CompositeMode::Plus => BlendMode::Plus,
        CompositeMode::Screen => BlendMode::Screen,
        CompositeMode::Overlay => BlendMode::Overlay,
        CompositeMode::Darken => BlendMode::Darken,
        CompositeMode::Lighten => BlendMode::Lighten,
        CompositeMode::ColorDodge => BlendMode::ColorDodge,
        CompositeMode::ColorBurn => BlendMode::ColorBurn,
        CompositeMode::HardLight => BlendMode::HardLight,
        CompositeMode::SoftLight => BlendMode::SoftLight,
        CompositeMode::Difference => BlendMode::Difference,
        CompositeMode::Exclusion => BlendMode::Exclusion,
        CompositeMode::Multiply => BlendMode::Multiply,
        CompositeMode::HslHue => BlendMode::Hue,
        CompositeMode::HslSaturation => BlendMode::Saturation,
        CompositeMode::HslColor => BlendMode::Color,
        CompositeMode::HslLuminosity => BlendMode::Luminosity,
        _ => BlendMode::SourceOver,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `make_test_color_v1_paints_font.py`, beside it, says what each glyph is.
    const FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestColorV1Paints.ttf");
    const CLEAR: [u8; 4] = [0, 0, 0, 0];
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    fn drawn(glyph_id: u16) -> Image {
        let image = render(FONT, 0, glyph_id, &[], 20., None).unwrap();
        let Placement {
            left,
            top,
            width,
            height,
        } = image.placement;
        assert_eq!((left, top, width, height), (0, 20, 20, 20));
        assert_eq!(image.content, Content::Color);
        image
    }

    fn at(image: &Image, x: usize, y: usize) -> [u8; 4] {
        let start = (y * image.placement.width as usize + x) * 4;
        image.data[start..start + 4].try_into().unwrap()
    }

    #[test]
    fn solid_layers_are_moved_and_laid_over_each_other() {
        let image = drawn(1);
        assert_eq!(at(&image, 15, 15), CLEAR);
        assert_eq!(at(&image, 5, 15), RED);
        let [r, g, b, a] = at(&image, 5, 5);
        assert!((126..=129).contains(&r) && (126..=129).contains(&g) && b == 0 && a == 255);
        // Its color is whole where it is half seen: not multiplied by its alpha.
        let [r, g, b, a] = at(&image, 15, 5);
        assert!(r == 0 && g == 255 && b == 0 && (126..=129).contains(&a));
    }

    #[test]
    fn gradients_go_from_their_first_stop_to_their_last() {
        let linear = drawn(2);
        let (first, last) = (at(&linear, 0, 10), at(&linear, 19, 10));
        assert!(first[0] > 240 && first[2] < 15 && last[2] > 240 && last[0] < 15);
        let radial = drawn(3);
        assert_eq!(at(&radial, 10, 10), RED);
        assert_eq!(at(&radial, 13, 10), RED);
        assert_eq!(at(&radial, 17, 10), BLUE);
        assert_eq!(at(&radial, 0, 0), BLUE);
    }

    #[test]
    fn a_composite_keeps_the_source_within_its_backdrop() {
        let image = drawn(4);
        assert_eq!((at(&image, 5, 10), at(&image, 15, 10)), (BLUE, CLEAR));
    }

    #[test]
    fn a_glyph_without_a_paint_graph_is_left_to_swash() {
        assert!(render(FONT, 0, 5, &[], 20., None).is_none());
    }
}
