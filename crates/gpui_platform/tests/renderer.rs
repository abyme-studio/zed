//! Rendering behavior that every platform's renderer must share.
//!
//! These tests draw scenes with [`gpui_platform::current_headless_renderer`]: Metal on macOS,
//! Direct3D 11 on Windows and wgpu on Linux, and read back the pixels.

use std::borrow::Cow;

use anyhow::{Context as _, Result};
use gpui::{
    AtlasKey, AtlasTile, Background, BgraImage, BorderStyle, Bounds, Clip, ColorSpace, ContentMask,
    Corners, DevicePixels, Edges, Hsla, ImageId, MonochromeSprite, PatternLines, PlatformAtlas,
    PlatformHeadlessRenderer, Point, PolychromeSprite, Quad, RenderImageParams, RenderSvgParams,
    ScaledPixels, Scene, SharedString, Size, TransformationMatrix, linear_color_stop,
    linear_gradient, pattern_dots, pattern_lines, radial_gradient,
};

/// Channels may differ by this much from the expected value, so the assertions hold across
/// drivers and gradient dithering without pinning exact rasterizer output.
const TOLERANCE: u8 = 3;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];

fn headless_renderer() -> Result<Box<dyn PlatformHeadlessRenderer>> {
    gpui_platform::current_headless_renderer()?.context("this platform has no headless renderer")
}

fn render_gradient(
    renderer: &mut dyn PlatformHeadlessRenderer,
    width: i32,
    height: i32,
    background: Background,
) -> Result<BgraImage> {
    let mut quad = solid_quad(0., 0., width as f32, height as f32, gpui::black());
    quad.background = background;
    let mut scene = Scene::default();
    scene.insert_primitive(quad);
    scene.finish();
    renderer.render_scene_to_image(&scene, device_size(width, height))
}

/// Draws a horizontal gradient from `from` to `to` and returns the pixel halfway along it.
fn gradient_midpoint(
    renderer: &mut dyn PlatformHeadlessRenderer,
    from: Hsla,
    to: Hsla,
    color_space: ColorSpace,
) -> Result<[u8; 4]> {
    // An odd width puts the middle pixel's center exactly halfway along the gradient.
    let (width, height) = (65, 4);
    let background = linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.))
        .color_space(color_space);
    let image = render_gradient(renderer, width, height, background)?;
    Ok(rgba_pixel(&image, width as usize / 2, height as usize / 2))
}

#[track_caller]
fn assert_color(actual: [u8; 4], expected: [u8; 4]) {
    assert!(
        colors_match(actual, expected),
        "pixel was {actual:?}, expected {expected:?}"
    );
}

fn colors_match(actual: [u8; 4], expected: [u8; 4]) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(actual, expected)| actual.abs_diff(expected) <= TOLERANCE)
}

#[test]
fn gradients_interpolate_in_their_color_space() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let renderer = renderer.as_mut();

    // Halfway between red and blue, as CSS `color-mix()` gives it in each space.
    let (red, blue) = (gpui::red(), gpui::blue());
    let midpoint = gradient_midpoint(renderer, red, blue, ColorSpace::Srgb)?;
    assert_color(midpoint, [128, 0, 128, 255]);
    let midpoint = gradient_midpoint(renderer, red, blue, ColorSpace::Oklab)?;
    assert_color(midpoint, [140, 83, 162, 255]);

    // Red and blue have only 0 and 1 channels, which every transfer function leaves alone.
    // Mid-tone stops check that the stops are read in the right space: mixing them as linear
    // values gives 118 in sRGB and 117 in Oklab.
    let dark: Hsla = gpui::rgb(0x404040).into();
    let light: Hsla = gpui::rgb(0xc0c0c0).into();
    let midpoint = gradient_midpoint(renderer, dark, light, ColorSpace::Srgb)?;
    assert_color(midpoint, [128, 128, 128, 255]);
    let midpoint = gradient_midpoint(renderer, dark, light, ColorSpace::Oklab)?;
    assert_color(midpoint, [125, 125, 125, 255]);
    Ok(())
}

