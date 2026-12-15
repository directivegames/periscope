//! The viewer window: draws the host's screen with wgpu and turns mouse and
//! keyboard events into input for the host.
//!
//! Inside the picture the local pointer takes the host pointer's shape, so it
//! moves without waiting for the network. Elsewhere the host's pointer is
//! drawn over the picture where the host says it is.
//!
//! The title shows the frame rate, bitrate and round trip. Ctrl+Alt+Shift+S
//! shows or hides an overlay with more.

use std::sync::{Arc, Mutex};

use anyhow::Context;
use periscope_core::stats::ViewerStats;
use periscope_core::wire::{CursorImage, InputEvent, MouseButton, ScreenInfo};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Cursor, CursorIcon, CustomCursor, Icon, Window, WindowId};

use crate::decode::Picture;
use crate::net::{Event, Frame, Latest, Session, StartOptions, Stream};
use crate::zero_copy::{self, GpuPicture, Importer, Target};
use crate::{keymap, overlay};
use periscope_core::yuv::Nv12;

/// Opens the window and runs until it closes or the host goes away. With
/// `screen`, asks the host for that screen first.
pub fn run(
    runtime: &tokio::runtime::Runtime,
    session: Session,
    options: StartOptions,
    screen: Option<usize>,
    name: &str,
) -> anyhow::Result<()> {
    let event_loop = EventLoop::<Event>::with_user_event().build()?;
    let proxy: Mutex<EventLoopProxy<Event>> = Mutex::new(event_loop.create_proxy());
    let screens = session.screens.clone();
    let current = session.current;
    let latest = session.latest.clone();
    let stream = {
        let _guard = runtime.enter();
        session.start(options, move |event| {
            let _ = proxy.lock().unwrap().send_event(event);
        })
    };
    if let Some(index) = screen {
        stream.select_screen(index);
    }
    let mut app = App {
        runtime: runtime.handle().clone(),
        name: name.to_string(),
        first_size: screens
            .get(screen.unwrap_or(current))
            .map_or((1920, 1080), |s| (s.width, s.height)),
        screens,
        current,
        latest,
        stream,
        window: None,
        gfx: None,
        pressed: Held::default(),
        buttons: Held::default(),
        modifiers: ModifiersState::empty(),
        pointer: Pointer::default(),
        stats: None,
        show_stats: false,
        error: None,
    };
    // `exiting` closes the connection.
    event_loop.run_app(&mut app)?;
    match app.error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

struct App {
    /// For closing the connection when the window goes.
    runtime: tokio::runtime::Handle,
    name: String,
    /// The size of the screen shown first, to size the window.
    first_size: (u32, u32),
    screens: Vec<ScreenInfo>,
    current: usize,
    latest: Arc<Latest>,
    stream: Stream,
    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    /// Keys and mouse buttons the host has as held down, so they can be
    /// let go if the window loses focus or closes.
    pressed: Held<u16>,
    buttons: Held<MouseButton>,
    modifiers: ModifiersState,
    pointer: Pointer,
    /// The newest stats, and whether the overlay shows them.
    stats: Option<Arc<ViewerStats>>,
    show_stats: bool,
    error: Option<anyhow::Error>,
}

/// What the window knows about the host's pointer and the local one.
#[derive(Default)]
struct Pointer {
    /// The host's pointer shape, as a local cursor.
    shape: Option<CustomCursor>,
    /// Where the host's pointer is, as a fraction of the screen shown, or
    /// `None` when it is hidden or on another screen.
    host: Option<(f32, f32)>,
    /// Whether the local pointer is over the picture.
    inside: bool,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, err: anyhow::Error) {
        self.error = Some(err);
        event_loop.exit();
    }

    /// Lets go of every key and mouse button the host has as held down.
    fn release_all(&mut self) {
        for usage in self.pressed.drain() {
            self.stream.send_input(InputEvent::Key {
                usage,
                pressed: false,
            });
        }
        for button in self.buttons.drain() {
            self.stream.send_input(InputEvent::MouseButton {
                button,
                pressed: false,
            });
        }
    }

    fn title(&self) -> String {
        let mut parts = vec![self.name.clone()];
        if self.screens.len() > 1 {
            parts.push(format!(
                "screen {} of {}",
                self.current + 1,
                self.screens.len()
            ));
        }
        if let Some(stats) = &self.stats {
            parts.extend(stats.summary());
        }
        parts.push("Periscope".into());
        parts.join(" - ")
    }

    /// Draws the overlay again from the newest stats, or takes it away.
    fn update_overlay(&mut self) {
        let (Some(window), Some(gfx)) = (&self.window, &mut self.gfx) else {
            return;
        };
        let scale = window.scale_factor() as f32;
        let image = self.show_stats.then(|| match &self.stats {
            Some(stats) => overlay::render(&stats.rows(), scale),
            None => overlay::render(&[("Stats", "in a moment".into())], scale),
        });
        gfx.set_overlay(image.as_ref(), 12.0 * scale);
        window.request_redraw();
    }

    fn set_shape(&mut self, event_loop: &ActiveEventLoop, image: &CursorImage) {
        match CustomCursor::from_rgba(
            image.rgba.clone(),
            image.width,
            image.height,
            image.hot_x,
            image.hot_y,
        ) {
            Ok(source) => self.pointer.shape = Some(event_loop.create_custom_cursor(source)),
            Err(err) => warn!("could not use the host's pointer shape: {err}"),
        }
        if let Some(gfx) = &mut self.gfx {
            gfx.set_pointer_image(image);
        }
        self.update_pointer();
    }

    /// Shows the local pointer the way the host's looks, and redraws when the
    /// drawn host pointer may have moved.
    fn update_pointer(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let pointer = &self.pointer;
        if pointer.inside {
            let cursor: Cursor = match &pointer.shape {
                Some(shape) => shape.clone().into(),
                None => CursorIcon::Default.into(),
            };
            window.set_cursor(cursor);
            window.set_cursor_visible(pointer.host.is_some() || pointer.shape.is_none());
        } else {
            window.set_cursor(CursorIcon::Default);
            window.set_cursor_visible(true);
        }
        let overlay = if pointer.inside { None } else { pointer.host };
        if let Some(gfx) = &mut self.gfx
            && gfx.set_pointer_position(overlay)
        {
            window.request_redraw();
        }
    }

    /// Ctrl+Alt+End presses Ctrl+Alt+Del on the host, as in Remote Desktop:
    /// Windows keeps Ctrl+Alt+Del on this machine for itself. Where it gets
    /// through, as on macOS, Ctrl+Alt+Delete does the same. Returns whether
    /// the key was used here, so it is not sent to the host.
    fn ctrl_alt_del_shortcut(&mut self, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        let wanted = ModifiersState::CONTROL | ModifiersState::ALT;
        if !self.modifiers.contains(wanted)
            || self.modifiers.contains(ModifiersState::SHIFT)
            || !matches!(code, KeyCode::End | KeyCode::Delete)
        {
            return false;
        }
        if pressed && !repeat {
            self.stream.send_ctrl_alt_del();
        }
        true
    }

    /// Ctrl+Alt+Shift+S shows or hides the stats overlay. Returns whether
    /// the key was used here, so it is not sent to the host.
    fn stats_shortcut(&mut self, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        let wanted = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
        if !self.modifiers.contains(wanted) || code != KeyCode::KeyS {
            return false;
        }
        if pressed && !repeat {
            self.show_stats = !self.show_stats;
            self.update_overlay();
        }
        true
    }

    /// Ctrl+Alt+Shift with 1 to 9 picks a host screen. Returns whether the
    /// key was used here, so it is not sent to the host.
    fn screen_shortcut(&mut self, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        let wanted = ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SHIFT;
        if !self.modifiers.contains(wanted) {
            return false;
        }
        let digit = match code {
            KeyCode::Digit1 => 0,
            KeyCode::Digit2 => 1,
            KeyCode::Digit3 => 2,
            KeyCode::Digit4 => 3,
            KeyCode::Digit5 => 4,
            KeyCode::Digit6 => 5,
            KeyCode::Digit7 => 6,
            KeyCode::Digit8 => 7,
            KeyCode::Digit9 => 8,
            _ => return false,
        };
        if pressed && !repeat && digit < self.screens.len() && digit != self.current {
            self.stream.select_screen(digit);
        }
        true
    }
}

