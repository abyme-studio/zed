//! Backdrop blurs ([`BackdropBlur`]), as the wgpu renderer draws them. The renderer ends its pass at
//! one. This copies the region under the box, grown by twice the radius, out of the target; blurs it
//! by dual Kawase, two passes down to a quarter and one up to a half; and draws the last pass up back
//! into the target, inside the box's corners and clip. The renderer then begins a new pass. The
//! textures are kept from frame to frame.

use crate::metal_renderer::{GlobalInputIndex, InstanceBinding};
use anyhow::{Context as _, Result};
use gpui::{BackdropBlur, Bounds, Corners, ScaledPixels, point, size};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandEncoder, MTLDevice, MTLLibrary,
    MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLScissorRect,
    MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
    MTLViewport,
};
use std::{mem, ptr};

type Pipeline = Retained<ProtocolObject<dyn MTLRenderPipelineState>>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

#[repr(C)]
enum BlurInputIndex {
    Params = 3,
    Source = 4,
    Sharp = 5,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BlurParams {
    /// The region copied out of the target, in device pixels.
    region: Bounds<ScaledPixels>,
    bounds: Bounds<ScaledPixels>,
    corner_radii: Corners<ScaledPixels>,
    /// How many device pixels a texel of the source and of the destination is.
    source_scale: f32,
    destination_scale: f32,
    /// How far apart the samples are, in texels of the source.
    offset: f32,
    clip: u32,
}

struct Textures {
    full: Texture,
    half: Texture,
    quarter: Texture,
    half_again: Texture,
}

impl Textures {
    /// Those in `kept`, or new ones where they were made for a target of another size.
    fn matching<'a>(
        kept: &'a mut Option<Self>,
        device: &ProtocolObject<dyn MTLDevice>,
        target: &ProtocolObject<dyn MTLTexture>,
        format: MTLPixelFormat,
    ) -> Result<&'a Self> {
        let (width, height) = (target.width(), target.height());
        let fits = |kept: &Self| kept.full.width() == width && kept.full.height() == height;
        let textures = match kept.take().filter(fits) {
            Some(textures) => textures,
            None => {
                let make = |divisor: usize| {
                    let descriptor = MTLTextureDescriptor::new();
                    // SAFETY: The size is at most that of an existing render target, and not zero.
                    unsafe {
                        descriptor.setWidth(width.div_ceil(divisor));
                        descriptor.setHeight(height.div_ceil(divisor));
                    }
                    descriptor.setPixelFormat(format);
                    descriptor.setStorageMode(MTLStorageMode::Private);
                    descriptor
                        .setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
                    device
                        .newTextureWithDescriptor(&descriptor)
                        .context("allocating backdrop blur texture")
                };
                Self {
                    full: make(1)?,
                    half: make(2)?,
                    quarter: make(4)?,
                    half_again: make(2)?,
                }
            }
        };
        Ok(kept.insert(textures))
    }
}

pub(crate) struct BackdropBlurs {
    down: Pipeline,
    up: Pipeline,
    back: Pipeline,
    format: MTLPixelFormat,
    /// Made at the first frame with a blur.
    textures: Option<Textures>,
}

impl BackdropBlurs {
    /// For targets of `format`.
    pub(crate) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
        format: MTLPixelFormat,
    ) -> Result<Self> {
        let pipeline = |fragment| build_pipeline_state(device, library, fragment, format);
        Ok(Self {
            down: pipeline("blur_down_fragment")?,
            up: pipeline("blur_up_fragment")?,
            back: pipeline("blur_back_fragment")?,
            format,
            textures: None,
        })
    }

    /// Blurs `blur` in `target`, between passes of `command_buffer`. A target that can only be drawn
    /// to is left sharp.
    pub(crate) fn run(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        target: &ProtocolObject<dyn MTLTexture>,
        clips: &InstanceBinding,
        blur: &BackdropBlur,
    ) -> Result<()> {
        let radius = blur.radius;
        let target_bounds = Bounds::new(
            point(ScaledPixels(0.), ScaledPixels(0.)),
            size(
                ScaledPixels(target.width() as f32),
                ScaledPixels(target.height() as f32),
            ),
        );
        // What the samples reach, and the part of it that is drawn back.
        let region = whole_pixels(blur.bounds.dilate(radius * 2.)).intersect(&target_bounds);
        let drawn =
            whole_pixels(blur.bounds.intersect(&blur.content_mask.bounds)).intersect(&region);
        if radius.0 <= 0. || drawn.is_empty() || target.isFramebufferOnly() {
            return Ok(());
        }
        let (width, height) = (region.size.width.0, region.size.height.0);

        let Textures {
            full,
            half,
            quarter,
            half_again,
        } = Textures::matching(&mut self.textures, device, target, self.format)?;
        let blit = command_buffer
            .blitCommandEncoder()
            .context("creating backdrop blur blit encoder")?;
        // SAFETY: The region is inside the target, which can be read, and `full` is as large.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                target,
                0,
                0,
                MTLOrigin {
                    x: region.origin.x.0 as usize,
                    y: region.origin.y.0 as usize,
                    z: 0,
                },
                MTLSize {
                    width: width as usize,
                    height: height as usize,
                    depth: 1,
                },
                full,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        blit.endEncoding();

        let mut params = BlurParams {
            region,
            bounds: blur.bounds,
            corner_radii: blur.corner_radii,
            source_scale: 1.,
            destination_scale: 1.,
            // Dual Kawase's offset for this radius: a CSS blur's radius is its sigma.
            offset: (radius.0 / 6.).max(0.5),
            clip: blur.content_mask.clip.index(),
        };
        for (pipeline, source, destination, source_scale, destination_scale) in [
            (&self.down, full, half, 1., 2.),
            (&self.down, half, quarter, 2., 4.),
            (&self.up, quarter, half_again, 4., 2.),
        ] {
            params.source_scale = source_scale;
            params.destination_scale = destination_scale;
            let encoder = begin_pass(command_buffer, destination, MTLLoadAction::DontCare)?;
            encoder.setViewport(MTLViewport {
                originX: 0.,
                originY: 0.,
                width: (width / destination_scale).ceil() as f64,
                height: (height / destination_scale).ceil() as f64,
                znear: 0.,
                zfar: 1.,
            });
            draw(&encoder, pipeline, source, full, clips, &params);
        }

        params.source_scale = 2.;
        params.destination_scale = 1.;
        let encoder = begin_pass(command_buffer, target, MTLLoadAction::Load)?;
        encoder.setScissorRect(MTLScissorRect {
            x: drawn.origin.x.0 as usize,
            y: drawn.origin.y.0 as usize,
            width: drawn.size.width.0 as usize,
            height: drawn.size.height.0 as usize,
        });
        draw(&encoder, &self.back, half_again, full, clips, &params);
        Ok(())
    }
}

