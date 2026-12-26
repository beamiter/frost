//! Direct stream textures for Iced's WGPU renderer. Scrolling changes the UV
//! rectangle, not the frame uploaded to the GPU. Software uses the Iced handle.
use crate::kitty_graphics::StreamPreroll;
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
use std::sync::Arc;

pub(crate) trait VideoRenderer {
    fn draw_video(
        &mut self,
        _image: &Handle,
        _bounds: Rectangle,
        _clip: Rectangle,
        _stream: &Arc<StreamPreroll>,
    ) -> bool {
        false
    }
}

#[cfg(test)]
impl VideoRenderer for crate::test_renderer::HeadlessRenderer {}

impl VideoRenderer for iced::Renderer {
    fn draw_video(
        &mut self,
        image: &Handle,
        bounds: Rectangle,
        clip: Rectangle,
        stream: &Arc<StreamPreroll>,
    ) -> bool {
        if !matches!(self, iced::Renderer::Primary(_)) || !matches!(image, Handle::Rgba { .. }) {
            return false;
        }
        let Some((visible, uv)) = placement(bounds, clip) else {
            // Fully clipped placements need neither an atlas entry nor a primitive.
            return true;
        };
        // Iced batches images and primitives separately. Isolate this draw so
        // it retains its correct position in the terminal's z-ordered list.
        self.with_layer(clip, |renderer| {
            renderer.draw_primitive(visible, Video(image.clone(), uv, Arc::clone(stream)));
        });
        true
    }
}

// The viewport must stay inside Iced's render target. Keep UVs in the source
// placement's coordinate system, even with fractional DPI and negative origins.
type Uv = [u32; 4];

fn placement(bounds: Rectangle, clip: Rectangle) -> Option<(Rectangle, Uv)> {
    let visible = bounds.intersection(&clip)?;
    let uv = [
        (visible.x - bounds.x) / bounds.width,
        (visible.y - bounds.y) / bounds.height,
        visible.width / bounds.width,
        visible.height / bounds.height,
    ];
    uv.iter()
        .all(|v| v.is_finite())
        .then(|| (visible, uv.map(f32::to_bits)))
}

#[derive(Debug)]
struct Video(Handle, Uv, Arc<StreamPreroll>);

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
    // One UV buffer per distinct crop in the current submission. A scrolled
    // video can rewrite a prior frame's buffer once the old draw is queued.
    crops: std::collections::HashMap<Uv, (wgpu::Buffer, bool)>,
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
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4],
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // JTS decodes through RGB24 and then RGBA. All submitted
                    // pixels are opaque. Transparent images use Iced instead.
                    blend: None,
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
            crops: Default::default(),
        }
    }

    fn trim(&mut self) {
        self.slots.retain_mut(|slot| std::mem::take(&mut slot.used));
        self.crops.retain(|_, (_, used)| std::mem::take(used));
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
        if let Some((_, used)) = pipeline.crops.get_mut(&self.1) {
            *used = true;
        } else {
            let reusable = pipeline
                .crops
                .iter()
                .find_map(|(&uv, (_, used))| (!used).then_some(uv));
            let contents = self.1.map(u32::to_ne_bytes);
            let buffer = if let Some(uv) = reusable {
                let (buffer, _) = pipeline.crops.remove(&uv).unwrap();
                queue.write_buffer(&buffer, 0, contents.as_flattened());
                buffer
            } else {
                use wgpu::util::DeviceExt;
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("video placement UV"),
                    contents: contents.as_flattened(),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                })
            };
            pipeline.crops.insert(self.1, (buffer, true));
        }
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
            pass.set_vertex_buffer(0, pipeline.crops[&self.1].0.slice(..));
            pass.draw(0..3, 0..1);
            if self.2.needs_ack() {
                // Tie preroll to this draw's submission. A dropped encoder
                // must not start the clock on a later, unrelated submission.
                let stream = Arc::clone(&self.2);
                pass.on_submitted_work_done(move || stream.drawn());
            }
        }
        true
    }
}