#[test]
fn gradient_angle_is_independent_of_aspect_ratio() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let background = linear_gradient(
        45.,
        linear_color_stop(gpui::red(), 0.),
        linear_color_stop(gpui::blue(), 1.),
    );
    for (width, height, dx, dy) in [(81, 23, 21, 5), (23, 81, 5, 21)] {
        let image = render_gradient(renderer.as_mut(), width, height, background)?;
        let (x, y) = (width as usize / 2, height as usize / 2);
        assert_pixel(&image, x + 5, y + 5, [128, 0, 128, 255]);
        assert_pixel(&image, x + dx, y - dy, [64, 0, 191, 255]);
        assert_pixel(&image, 0, height as usize - 1, [253, 0, 2, 255]);
        assert_pixel(&image, width as usize - 1, 0, [2, 0, 253, 255]);
    }
    Ok(())
}

#[test]
fn gradient_interpolates_between_stop_positions() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let background = linear_gradient(
        90.,
        linear_color_stop(gpui::red(), 0.125),
        linear_color_stop(gpui::blue(), 0.625),
    );
    let image = render_gradient(renderer.as_mut(), 68, 5, background)?;
    assert_pixel(&image, 0, 2, RED);
    assert_pixel(&image, 8, 2, RED);
    assert_pixel(&image, 25, 2, [128, 0, 128, 255]);
    assert_pixel(&image, 42, 2, BLUE);
    assert_pixel(&image, 67, 2, BLUE);
    Ok(())
}

#[test]
fn gradient_preserves_hard_stop_order() -> Result<()> {
    let mut renderer = headless_renderer()?;
    for to in [0.625, 0.25] {
        let background = linear_gradient(
            90.,
            linear_color_stop(gpui::red(), 0.625),
            linear_color_stop(gpui::blue(), to),
        );
        let image = render_gradient(renderer.as_mut(), 68, 5, background)?;
        assert_pixel(&image, 41, 2, RED);
        assert_pixel(&image, 42, 2, BLUE);
        assert_pixel(&image, 43, 2, BLUE);
    }
    Ok(())
}

#[test]
fn patterns_tile_from_the_corner() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let red = gpui::red();
    for (lines, on_vertical_line, on_horizontal_line) in [
        (PatternLines::Grid, RED, RED),
        (PatternLines::Horizontal, BLACK, RED),
        (PatternLines::Vertical, RED, BLACK),
    ] {
        let background = pattern_lines(red, 10., 2., lines);
        let image = render_gradient(renderer.as_mut(), 30, 30, background)?;
        assert_pixel(&image, 10, 15, on_vertical_line);
        assert_pixel(&image, 15, 10, on_horizontal_line);
        assert_pixel(&image, 15, 15, BLACK);
    }
    let image = render_gradient(renderer.as_mut(), 30, 30, pattern_dots(red, 10., 3.))?;
    assert_pixel(&image, 15, 15, RED);
    assert_pixel(&image, 5, 25, RED);
    assert_pixel(&image, 10, 10, BLACK);
    assert_pixel(&image, 10, 15, BLACK);
    Ok(())
}

#[test]
fn a_radial_gradient_runs_from_its_center_to_its_radii() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let stops = (
        linear_color_stop(gpui::red(), 0.),
        linear_color_stop(gpui::blue(), 1.),
    );
    let gradient = |ring| radial_gradient((20.5, 10.5), (20., 10.), stops.0, stops.1, ring);
    let image = render_gradient(renderer.as_mut(), 60, 30, gradient(0.))?;
    assert_pixel(&image, 20, 10, RED);
    assert_pixel(&image, 30, 10, [128, 0, 128, 255]);
    assert_pixel(&image, 20, 15, [128, 0, 128, 255]);
    assert_pixel(&image, 50, 10, BLUE);

    let image = render_gradient(renderer.as_mut(), 60, 30, gradient(2.))?;
    assert_pixel(&image, 20, 10, BLACK);
    assert_pixel(&image, 59, 10, BLUE);
    assert_pixel(&image, 55, 10, BLACK);
    Ok(())
}

