//! The viewer window: draws the host's screen with wgpu and turns mouse and
//! keyboard events into input for the host.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::Context;
use periscope_core::wire::{InputEvent, MouseButton};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

use crate::keymap;
use crate::net::{Event, Frame, Session, Stream};

/// Opens the window and runs until it closes or the host goes away.
pub fn run(
    runtime: &tokio::runtime::Runtime,
    session: Session,
    software: bool,
    name: &str,
) -> anyhow::Result<()> {
    let event_loop = EventLoop::<Event>::with_user_event().build()?;
    let proxy: Mutex<EventLoopProxy<Event>> = Mutex::new(event_loop.create_proxy());
    let host_size = (session.width, session.height);
    let latest = session.latest.clone();
    let stream = {
        let _guard = runtime.enter();
        session.start(software, move |event| {
            let _ = proxy.lock().unwrap().send_event(event);
        })
    };
    let mut app = App {
        title: format!("{name} - periscope"),
        host_size,
        latest,
        stream,
        window: None,
        gfx: None,
        pressed: HashSet::new(),
        error: None,
    };
    event_loop.run_app(&mut app)?;
    runtime.block_on(app.stream.close());
    match app.error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

struct App {
    title: String,
    host_size: (u32, u32),
    latest: Arc<Mutex<Option<Frame>>>,
    stream: Stream,
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    /// Keys held down, so they can be let go if the window loses focus.
    pressed: HashSet<u16>,
    error: Option<anyhow::Error>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, err: anyhow::Error) {
        self.error = Some(err);
        event_loop.exit();
    }

    fn release_all_keys(&mut self) {
        for usage in self.pressed.drain() {
            self.stream.send_input(InputEvent::Key {
                usage,
                pressed: false,
            });
        }
    }
}

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Start at the host's size, scaled down to fit a typical screen.
        let (w, h) = (self.host_size.0 as f64, self.host_size.1 as f64);
        let scale = (1600.0 / w).min(900.0 / h).min(1.0);
        let attributes = Window::default_attributes()
            .with_title(&self.title)
            .with_inner_size(LogicalSize::new(w * scale, h * scale));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(err) => return self.fail(event_loop, err.into()),
        };
        match pollster::block_on(Gfx::new(window.clone())) {
            Ok(gfx) => self.gfx = Some(gfx),
            Err(err) => return self.fail(event_loop, err),
        }
        self.window = Some(window);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        match event {
            Event::Frame => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            Event::Closed(reason) => {
                self.fail(
                    event_loop,
                    anyhow::anyhow!("the host closed the connection: {reason}"),
                );
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gfx) = &mut self.gfx {
                    gfx.resize(size);
                }
            }
            WindowEvent::RedrawRequested => {
                let frame = self.latest.lock().unwrap().take();
                if let Some(gfx) = &mut self.gfx {
                    if let Some(frame) = frame {
                        gfx.upload(&frame);
                    }
                    gfx.draw();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some((x, y)) = self.gfx.as_ref().and_then(|g| g.to_host(position)) {
                    self.stream.send_input(InputEvent::MouseMove { x, y });
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    winit::event::MouseButton::Left => MouseButton::Left,
                    winit::event::MouseButton::Right => MouseButton::Right,
                    winit::event::MouseButton::Middle => MouseButton::Middle,
                    _ => return,
                };
                self.stream.send_input(InputEvent::MouseButton {
                    button,
                    pressed: state == ElementState::Pressed,
                });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    // About 40 pixels to a wheel line.
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32 / 40.0, p.y as f32 / 40.0),
                };
                self.stream.send_input(InputEvent::Scroll { dx, dy });
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let Some(usage) = keymap::hid_usage(code) else {
                    return;
                };
                let pressed = event.state == ElementState::Pressed;
                if pressed {
                    self.pressed.insert(usage);
                } else {
                    self.pressed.remove(&usage);
                }
                self.stream.send_input(InputEvent::Key { usage, pressed });
            }
            WindowEvent::Focused(false) => self.release_all_keys(),
            _ => {}
        }
    }
}

