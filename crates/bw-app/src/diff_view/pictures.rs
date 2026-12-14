//! Other versions of the circuit on the canvas, drawn by the GPU like the
//! live one: their scenes (built on the `bw-diff` thread) and up to two more
//! canvas renderers, made when first needed and given back when the diff
//! closes. Panning and zooming an old version of a large circuit costs the
//! same as the circuit itself.

use std::sync::Arc;

use bw_core::Circuit;
use bw_render::{CanvasRenderer, FrameView, Scene, SymbolStyle};
use egui::Rect;

use super::worker::{Job, Worker};

/// The canvas renderers of other versions, among egui's resources.
struct Renderers(Vec<CanvasRenderer>);

struct Picture {
    circuit: Arc<Circuit>,
    /// `None` while it is being built.
    scene: Option<Box<Scene>>,
}

#[derive(Default)]
pub struct Pictures {
    all: Vec<Picture>,
    /// Renderers asked for and received.
    asked: usize,
    ready: usize,
}

impl Pictures {
    /// Has these versions built, and forgets those that are in neither list.
    pub fn want(
        &mut self,
        wanted: &[Arc<Circuit>],
        shown: &[Arc<Circuit>],
        worker: &mut Worker,
        gpu: Option<&egui_wgpu::RenderState>,
    ) {
        let has = |list: &[Arc<Circuit>], p: &Picture| list.iter().any(|c| Arc::ptr_eq(c, &p.circuit));
        for old in self.all.extract_if(.., |p| !has(wanted, p) && !has(shown, p)) {
            worker.free((old.circuit, old.scene));
        }
        for c in wanted {
            if !self.all.iter().any(|p| Arc::ptr_eq(&p.circuit, c)) {
                worker.send(Job::Scene { circuit: Arc::clone(c) });
                self.all.push(Picture { circuit: Arc::clone(c), scene: None });
            }
        }
        while let Some(gpu) = gpu.filter(|_| self.asked < wanted.len()) {
            self.asked += 1;
            worker.send(Job::Renderer { device: gpu.device.clone(), format: gpu.target_format });
        }
    }

    pub fn built(&mut self, circuit: &Arc<Circuit>, scene: Box<Scene>, worker: &Worker) {
        match self.all.iter_mut().find(|p| Arc::ptr_eq(&p.circuit, circuit)) {
            Some(p) => p.scene = Some(scene),
            None => worker.free(scene),
        }
    }

    pub fn add_renderer(&mut self, renderer: CanvasRenderer, gpu: Option<&egui_wgpu::RenderState>) {
        // Closed while it was being made.
        let Some(gpu) = gpu.filter(|_| self.ready < self.asked) else { return };
        let mut renderers = gpu.renderer.write();
        self.ready += 1;
        match renderers.callback_resources.get_mut::<Renderers>() {
            Some(r) => r.0.push(renderer),
            None => {
                renderers.callback_resources.insert(Renderers(vec![renderer]));
            }
        }
    }

    /// Can all of these be drawn now?
    pub fn are_ready(&self, circuits: &[Arc<Circuit>], gpu: bool) -> bool {
        (!gpu || self.ready >= circuits.len()) && circuits.iter().all(|c| self.scene(c).is_some())
    }

    pub fn scene(&self, circuit: &Arc<Circuit>) -> Option<&Scene> {
        self.all.iter().find(|p| Arc::ptr_eq(&p.circuit, circuit))?.scene.as_deref()
    }

    /// Uploads what renderer `n` needs to draw a version, and returns what
    /// draws it into `rect`. Asks for another frame while it streams.
    #[allow(clippy::too_many_arguments, reason = "what the renderer needs, from one caller")]
    pub fn prepare(
        &mut self,
        n: usize,
        circuit: &Arc<Circuit>,
        gpu: &egui_wgpu::RenderState,
        view: &FrameView,
        style: SymbolStyle,
        ctx: &egui::Context,
        rect: Rect,
    ) -> Option<egui::PaintCallback> {
        let scene = self.all.iter_mut().find(|p| Arc::ptr_eq(&p.circuit, circuit))?.scene.as_deref_mut()?;
        let mut renderer = gpu.renderer.write();
        let r = renderer.callback_resources.get_mut::<Renderers>()?.0.get_mut(n)?;
        r.set_symbol_style(style);
        r.sync_macros(&gpu.device, &gpu.queue, circuit.macros());
        r.prepare(&gpu.device, &gpu.queue, scene, view, None);
        if r.stream_progress().is_some() {
            ctx.request_repaint();
        }
        Some(egui_wgpu::Callback::new_paint_callback(rect, Version(n)))
    }

    /// Gives everything back.
    pub fn close(&mut self, worker: &Worker, gpu: Option<&egui_wgpu::RenderState>) {
        for p in self.all.drain(..) {
            worker.free((p.circuit, p.scene));
        }
        if let Some(gpu) = gpu.filter(|_| self.ready > 0) {
            let old: Option<Renderers> = gpu.renderer.write().callback_resources.remove();
            worker.free(old);
        }
        (self.asked, self.ready) = (0, 0);
    }
}

/// Draws one version; like the canvas's own callback.
struct Version(usize);

impl egui_wgpu::CallbackTrait for Version {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        if let Some(r) = resources.get_mut::<Renderers>().and_then(|r| r.0.get_mut(self.0)) {
            r.submit_culling(device, queue);
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &egui_wgpu::CallbackResources,
    ) {
        if let Some(r) = resources.get::<Renderers>().and_then(|r| r.0.get(self.0)) {
            r.paint(pass);
        }
    }
}