#[test]
fn a_dotted_border_is_round_dots() -> Result<()> {
    let mut renderer = headless_renderer()?;
    // Dots 10 wide with gaps of 10 between them: they start at 0, 20, 40 and so on.
    let mut quad = solid_quad(0., 0., 110., 110., gpui::black());
    quad.border_style = BorderStyle::Dotted;
    quad.border_color = gpui::red();
    quad.border_widths = Edges::all(ScaledPixels(10.));
    let mut scene = Scene::default();
    scene.insert_primitive(quad);
    scene.finish();
    let image = renderer.render_scene_to_image(&scene, device_size(110, 110))?;
    for x in [5, 25, 45, 105] {
        assert_pixel(&image, x, 5, RED);
        assert_pixel(&image, 5, x, RED);
    }
    assert_pixel(&image, 15, 5, BLACK);
    // The corners of a dot's square are left out.
    assert_pixel(&image, 20, 0, BLACK);
    assert_pixel(&image, 55, 55, BLACK);
    Ok(())
}

#[test]
fn quads_draw_with_distinct_colors() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(0., 0., 32., 32., gpui::red()));
    scene.insert_primitive(solid_quad(32., 0., 32., 32., gpui::blue()));
    scene.finish();

    let image = renderer.render_scene_to_image(&scene, device_size(64, 32))?;
    assert_eq!(image.size(), device_size(64, 32));
    assert_pixel(&image, 8, 16, RED);
    assert_pixel(&image, 24, 16, RED);
    assert_pixel(&image, 40, 16, BLUE);
    assert_pixel(&image, 56, 16, BLUE);
    Ok(())
}

#[test]
fn images_have_each_requested_size() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(2., 2., 4., 3., gpui::red()));
    scene.finish();

    // 13 px rows are 52 bytes, so readback must strip any row padding the GPU adds.
    let image = renderer.render_scene_to_image(&scene, device_size(13, 7))?;
    assert_eq!(image.size(), device_size(13, 7));
    assert_pixel(&image, 0, 0, BLACK);
    assert_pixel(&image, 3, 3, RED);
    assert_pixel(&image, 12, 6, BLACK);

    let image = renderer.render_scene_to_image(&scene, device_size(17, 9))?;
    assert_eq!(image.size(), device_size(17, 9));
    assert_pixel(&image, 3, 3, RED);
    assert_pixel(&image, 16, 8, BLACK);

    let image = renderer.render_scene_to_image(&Scene::default(), device_size(13, 7))?;
    assert_eq!(image.size(), device_size(13, 7));
    assert!(image.pixels().iter().all(|pixel| *pixel == BLACK));
    Ok(())
}

#[test]
fn invalid_sizes_are_rejected() -> Result<()> {
    let mut renderer = headless_renderer()?;
    // Larger than any GPU's texture size limit.
    let too_large = 1 << 16;

    for size in [
        device_size(0, 8),
        device_size(8, 0),
        device_size(-1, 8),
        device_size(too_large, 8),
    ] {
        assert!(
            renderer.render_scene(&Scene::default(), size).is_err(),
            "render_scene should reject {size:?}"
        );
        assert!(
            renderer
                .render_scene_to_image(&Scene::default(), size)
                .is_err(),
            "render_scene_to_image should reject {size:?}"
        );
    }

    let image = renderer.render_scene_to_image(&Scene::default(), device_size(4, 4))?;
    assert_eq!(
        image.size(),
        device_size(4, 4),
        "a rejected size leaves the renderer usable"
    );
    Ok(())
}

