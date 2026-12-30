//! Backdrop blurs ([`BackdropBlur`]). At each, the renderer ends its pass. This copies the region
//! under the box, grown by twice the radius, out of the target; blurs it by dual Kawase, two passes
//! down to a quarter and one up to a half; and draws the last pass up back into the target, inside
//! the box's corners and clip. The renderer then begins a new pass. The textures, bind groups and
//! uniform slots are kept from frame to frame.

use bytemuck::{Pod, Zeroable};
use gpui::BackdropBlur;

/// `BlurParams` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct Params {
    region: [f32; 4],
    bounds: [f32; 4],
    corner_radii: [f32; 4],
    source_scale: f32,
    destination_scale: f32,
    offset: f32,
    clip: u32,
}

/// Slots per blur: down, down, up, back.
const PASSES: u64 = 4;

pub(crate) struct BackdropBlurs {
    layout: wgpu::BindGroupLayout,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    back: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    /// Bytes per uniform slot: the device's dynamic offset alignment.
    slot: u64,
    slots: u64,
    uniforms: wgpu::Buffer,
    /// Full size, half, quarter, half again; and a bind group reading each.
    textures: Vec<wgpu::Texture>,
    reads: Vec<wgpu::BindGroup>,
    size: (u32, u32),
    /// The next free blur of this frame.
    next: u64,
}

