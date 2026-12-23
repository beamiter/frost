//! Direct stream textures for Iced's WGPU renderer. A software or clipped
//! placement keeps using the regular Iced handle (which shares decoder bytes).
use iced::{
    advanced::{
        image::{Handle, Id},
        Renderer as _,
    },
    wgpu,
    widget::shader::{Pipeline, Primitive, Viewport},
    Rectangle,
};
use iced_wgpu::primitive::Renderer as _;

pub(crate) trait VideoRenderer {
    fn draw_video(&mut self, _image: &Handle, _bounds: Rectangle, _clip: Rectangle) -> bool {
        false
    }
}

#[cfg(test)]
impl VideoRenderer for crate::test_renderer::HeadlessRenderer {}

impl VideoRenderer for iced::Renderer {
    fn draw_video(&mut self, image: &Handle, bounds: Rectangle, clip: Rectangle) -> bool {
        // Keep the stock path when the video is partially scrolled away.
        // Custom primitives require a viewport contained in the render target.
        if !matches!(self, iced::Renderer::Primary(_))
            || bounds.x < clip.x
            || bounds.y < clip.y
            || bounds.x + bounds.width > clip.x + clip.width
            || bounds.y + bounds.height > clip.y + clip.height
        {
            return false;
        }
        // Iced batches images and primitives separately. Isolate this draw so
        // it retains its correct position in the terminal's z-ordered list.
        self.with_layer(clip, |renderer| {
            renderer.draw_primitive(bounds, Video(image.clone()));
        });
        true
    }
}

#[derive(Debug)]
struct Video(Handle);

struct Resident {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
    id: Id,
    used: bool,
}

struct VideoPipeline {
    render: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    format: wgpu::TextureFormat,
    // Every resident slot corresponds to one distinct visible frame. Different
    // placements can share a frame. Cloned old snapshots keep their own slot
    // if drawn alongside the live stream.
    slots: Vec<Resident>,
}

impl Pipeline for VideoPipeline {
    fn new(device: &wgpu::Device, _: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("media_texture.wgsl"));
        let render = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("inline video"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let format = if format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        Self {
            render,
            sampler,
            format,
            slots: Vec::new(),
        }
    }

    fn trim(&mut self) {
        self.slots.retain_mut(|slot| std::mem::take(&mut slot.used));
    }
}

impl Primitive for Video {
    type Pipeline = VideoPipeline;

    fn prepare(
        &self,
        pipeline: &mut VideoPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &Rectangle,
        _: &Viewport,
    ) {
        let Handle::Rgba {
            width,
            height,
            pixels,
            id,
        } = &self.0
        else {
            return;
        };
        if let Some(slot) = pipeline.slots.iter_mut().find(|slot| slot.id == *id) {
            slot.used = true;
            return;
        }
        let size = wgpu::Extent3d {
            width: *width,
            height: *height,
            depth_or_array_layers: 1,
        };
        let slot = if let Some(slot) = pipeline
            .slots
            .iter_mut()
            .find(|slot| !slot.used && slot.texture.size() == size)
        {
            slot.used = true;
            slot.id = *id;
            slot
        } else {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("stream RGBA"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: pipeline.format,
                usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("stream frame"),
                layout: &pipeline.render.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(
                            &texture.create_view(&Default::default()),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
                    },
                ],
            });
            pipeline.slots.push(Resident {
                texture,
                binding,
                id: *id,
                used: true,
            });
            pipeline.slots.last_mut().unwrap()
        };
        queue.write_texture(
            slot.texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: None,
            },
            size,
        );
    }

    fn draw(&self, pipeline: &VideoPipeline, pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(slot) = pipeline.slots.iter().find(|slot| slot.id == self.0.id()) {
            pass.set_pipeline(&pipeline.render);
            pass.set_bind_group(0, &slot.binding, &[]);
            pass.draw(0..3, 0..1);
        }
        true
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a WGPU adapter"]
fn video_pipeline_reuses_a_slot_without_aliasing_held_snapshots() {
    use iced::futures::executor::block_on;
    let adapter = block_on(wgpu::Instance::default().request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let mut pipeline = VideoPipeline::new(&device, &queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let viewport = Viewport::with_physical_size(iced::Size::new(640, 360), 1.);
    let present = |pipeline: &mut VideoPipeline, video: &Video| {
        video.prepare(pipeline, &device, &queue, &Rectangle::default(), &viewport);
    };
    let red = Video(Handle::from_rgba(1, 1, vec![255, 0, 0, 255]));
    let blue = Video(Handle::from_rgba(1, 1, vec![0, 0, 255, 255]));
    present(&mut pipeline, &red);
    let texture = pipeline.slots[0].texture.clone();
    present(&mut pipeline, &red);
    assert_eq!(pipeline.slots.len(), 1);
    pipeline.trim();
    present(&mut pipeline, &blue);
    assert_eq!(pipeline.slots[0].texture, texture);
    present(&mut pipeline, &red);
    assert_eq!(pipeline.slots.len(), 2);
    assert_ne!(pipeline.slots[1].texture, texture);
    assert_eq!(pipeline.slots[0].id, blue.0.id());
    assert_eq!(pipeline.slots[1].id, red.0.id());
    pipeline.trim();
    present(&mut pipeline, &red);
    pipeline.trim();
    assert_eq!(pipeline.slots.len(), 1);
    assert_eq!(pipeline.slots[0].id, red.0.id());
    pipeline.trim();
    assert!(pipeline.slots.is_empty());
    queue.submit([]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}