impl ApplicationHandler<Event> for App {
    /// The last call before the window goes, on every way out. On a Mac,
    /// Command+Q ends the process right after it, without returning from
    /// the event loop, so the connection is closed here: otherwise the host
    /// would think the viewer is still there until the connection times
    /// out.
    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Keys held for Alt+F4 or Command+Q must not stay down on the host.
        self.release_all();
        self.runtime.block_on(self.stream.close());
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // Start at the host's size, scaled down to fit a typical screen.
        let (w, h) = (self.first_size.0 as f64, self.first_size.1 as f64);
        let scale = (1600.0 / w).min(900.0 / h).min(1.0);
        let attributes = Window::default_attributes()
            .with_title(self.title())
            .with_window_icon(app_icon())
            .with_inner_size(LogicalSize::new(w * scale, h * scale));
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(err) => return self.fail(event_loop, err.into()),
        };
        match pollster::block_on(Gfx::new(window.clone(), self.latest.target())) {
            Ok(gfx) => self.gfx = Some(gfx),
            Err(err) => return self.fail(event_loop, err),
        }
        let size = window.inner_size();
        self.stream.window_size(size.width, size.height);
        self.window = Some(window);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        match event {
            Event::Frame => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            Event::CursorShape(image) => self.set_shape(event_loop, &image),
            Event::CursorPosition { x, y, visible } => {
                self.pointer.host = visible.then_some((x, y));
                self.update_pointer();
            }
            Event::ScreenChanged(index) => {
                self.current = index;
                if let Some(window) = &self.window {
                    window.set_title(&self.title());
                }
            }
            Event::Stats(stats) => {
                self.stats = Some(stats);
                if let Some(window) = &self.window {
                    window.set_title(&self.title());
                }
                if self.show_stats {
                    self.update_overlay();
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
            WindowEvent::CloseRequested => {
                self.release_all();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(gfx) = &mut self.gfx {
                    gfx.resize(size);
                }
                // The host fits the video to the window. A minimized
                // window is 0 by 0, and keeps the size it had.
                self.stream.window_size(size.width, size.height);
            }
            // The overlay's text follows the window's scale.
            WindowEvent::ScaleFactorChanged { .. } if self.show_stats => self.update_overlay(),
            WindowEvent::RedrawRequested => {
                let frame = self.latest.take();
                if let Some(gfx) = &mut self.gfx {
                    if let Some(frame) = frame {
                        gfx.upload(&frame);
                    }
                    // A still host sends no new frame to draw instead.
                    if gfx.draw() == Drawn::Again
                        && let Some(window) = &self.window
                    {
                        window.request_redraw();
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let host = self.gfx.as_ref().and_then(|g| g.to_host(position));
                if let Some((x, y)) = host {
                    self.stream.send_input(InputEvent::MouseMove { x, y });
                }
                if self.pointer.inside != host.is_some() {
                    self.pointer.inside = host.is_some();
                    self.update_pointer();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.pointer.inside = false;
                self.update_pointer();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    winit::event::MouseButton::Left => MouseButton::Left,
                    winit::event::MouseButton::Right => MouseButton::Right,
                    winit::event::MouseButton::Middle => MouseButton::Middle,
                    _ => return,
                };
                let pressed = state == ElementState::Pressed;
                if mouse_button(&mut self.buttons, button, pressed, self.pointer.inside) {
                    self.stream
                        .send_input(InputEvent::MouseButton { button, pressed });
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    // About 40 pixels to a wheel line.
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32 / 40.0, p.y as f32 / 40.0),
                };
                self.stream.send_input(InputEvent::Scroll { dx, dy });
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let pressed = event.state == ElementState::Pressed;
                let usage = keymap::hid_usage(code);
                // A key the host has as down gets its release, even if the
                // shortcut's modifiers went down after it.
                if !pressed
                    && let Some(usage) = usage
                    && self.pressed.release(usage)
                {
                    self.stream.send_input(InputEvent::Key { usage, pressed });
                    return;
                }
                if self.screen_shortcut(code, pressed, event.repeat)
                    || self.stats_shortcut(code, pressed, event.repeat)
                    || self.ctrl_alt_del_shortcut(code, pressed, event.repeat)
                {
                    return;
                }
                // A release here was pressed before the window had focus,
                // or used here.
                let Some(usage) = usage.filter(|_| pressed) else {
                    return;
                };
                self.pressed.press(usage);
                self.stream.send_input(InputEvent::Key { usage, pressed });
            }
            WindowEvent::Focused(false) => self.release_all(),
            _ => {}
        }
    }
}

/// Keys or mouse buttons sent to the host as pressed and not yet released.
/// There are only ever a few, so a list does.
struct Held<T> {
    down: Vec<T>,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Self { down: Vec::new() }
    }
}