/// An image drawn bigger than it is shows only its own pixels, up to its edges, where
/// filtering could otherwise blend in the image next to it in the atlas.
#[test]
fn images_sample_only_inside_their_tile() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let red = insert_image(&*atlas, 1, device_size(2, 2), &bgra(RED).repeat(4))?;
    let blue = insert_image(&*atlas, 2, device_size(2, 2), &bgra(BLUE).repeat(4))?;
    assert_eq!(red.texture_id, blue.texture_id);

    let image = renderer.render_scene_to_image(&sprite_scene(red, 64.), device_size(64, 64))?;
    for along in [0, 32, 63] {
        for (x, y) in [(along, 0), (along, 63), (0, along), (63, along)] {
            assert_pixel(&image, x, y, RED);
        }
    }
    Ok(())
}

#[test]
fn svg_dimensions_follow_the_atlas_tile() -> Result<()> {
    let renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let key = RenderSvgParams {
        path: "fractional".into(),
        size: device_size(20, 20),
    };
    for intrinsic_size in [Size::new(3., 1.), Size::new(3.1, 1.)] {
        let entry = atlas
            .get_or_insert_svg_with(key.clone(), &mut || {
                Ok(Some(gpui::SvgAlphaMask {
                    intrinsic_size,
                    size: device_size(20, 6),
                    bytes: vec![255; 120],
                }))
            })?
            .context("missing SVG tile")?;
        assert_eq!(entry.svg_size, Some(intrinsic_size));
        let hit = atlas
            .get_or_insert_svg_with(key.clone(), &mut || anyhow::bail!("unexpected rebuild"))?
            .context("missing cached SVG tile")?;
        assert_eq!(hit.tile, entry.tile);
        assert_eq!(hit.svg_size, Some(intrinsic_size));
        atlas.remove(&AtlasKey::Svg(key.clone()));
    }
    Ok(())
}

/// A monochrome sprite, such as an SVG icon, drawn bigger than its tile shows only its own
/// coverage up to its edges, where filtering could otherwise blend in the coverage of the
/// sprite next to it in the atlas.
#[test]
fn monochrome_sprites_sample_only_inside_their_tile() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let blank = insert_svg(&*atlas, "blank", device_size(2, 2), &[0; 4])?;
    let solid = insert_svg(&*atlas, "solid", device_size(2, 2), &[255; 4])?;
    assert_eq!(blank.texture_id, solid.texture_id);

    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(0., 0., 128., 64., gpui::black()));
    for (tile, x) in [(blank, 0.), (solid, 64.)] {
        let bounds = Bounds {
            origin: Point::new(ScaledPixels(x), ScaledPixels(0.)),
            size: Size::new(ScaledPixels(64.), ScaledPixels(64.)),
        };
        scene.insert_primitive(MonochromeSprite {
            order: 1,
            animation: Default::default(),
            tile,
            bounds,
            content_mask: ContentMask {
                bounds,
                ..Default::default()
            },
            color: gpui::red(),
            transformation: TransformationMatrix::unit(),
        });
    }
    scene.finish();

    let image = renderer.render_scene_to_image(&scene, device_size(128, 64))?;
    for along in [0, 32, 63] {
        for (x, y) in [(along, 0), (along, 63), (0, along), (63, along)] {
            assert_pixel(&image, x, y, BLACK);
            assert_pixel(&image, x + 64, y, RED);
        }
    }
    Ok(())
}

/// Image bytes are BGRA rows from the top, and the drawn image keeps that orientation and
/// channel order.
#[test]
fn images_draw_their_pixels_in_place() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let bytes = [RED, GREEN, BLUE, WHITE].map(bgra).concat();
    let tile = insert_image(&*atlas, 1, device_size(2, 2), &bytes)?;

    let image = renderer.render_scene_to_image(&sprite_scene(tile, 64.), device_size(64, 64))?;
    assert_pixel(&image, 4, 4, RED);
    assert_pixel(&image, 59, 4, GREEN);
    assert_pixel(&image, 4, 59, BLUE);
    assert_pixel(&image, 59, 59, WHITE);
    Ok(())
}

