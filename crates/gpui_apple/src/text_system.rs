use anyhow::anyhow;
use collections::{HashMap, HashSet};
use core_foundation::{
    array::{CFArray, CFArrayRef},
    attributed_string::{CFAttributedStringRef, CFMutableAttributedString},
    base::{CFRange, CFType, CFTypeRef, TCFType},
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::{CFString, CFStringRef},
};
use core_graphics::{
    base::{CGFloat, CGGlyph, kCGImageAlphaPremultipliedLast},
    color_space::CGColorSpace,
    context::{CGContext, CGTextDrawingMode},
    geometry::{CGAffineTransform, CGPoint},
};
use core_text::{
    font::CTFont,
    font_collection::CTFontCollectionRef,
    font_descriptor::CTFontDescriptor,
    line::{CTLine, CTLineRef},
    string_attributes::kCTFontAttributeName,
};
use font_kit::{
    font::Font as FontKitFont,
    handle::Handle,
    hinting::HintingOptions,
    metrics::Metrics,
    properties::{Style as FontkitStyle, Weight as FontkitWeight},
    source::SystemSource,
    sources::mem::MemSource,
};
use gpui::{
    Bounds, DevicePixels, Font, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun,
    FontStyle, FontWeight, GlyphId, LineLayout, Pixels, PlatformTextSystem, RenderGlyphParams,
    Result, SUBPIXEL_VARIANTS_X, ShapedGlyph, ShapedRun, SharedString, Size, TextRenderingMode,
    point, px, size, swap_rgba_pa_to_bgra,
};
use parking_lot::{RwLock, RwLockUpgradableReadGuard};
use pathfinder_geometry::{
    rect::{RectF, RectI},
    transform2d::Transform2F,
    vector::Vector2F,
};
use smallvec::SmallVec;
use std::{borrow::Cow, char, convert::TryFrom, sync::Arc};

#[cfg(target_os = "macos")]
use {
    gpui::{Hsla, Rgba},
    std::sync::OnceLock,
};

use crate::open_type::apply_features_and_fallbacks;

#[allow(non_upper_case_globals)]
const kCGImageAlphaOnly: u32 = 7;

/// The `wght` axis's tag, as CoreText's variation identifiers are: its four bytes as a number.
const WGHT: u32 = u32::from_be_bytes(*b"wght");

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateCopyWithAttributes(
        font: core_text::font::CTFontRef,
        size: CGFloat,
        matrix: *const core_graphics::geometry::CGAffineTransform,
        attributes: core_text::font_descriptor::CTFontDescriptorRef,
    ) -> core_text::font::CTFontRef;
    static kCTTypesetterOptionAllowUnboundedLayout: CFStringRef;
    fn CTTypesetterCreateWithAttributedStringAndOptions(
        string: CFAttributedStringRef,
        options: CFDictionaryRef,
    ) -> CFTypeRef;
    fn CTTypesetterCreateLine(typesetter: CFTypeRef, range: CFRange) -> CTLineRef;
}

/// The most letters past Cyrillic in a line that is laid out unbounded.
const UNBOUNDED_LETTERS: usize = 5_000;

/// `string`, which holds `text`, as one line. `CTLineCreateWithAttributedString` leaves out kerning
/// once a line is some ten thousand characters long, so a paragraph would grow wider as it passes
/// that. Unbounded, a right-to-left line takes the square of its length, 26 s for 100,000 letters
/// of Arabic, and Hindi, Thai and emoji several times as long as bounded: a line with many such
/// letters is left as Core Text bounds it.
fn shape_line(string: &CFMutableAttributedString, text: &str) -> CTLine {
    if text.len() > UNBOUNDED_LETTERS
        && text
            .chars()
            .filter(|c| *c >= '\u{590}')
            .nth(UNBOUNDED_LETTERS)
            .is_some()
    {
        return CTLine::new_with_attributed_string(string.as_concrete_TypeRef());
    }
    unsafe {
        let options = CFDictionary::from_CFType_pairs(&[(
            CFString::wrap_under_get_rule(kCTTypesetterOptionAllowUnboundedLayout),
            CFBoolean::true_value(),
        )]);
        let typesetter = CTTypesetterCreateWithAttributedStringAndOptions(
            string.as_concrete_TypeRef() as CFAttributedStringRef,
            options.as_concrete_TypeRef(),
        );
        if typesetter.is_null() {
            return CTLine::new_with_attributed_string(string.as_concrete_TypeRef());
        }
        let typesetter = CFType::wrap_under_create_rule(typesetter);
        // An empty range is the whole string.
        let line = CTTypesetterCreateLine(typesetter.as_CFTypeRef(), CFRange::init(0, 0));
        CTLine::wrap_under_create_rule(line)
    }
}

/// A face's `wght` axis, its least and greatest weight; `None` for a face that has none.
fn wght_axis(font: &CTFont) -> Option<(f32, f32)> {
    use core_foundation::number::CFNumber;
    let axes = font.get_variation_axes()?;
    let key = |k: &str| CFString::new(k);
    let num = |d: &CFDictionary<CFString, CFType>, k: &str| {
        d.find(key(k)).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_f64())
    };
    axes.iter().find_map(|axis| {
        let id = num(&axis, "NSCTVariationAxisIdentifier")?;
        (id as u32 == WGHT).then(|| {
            Some((num(&axis, "NSCTVariationAxisMinimumValue")? as f32, num(&axis, "NSCTVariationAxisMaximumValue")? as f32))
        })?
    })
}

/// Apple text system using CoreText for font shaping.
pub struct AppleTextSystem(RwLock<AppleTextSystemState>);

#[derive(Clone, PartialEq, Eq, Hash)]
struct FontKey {
    font_family: SharedString,
    font_features: FontFeatures,
    font_fallbacks: Option<FontFallbacks>,
}

struct AppleTextSystemState {
    memory_source: MemSource,
    system_source: SystemSource,
    fonts: Vec<FontKitFont>,
    font_selections: HashMap<Font, FontId>,
    font_ids_by_postscript_name: HashMap<String, FontId>,
    font_ids_by_font_key: HashMap<FontKey, SmallVec<[FontId; 4]>>,
    postscript_names_by_font_id: HashMap<FontId, String>,
    /// A variable face drawn at another weight than its own, by its own `FontId` and the weight's
    /// bits: a `FontId` of its own, a copy of the face at that point of its `wght` axis.
    weighted_font_ids: HashMap<(FontId, u32), FontId>,
    /// An upright face drawn slanted (`SLANT_DEGREES`), by its upright `FontId`: a faux italic.
    slanted_font_ids: HashMap<FontId, FontId>,
    /// The slant of each faux italic `FontId`, as the tangent of its angle: x moves right by it per
    /// unit up.
    slants: HashMap<FontId, f32>,
}

/// A faux italic's slant, degrees: Skia's, Chromium's and Parley's (fontique's `Synthesis::skew`).
pub const SLANT_DEGREES: f32 = 14.0;

impl AppleTextSystem {
    /// Create a new AppleTextSystem.
    pub fn new() -> Self {
        Self(RwLock::new(AppleTextSystemState {
            memory_source: MemSource::empty(),
            system_source: SystemSource::new(),
            fonts: Vec::new(),
            font_selections: HashMap::default(),
            font_ids_by_postscript_name: HashMap::default(),
            font_ids_by_font_key: HashMap::default(),
            postscript_names_by_font_id: HashMap::default(),
            weighted_font_ids: HashMap::default(),
            slanted_font_ids: HashMap::default(),
            slants: HashMap::default(),
        }))
    }
}