impl<T: PartialEq + Copy> Held<T> {
    fn press(&mut self, item: T) {
        if !self.down.contains(&item) {
            self.down.push(item);
        }
    }

    /// Returns whether it was held, so its release goes to the host.
    fn release(&mut self, item: T) -> bool {
        let before = self.down.len();
        self.down.retain(|held| *held != item);
        self.down.len() != before
    }

    fn drain(&mut self) -> Vec<T> {
        std::mem::take(&mut self.down)
    }
}

/// Whether to send a mouse button event to the host. A press outside the
/// picture, on the black bars, stays here. A release goes to the host if it
/// had the press, wherever the pointer is by then.
fn mouse_button(
    held: &mut Held<MouseButton>,
    button: MouseButton,
    pressed: bool,
    inside: bool,
) -> bool {
    if !pressed {
        return held.release(button);
    }
    if inside {
        held.press(button);
    }
    inside
}

/// Whether a frame was drawn, or should be drawn again.
#[derive(Debug, PartialEq, Eq)]
enum Drawn {
    Done,
    /// The surface was set up again: ask for another redraw.
    Again,
}

/// The wgpu state: the host's screen as two NV12 planes, turned into colour
/// by the shader and drawn letterboxed to keep its shape, and the host's
/// pointer drawn over it when the local pointer is elsewhere.
struct Gfx {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    screen: Option<Screen>,
    pointer_pipeline: wgpu::RenderPipeline,
    /// Where the pointer goes, in clip space: left, top, right, bottom.
    pointer_rect: wgpu::Buffer,
    pointer: Option<PointerImage>,
    /// Where to draw the host's pointer, as a fraction of the screen.
    pointer_at: Option<(f32, f32)>,
    /// The stats overlay, drawn with the pointer's pipeline at the top
    /// right, `overlay_margin` pixels in from the corner.
    overlay_rect: wgpu::Buffer,
    overlay: Option<OverlayImage>,
    overlay_margin: f32,
    /// The widest or tallest texture the device takes.
    max_texture: u32,
    /// The surface was just set up again after it was lost or out of date.
    reconfigured: bool,
    /// Draws pictures the decoder left on the GPU, where it can.
    importer: Option<Importer>,
}