#[test]
fn removing_a_tile_frees_its_space_for_reuse() -> Result<()> {
    let renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let small = device_size(64, 64);
    let medium = device_size(500, 500);

    let keeper = insert_blank_image(&*atlas, 1, small)?;
    let removed = insert_blank_image(&*atlas, 2, medium)?;
    let kept = insert_blank_image(&*atlas, 3, medium)?;
    assert_eq!(removed.texture_id, keeper.texture_id);
    assert_eq!(kept.texture_id, keeper.texture_id);

    atlas.remove(&image_key(2));
    let replacement = insert_blank_image(&*atlas, 4, medium)?;
    assert_eq!(replacement.texture_id, keeper.texture_id);
    Ok(())
}

#[test]
fn removing_a_missing_tile_does_nothing() -> Result<()> {
    let renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    atlas.remove(&image_key(1));

    let tile = insert_blank_image(&*atlas, 1, device_size(4, 4))?;
    atlas.remove(&image_key(2));
    assert_eq!(insert_blank_image(&*atlas, 1, device_size(4, 4))?, tile);
    Ok(())
}

#[test]
fn tiles_too_wide_for_a_shared_texture_get_their_own() -> Result<()> {
    let renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let wide_size = device_size(1400, 300);

    let wide = insert_blank_image(&*atlas, 1, wide_size)?;
    let small = insert_blank_image(&*atlas, 2, device_size(32, 32))?;
    assert_ne!(wide.texture_id, small.texture_id);
    assert_eq!(wide.bounds.size, wide_size);
    Ok(())
}

/// Removing many tiny tiles and adding another never hands out the place of a tile that is
/// still in the atlas.
#[test]
fn tiny_tile_churn_does_not_overlap_a_live_tile() -> Result<()> {
    let renderer = headless_renderer()?;
    let atlas = renderer.sprite_atlas();
    let total = 65_535;

    let tiny = device_size(1, 1);
    let mut keeper = None;
    for id in 1..=total {
        keeper = Some(insert_image(&*atlas, id, tiny, &bgra(BLACK))?);
    }
    let keeper = keeper.context("no tiles were added")?;
    for id in 1..total {
        atlas.remove(&image_key(id));
    }
    let replacement = insert_image(&*atlas, total + 1, tiny, &bgra(RED))?;
    assert_ne!(
        (replacement.texture_id, replacement.bounds.origin),
        (keeper.texture_id, keeper.bounds.origin)
    );

    let mono_size = device_size(1, 8);
    let mono_bytes = [255; 8];
    let svg_key = |name: String| {
        AtlasKey::Svg(RenderSvgParams {
            path: SharedString::from(name),
            size: mono_size,
        })
    };
    let insert_svg = |name: String| -> Result<AtlasTile> {
        atlas
            .get_or_insert_with(svg_key(name), &mut || {
                Ok(Some((mono_size, Cow::Borrowed(&mono_bytes))))
            })?
            .context("the glyph wasn't added to the atlas")
    };
    let mut keeper = None;
    for index in 0..total {
        keeper = Some(insert_svg(format!("g{index}"))?);
    }
    let keeper = keeper.context("no glyphs were added")?;
    for index in 0..total - 1 {
        atlas.remove(&svg_key(format!("g{index}")));
    }
    let replacement = insert_svg("replacement".to_string())?;
    assert_ne!(
        (replacement.texture_id, replacement.bounds.origin),
        (keeper.texture_id, keeper.bounds.origin)
    );
    Ok(())
}

/// A quad is cut to the round corners and faded by the clip its mask names, and by the one around it.
#[test]
fn a_clip_cuts_to_round_corners_and_fades() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let mut scene = Scene::default();
    scene.insert_primitive(solid_quad(0., 0., 64., 64., gpui::black()));

    let place = || Clip::new(TransformationMatrix::unit()).expect("the unit matrix has an inverse");
    let at = |x| Point::new(ScaledPixels(x), ScaledPixels(0.));
    let round = scene.insert_clip(place().to_bounds(
        Bounds::new(at(0.), Size::new(ScaledPixels(64.), ScaledPixels(64.))),
        Corners::all(ScaledPixels(16.)),
    ));
    let faded = scene.insert_clip(place().fading(at(32.), at(64.)).inside(round));
    let mut quad = solid_quad(0., 0., 64., 64., gpui::red());
    quad.content_mask.clip = faded;
    scene.insert_primitive(quad);
    scene.finish();

    let image = renderer.render_scene_to_image(&scene, device_size(64, 64))?;
    assert_pixel(&image, 2, 2, BLACK);
    assert_pixel(&image, 61, 61, BLACK);
    assert_pixel(&image, 6, 6, RED);
    assert_pixel(&image, 0, 32, RED);
    assert_pixel(&image, 31, 32, RED);
    // The center of the pixel at 48 is 16.5 of the fade's 32 along it.
    assert_pixel(&image, 48, 32, [123, 0, 0, 255]);
    assert_pixel(&image, 63, 32, [4, 0, 0, 255]);
    Ok(())
}