impl Default for AppleTextSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl PlatformTextSystem for AppleTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.0.write().add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let collection = core_text::font_collection::create_for_all_families();
        // NOTE: We intentionally avoid using `collection.get_descriptors()` here because
        // it has a memory leak bug in core-text v21.0.0. The upstream code uses
        // `wrap_under_get_rule` but `CTFontCollectionCreateMatchingFontDescriptors`
        // follows the Create Rule (caller owns the result), so it should use
        // `wrap_under_create_rule`. We call the function directly with correct memory management.
        unsafe extern "C" {
            fn CTFontCollectionCreateMatchingFontDescriptors(
                collection: CTFontCollectionRef,
            ) -> CFArrayRef;
        }
        let descriptors: Option<CFArray<CTFontDescriptor>> = unsafe {
            let array_ref =
                CTFontCollectionCreateMatchingFontDescriptors(collection.as_concrete_TypeRef());
            if array_ref.is_null() {
                None
            } else {
                Some(CFArray::wrap_under_create_rule(array_ref))
            }
        };
        let Some(descriptors) = descriptors else {
            return names;
        };
        for descriptor in descriptors.into_iter() {
            names.extend(lenient_font_attributes::family_name(&descriptor));
        }
        if let Ok(fonts_in_memory) = self.0.read().memory_source.all_families() {
            names.extend(fonts_in_memory);
        }
        names
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let lock = self.0.upgradable_read();
        if let Some(font_id) = lock.font_selections.get(font) {
            Ok(*font_id)
        } else {
            let mut lock = RwLockUpgradableReadGuard::upgrade(lock);
            let font_key = FontKey {
                font_family: font.family.clone(),
                font_features: font.features.clone(),
                font_fallbacks: font.fallbacks.clone(),
            };
            let candidates = if let Some(font_ids) = lock.font_ids_by_font_key.get(&font_key) {
                font_ids.as_slice()
            } else {
                let font_ids =
                    lock.load_family(&font.family, &font.features, font.fallbacks.as_ref())?;
                lock.font_ids_by_font_key.insert(font_key.clone(), font_ids);
                lock.font_ids_by_font_key[&font_key].as_ref()
            };

            let candidate_properties = candidates
                .iter()
                .map(|font_id| {
                    unsafe { lenient_traits::properties(&lock.fonts[font_id.0].native_font()) }
                        .unwrap_or_default()
                })
                .collect::<SmallVec<[_; 4]>>();

            // Oblique is the upright face slanted (abyme's tessera asks it for a faux italic its own
            // shaper drew), never an italic face; Italic is the family's italic face, else the same.
            let asked = if font.style == FontStyle::Oblique {
                FontStyle::Normal
            } else {
                font.style
            };
            let ix = font_kit::matching::find_best_match(
                &candidate_properties,
                &font_kit::properties::Properties {
                    style: fontkit_style(asked),
                    weight: fontkit_weight(font.weight),
                    stretch: Default::default(),
                },
            )?;

            let font_id = candidates[ix];
            let mut font_id = lock.at_weight(font_id, font.weight.0);
            if font.style != FontStyle::Normal && !lock.is_slanted(font_id) {
                font_id = lock.slanted(font_id);
            }
            lock.font_selections.insert(font.clone(), font_id);
            Ok(font_id)
        }
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        font_kit_metrics_to_metrics(self.0.read().fonts[font_id.0].metrics())
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        Ok(bounds_from_rect(
            self.0.read().fonts[font_id.0].typographic_bounds(glyph_id.0)?,
        ))
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        self.0.read().advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.0.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        self.0.read().raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        glyph_id: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        self.0.read().rasterize_glyph(glyph_id, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, font_runs: &[FontRun]) -> LineLayout {
        self.0.write().layout_line(text, font_size, font_runs)
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        TextRenderingMode::Grayscale
    }

    #[cfg(target_os = "macos")]
    fn glyph_dilation_for_color(&self, color: Hsla) -> u8 {
        // When font smoothing is enabled, CoreGraphics thickens glyph strokes by an amount that
        // depends on the foreground color's luminance. We replicate the logic used by CoreGraphics
        // to select between the different levels of dilation.
        if !font_smoothing_allowed_by_user() {
            return 0;
        }
        let rgba: Rgba = color.into();
        let luminance = 0.2126 * rgba.r + 0.7152 * rgba.g + 0.0722 * rgba.b;
        let level = ((4.0 * luminance) + 0.5).floor() as i32;
        level.clamp(0, 4) as u8
    }
}

#[cfg(target_os = "macos")]
fn font_smoothing_allowed_by_user() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| {
        use core_foundation_sys::preferences::{
            CFPreferencesCopyAppValue, kCFPreferencesCurrentApplication,
        };

        let key = CFString::new("AppleFontSmoothing");
        let value_ref = unsafe {
            CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), kCFPreferencesCurrentApplication)
        };
        if value_ref.is_null() {
            return true;
        }
        let value = unsafe { CFType::wrap_under_create_rule(value_ref) };
        let Some(number) = value.downcast_into::<core_foundation::number::CFNumber>() else {
            return true;
        };
        // Only an explicit value of `0` means that font smoothing is disabled.
        number.to_i64() != Some(0)
    })
}

impl AppleTextSystemState {
    fn add_fonts(&mut self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let fonts = fonts
            .into_iter()
            .map(|bytes| match bytes {
                Cow::Borrowed(embedded_font) => {
                    let data_provider = unsafe {
                        core_graphics::data_provider::CGDataProvider::from_slice(embedded_font)
                    };
                    let font = core_graphics::font::CGFont::from_data_provider(data_provider)
                        .map_err(|()| anyhow!("Could not load an embedded font."))?;
                    let font = font_kit::loaders::core_text::Font::from_core_graphics_font(font);
                    Ok(Handle::from_native(&font))
                }
                Cow::Owned(bytes) => Ok(Handle::from_memory(Arc::new(bytes), 0)),
            })
            .collect::<Result<Vec<_>>>()?;
        self.memory_source.add_fonts(fonts.into_iter())?;
        Ok(())
    }