impl Drop for Gfx {
    /// Frees the decoder's shared textures and fences while wgpu's device,
    /// queue and surface are still alive. The fields would go in the order
    /// they are declared, which frees them last, and on D3D12 that crashed
    /// the viewer on every close: Windows then took seconds to end it.
    fn drop(&mut self) {
        self.importer = None;
        // The screen may hold a bind group of a shared texture.
        self.screen = None;
    }
}

struct OverlayImage {
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

struct PointerImage {
    bind_group: wgpu::BindGroup,
    width: u16,
    height: u16,
    hot_x: u16,
    hot_y: u16,
}

struct Screen {
    /// The luma and chroma textures pictures from memory go into; `None`
    /// for a picture the decoder left on the GPU.
    planes: Option<(wgpu::Texture, wgpu::Texture)>,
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

const POINTER_SHADER: &str = r#"
@group(0) @binding(0) var<uniform> rect: vec4<f32>;
@group(0) @binding(1) var image: texture_2d<f32>;
@group(0) @binding(2) var image_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// Four corners as a triangle strip.
@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    let uv = vec2<f32>(f32(index & 1u), f32(index >> 1u));
    var out: VertexOut;
    out.position = vec4<f32>(mix(rect.xy, rect.zw, uv), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return textureSample(image, image_sampler, in.uv);
}
"#;

impl Gfx {
    async fn new(window: Arc<Window>, target: Arc<Target>) -> anyhow::Result<Self> {
        let size = window.inner_size();
        // The backends that can draw the decoder's pictures in place first,
        // then any.
        let mut found = None;
        for backends in [zero_copy::backends(), wgpu::Backends::all()] {
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = backends;
            let instance = wgpu::Instance::new(desc);
            let surface = instance.create_surface(window.clone())?;
            if let Ok(adapter) = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: Some(&surface),
                    ..Default::default()
                })
                .await
            {
                found = Some((surface, adapter));
                break;
            }
        }
        let (surface, adapter) = found.context("no graphics adapter can draw to this window")?;
        // The adapter's own limits, not the defaults: a 5K screen is wider
        // than the default 8192 pixels allow for a texture.
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_limits: adapter.limits(),
                required_features: zero_copy::features(&adapter),
                ..Default::default()
            })
            .await
            .context("could not open the graphics device")?;
        let importer = Importer::new(&adapter, &device, target);
        let max_texture = device.limits().max_texture_dimension_2d;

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

        let pointer_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pointer"),
            source: wgpu::ShaderSource::Wgsl(POINTER_SHADER.into()),
        });
        let pointer_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pointer"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &pointer_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &pointer_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let rect = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let pointer_rect = rect("pointer rect");
        let overlay_rect = rect("overlay rect");

        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            sampler,
            screen: None,
            pointer_pipeline,
            pointer_rect,
            pointer: None,
            pointer_at: None,
            overlay_rect,
            overlay: None,
            overlay_margin: 0.0,
            max_texture,
            reconfigured: false,
            importer,
        })
    }

    /// Whether the device can hold a texture of this size. wgpu panics on
    /// one that is empty or too big.
    fn fits(&self, width: u32, height: u32) -> bool {
        width > 0 && height > 0 && width <= self.max_texture && height <= self.max_texture
    }

    /// Uses `image` for the host's pointer from now on.
    fn set_pointer_image(&mut self, image: &CursorImage) {
        if !self.fits(image.width as u32, image.height as u32) {
            self.pointer = None;
            return;
        }
        let (width, height) = (image.width as u32, image.height as u32);
        let bind_group = self.image("pointer", &self.pointer_rect, &image.rgba, width, height);
        self.pointer = Some(PointerImage {
            bind_group,
            width: image.width,
            height: image.height,
            hot_x: image.hot_x,
            hot_y: image.hot_y,
        });
    }

    /// Shows `image` as the overlay, `margin` pixels in from the top right,
    /// or takes the overlay away.
    fn set_overlay(&mut self, image: Option<&overlay::Image>, margin: f32) {
        let image = image.filter(|image| self.fits(image.width, image.height));
        self.overlay = image.map(|image| OverlayImage {
            bind_group: self.image(
                "overlay",
                &self.overlay_rect,
                &image.rgba,
                image.width,
                image.height,
            ),
            width: image.width,
            height: image.height,
        });
        self.overlay_margin = margin;
    }

    /// An RGBA image for the pointer's pipeline, drawn where `rect` says.
    fn image(
        &self,
        label: &str,
        rect: &wgpu::Buffer,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> wgpu::BindGroup {
        let texture = self.plane(label, width, height, wgpu::TextureFormat::Rgba8Unorm);
        self.write_plane(&texture, rgba, width, height, 4);
        let view = texture.create_view(&Default::default());
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.pointer_pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: rect.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    /// The overlay's place in clip space: whole pixels at the top right.
    fn overlay_quad(&self) -> Option<[f32; 4]> {
        let image = self.overlay.as_ref()?;
        let (tw, th) = (self.config.width as f32, self.config.height as f32);
        let margin = self.overlay_margin.round();
        let left = (tw - margin - image.width as f32).max(0.0);
        let top = margin;
        let right = left + image.width as f32;
        let bottom = top + image.height as f32;
        Some([
            left / tw * 2.0 - 1.0,
            1.0 - top / th * 2.0,
            right / tw * 2.0 - 1.0,
            1.0 - bottom / th * 2.0,
        ])
    }

    /// Where to draw the host's pointer, or `None` to leave it out. Returns
    /// whether the picture needs drawing again.
    fn set_pointer_position(&mut self, at: Option<(f32, f32)>) -> bool {
        std::mem::replace(&mut self.pointer_at, at) != at
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn upload(&mut self, picture: &Frame) {
        let frame = match picture {
            Picture::Memory(frame) => frame,
            Picture::Gpu(picture) => return self.show_gpu(picture),
        };
        if let Some(importer) = &mut self.importer {
            importer.hide();
        }
        if !self.fits(frame.width, frame.height) {
            warn!(
                "cannot show a {}x{} frame: this GPU takes at most {} pixels a side",
                frame.width, frame.height, self.max_texture
            );
            return;
        }
        let (cw, ch) = Nv12::chroma_size(frame.width, frame.height);
        if self.screen.as_ref().is_none_or(|s| {
            s.planes.is_none() || s.width != frame.width || s.height != frame.height
        }) {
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
                planes: Some((luma, chroma)),
                bind_group,
                width: frame.width,
                height: frame.height,
            });
        }
        let screen = self.screen.as_ref().expect("set above");
        let (luma, chroma) = screen.planes.as_ref().expect("set above");
        self.write_plane(luma, &frame.y, frame.width, frame.height, 1);
        self.write_plane(chroma, &frame.uv, cw, ch, 2);
    }

    /// Shows a picture the decoder left on the GPU.
    fn show_gpu(&mut self, picture: &GpuPicture) {
        let (width, height) = picture.size();
        if !self.fits(width, height) {
            return;
        }
        let layout = self.pipeline.get_bind_group_layout(0);
        let Some(importer) = &mut self.importer else {
            return;
        };
        match importer.show(picture, &layout, &self.sampler) {
            Ok(bind_group) => {
                self.screen = Some(Screen {
                    planes: None,
                    bind_group,
                    width,
                    height,
                });
            }
            // The decoder sends the next pictures through memory.
            Err(err) => warn!("could not draw the decoded picture in place: {err:#}"),
        }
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

    /// The scissor rectangle of the picture and the pointer's place in clip
    /// space, when the host's pointer is to be drawn.
    fn pointer_quad(&self) -> Option<([u32; 4], [f32; 4])> {
        let image = self.pointer.as_ref()?;
        let (fx, fy) = self.pointer_at?;
        let (x, y, w, h) = self.screen_rect()?;
        // Whole pixels, so the image stays sharp.
        let left = (x + fx * w).round() - image.hot_x as f32;
        let top = (y + fy * h).round() - image.hot_y as f32;
        let right = left + image.width as f32;
        let bottom = top + image.height as f32;
        let (tw, th) = (self.config.width as f32, self.config.height as f32);
        let quad = [
            left / tw * 2.0 - 1.0,
            1.0 - top / th * 2.0,
            right / tw * 2.0 - 1.0,
            1.0 - bottom / th * 2.0,
        ];
        let sx = (x.floor().max(0.0) as u32).min(self.config.width);
        let sy = (y.floor().max(0.0) as u32).min(self.config.height);
        let sw = ((x + w).ceil() as u32).min(self.config.width) - sx;
        let sh = ((y + h).ceil() as u32).min(self.config.height) - sy;
        (sw > 0 && sh > 0).then_some(([sx, sy, sw, sh], quad))
    }

    fn draw(&mut self) -> Drawn {
        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                // Once: a minimized window stays out of date, and asking
                // again would spin.
                let again = !std::mem::replace(&mut self.reconfigured, true);
                return if again { Drawn::Again } else { Drawn::Done };
            }
            _ => return Drawn::Done,
        };
        self.reconfigured = false;
        let view = output.texture.create_view(&Default::default());
        let pointer = self.pointer_quad();
        if let Some((_, quad)) = &pointer {
            let bytes: Vec<u8> = quad.iter().flat_map(|v| v.to_ne_bytes()).collect();
            self.queue.write_buffer(&self.pointer_rect, 0, &bytes);
        }
        let overlay = self.overlay_quad();
        if let Some(quad) = &overlay {
            let bytes: Vec<u8> = quad.iter().flat_map(|v| v.to_ne_bytes()).collect();
            self.queue.write_buffer(&self.overlay_rect, 0, &bytes);
        }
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
            if let (Some((scissor, _)), Some(image)) = (pointer, &self.pointer) {
                // Draw over the whole target, but only inside the picture.
                let (w, h) = (self.config.width as f32, self.config.height as f32);
                pass.set_viewport(0.0, 0.0, w, h, 0.0, 1.0);
                pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                pass.set_pipeline(&self.pointer_pipeline);
                pass.set_bind_group(0, &image.bind_group, &[]);
                pass.draw(0..4, 0..1);
            }
            if let (Some(_), Some(image)) = (overlay, &self.overlay) {
                let (w, h) = (self.config.width, self.config.height);
                pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, w, h);
                pass.set_pipeline(&self.pointer_pipeline);
                pass.set_bind_group(0, &image.bind_group, &[]);
                pass.draw(0..4, 0..1);
            }
        }
        if self.screen.as_ref().is_some_and(|s| s.planes.is_none())
            && let Some(importer) = &mut self.importer
        {
            importer.before_submit(&self.queue);
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(output);
        Drawn::Done
    }
}

