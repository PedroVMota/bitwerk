//! The whole app without a window, for tests: real simulator and scene
//! threads and real egui passes, no GPU and no files outside a temporary
//! folder.
//!
//! `BW_UI_PNG=<dir> cargo test -p bw-app ui_pictures` renders the interface
//! offscreen on the GPU and writes PNG files there, to look at a change
//! without opening a window.
#![allow(clippy::used_underscore_items, reason = "eframe's entry points for tests start with an underscore")]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bw_core::{ComponentId, ComponentKind, GridPos, SwitchMode};
use eframe::App as _;
use egui::{Event, Key, Modifiers, PointerButton, Pos2};

use crate::app::BitwerkApp;
use crate::paths::Paths;

const SIZE: egui::Vec2 = egui::vec2(1280.0, 800.0);

pub struct Headless {
    pub app: BitwerkApp,
    pub ctx: egui::Context,
    frame: eframe::Frame,
    gpu: Option<egui_wgpu::RenderState>,
    textures: egui::TexturesDelta,
    /// Where the canvas is on the screen.
    canvas: egui::Rect,
}

/// A folder that is removed at the end of the test.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bw-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Drop for Headless {
    fn drop(&mut self) {
        // epaint complains about font textures nobody used.
        self.textures.clear();
    }
}

impl Headless {
    /// An empty document that writes no files.
    pub fn new() -> Self {
        Self::with(None, None)
    }

    /// An empty document with this data folder.
    pub fn in_dir(dir: &Path) -> Self {
        Self::with(Some(&Paths::at(dir)), None)
    }

    fn with(paths: Option<&Paths>, gpu: Option<egui_wgpu::RenderState>) -> Self {
        let ctx = egui::Context::default();
        let mut app = BitwerkApp::with(&ctx, gpu.clone(), None, paths).unwrap();
        app.commit_full();
        let mut h = Self {
            app,
            ctx,
            frame: eframe::Frame::_new_kittest(),
            gpu,
            textures: egui::TexturesDelta::default(),
            canvas: egui::Rect::NOTHING,
        };
        h.settle();
        h
    }

    fn input(events: Vec<Event>) -> egui::RawInput {
        let screen_rect = Some(egui::Rect::from_min_size(Pos2::ZERO, SIZE));
        egui::RawInput { screen_rect, events, focused: true, ..Default::default() }
    }

    /// One frame, as eframe runs it.
    pub fn pass(&mut self, events: Vec<Event>) -> egui::FullOutput {
        let ctx = self.ctx.clone();
        let mut out = ctx.run_ui(Self::input(events), |ui| {
            self.app.logic(&ctx, &mut self.frame);
            self.app.ui(ui, &mut self.frame);
        });
        self.textures.append(std::mem::take(&mut out.textures_delta));
        let canvas = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Callback(c) => Some(c.rect),
            _ => None,
        });
        self.canvas = canvas.unwrap_or(self.canvas);
        out
    }

    /// One frame of a hidden window: eframe runs only `logic`.
    pub fn hidden_pass(&mut self) {
        let ctx = self.ctx.clone();
        let mut out = ctx.run_ui(Self::input(vec![]), |_| self.app.logic(&ctx, &mut self.frame));
        self.textures.append(std::mem::take(&mut out.textures_delta));
    }

    /// Frames until the scene is up to date (the first one also gives every
    /// widget its place).
    pub fn settle(&mut self) {
        self.until("the scene", |app| !app.full_build_pending);
        self.pass(vec![]);
    }

    /// Runs frames until `ready`.
    pub fn until(&mut self, what: &str, ready: impl Fn(&BitwerkApp) -> bool) {
        let start = Instant::now();
        loop {
            self.pass(vec![]);
            if ready(&self.app) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn key(&mut self, key: Key) {
        let event =
            |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        self.pass(vec![event(true)]);
        self.pass(vec![event(false)]);
    }

    /// Where the canvas was in the last frame.
    pub fn canvas_rect(&self) -> egui::Rect {
        self.canvas
    }

    /// Screen position of a grid point.
    fn at(&self, p: GridPos) -> Pos2 {
        #[allow(clippy::cast_precision_loss, reason = "small test coordinates")]
        let w = glam::Vec2::new(p.x as f32, p.y as f32);
        let s = self.app.camera.world_to_screen(w, self.app.canvas_size);
        self.canvas.min + egui::vec2(s.x, s.y)
    }

    /// Moves the pointer.
    pub fn drag_to(&mut self, to: GridPos) {
        let pos = self.at(to);
        self.pass(vec![Event::PointerMoved(pos)]);
    }

    /// Moves the pointer, then presses or releases the primary button.
    pub fn button(&mut self, at: GridPos, pressed: bool) {
        let pos = self.at(at);
        self.pass(vec![Event::PointerMoved(pos)]);
        let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
        self.pass(vec![Event::PointerButton { pos, button, pressed, modifiers }]);
    }
}

pub fn led(app: &mut BitwerkApp, x: i32) -> ComponentId {
    let id = app.edit_place(ComponentKind::Led, GridPos::new(x, 0)).unwrap();
    app.history_commit();
    id
}

pub fn switch(app: &mut BitwerkApp, x: i32) -> ComponentId {
    let kind = ComponentKind::Switch { on: false, mode: SwitchMode::Toggle };
    let id = app.edit_place(kind, GridPos::new(x, 0)).unwrap();
    app.history_commit();
    id
}

// ---- pictures --------------------------------------------------------------

/// Runs a future that needs no reactor (wgpu's set-up on native systems).
fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(r) = f.as_mut().poll(&mut cx) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Headless {
    /// With a GPU, so that [`Self::picture`] works. `None`: there is none.
    pub fn with_gpu(dir: &Path) -> Option<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let options =
            egui_wgpu::RendererOptions { msaa_samples: u32::from(crate::app::MSAA_SAMPLES), ..Default::default() };
        let rs = block_on(egui_wgpu::RenderState::create(
            &egui_wgpu::WgpuConfiguration::default(),
            &instance,
            None,
            options,
        ))
        .ok()?;
        crate::app::install_canvas_renderer(&rs);
        Some(Self::with(Some(&Paths::at(dir)), Some(rs)))
    }

    /// Renders one frame and saves it as a PNG file.
    pub fn picture(&mut self, path: &Path) {
        self.until("the canvas upload", BitwerkApp::scene_ready);
        // Windows fade in.
        for _ in 0..20 {
            self.pass(vec![]);
        }
        let out = self.pass(vec![]);
        self.save(out, path);
    }

    /// Renders something else than the app, once `show` says it is ready.
    pub fn picture_of(&mut self, path: &Path, show: impl Fn(&egui::Ui) -> bool) {
        let start = Instant::now();
        loop {
            let mut ready = false;
            let mut out = self.ctx.clone().run_ui(Self::input(vec![]), |ui| ready = show(ui));
            self.textures.append(std::mem::take(&mut out.textures_delta));
            if ready {
                return self.save(out, path);
            }
            assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for the picture");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Renders what one frame painted and saves it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small fixed size")]
    fn save(&mut self, out: egui::FullOutput, path: &Path) {
        let (w, h) = (SIZE.x as u32, SIZE.y as u32);
        let rs = self.gpu.as_ref().unwrap();
        let (device, queue) = (&rs.device, &rs.queue);
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [w, h], pixels_per_point: 1.0 };
        let jobs = self.ctx.tessellate(out.shapes, 1.0);
        let texture = |samples, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format: rs.target_format,
                usage,
                view_formats: &[],
            })
        };
        let target = texture(1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let multi = texture(u32::from(crate::app::MSAA_SAMPLES), wgpu::TextureUsages::RENDER_ATTACHMENT);
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut renderer = rs.renderer.write();
        for (id, deltas) in std::mem::take(&mut self.textures.set) {
            for delta in &deltas {
                renderer.update_texture(device, queue, id, delta);
            }
        }
        let extra = renderer.update_buffers(device, queue, &mut encoder, &jobs, &screen);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view(&multi),
                        depth_slice: None,
                        resolve_target: Some(&view(&target)),
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            renderer.render(&mut pass, &jobs, &screen);
        }
        // Rows of a buffer copy are padded to 256 bytes; 1280 × 4 already is.
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(w * h * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit(extra.into_iter().chain([encoder.finish()]));
        buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let pixels = buffer.slice(..).get_mapped_range().unwrap().to_vec();
        image::RgbaImage::from_raw(w, h, pixels).unwrap().save(path).unwrap();
    }
}