    fn load_family(
        &mut self,
        name: &str,
        features: &FontFeatures,
        fallbacks: Option<&FontFallbacks>,
    ) -> Result<SmallVec<[FontId; 4]>> {
        let name = gpui::font_name_with_fallbacks(name, ".AppleSystemUIFont");

        let mut font_ids = SmallVec::new();
        let mut postscript_names_seen = HashSet::default();
        let family = self
            .memory_source
            .select_family_by_name(name)
            .or_else(|_| self.system_source.select_family_by_name(name))?;
        for font in family.fonts() {
            let mut font = font.load()?;

            apply_features_and_fallbacks(&mut font, features, fallbacks, &self.memory_source)?;
            // This block contains a precautionary fix to guard against loading fonts
            // that might cause panics due to `.unwrap()`s up the chain.
            {
                // We use the 'm' character for text measurements in various spots
                // (e.g., the editor). However, at time of writing some of those usages
                // will panic if the font has no 'm' glyph.
                //
                // Therefore, we check up front that the font has the necessary glyph.
                let has_m_glyph = font.glyph_for_char('m').is_some();

                // HACK: The 'Segoe Fluent Icons' font does not have an 'm' glyph,
                // but we need to be able to load it for rendering Windows icons in
                // the Storybook (on macOS).
                let is_segoe_fluent_icons = font.full_name() == "Segoe Fluent Icons";

                if !has_m_glyph && !is_segoe_fluent_icons {
                    // I spent far too long trying to track down why a font missing the 'm'
                    // character wasn't loading. This log statement will hopefully save
                    // someone else from suffering the same fate.
                    log::warn!(
                        "font '{}' has no 'm' character and was not loaded",
                        font.full_name()
                    );
                    continue;
                }
            }

            // font-kit's `properties()` unwraps each trait as a `CFNumber` and panics on any
            // other; iOS stores a zero weight, width or slant as `kCFBooleanFalse`. Only a font
            // whose traits cannot be read at all is skipped; `lenient_traits` reads the rest.
            if unsafe { lenient_traits::properties(&font.native_font()).is_none() } {
                log::error!(
                    "Failed to read traits for font {:?} (PostScript name {:?})",
                    font.full_name(),
                    font.postscript_name(),
                );
                continue;
            }

            let Some(postscript_name) = font.postscript_name() else {
                log::warn!(
                    "font {:?} in family {:?} has no PostScript name; skipping",
                    font.full_name(),
                    name,
                );
                continue;
            };
            // Dedup is scoped to this single `load_family` call (issue #55472).
            // The same family can be reloaded later under a different `FontKey`
            // (different features/fallbacks); a global check against
            // `font_ids_by_postscript_name` would skip every already-registered
            // font and leave the second call's `font_ids` empty.
            if !postscript_names_seen.insert(postscript_name.clone()) {
                log::warn!(
                    "skipping duplicate font {:?} with PostScript name {:?} \
                     in family {:?}",
                    font.full_name(),
                    postscript_name,
                    name,
                );
                continue;
            }
            let font_id = FontId(self.fonts.len());
            font_ids.push(font_id);
            self.font_ids_by_postscript_name
                .insert(postscript_name.clone(), font_id);
            self.postscript_names_by_font_id
                .insert(font_id, postscript_name);
            self.fonts.push(font);
        }
        Ok(font_ids)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        Ok(size_from_vector2f(
            self.fonts[font_id.0].advance(glyph_id.0)?,
        ))
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.fonts[font_id.0].glyph_for_char(ch).map(GlyphId)
    }

    /// `font_id` drawn at `weight`: itself, unless it is a variable face with a `wght` axis whose own
    /// weight is another, when it is a `FontId` of its own, a copy at that weight, made once. A
    /// family of one variable file (one added from memory, which font-kit holds as one face) then
    /// draws every weight it has, as CSS's `font-weight` does.
    fn at_weight(&mut self, font_id: FontId, weight: f32) -> FontId {
        if let Some(&id) = self.weighted_font_ids.get(&(font_id, weight.to_bits())) {
            return id;
        }
        let native = self.fonts[font_id.0].native_font();
        let own = unsafe { lenient_traits::properties(&native) }.map(|p| p.weight.0);
        if own.is_none_or(|w| (w - weight).abs() < 1.0) {
            return font_id;
        }
        let Some((min, max)) = wght_axis(&native) else {
            return font_id;
        };
        let at = weight.clamp(min, max);
        let copy = unsafe {
            let tag = core_foundation::number::CFNumber::from(WGHT as i64);
            let desc = core_text::font_descriptor::CTFontDescriptorCreateCopyWithVariation(
                native.copy_descriptor().as_concrete_TypeRef(),
                tag.as_concrete_TypeRef(),
                at as CGFloat,
            );
            if desc.is_null() {
                return font_id;
            }
            let desc = CTFontDescriptor::wrap_under_create_rule(desc);
            let font = CTFontCreateCopyWithAttributes(
                native.as_concrete_TypeRef(),
                native.pt_size() as CGFloat,
                std::ptr::null(),
                desc.as_concrete_TypeRef(),
            );
            if font.is_null() {
                return font_id;
            }
            CTFont::wrap_under_create_rule(font)
        };
        let id = FontId(self.fonts.len());
        let postscript_name = copy.postscript_name();
        // A shaped run in this copy maps back to it, unless CoreText names it as the face it copies.
        self.font_ids_by_postscript_name
            .entry(postscript_name.clone())
            .or_insert(id);
        self.postscript_names_by_font_id.insert(id, postscript_name);
        self.fonts
            .push(unsafe { FontKitFont::from_core_text_font_no_path(copy) });
        self.weighted_font_ids.insert((font_id, weight.to_bits()), id);
        id
    }

    /// Whether `font_id` draws slanted: an italic or oblique face, or a faux italic.
    fn is_slanted(&self, font_id: FontId) -> bool {
        self.slants.contains_key(&font_id)
            || unsafe { lenient_traits::properties(&self.fonts[font_id.0].native_font()) }
                .is_some_and(|p| p.style != FontkitStyle::Normal)
    }

    /// `font_id`, an upright face, drawn slanted `SLANT_DEGREES` right: a `FontId` of its own, made
    /// once. Its glyphs, advances and metrics are the upright face's, as a browser's faux italic.
    fn slanted(&mut self, font_id: FontId) -> FontId {
        if let Some(&id) = self.slanted_font_ids.get(&font_id) {
            return id;
        }
        let id = FontId(self.fonts.len());
        self.fonts.push(self.fonts[font_id.0].clone());
        if let Some(name) = self.postscript_names_by_font_id.get(&font_id).cloned() {
            self.postscript_names_by_font_id.insert(id, name);
        }
        self.slants.insert(id, SLANT_DEGREES.to_radians().tan());
        self.slanted_font_ids.insert(font_id, id);
        id
    }

    fn id_for_native_font(&mut self, requested_font: CTFont) -> FontId {
        let postscript_name = requested_font.postscript_name();
        if let Some(font_id) = self.font_ids_by_postscript_name.get(&postscript_name) {
            *font_id
        } else {
            let font_id = FontId(self.fonts.len());
            self.font_ids_by_postscript_name
                .insert(postscript_name.clone(), font_id);
            self.postscript_names_by_font_id
                .insert(font_id, postscript_name);
            self.fonts
                .push(font_kit::font::Font::from_core_graphics_font(
                    requested_font.copy_to_CGFont(),
                ));
            font_id
        }
    }

    fn is_emoji(&self, font_id: FontId) -> bool {
        self.postscript_names_by_font_id
            .get(&font_id)
            .is_some_and(|postscript_name| {
                postscript_name == "AppleColorEmoji" || postscript_name == ".AppleColorEmojiUI"
            })
    }

    fn raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        let font = &self.fonts[params.font_id.0];
        let scale = Transform2F::from_scale(params.scale_factor);
        let bounds: Bounds<DevicePixels> = bounds_from_rect_i(font.raster_bounds(
            params.glyph_id.0,
            params.font_size.into(),
            scale,
            HintingOptions::None,
            font_kit::canvas::RasterizationOptions::GrayscaleAa,
        )?);