/// Under a clip that turns and scales, every kind of primitive is drawn where it places it, and cut
/// by the rectangle around it.
#[test]
fn a_clip_turns_what_is_drawn_under_it() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let tile = insert_image(&*renderer.sprite_atlas(), 1, device_size(1, 1), &bgra(RED))?;
    let mask_tile = insert_svg(&*renderer.sprite_atlas(), "red", device_size(1, 1), &[255])?;
    let at = |x, y| Point::new(ScaledPixels(x), ScaledPixels(y));
    let square =
        |x, y, side: f32| Bounds::new(at(x, y), Size::new(ScaledPixels(side), ScaledPixels(side)));
    // A square of 10 at 27, twice as large and turned by 45 degrees about (32, 32): a diamond that
    // reaches 14.1 from there, of which only what is left of 40 is to be seen.
    let bounds = square(27., 27., 10.);
    let red = gpui::red();
    let mut path = gpui::PathBuilder::fill();
    path.add_polygon(
        &[(27., 27.), (37., 27.), (37., 37.), (27., 37.)]
            .map(|(x, y)| Point::new(gpui::px(x), gpui::px(y))),
        true,
    );
    let path = path.build()?;
    let quad = solid_quad(27., 27., 10., 10., red);
    let primitives: [(&str, gpui::Primitive); 7] = [
        ("quad", quad.into()),
        (
            "bordered quad",
            Quad {
                border_widths: Edges::all(ScaledPixels(5.)),
                ..quad
            }
            .into(),
        ),
        (
            "shadow",
            gpui::Shadow {
                bounds,
                shape_bounds: bounds,
                content_mask: quad.content_mask,
                color: red,
                order: 0,
                blur_radius: ScaledPixels(0.),
                corner_radii: Corners::default(),
                shape_corner_radii: Corners::default(),
                inset: false.into(),
                pad: 0,
            }
            .into(),
        ),
        (
            "path",
            gpui::PaintedPath::new(
                path,
                1.,
                ContentMask {
                    bounds: Bounds::new(Point::default(), Size::new(gpui::px(64.), gpui::px(64.))),
                    ..Default::default()
                },
                red.into(),
            )
            .into(),
        ),
        (
            "underline",
            gpui::Underline {
                bounds,
                content_mask: quad.content_mask,
                color: red,
                thickness: ScaledPixels(10.),
                order: 0,
                wave_thickness: ScaledPixels(0.),
                wavy: false.into(),
            }
            .into(),
        ),
        (
            "monochrome sprite",
            MonochromeSprite {
                order: 0,
                animation: Default::default(),
                tile: mask_tile,
                bounds,
                content_mask: quad.content_mask,
                color: red,
                transformation: TransformationMatrix::unit(),
            }
            .into(),
        ),
        (
            "polychrome sprite",
            PolychromeSprite {
                order: 0,
                brightness: 1.,
                tile,
                grayscale: 0.,
                opacity: 1.,
                bounds,
                content_mask: quad.content_mask,
                corner_radii: Corners::default(),
            }
            .into(),
        ),
    ];
    for (name, mut primitive) in primitives {
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0., 0., 64., 64., gpui::black()));
        let place = Clip::new(TransformationMatrix::unit()).context("no inverse")?;
        let around = scene.insert_clip(place.to_bounds(square(-24., 0., 64.), Corners::default()));
        let turn = TransformationMatrix::unit()
            .translate(at(32., 32.))
            .rotate(gpui::radians(std::f32::consts::FRAC_PI_4))
            .scale(Size::new(2., 2.))
            .translate(at(-32., -32.));
        let turned = scene.insert_clip(Clip::new(turn).context("no inverse")?.inside(around));
        primitive.content_mask_mut().clip = turned;
        scene.insert_primitive(primitive);
        scene.finish();
        let image = renderer.render_scene_to_image(&scene, device_size(64, 64))?;
        for (x, y, color) in [
            (32, 32, RED),
            (32, 20, RED),
            (20, 32, RED),
            (38, 32, RED),
            (42, 32, BLACK),
            (23, 23, BLACK),
            (32, 15, BLACK),
        ] {
            let actual = rgba_pixel(&image, x, y);
            assert!(
                colors_match(actual, color),
                "{name} at ({x}, {y}) was {actual:?}"
            );
        }
    }
    Ok(())
}