/// See the module documentation. Does nothing unless `BW_UI_PNG` is set.
#[test]
fn ui_pictures() {
    use crate::journal::Origin;
    let Some(dir) = std::env::var_os("BW_UI_PNG").map(PathBuf::from) else { return };
    let tmp = TempDir::new("pictures");
    let Some(mut h) = Headless::with_gpu(tmp.path()) else { return };
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/all-components.bitwerk");
    let project = bw_io::load_from_path(&example).unwrap();
    h.app.replace_circuit(project.circuit, project.name, None);
    let ids: Vec<ComponentId> = h.app.circuit.components().map(|c| c.id).collect();
    let label = |(i, id): (usize, &ComponentId)| bw_core::Edit::SetLabel(*id, Some(format!("U{i}").into()));
    let ai = Origin::ai("s1", "Assistant", None);
    h.app.history.open = true;
    h.app.apply_batch(ids.iter().enumerate().map(label).collect(), "Name every part", &ai).unwrap();
    h.app.selection = ids.get(3).copied();
    h.settle();
    h.app.edit_rotate(ids[4]);
    h.pass(vec![]);
    h.picture(&dir.join("labels-fit.png"));
    h.app.camera.zoom = 24.0;
    h.app.camera.center = glam::Vec2::new(14.0, 10.0);
    h.app.drag = Some(crate::canvas::DragState::Component {
        id: ids[3],
        grab: glam::Vec2::ZERO,
        to: h.app.circuit.component(ids[3]).unwrap().pos.offset(3, 2),
    });
    h.picture(&dir.join("labels-near.png"));
    h.app.drag = None;
    h.app.show_labels = false;
    h.picture(&dir.join("labels-hidden.png"));
    // Work left behind by another process, and a label that is taken.
    let mut lost = Headless::in_dir(tmp.path());
    lost.app.path = Some("/Users/someone/Circuits/counter.bitwerk".into());
    let add = bw_core::Edit::AddComponent {
        kind: ComponentKind::Led,
        pos: GridPos::new(0, 0),
        rotation: bw_core::Rotation::R0,
    };
    lost.app.apply_batch(vec![add], "Add an LED", &ai).unwrap();
    lost.app.recovery_finish(false);
    drop(lost);
    h.app.recovery.look_for_lost_work();
    h.ctx.memory_mut(|m| m.request_focus(crate::labels::field_id(ids[3])));
    h.key(Key::Backspace);
    h.pass(vec![Event::Text("1".into())]);
    h.picture(&dir.join("recover.png"));
}