        // A faux italic moves each row right by its height above the baseline times the slant:
        // the bottom row's left edge and the top row's right edge bound it (y is down here).
        let bounds = match self.slants.get(&params.font_id) {
            Some(&slant) => {
                let (top, bottom) = (bounds.origin.y.0 as f32, (bounds.origin.y.0 + bounds.size.height.0) as f32);
                let left = bounds.origin.x.0 + (-slant * bottom).floor() as i32;
                let right = bounds.origin.x.0 + bounds.size.width.0 + (-slant * top).ceil() as i32;
                Bounds {
                    origin: point(DevicePixels(left), bounds.origin.y),
                    size: size(DevicePixels(right - left), bounds.size.height),
                }
            }
            None => bounds,
        };
        // Expand the bounds by 1 pixel on each side to give CG room for anti-aliasing.
        Ok(bounds.dilate(DevicePixels(1)))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if glyph_bounds.size.width.0 == 0 || glyph_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        } else {
            // Add an extra pixel when the subpixel variant isn't zero to make room for anti-aliasing.
            let mut bitmap_size = glyph_bounds.size;
            if params.subpixel_variant.x > 0 {
                bitmap_size.width += DevicePixels(1);
            }
            if params.subpixel_variant.y > 0 {
                bitmap_size.height += DevicePixels(1);
            }
            let bitmap_size = bitmap_size;

            let mut bytes;
            let cx;
            if params.is_emoji {
                bytes = vec![0; bitmap_size.width.0 as usize * 4 * bitmap_size.height.0 as usize];
                cx = CGContext::create_bitmap_context(
                    Some(bytes.as_mut_ptr() as *mut _),
                    bitmap_size.width.0 as usize,
                    bitmap_size.height.0 as usize,
                    8,
                    bitmap_size.width.0 as usize * 4,
                    &CGColorSpace::create_device_rgb(),
                    kCGImageAlphaPremultipliedLast,
                );
            } else {
                bytes = vec![0; bitmap_size.width.0 as usize * bitmap_size.height.0 as usize];
                cx = CGContext::create_bitmap_context(
                    Some(bytes.as_mut_ptr() as *mut _),
                    bitmap_size.width.0 as usize,
                    bitmap_size.height.0 as usize,
                    8,
                    bitmap_size.width.0 as usize,
                    &CGColorSpace::create_device_gray(),
                    kCGImageAlphaOnly,
                );
            }

            // Move the origin to bottom left and account for scaling, this
            // makes drawing text consistent with the font-kit's raster_bounds.
            cx.translate(
                -glyph_bounds.origin.x.0 as CGFloat,
                (glyph_bounds.origin.y.0 + glyph_bounds.size.height.0) as CGFloat,
            );
            cx.scale(
                params.scale_factor as CGFloat,
                params.scale_factor as CGFloat,
            );
            // A faux italic: y is up here, so x moves right by the slant per unit up.
            if let Some(&slant) = self.slants.get(&params.font_id) {
                cx.concat_ctm(CGAffineTransform::new(1.0, 0.0, slant as CGFloat, 1.0, 0.0, 0.0));
            }

            let subpixel_shift = params
                .subpixel_variant
                .map(|v| v as f32 / SUBPIXEL_VARIANTS_X as f32);
            cx.set_text_drawing_mode(CGTextDrawingMode::CGTextFill);
            cx.set_allows_antialiasing(true);
            cx.set_should_antialias(true);
            cx.set_allows_font_subpixel_positioning(true);
            cx.set_should_subpixel_position_fonts(true);
            cx.set_allows_font_subpixel_quantization(false);
            cx.set_should_subpixel_quantize_fonts(false);

            if cfg!(target_os = "macos") && params.dilation > 0 {
                let luminance = params.dilation as f64 * 0.25;
                cx.set_should_smooth_fonts(true);
                cx.set_gray_fill_color(luminance, 1.0);
            } else {
                cx.set_gray_fill_color(0.0, 1.0);
            }
            self.fonts[params.font_id.0]
                .native_font()
                .clone_with_font_size(f32::from(params.font_size) as CGFloat)
                .draw_glyphs(
                    &[params.glyph_id.0 as CGGlyph],
                    &[CGPoint::new(
                        (subpixel_shift.x / params.scale_factor) as CGFloat,
                        (subpixel_shift.y / params.scale_factor) as CGFloat,
                    )],
                    cx,
                );

            if params.is_emoji {
                // Convert from RGBA with premultiplied alpha to BGRA with straight alpha.
                for pixel in bytes.chunks_exact_mut(4) {
                    swap_rgba_pa_to_bgra(pixel);
                }
            }

            Ok((bitmap_size, bytes))
        }
    }

    fn layout_line(&mut self, text: &str, font_size: Pixels, font_runs: &[FontRun]) -> LineLayout {
        // Construct the attributed string, converting UTF8 ranges to UTF16 ranges.
        let mut string = CFMutableAttributedString::new();
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;
        // Where the text asked for in a faux italic ends up, in UTF16: CoreText answers with the
        // upright face, which it shares.
        let mut slanted = Vec::<std::ops::Range<isize>>::new();

        {
            let mut text = text;
            // CoreText merges adjacent runs that end up in equal fonts, including runs of
            // different fonts that fall back to the same one, so every other run that inserts
            // text is set a hair larger to keep ligatures from forming across them. The first
            // run keeps its exact size: SF tracks by its exact point size, and a nudged size
            // draws wider or narrower than AppKit sets the same text.
            let mut break_ligature = false;
            for run in font_runs {
                let text_run;
                (text_run, text) = text.split_at(run.len);

                let utf16_start = string.char_len(); // insert at end of string
                // note: replace_str may silently ignore codepoints it dislikes (e.g., BOM at start of string)
                string.replace_str(&CFString::new(text_run), CFRange::init(utf16_start, 0));
                let utf16_end = string.char_len();

                let length = utf16_end - utf16_start;
                let cf_range = CFRange::init(utf16_start, length);
                if length > 0 && self.slants.contains_key(&run.font_id) {
                    slanted.push(utf16_start..utf16_end);
                }
                let font = &self.fonts[run.font_id.0];
                let font_size = run.font_size.unwrap_or(font_size);

                let font_metrics = font.metrics();
                let font_scale = f32::from(font_size) / font_metrics.units_per_em as f32;
                max_ascent = max_ascent.max(font_metrics.ascent * font_scale);
                max_descent = max_descent.max(-font_metrics.descent * font_scale);

                let font_size = if break_ligature {
                    px(f32::from(font_size).next_up())
                } else {
                    font_size
                };
                unsafe {
                    string.set_attribute(
                        cf_range,
                        kCTFontAttributeName,
                        &font.native_font().clone_with_font_size(font_size.into()),
                    );
                }
                if length > 0 {
                    break_ligature = !break_ligature;
                }
            }
        }
        // Retrieve the glyphs from the shaped line, converting UTF16 offsets to UTF8 offsets.
        let line = shape_line(&string, text);
        let glyph_runs = line.glyph_runs();
        let mut runs = <Vec<ShapedRun>>::with_capacity(glyph_runs.len() as usize);
        let mut ix_converter = StringIndexConverter::new(text);
        for run in glyph_runs.into_iter() {
            let attributes = run.attributes().unwrap();
            let font = unsafe {
                attributes
                    .get(kCTFontAttributeName)
                    .downcast::<CTFont>()
                    .unwrap()
            };
            let mut font_id = self.id_for_native_font(font);
            // Adjacent runs differ in size, so a glyph run lies in one of them whole. A face it
            // falls back to is slanted too, as a browser does; an emoji stands upright.
            if !slanted.is_empty()
                && let Some(&at) = run.string_indices().first()
                && slanted.iter().any(|range| range.contains(&at))
                && !self.is_emoji(font_id)
                && !self.is_slanted(font_id)
            {
                font_id = self.slanted(font_id);
            }

            let glyphs = match runs.last_mut() {
                Some(run) if run.font_id == font_id => &mut run.glyphs,
                _ => {
                    runs.push(ShapedRun {
                        font_id,
                        glyphs: Vec::with_capacity(run.glyph_count().try_into().unwrap_or(0)),
                        font_size: None,
                    });
                    &mut runs.last_mut().unwrap().glyphs
                }
            };
            for ((&glyph_id, position), &glyph_utf16_ix) in run
                .glyphs()
                .iter()
                .zip(run.positions().iter())
                .zip(run.string_indices().iter())
            {
                let glyph_utf16_ix = usize::try_from(glyph_utf16_ix).unwrap();
                if ix_converter.utf16_ix > glyph_utf16_ix {
                    // We cannot reuse current index converter, as it can only seek forward. Restart the search.
                    ix_converter = StringIndexConverter::new(text);
                }
                ix_converter.advance_to_utf16_ix(glyph_utf16_ix);
                glyphs.push(ShapedGlyph {
                    id: GlyphId(glyph_id as u32),
                    // CoreText counts y upwards from the baseline.
                    position: point(position.x as f32, -position.y as f32).map(px),
                    index: ix_converter.utf8_ix,
                    is_emoji: self.is_emoji(font_id),
                    is_replaced: false,
                });
            }
        }
        let typographic_bounds = line.get_typographic_bounds();
        LineLayout {
            runs,
            font_size,
            width: typographic_bounds.width.into(),
            ascent: max_ascent.into(),
            descent: max_descent.into(),
            len: text.len(),
        }
    }
}