impl BackdropBlurs {
    /// `globals_layout` is of the bind group that `shaders`, which holds `shaders_blur.wgsl` too,
    /// reads the clips from.
    pub(crate) fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        globals_layout: &wgpu::BindGroupLayout,
        shaders: &str,
    ) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("backdrop_blur"),
            source: wgpu::ShaderSource::Wgsl(shaders.into()),
        });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop_blur"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(size_of::<Params>() as u64),
                    },
                    count: None,
                },
                texture(1),
                texture(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop_blur"),
            bind_group_layouts: &[Some(globals_layout), Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_blur"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let down = pipeline("fs_blur_down");
        let up = pipeline("fs_blur_up");
        let back = pipeline("fs_blur_back");
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("backdrop_blur"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let slot = (device.limits().min_uniform_buffer_offset_alignment as u64)
            .max(size_of::<Params>() as u64);
        let slots = 4 * PASSES;
        let uniforms = Self::buffer(device, slot * slots);
        Self {
            layout,
            down,
            up,
            back,
            sampler,
            slot,
            slots,
            uniforms,
            textures: Vec::new(),
            reads: Vec::new(),
            size: (0, 0),
            next: 0,
        }
    }

    fn buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop_blur"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Room for `count` blurs this frame, and textures for a `width` x `height` target.
    pub(crate) fn begin(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        count: usize,
        width: u32,
        height: u32,
    ) {
        self.next = 0;
        let count = count as u64;
        if count * PASSES > self.slots {
            self.slots = (count * PASSES).max(self.slots * 2);
            self.uniforms = Self::buffer(device, self.slot * self.slots);
            self.reads.clear();
        }
        if self.size != (width, height) || self.reads.is_empty() {
            let make = |div: u32| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("backdrop_blur"),
                    size: wgpu::Extent3d {
                        width: width.div_ceil(div).max(1),
                        height: height.div_ceil(div).max(1),
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
            };
            self.textures = vec![make(1), make(2), make(4), make(2)];
            let sharp = self.textures[0].create_view(&wgpu::TextureViewDescriptor::default());
            self.reads = self
                .textures
                .iter()
                .map(|texture| {
                    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("backdrop_blur"),
                        layout: &self.layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                    buffer: &self.uniforms,
                                    offset: 0,
                                    size: wgpu::BufferSize::new(size_of::<Params>() as u64),
                                }),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::TextureView(&sharp),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: wgpu::BindingResource::Sampler(&self.sampler),
                            },
                        ],
                    })
                })
                .collect();
            self.size = (width, height);
        }
    }

    /// Blurs `blur` in the texture of `target_view`, which needs `COPY_SRC`. The caller's pass is
    /// ended before and begun again after.
    pub(crate) fn run(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        globals: &wgpu::BindGroup,
        blur: &BackdropBlur,
    ) {
        let target = target_view.texture();
        let slot = self.next;
        if (slot + 1) * PASSES > self.slots || self.textures.len() != 4 {
            return;
        }
        self.next += 1;
        let (tw, th) = (target.width() as f32, target.height() as f32);
        let b = blur.bounds;
        let (bx, by, bw, bh) = (b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0);
        let m = blur.content_mask.bounds;
        let (mx, my, mw, mh) = (m.origin.x.0, m.origin.y.0, m.size.width.0, m.size.height.0);
        let radius = blur.radius.0;
        // The region: the box grown by twice the radius, within the target.
        let grow = 2.0 * radius;
        let x0 = (bx - grow).floor().max(0.0);
        let y0 = (by - grow).floor().max(0.0);
        let x1 = (bx + bw + grow).ceil().min(tw);
        let y1 = (by + bh + grow).ceil().min(th);
        // Its part that is drawn back: the box within its clip and the target.
        let sx0 = bx.max(mx).floor().max(x0);
        let sy0 = by.max(my).floor().max(y0);
        let sx1 = (bx + bw).min(mx + mw).ceil().min(x1);
        let sy1 = (by + bh).min(my + mh).ceil().min(y1);
        if radius <= 0.0 || x1 <= x0 || y1 <= y0 || sx1 <= sx0 || sy1 <= sy0 {
            return;
        }
        let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
        let r = blur.corner_radii;
        let mut params = Params {
            region: [x0, y0, w as f32, h as f32],
            bounds: [bx, by, bw, bh],
            corner_radii: [
                r.top_left.0,
                r.top_right.0,
                r.bottom_right.0,
                r.bottom_left.0,
            ],
            clip: blur.content_mask.clip.index(),
            // Dual Kawase's offset for this radius: a CSS blur's radius is its sigma.
            offset: (radius / 6.0).max(0.5),
            ..Params::default()
        };
        // down: full to half, half to quarter; up: quarter to half; back: half to the target.
        let divs = [(1.0, 2.0), (2.0, 4.0), (4.0, 2.0), (2.0, 1.0)];
        for (pass, (src, dst)) in divs.into_iter().enumerate() {
            params.source_scale = src;
            params.destination_scale = dst;
            queue.write_buffer(
                &self.uniforms,
                (slot * PASSES + pass as u64) * self.slot,
                bytemuck::bytes_of(&params),
            );
        }
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: x0 as u32,
                    y: y0 as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &self.textures[0],
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let offset = |pass: u64| ((slot * PASSES + pass) * self.slot) as u32;
        let steps = [
            (&self.down, 0usize, 1usize, 0u64, 2u32),
            (&self.down, 1, 2, 1, 4),
            (&self.up, 2, 3, 2, 2),
        ];
        for (pipeline, read, into, pass, div) in steps {
            let view = self.textures[into].create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass_encoder = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("backdrop_blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass_encoder.set_pipeline(pipeline);
            pass_encoder.set_bind_group(0, globals, &[]);
            pass_encoder.set_bind_group(1, &self.reads[read], &[offset(pass)]);
            pass_encoder.set_viewport(
                0.0,
                0.0,
                w.div_ceil(div) as f32,
                h.div_ceil(div) as f32,
                0.0,
                1.0,
            );
            pass_encoder.draw(0..3, 0..1);
        }
        let mut pass_encoder = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("backdrop_blur_back"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        pass_encoder.set_pipeline(&self.back);
        pass_encoder.set_bind_group(0, globals, &[]);
        pass_encoder.set_bind_group(1, &self.reads[3], &[offset(3)]);
        pass_encoder.set_scissor_rect(
            sx0 as u32,
            sy0 as u32,
            (sx1 - sx0) as u32,
            (sy1 - sy0) as u32,
        );
        pass_encoder.draw(0..3, 0..1);
    }
}