#[test]
fn clipping_preserves_fractional_video_uvs() {
    let bounds = Rectangle {
        x: -10.5,
        y: -15.25,
        width: 42.,
        height: 61.,
    };
    let clip = Rectangle {
        x: 0.,
        y: 0.,
        width: 21.,
        height: 61.,
    };
    let (visible, uv) = placement(bounds, clip).unwrap();
    assert_eq!(visible.width, 21.);
    assert_eq!(visible.height, 45.75);
    assert_eq!(uv.map(f32::from_bits), [0.25, 0.25, 0.5, 0.75]);
    assert!(placement(Rectangle { y: -62., ..bounds }, clip).is_none());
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
    let full = [0., 0., 1., 1.].map(f32::to_bits);
    let red = Video(
        Handle::from_rgba(1, 1, vec![255, 0, 0, 255]),
        full,
        Arc::default(),
    );
    let blue = Video(
        Handle::from_rgba(1, 1, vec![0, 0, 255, 255]),
        full,
        Arc::default(),
    );
    present(&mut pipeline, &red);
    let texture = pipeline.slots[0].texture.clone();
    present(&mut pipeline, &red);
    present(
        &mut pipeline,
        &Video(
            red.0.clone(),
            [0., 0.5, 1., 0.5].map(f32::to_bits),
            red.2.clone(),
        ),
    );
    assert_eq!(pipeline.crops.len(), 2);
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
    assert!(pipeline.crops.is_empty());

    // Draw the right and left halves in reverse order from one upload. Read
    // actual GPU output to catch a stale binding, UV reversal or rescaling.
    let pair = Handle::from_rgba(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    let right = Video(
        pair.clone(),
        [0.5, 0., 0.5, 1.].map(f32::to_bits),
        Arc::default(),
    );
    let left = Video(pair, [0., 0., 0.5, 1.].map(f32::to_bits), Arc::default());
    let now = std::time::Instant::now();
    assert!(right.2.waiting(now));
    // A scroll replaces the previous full-frame UVs. Reuse its buffer, but
    // never overwrite a crop that is already needed by this submission.
    present(
        &mut pipeline,
        &Video(right.0.clone(), full, right.2.clone()),
    );
    let crop_buffer = pipeline.crops[&full].0.clone();
    pipeline.trim();
    present(&mut pipeline, &right);
    assert_eq!(pipeline.crops[&right.1].0, crop_buffer);
    present(&mut pipeline, &left);
    assert_ne!(pipeline.crops[&left.1].0, crop_buffer);
    assert!(
        right.2.waiting(now),
        "prepare alone must not start playback"
    );
    assert_eq!(pipeline.slots.len(), 1);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("crop test"),
        size: wgpu::Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 8,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let record = |pipeline: &VideoPipeline, encoder: &mut wgpu::CommandEncoder| {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.create_view(&Default::default()),
                depth_slice: None,
                resolve_target: None,
                ops: Default::default(),
            })],
            ..Default::default()
        });
        for (x, video) in [&right, &left].into_iter().enumerate() {
            pass.set_viewport(x as f32, 0., 1., 1., 0., 1.);
            assert!(video.draw(pipeline, &mut pass));
        }
    };
    let mut discarded = device.create_command_encoder(&Default::default());
    record(&pipeline, &mut discarded);
    drop(discarded);
    pipeline.trim();
    present(&mut pipeline, &right);
    present(&mut pipeline, &left);
    queue.submit([]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(
        right.2.waiting(now) && left.2.waiting(now),
        "discarded draw released preroll"
    );
    let mut encoder = device.create_command_encoder(&Default::default());
    record(&pipeline, &mut encoder);
    assert!(right.2.waiting(now), "encoding does not finish a GPU draw");
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: Default::default(),
        },
        target.size(),
    );
    queue.submit([encoder.finish()]);
    pipeline.trim();
    // No subsequent prepare is required to acknowledge the completed pass.
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(!right.2.waiting(now), "finished GPU draw releases preroll");
    assert!(!left.2.waiting(now));
    assert_eq!(
        &*readback.slice(..).get_mapped_range(),
        &[0, 0, 255, 255, 255, 0, 0, 255]
    );
}