/// The wgpu state: the host's screen as two NV12 planes, turned into colour
/// by the shader and drawn letterboxed to keep its shape.
struct Gfx {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    screen: Option<Screen>,
}

struct Screen {
    luma: wgpu::Texture,
    chroma: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

const SHADER: &str = r#"
@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var screen_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// One triangle that covers the viewport.
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: VertexOut;
    out.position = vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2<f32>(uv.x, 1.0 - uv.y);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // BT.601 with limited range, as both ends use: see periscope_core::yuv.
    let y = (textureSample(luma, screen_sampler, in.uv).r - 16.0 / 255.0) * 1.164384;
    let c = textureSample(chroma, screen_sampler, in.uv).rg - vec2<f32>(128.0 / 255.0);
    let rgb = vec3<f32>(
        y + 1.596027 * c.y,
        y - 0.391762 * c.x - 0.812968 * c.y,
        y + 2.017232 * c.x,
    );
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

impl Gfx {
    async fn new(window: Arc<Window>) -> anyhow::Result<Self> {
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance.create_surface(window)?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .context("no graphics adapter can draw to this window")?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .context("could not open the graphics device")?;

        let caps = surface.get_capabilities(&adapter);
        // The shader gives sRGB-encoded colour, as video carries it, so the
        // surface must not encode it again.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.remove_srgb_suffix() == *f)
            .unwrap_or(caps.formats[0]);
        // Mailbox shows the newest frame without waiting for vsync to drain a queue.
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            color_space: Default::default(),
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("screen"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("screen"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            sampler,
            screen: None,
        })
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn upload(&mut self, frame: &Frame) {
        let (cw, ch) = Frame::chroma_size(frame.width, frame.height);
        if self
            .screen
            .as_ref()
            .is_none_or(|s| s.width != frame.width || s.height != frame.height)
        {
            let luma = self.plane(
                "luma",
                frame.width,
                frame.height,
                wgpu::TextureFormat::R8Unorm,
            );
            let chroma = self.plane("chroma", cw, ch, wgpu::TextureFormat::Rg8Unorm);
            let luma_view = luma.create_view(&Default::default());
            let chroma_view = chroma.create_view(&Default::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("screen"),
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&luma_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&chroma_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.screen = Some(Screen {
                luma,
                chroma,
                bind_group,
                width: frame.width,
                height: frame.height,
            });
        }
        let screen = self.screen.as_ref().expect("set above");
        self.write_plane(&screen.luma, &frame.y, frame.width, frame.height, 1);
        self.write_plane(&screen.chroma, &frame.uv, cw, ch, 2);
    }

    fn plane(
        &self,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    fn write_plane(
        &self,
        texture: &wgpu::Texture,
        data: &[u8],
        width: u32,
        height: u32,
        bytes_per_texel: u32,
    ) {
        self.queue.write_texture(
            texture.as_image_copy(),
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * bytes_per_texel),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
    /// Where the host's screen sits in the window: as large as fits, centred.
    fn screen_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let screen = self.screen.as_ref()?;
        let (ww, wh) = (self.config.width as f32, self.config.height as f32);
        let (sw, sh) = (screen.width as f32, screen.height as f32);
        let scale = (ww / sw).min(wh / sh);
        let (w, h) = (sw * scale, sh * scale);
        Some(((ww - w) / 2.0, (wh - h) / 2.0, w, h))
    }

    /// A window position as a fraction of the host screen, or `None` outside it.
    fn to_host(&self, position: PhysicalPosition<f64>) -> Option<(f32, f32)> {
        let (x, y, w, h) = self.screen_rect()?;
        let fx = (position.x as f32 - x) / w;
        let fy = (position.y as f32 - y) / h;
        ((0.0..=1.0).contains(&fx) && (0.0..=1.0).contains(&fy)).then_some((fx, fy))
    }

    fn draw(&mut self) {
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = output.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("screen"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if let (Some(screen), Some((x, y, w, h))) = (&self.screen, self.screen_rect()) {
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &screen.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(output);
    }
}