#[derive(Debug, Clone)]
struct StringIndexConverter<'a> {
    text: &'a str,
    /// Index in UTF-8 bytes
    utf8_ix: usize,
    /// Index in UTF-16 code units
    utf16_ix: usize,
}

impl<'a> StringIndexConverter<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            utf8_ix: 0,
            utf16_ix: 0,
        }
    }

    fn advance_to_utf16_ix(&mut self, utf16_target: usize) {
        for (ix, c) in self.text[self.utf8_ix..].char_indices() {
            if self.utf16_ix >= utf16_target {
                self.utf8_ix += ix;
                return;
            }
            self.utf16_ix += c.len_utf16();
        }
        self.utf8_ix = self.text.len();
    }
}

fn font_kit_metrics_to_metrics(metrics: Metrics) -> FontMetrics {
    FontMetrics {
        units_per_em: metrics.units_per_em,
        ascent: metrics.ascent,
        descent: metrics.descent,
        line_gap: metrics.line_gap,
        underline_position: metrics.underline_position,
        underline_thickness: metrics.underline_thickness,
        cap_height: metrics.cap_height,
        x_height: metrics.x_height,
        bounding_box: bounds_from_rect(metrics.bounding_box),
    }
}

fn bounds_from_rect(rect: RectF) -> Bounds<f32> {
    Bounds {
        origin: point(rect.origin_x(), rect.origin_y()),
        size: size(rect.width(), rect.height()),
    }
}

fn bounds_from_rect_i(rect: RectI) -> Bounds<DevicePixels> {
    Bounds {
        origin: point(DevicePixels(rect.origin_x()), DevicePixels(rect.origin_y())),
        size: size(DevicePixels(rect.width()), DevicePixels(rect.height())),
    }
}

// impl From<Vector2I> for Size<DevicePixels> {
//     fn from(value: Vector2I) -> Self {
//         size(value.x().into(), value.y().into())
//     }
// }

// impl From<RectI> for Bounds<i32> {
//     fn from(rect: RectI) -> Self {
//         Bounds {
//             origin: point(rect.origin_x(), rect.origin_y()),
//             size: size(rect.width(), rect.height()),
//         }
//     }
// }

// impl From<Point<u32>> for Vector2I {
//     fn from(size: Point<u32>) -> Self {
//         Vector2I::new(size.x as i32, size.y as i32)
//     }
// }

fn size_from_vector2f(vec: Vector2F) -> Size<f32> {
    size(vec.x(), vec.y())
}

fn fontkit_weight(value: FontWeight) -> FontkitWeight {
    FontkitWeight(value.0)
}

fn fontkit_style(style: FontStyle) -> FontkitStyle {
    match style {
        FontStyle::Normal => FontkitStyle::Normal,
        FontStyle::Italic => FontkitStyle::Italic,
        FontStyle::Oblique => FontkitStyle::Oblique,
    }
}

// A font's traits as font-kit's `properties()` reads them, without its panics: a trait that is a
// `CFBoolean` (iOS's zero) or missing reads as zero. The weight and width mappings are font-kit's
// (`loaders/core_text.rs`), which keeps them private.
pub(crate) mod lenient_traits {
    use core_foundation::{boolean::CFBoolean, number::CFNumber, string::CFStringRef};
    use core_text::{
        font::CTFont,
        font_descriptor::{
            CTFontTraits, SymbolicTraitAccessors, kCTFontSlantTrait, kCTFontSymbolicTrait,
            kCTFontWeightTrait, kCTFontWidthTrait,
        },
    };
    use font_kit::properties::{Properties, Stretch, Style, Weight};

    const WEIGHTS: [f32; 9] = [-0.7, -0.5, -0.23, 0.0, 0.2, 0.3, 0.4, 0.6, 0.8];
    const STRETCHES: [f32; 9] = [0.5, 0.625, 0.75, 0.875, 1.0, 1.125, 1.25, 1.5, 2.0];

    /// The trait's number; a `CFBoolean` as 0 or 1; `None` when it is neither.
    unsafe fn number(traits: &CTFontTraits, key: CFStringRef) -> Option<f64> {
        let value = traits.find(key)?;
        if let Some(n) = value.downcast::<CFNumber>() {
            return n.to_f64();
        }
        value.downcast::<CFBoolean>().map(|b| if bool::from(b) { 1.0 } else { 0.0 })
    }

    /// The font's weight as CoreText gives it, -1 to 1; zero when it is not a number.
    pub fn normalized_weight(font: &CTFont) -> f64 {
        unsafe { number(&font.all_traits(), kCTFontWeightTrait) }.unwrap_or(0.0)
    }

    /// `None` when the font has no symbolic traits to read.
    pub unsafe fn properties(font: &CTFont) -> Option<Properties> {
        let traits = font.all_traits();
        let symbolic = unsafe { number(&traits, kCTFontSymbolicTrait) }? as i64 as u32;
        let weight = unsafe { number(&traits, kCTFontWeightTrait) }.unwrap_or(0.0) as f32;
        let width = unsafe { number(&traits, kCTFontWidthTrait) }.unwrap_or(0.0) as f32;
        let slant = unsafe { number(&traits, kCTFontSlantTrait) }.unwrap_or(0.0);
        let style = if symbolic.is_italic() {
            Style::Italic
        } else if slant > 0.0 {
            Style::Oblique
        } else {
            Style::Normal
        };
        Some(Properties {
            style,
            weight: Weight(find_index(weight, &WEIGHTS) * 100.0 + 100.0),
            stretch: Stretch(lookup(((width.clamp(-1.0, 1.0) + 1.0) * 4.0).clamp(0.0, 8.0), &STRETCHES)),
        })
    }

    fn lookup(index: f32, mapping: &[f32]) -> f32 {
        let (lower, upper) = (mapping[index.floor() as usize], mapping[index.ceil() as usize]);
        lower + (upper - lower) * index.fract()
    }

    fn find_index(value: f32, mapping: &[f32]) -> f32 {
        let upper = match mapping.binary_search_by(|v| v.partial_cmp(&value).unwrap_or(std::cmp::Ordering::Less)) {
            Ok(index) => return index as f32,
            Err(upper) => upper,
        };
        if upper == 0 || upper >= mapping.len() {
            return upper as f32;
        }
        let (lo, hi) = (mapping[upper - 1], mapping[upper]);
        (upper - 1) as f32 + (value - lo) / (hi - lo)
    }
}

// Some fonts may have no attributes despite `core_text` requiring them (and panicking).
// This is the same version as `core_text` has without `expect` calls.
mod lenient_font_attributes {
    use core_foundation::{
        base::{CFRetain, CFType, TCFType},
        string::{CFString, CFStringRef},
    };
    use core_text::font_descriptor::{
        CTFontDescriptor, CTFontDescriptorCopyAttribute, kCTFontFamilyNameAttribute,
    };