/// An image is grayed and dimmed by the color filter it is drawn under.
#[test]
fn an_image_is_grayed_and_dimmed() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let tile = insert_image(&*renderer.sprite_atlas(), 1, device_size(1, 1), &bgra(RED))?;
    let quad = solid_quad(0., 0., 16., 16., gpui::black());
    for (grayscale, brightness, color) in [
        (0., 1., RED),
        (1., 1., [54, 54, 54, 255]),
        (0.5, 1., [155, 27, 27, 255]),
        (1., 2., [108, 108, 108, 255]),
        (0., 0.5, [128, 0, 0, 255]),
    ] {
        let mut scene = Scene::default();
        scene.insert_primitive(PolychromeSprite {
            order: 0,
            brightness,
            tile,
            grayscale,
            opacity: 1.,
            bounds: quad.bounds,
            content_mask: quad.content_mask,
            corner_radii: Corners::default(),
        });
        scene.finish();
        let image = renderer.render_scene_to_image(&scene, device_size(16, 16))?;
        let actual = rgba_pixel(&image, 8, 8);
        assert!(
            colors_match(actual, color),
            "{grayscale} {brightness} was {actual:?}"
        );
    }
    Ok(())
}

/// A blur softens what was drawn before it, inside its box, corners and clip, and nothing else.
#[test]
fn a_backdrop_blur_softens_only_what_is_under_it() -> Result<()> {
    let mut renderer = headless_renderer()?;
    let mut scene = Scene::default();
    // White on the left half, black on the right, and the box over their edge. Its right quarter
    // is cut off by a clip.
    scene.insert_primitive(solid_quad(0., 0., 32., 64., gpui::white()));
    let around = Clip::new(TransformationMatrix::unit()).context("no inverse")?;
    let cut = solid_quad(0., 0., 40., 64., gpui::white()).bounds;
    let clip = scene.insert_clip(around.to_bounds(cut, Corners::default()));
    let quad = solid_quad(16., 16., 32., 32., gpui::red());
    let blur = gpui::BackdropBlur {
        order: 0,
        radius: ScaledPixels(8.),
        bounds: quad.bounds,
        content_mask: ContentMask {
            bounds: solid_quad(0., 0., 64., 64., gpui::white()).bounds,
            clip,
            ..Default::default()
        },
        corner_radii: Corners::all(ScaledPixels(8.)),
    };
    // In one layer with the blur, below and above it.
    scene.push_layer();
    scene.insert_primitive(solid_quad(33., 30., 2., 4., gpui::white()));
    scene.insert_primitive(blur);
    scene.insert_primitive(solid_quad(20., 40., 4., 4., gpui::red()));
    scene.pop_layer();
    scene.finish();
    let image = renderer.render_scene_to_image(&scene, device_size(64, 64))?;
    let red = |x, y| rgba_pixel(&image, x, y)[0];
    assert!(
        (40..230).contains(&red(30, 24)),
        "soft inside: {}",
        red(30, 24)
    );
    assert!(
        (20..200).contains(&red(34, 24)),
        "soft inside: {}",
        red(34, 24)
    );
    assert!(
        red(34, 32) < 230,
        "what is below in the layer is blurred: {}",
        red(34, 32)
    );
    assert_eq!((red(31, 8), red(32, 8)), (255, 0), "sharp outside the box");
    assert_eq!(
        (red(44, 32), red(17, 17)),
        (0, 255),
        "sharp outside its clip and corners"
    );
    let above = [(20, 40), (23, 43)].map(|(x, y)| rgba_pixel(&image, x, y));
    assert_eq!(above, [RED, RED], "what is above is not blurred");
    Ok(())
}

fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
    Size {
        width: DevicePixels(width),
        height: DevicePixels(height),
    }
}

fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
    let bounds = Bounds {
        origin: Point {
            x: x.into(),
            y: y.into(),
        },
        size: Size {
            width: width.into(),
            height: height.into(),
        },
    };
    Quad {
        order: 0,
        border_style: BorderStyle::Solid,
        bounds,
        content_mask: ContentMask {
            bounds,
            ..Default::default()
        },
        background: color.into(),
        border_color: color,
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
    }
}

/// A scene drawing `tile` as a square `side` pixels wide at the origin.
fn sprite_scene(tile: AtlasTile, side: f32) -> Scene {
    let bounds = Bounds {
        origin: Point::default(),
        size: Size {
            width: ScaledPixels(side),
            height: ScaledPixels(side),
        },
    };
    let mut scene = Scene::default();
    scene.insert_primitive(PolychromeSprite {
        order: 0,
        brightness: 1.,
        tile,
        grayscale: 0.,
        opacity: 1.0,
        bounds,
        content_mask: ContentMask {
            bounds,
            ..Default::default()
        },
        corner_radii: Corners::default(),
    });
    scene.finish();
    scene
}

/// The bytes the atlas takes for an RGBA pixel.
fn bgra([red, green, blue, alpha]: [u8; 4]) -> [u8; 4] {
    [blue, green, red, alpha]
}

fn image_key(id: usize) -> AtlasKey {
    AtlasKey::Image(RenderImageParams {
        image_id: ImageId(id),
        frame_index: 0,
    })
}

fn insert_image(
    atlas: &dyn PlatformAtlas,
    id: usize,
    size: Size<DevicePixels>,
    bytes: &[u8],
) -> Result<AtlasTile> {
    atlas
        .get_or_insert_with(image_key(id), &mut || {
            Ok(Some((size, Cow::Borrowed(bytes))))
        })?
        .context("the image wasn't added to the atlas")
}

/// Adds a monochrome tile of one coverage byte per pixel, as an SVG icon would be.
fn insert_svg(
    atlas: &dyn PlatformAtlas,
    path: &'static str,
    size: Size<DevicePixels>,
    coverage: &[u8],
) -> Result<AtlasTile> {
    let key = AtlasKey::Svg(RenderSvgParams {
        path: SharedString::from(path),
        size,
    });
    atlas
        .get_or_insert_with(key, &mut || Ok(Some((size, Cow::Borrowed(coverage)))))?
        .context("the SVG wasn't added to the atlas")
}

fn insert_blank_image(
    atlas: &dyn PlatformAtlas,
    id: usize,
    size: Size<DevicePixels>,
) -> Result<AtlasTile> {
    let bytes = vec![0; size.width.0 as usize * size.height.0 as usize * 4];
    insert_image(atlas, id, size, &bytes)
}

fn rgba_pixel(image: &gpui::BgraImage, x: usize, y: usize) -> [u8; 4] {
    let [blue, green, red, alpha] = image.pixels()[y * usize::from(image.size().width) + x];
    [red, green, blue, alpha]
}

#[track_caller]
fn assert_pixel(image: &gpui::BgraImage, x: usize, y: usize, expected: [u8; 4]) {
    let actual = rgba_pixel(image, x, y);
    assert!(
        colors_match(actual, expected),
        "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
    );
}