/// The app icon for the title bar and the taskbar. macOS takes the Dock icon
/// from the app bundle instead, so there winit ignores it.
fn app_icon() -> Option<Icon> {
    let decoded = image::load_from_memory(include_bytes!("../../../assets/icon/periscope-64.png"))
        .context("could not decode the app icon")
        .and_then(|image| {
            let image = image.into_rgba8();
            let (width, height) = image.dimensions();
            Icon::from_rgba(image.into_raw(), width, height).context("could not make the app icon")
        });
    match decoded {
        Ok(icon) => Some(icon),
        Err(err) => {
            warn!("{err:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_decodes() {
        assert!(app_icon().is_some());
    }

    #[test]
    fn a_click_on_the_black_bars_is_not_sent() {
        let mut held = Held::default();
        assert!(!mouse_button(&mut held, MouseButton::Left, true, false));
        assert!(!mouse_button(&mut held, MouseButton::Left, false, true));
    }

    #[test]
    fn a_button_pressed_in_the_picture_is_released_outside_it() {
        let mut held = Held::default();
        assert!(mouse_button(&mut held, MouseButton::Left, true, true));
        assert!(mouse_button(&mut held, MouseButton::Left, false, false));
        assert!(held.drain().is_empty());
    }

    #[test]
    fn buttons_still_held_are_let_go_together() {
        let mut held = Held::default();
        mouse_button(&mut held, MouseButton::Left, true, true);
        mouse_button(&mut held, MouseButton::Right, true, true);
        mouse_button(&mut held, MouseButton::Left, false, true);
        assert_eq!(held.drain(), vec![MouseButton::Right]);
        assert!(held.drain().is_empty());
    }

    #[test]
    fn a_key_pressed_twice_is_released_once() {
        let mut held = Held::default();
        held.press(4u16);
        held.press(4);
        assert!(held.release(4));
        assert!(!held.release(4));
    }
}