    pub fn family_name(descriptor: &CTFontDescriptor) -> Option<String> {
        unsafe { get_string_attribute(descriptor, kCTFontFamilyNameAttribute) }
    }

    fn get_string_attribute(
        descriptor: &CTFontDescriptor,
        attribute: CFStringRef,
    ) -> Option<String> {
        unsafe {
            let value = CTFontDescriptorCopyAttribute(descriptor.as_concrete_TypeRef(), attribute);
            if value.is_null() {
                return None;
            }

            let value = CFType::wrap_under_create_rule(value);
            assert!(value.instance_of::<CFString>());
            let s = wrap_under_get_rule(value.as_CFTypeRef() as CFStringRef);
            Some(s.to_string())
        }
    }

    unsafe fn wrap_under_get_rule(reference: CFStringRef) -> CFString {
        unsafe {
            assert!(!reference.is_null(), "Attempted to create a NULL object.");
            let reference = CFRetain(reference as *const ::std::os::raw::c_void) as CFStringRef;
            TCFType::wrap_under_create_rule(reference)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::AppleTextSystem;
    use gpui::{
        FontFallbacks, FontFeatures, FontId, FontRun, FontStyle, GlyphId, PlatformTextSystem,
        TextRun, TextSystem, WindowTextSystem, WrappedLine, font, point, px,
    };
    use std::sync::Arc;

    const ROW: gpui::Pixels = px(20.);

    fn wrapped(text: &str, width: gpui::Pixels) -> WrappedLine {
        let fonts = WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(
            AppleTextSystem::new(),
        ))));
        let run = TextRun {
            len: text.len(),
            font: font("Helvetica"),
            ..Default::default()
        };
        fonts
            .shape_text(text.to_string().into(), px(16.), &[run], Some(width), None)
            .unwrap()
            .remove(0)
    }

    /// Each row's text, and that no row is wider than `width`.
    fn rows(text: &str, line: &WrappedLine, width: gpui::Pixels) -> Vec<String> {
        line.wrapped_rows(ROW)
            .iter()
            .map(|row| {
                let wide = row.unwrapped_x_range.end - row.unwrapped_x_range.start;
                assert!(wide <= width + px(0.5), "{wide:?}");
                text[row.byte_range.clone()].to_string()
            })
            .collect()
    }

    #[test]
    fn test_right_to_left_text_wraps_in_its_own_order() {
        let arabic = "هذا نص عربي طويل يكفي ليملأ أكثر من سطر واحد في هذا العمود الضيق";
        let hebrew = "זה משפט ארוך בעברית שממלא יותר משורה אחת בעמודה הצרה הזאת";
        let mixed = "هذا نص عربي with some English words و 1234 رقم ثم كلمات أخرى بعد ذلك";
        let english = "An English line that quotes عبارة عربية طويلة نوعا ما here, then goes on";
        for text in [arabic, hebrew, mixed, english] {
            for width in [90., 140., 220., 330.] {
                let width = px(width);
                let line = wrapped(text, width);
                let rows = rows(text, &line, width);
                assert!(rows.len() > 1);
                assert_eq!(rows.concat(), text);
                // Cut between words only: each fits.
                for row in &rows[..rows.len() - 1] {
                    assert!(row.ends_with(' '), "{rows:?}");
                }
            }
        }
        // A word wider than its row is cut, and nothing is lost.
        let line = wrapped("الاستقلالية", px(30.));
        assert!(rows("الاستقلالية", &line, px(30.)).len() > 1);
    }

    #[test]
    fn test_the_caret_and_a_click_in_a_wrapped_right_to_left_line() {
        let text = "هذا نص عربي with English و 1234 ثم كلمات أخرى بعد ذلك في آخر السطر";
        let width = px(150.);
        let line = wrapped(text, width);
        let rows = line.wrapped_rows(ROW);
        assert!(rows.len() > 2);

        // The first row begins at its right, and so does every row that begins with Arabic.
        let wide = rows[0].unwrapped_x_range.end;
        let first = line.position_for_index(0, ROW).unwrap();
        assert!((first.x - wide).abs() < px(0.5) && first.y == px(0.));

        // A click just inside a word's first letter, from the side it is read, puts the caret there.
        for (index, _) in text.match_indices(' ') {
            let start = index + 1;
            let at = line.position_for_index(start, ROW).unwrap();
            let row = (at.y / ROW) as usize;
            assert!(rows[row].byte_range.contains(&start), "{start}");
            let arabic = !text[start..].starts_with(|c: char| c.is_ascii());
            let inside = point(at.x + px(if arabic { -1. } else { 1. }), at.y + px(5.));
            assert_eq!(
                line.closest_index_for_position(inside, ROW),
                Ok(start),
                "{:?}",
                &text[start..]
            );
        }

        // A selection over two rows is drawn by the glyphs that stand in each: a row's are its own
        // text's, all of it but the space it ends with.
        for row in &rows {
            let mut own: Vec<usize> = line
                .unwrapped_layout
                .runs
                .iter()
                .flat_map(|run| &run.glyphs)
                .filter(|glyph| row.unwrapped_x_range.contains(&glyph.position.x))
                .map(|glyph| glyph.index)
                .collect();
            own.sort_unstable();
            own.dedup();
            let words = text[row.byte_range.clone()].trim_end();
            assert_eq!(own.first(), Some(&row.byte_range.start));
            assert!(own.iter().all(|index| row.byte_range.contains(index)));
            let last = words.char_indices().next_back().unwrap().0 + row.byte_range.start;
            assert!(own.last().is_some_and(|index| *index + 4 >= last), "{own:?}");
        }

        // Every click along a row stays in it.
        for (nth, row) in rows.iter().enumerate() {
            let wide = row.unwrapped_x_range.end - row.unwrapped_x_range.start;
            for step in 0..20 {
                let at = point(wide * (step as f32 / 20.), row.y + px(5.));
                let (Ok(index) | Err(index)) = line.closest_index_for_position(at, ROW);
                assert!(
                    index >= row.byte_range.start && index <= row.byte_range.end,
                    "row {nth}: {index} is not in {:?}",
                    row.byte_range
                );
            }
        }
    }

    #[test]
    fn test_a_run_is_shaped_at_its_own_size() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        let run = |len, font_size| FontRun {
            font_id,
            len,
            letter_spacing: None,
            font_size,
        };
        let width = |runs: &[FontRun], size| fonts.layout_line("mmmm", px(size), runs).width;

        let small = width(&[run(4, None)], 10.);
        assert!((width(&[run(4, Some(px(10.)))], 20.) - small).abs() < px(0.01));

        let large = width(&[run(4, None)], 20.);
        let mixed = width(&[run(2, None), run(2, Some(px(10.)))], 20.);
        assert!((mixed - (large + small) / 2.).abs() < px(0.01));
    }

    #[test]
    fn test_reload_family_with_features_and_fallbacks() {
        let fonts = AppleTextSystem::new();
        let mut font = font("Helvetica");
        let original_id = fonts.font_id(&font).unwrap();
        font.features = FontFeatures::disable_ligatures();
        font.fallbacks = Some(FontFallbacks(Arc::new(vec!["Times".into()])));
        let configured_id = fonts.font_id(&font).unwrap();
        assert_ne!(original_id, configured_id);
        assert_eq!(fonts.font_id(&font).unwrap(), configured_id);
        assert!(fonts.glyph_for_char(configured_id, 'm').is_some());
        let layout = fonts.layout_line(
            "office",
            px(16.),
            &[FontRun {
                font_id: configured_id,
                len: 6,
                letter_spacing: None,
                font_size: None,
            }],
        );
        assert_eq!(layout.len, 6);
        assert!(!layout.runs.is_empty());
    }

    #[test]
    fn test_an_added_font_draws_as_a_fallback() {
        let fonts = AppleTextSystem::new();
        fonts
            .add_fonts(vec![std::borrow::Cow::Borrowed(
                include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf").as_slice(),
            )])
            .unwrap();
        // Lilex has Powerline's branch, which no font of macOS has as a branch.
        let branch = '\u{E0A0}';
        let lilex = fonts.font_id(&font("Lilex")).unwrap();
        let glyph = fonts.glyph_for_char(lilex, branch).unwrap();

        let mut menlo = font("Menlo");
        menlo.fallbacks = Some(FontFallbacks(Arc::new(vec!["Lilex".into()])));
        let menlo = fonts.font_id(&menlo).unwrap();
        let layout = fonts.layout_line(
            "a\u{E0A0}",
            px(16.),
            &[FontRun {
                font_id: menlo,
                len: 1 + branch.len_utf8(),
                letter_spacing: None,
                font_size: None,
            }],
        );
        let drawn = layout.runs.last().unwrap();
        assert_eq!(drawn.glyphs.last().unwrap().id, glyph);
        assert_eq!(
            fonts.0.read().postscript_names_by_font_id.get(&drawn.font_id).unwrap(),
            "Lilex-Regular"
        );
    }

    #[test]
    fn test_a_mark_stands_on_the_side_it_is_written() {
        let fonts = AppleTextSystem::new();
        let helvetica = fonts.font_id(&font("Helvetica")).unwrap();
        let mark = |text: &str| {
            let run = FontRun {
                font_id: helvetica,
                len: text.len(),
                letter_spacing: None,
                font_size: None,
            };
            let layout = fonts.layout_line(text, px(100.), &[run]);
            layout.runs.last().unwrap().glyphs.last().unwrap().position.y
        };
        // A window's y grows downwards.
        assert!(mark("x\u{301}\u{302}") < px(-10.), "a second accent stands above the first");
        assert!(mark("g\u{323}") > px(10.), "a dot stands below the g's tail");
    }

    #[test]
    fn test_a_very_long_line_is_kerned() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        let end_of_pairs = |text: &str| {
            let run = FontRun {
                font_id,
                len: text.len(),
                letter_spacing: None,
                font_size: None,
            };
            let layout = fonts.layout_line(text, px(14.), &[run]);
            f32::from(layout.x_for_index(20))
        };
        let short = "AVAVAVAVAVAVAVAVAVAV Today";
        let long = format!("{short}{}", " and on it goes".repeat(2000));
        assert_eq!(end_of_pairs(&long), end_of_pairs(short));
    }

    #[test]
    fn test_a_very_long_line_is_laid_out_at_once() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        for (script, words) in [
            ("Latin", "AVAVA Today and on it goes "),
            ("Arabic", "هذا نص عربي طويل يكفي "),
            ("Hebrew", "זה משפט ארוך בעברית "),
            ("Hindi", "यह एक लंबा वाक्य है "),
        ] {
            let text: String = words.chars().cycle().take(100_000).collect();
            let run = FontRun {
                font_id,
                len: text.len(),
                letter_spacing: None,
                font_size: None,
            };
            let start = std::time::Instant::now();
            let layout = fonts.layout_line(&text, px(14.), &[run]);
            let took = start.elapsed();
            println!("{script}: {took:?}");
            assert_eq!(layout.len, text.len());
            // Unbounded, Arabic and Hebrew take over ten seconds.
            assert!(took.as_secs() < 5, "{script} took {took:?}");
        }
    }

    #[test]
    fn test_layout_line_sets_a_lone_run_at_its_exact_size() {
        use core_foundation::attributed_string::CFMutableAttributedString;
        use core_foundation::base::{CFRange, TCFType};
        use core_foundation::string::CFString;
        use core_text::line::CTLine;
        use core_text::string_attributes::kCTFontAttributeName;

        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font(".SystemUIFont")).unwrap();
        let text = "Hamburgefonstiv 0123 Wafer";
        let bom = "\u{feff}";
        let with_bom = format!("{bom}{text}");
        for size in [11., 17., 22.] {
            let exact = fonts.0.read().fonts[font_id.0]
                .native_font()
                .clone_with_font_size(size as f64);
            let mut string = CFMutableAttributedString::new();
            string.replace_str(&CFString::new(text), CFRange::init(0, 0));
            let range = CFRange::init(0, string.char_len());
            unsafe { string.set_attribute(range, kCTFontAttributeName, &exact) };
            let line = CTLine::new_with_attributed_string(string.as_concrete_TypeRef());
            let width = line.get_typographic_bounds().width as f32;

            let layout = fonts.layout_line(
                text,
                px(size),
                &[FontRun {
                    font_id,
                    len: text.len(),
                    letter_spacing: None,
                    font_size: None,
                }],
            );
            assert_eq!(f32::from(layout.width), width, "{size} px");

            // replace_str drops a leading BOM, so its run must not count as the previous run.
            let layout = fonts.layout_line(
                &with_bom,
                px(size),
                &[
                    FontRun {
                        font_id,
                        len: bom.len(),
                        letter_spacing: None,
                        font_size: None,
                    },
                    FontRun {
                        font_id,
                        len: text.len(),
                        letter_spacing: None,
                        font_size: None,
                    },
                ],
            );
            assert_eq!(f32::from(layout.width), width, "{size} px after a BOM run");
        }
    }

    #[test]
    fn test_layout_line_breaks_ligatures_between_runs() {
        let fonts = AppleTextSystem::new();
        fonts
            .add_fonts(vec![
                include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf")
                    .as_slice()
                    .into(),
            ])
            .unwrap();
        let glyphs = |text: &str, runs: &[(FontId, usize)]| -> Vec<GlyphId> {
            let runs = runs
                .iter()
                .map(|&(font_id, len)| FontRun {
                    font_id,
                    len,
                    letter_spacing: None,
                    font_size: None,
                })
                .collect::<Vec<_>>();
            fonts
                .layout_line(text, px(16.), &runs)
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.id))
                .collect()
        };

        let lilex = fonts.font_id(&font("Lilex")).unwrap();
        let gt = glyphs(">", &[(lilex, 1)])[0];
        assert_ne!(glyphs(">>>", &[(lilex, 3)]), vec![gt; 3], ">>> as one run");
        assert_eq!(
            glyphs(">>>", &[(lilex, 1), (lilex, 1), (lilex, 1)]),
            vec![gt; 3]
        );
        let mut split = glyphs(">>", &[(lilex, 2)]);
        split.push(gt);
        assert_eq!(glyphs(">>>", &[(lilex, 2), (lilex, 1)]), split);
        let mut split = vec![gt];
        split.extend(glyphs(">>", &[(lilex, 2)]));
        assert_eq!(glyphs(">>>", &[(lilex, 1), (lilex, 2)]), split);

        // Distinct font ids that resolve to the same font.
        let zed_mono = fonts.font_id(&font(".ZedMono")).unwrap();
        let mut no_fallbacks = font("Lilex");
        no_fallbacks.fallbacks = Some(FontFallbacks(Arc::new(Vec::new())));
        let no_fallbacks = fonts.font_id(&no_fallbacks).unwrap();
        for other in [zed_mono, no_fallbacks] {
            assert_ne!(lilex, other);
            assert_eq!(
                glyphs(">>>", &[(lilex, 1), (other, 1), (lilex, 1)]),
                vec![gt; 3]
            );
        }

        // Empty runs between two runs of one font.
        let times = fonts.font_id(&font("Times")).unwrap();
        let helvetica = fonts.font_id(&font("Helvetica")).unwrap();
        let system = fonts.font_id(&font(".SystemUIFont")).unwrap();
        let mut split = glyphs("f", &[(times, 1)]);
        split.extend(glyphs("i", &[(times, 1)]));
        assert_ne!(glyphs("fi", &[(times, 2)]), split, "fi as one run");
        assert_eq!(
            glyphs("fi", &[(times, 1), (helvetica, 0), (system, 0), (times, 1)]),
            split
        );

        // Runs of different fonts that both fall back to Geeza Pro for Arabic.
        assert_eq!(glyphs("لا", &[(helvetica, 4)]).len(), 1, "لا as one run");
        assert_eq!(glyphs("لا", &[(helvetica, 2), (times, 2)]).len(), 2);
    }

    #[test]
    fn test_a_faux_italic_is_laid_out_slanted() {
        let fonts = AppleTextSystem::new();
        fonts
            .add_fonts(vec![
                include_bytes!("../../../assets/fonts/lilex/Lilex-Regular.ttf")
                    .as_slice()
                    .into(),
            ])
            .unwrap();
        let upright = fonts.font_id(&font("Lilex")).unwrap();
        let mut oblique = font("Lilex");
        oblique.style = FontStyle::Oblique;
        let oblique = fonts.font_id(&oblique).unwrap();
        assert_ne!(upright, oblique);

        let run = |font_id, text: &str| FontRun {
            font_id,
            len: text.len(),
            letter_spacing: None,
            font_size: None,
        };
        let line = |parts: &[(FontId, &str)]| {
            let text = parts.iter().map(|(_, text)| *text).collect::<String>();
            let runs = parts
                .iter()
                .map(|(font_id, text)| run(*font_id, text))
                .collect::<Vec<_>>();
            fonts.layout_line(&text, px(16.), &runs)
        };
        let ids = |parts: &[(FontId, &str)]| {
            line(parts)
                .runs
                .iter()
                .map(|run| run.font_id)
                .collect::<Vec<_>>()
        };

        assert_eq!(ids(&[(upright, "word")]), [upright]);
        assert_eq!(ids(&[(oblique, "word")]), [oblique]);
        assert_eq!(
            ids(&[(upright, "one "), (oblique, "two"), (upright, " three")]),
            [upright, oblique, upright]
        );
        // Its glyphs stand where the upright face's do.
        assert_eq!(
            line(&[(oblique, "word")]).width,
            line(&[(upright, "word")]).width
        );

        // A face it falls back to is slanted; an emoji is not.
        let fallback = ids(&[(upright, "漢")]);
        let slanted = ids(&[(oblique, "漢")]);
        assert_ne!(fallback, slanted);
        assert!(fonts.0.read().is_slanted(slanted[0]));
        assert_eq!(ids(&[(oblique, "\u{1f600}")]), ids(&[(upright, "\u{1f600}")]));
    }

    #[test]
    fn test_layout_line_bom_char() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();
        let line = "\u{feff}";
        let mut style = FontRun {
            font_id,
            len: line.len(),
            letter_spacing: None,
            font_size: None,
        };

        let layout = fonts.layout_line(line, px(16.), &[style]);
        assert_eq!(layout.len, line.len());
        assert!(layout.runs.is_empty());

        let line = "a\u{feff}b";
        style.len = line.len();
        let layout = fonts.layout_line(line, px(16.), &[style]);
        assert_eq!(layout.len, line.len());
        assert_eq!(layout.runs.len(), 1);
        assert_eq!(layout.runs[0].glyphs.len(), 2);
        assert_eq!(layout.runs[0].glyphs[0].id, GlyphId(68u32)); // a
        // There's no glyph for \u{feff}
        assert_eq!(layout.runs[0].glyphs[1].id, GlyphId(69u32)); // b

        let line = "\u{feff}ab";
        let font_runs = &[
            FontRun {
                len: "\u{feff}".len(),
                font_id,
                letter_spacing: None,
                font_size: None,
            },
            FontRun {
                len: "ab".len(),
                font_id,
                letter_spacing: None,
                font_size: None,
            },
        ];
        let layout = fonts.layout_line(line, px(16.), font_runs);
        assert_eq!(layout.len, line.len());
        assert_eq!(layout.runs.len(), 1);
        assert_eq!(layout.runs[0].glyphs.len(), 2);
        // There's no glyph for \u{feff}
        assert_eq!(layout.runs[0].glyphs[0].id, GlyphId(68u32)); // a
        assert_eq!(layout.runs[0].glyphs[1].id, GlyphId(69u32)); // b
    }

    #[test]
    fn test_layout_line_zwnj_insertion() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();

        let text = "hello world";
        let font_runs = &[
            FontRun {
                font_id,
                len: 5,
                letter_spacing: None,
                font_size: None,
            }, // "hello"
            FontRun {
                font_id,
                len: 6,
                letter_spacing: None,
                font_size: None,
            }, // " world"
        ];

        let layout = fonts.layout_line(text, px(16.), font_runs);
        assert_eq!(layout.len, text.len());

        for run in &layout.runs {
            for glyph in &run.glyphs {
                assert!(
                    glyph.index < text.len(),
                    "Glyph index {} is out of bounds for text length {}",
                    glyph.index,
                    text.len()
                );
            }
        }

        // Test with different font runs - should not insert ZWNJ
        let font_id2 = fonts.font_id(&font("Times")).unwrap_or(font_id);
        let font_runs_different = &[
            FontRun {
                font_id,
                len: 5,
                letter_spacing: None,
                font_size: None,
            }, // "hello"
            // " world"
            FontRun {
                font_id: font_id2,
                len: 6,
                letter_spacing: None,
                font_size: None,
            },
        ];

        let layout2 = fonts.layout_line(text, px(16.), font_runs_different);
        assert_eq!(layout2.len, text.len());

        for run in &layout2.runs {
            for glyph in &run.glyphs {
                assert!(
                    glyph.index < text.len(),
                    "Glyph index {} is out of bounds for text length {}",
                    glyph.index,
                    text.len()
                );
            }
        }
    }

    #[test]
    fn test_layout_line_zwnj_edge_cases() {
        let fonts = AppleTextSystem::new();
        let font_id = fonts.font_id(&font("Helvetica")).unwrap();

        let text = "hello";
        let font_runs = &[FontRun {
            font_id,
            len: 5,
            letter_spacing: None,
            font_size: None,
        }];
        let layout = fonts.layout_line(text, px(16.), font_runs);
        assert_eq!(layout.len, text.len());

        let text = "abc";
        let font_runs = &[
            FontRun {
                font_id,
                len: 1,
                letter_spacing: None,
                font_size: None,
            }, // "a"
            FontRun {
                font_id,
                len: 1,
                letter_spacing: None,
                font_size: None,
            }, // "b"
            FontRun {
                font_id,
                len: 1,
                letter_spacing: None,
                font_size: None,
            }, // "c"
        ];
        let layout = fonts.layout_line(text, px(16.), font_runs);
        assert_eq!(layout.len, text.len());

        for run in &layout.runs {
            for glyph in &run.glyphs {
                assert!(
                    glyph.index < text.len(),
                    "Glyph index {} is out of bounds for text length {}",
                    glyph.index,
                    text.len()
                );
            }
        }

        // Test with empty text
        let text = "";
        let font_runs = &[];
        let layout = fonts.layout_line(text, px(16.), font_runs);
        assert_eq!(layout.len, 0);
        assert!(layout.runs.is_empty());
    }
}