/// The smallest bounds of whole device pixels around `bounds`.
fn whole_pixels(bounds: Bounds<ScaledPixels>) -> Bounds<ScaledPixels> {
    Bounds::from_corners(
        bounds.origin.map(|value| ScaledPixels(value.0.floor())),
        bounds
            .bottom_right()
            .map(|value| ScaledPixels(value.0.ceil())),
    )
}

fn begin_pass(
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    texture: &ProtocolObject<dyn MTLTexture>,
    load_action: MTLLoadAction,
) -> Result<Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>> {
    let descriptor = MTLRenderPassDescriptor::new();
    // SAFETY: Index zero is within the render pass's color attachment array.
    let color_attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color_attachment.setTexture(Some(texture));
    color_attachment.setLoadAction(load_action);
    color_attachment.setStoreAction(MTLStoreAction::Store);
    command_buffer
        .renderCommandEncoderWithDescriptor(&descriptor)
        .context("creating backdrop blur command encoder")
}

/// Draws the whole viewport and ends the pass.
fn draw(
    encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
    source: &ProtocolObject<dyn MTLTexture>,
    sharp: &ProtocolObject<dyn MTLTexture>,
    clips: &InstanceBinding,
    params: &BlurParams,
) {
    encoder.setRenderPipelineState(pipeline);
    // SAFETY: Metal copies the parameters and retains the buffer and textures, which match the
    // shaders' slots. The draw is one triangle, whose corners the shader makes from their ids.
    unsafe {
        encoder.setFragmentBytes_length_atIndex(
            ptr::NonNull::from(params).cast(),
            mem::size_of_val(params),
            BlurInputIndex::Params as usize,
        );
        encoder.setFragmentBuffer_offset_atIndex(
            Some(&clips.buffer),
            clips.offset,
            GlobalInputIndex::Clips as usize,
        );
        encoder.setFragmentTexture_atIndex(Some(source), BlurInputIndex::Source as usize);
        encoder.setFragmentTexture_atIndex(Some(sharp), BlurInputIndex::Sharp as usize);
        encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
    }
    encoder.endEncoding();
}

/// Unlike the primitives' pipelines, these blend nothing and have no depth.
fn build_pipeline_state(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    fragment_fn_name: &str,
    format: MTLPixelFormat,
) -> Result<Pipeline> {
    let function = |name: &str| {
        library
            .newFunctionWithName(&NSString::from_str(name))
            .with_context(|| format!("locating function {name}"))
    };
    let descriptor = MTLRenderPipelineDescriptor::new();
    descriptor.setLabel(Some(&NSString::from_str(fragment_fn_name)));
    let vertex_fn = function("blur_vertex")?;
    let fragment_fn = function(fragment_fn_name)?;
    descriptor.setVertexFunction(Some(&vertex_fn));
    descriptor.setFragmentFunction(Some(&fragment_fn));
    // SAFETY: Index zero is within the pipeline's color attachment array.
    let color_attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
    color_attachment.setPixelFormat(format);
    device
        .newRenderPipelineStateWithDescriptor_error(&descriptor)
        .with_context(|| format!("creating {fragment_fn_name} render pipeline"))
}
