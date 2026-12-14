//! Threads of the visual diff, started when first needed:
//! * `bw-diff` compares circuits, builds the scenes of older versions and
//!   the pictures of chat cards, and frees what is no longer shown (large
//!   circuits take milliseconds);
//! * `bw-behaviour` compares truth tables. It may take seconds, so it is a
//!   thread of its own and there is only one at a time.
//!
//! Answers carry the ticket of their request: [`super::DiffView`] drops
//! those it no longer waits for.

use std::sync::Arc;
use std::time::Duration;

use bw_control::behaviour::BehaviourDiff;
use bw_core::Circuit;
use bw_render::{CanvasRenderer, Scene};
use crossbeam_channel::{Receiver, Sender, unbounded};

use super::card::Drawing;
use super::comparison::Comparison;

/// Limits of the truth table comparison.
const ROWS: usize = 4_096;
const TIME: Duration = Duration::from_secs(4);
/// Components, with macros expanded, from which it is not even tried.
const MAX_FLAT: u64 = 20_000;

pub enum Job {
    /// Only the newest comparison of each `slot` is made.
    Compare {
        ticket: u64,
        slot: Slot,
        before: Arc<Circuit>,
        after: Arc<Circuit>,
    },
    Scene {
        circuit: Arc<Circuit>,
    },
    Renderer {
        device: wgpu::Device,
        format: wgpu::TextureFormat,
    },
    Card {
        before: Arc<Circuit>,
        after: Arc<Circuit>,
        reply: Sender<Arc<Drawing>>,
    },
    Free(Box<dyn Send>),
}

/// Which comparison of a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The whole change.
    Whole,
    /// One step of it.
    Step,
}

pub enum Done {
    Compared { ticket: u64, slot: Slot, comparison: Arc<Comparison> },
    Scene { circuit: Arc<Circuit>, scene: Box<Scene> },
    Renderer(Box<CanvasRenderer>),
    Behaviour { ticket: u64, result: Result<BehaviourDiff, String> },
}

pub struct Worker {
    ctx: egui::Context,
    jobs: Option<Sender<Job>>,
    done: (Sender<Done>, Receiver<Done>),
}

impl Worker {
    pub fn new(ctx: &egui::Context) -> Self {
        Self { ctx: ctx.clone(), jobs: None, done: unbounded() }
    }

    /// Has anything been asked of it yet?
    #[cfg(test)]
    pub fn is_started(&self) -> bool {
        self.jobs.is_some()
    }

    pub fn send(&mut self, job: Job) {
        if self.jobs.is_none() {
            let (tx, rx) = unbounded();
            let (done, ctx) = (self.done.0.clone(), self.ctx.clone());
            match std::thread::Builder::new().name("bw-diff".into()).spawn(move || run(&rx, &done, &ctx)) {
                Ok(_) => self.jobs = Some(tx),
                Err(e) => {
                    tracing::error!("no thread to compare circuits: {e}");
                    return;
                }
            }
        }
        if let Some(tx) = &self.jobs {
            let _ = tx.send(job);
        }
    }

    /// Frees something large on the worker, if it runs.
    pub fn free(&self, old: impl Send + 'static) {
        if let Some(tx) = &self.jobs {
            let _ = tx.send(Job::Free(Box::new(old)));
        }
    }

    /// Compares the truth tables on a thread of its own.
    pub fn behaviour(&self, ticket: u64, before: Arc<Circuit>, after: Arc<Circuit>) {
        let (done, ctx) = (self.done.0.clone(), self.ctx.clone());
        let work = move || {
            let result = behaviour(&before, &after);
            let _ = done.send(Done::Behaviour { ticket, result });
            ctx.request_repaint();
        };
        if let Err(e) = std::thread::Builder::new().name("bw-behaviour".into()).spawn(work) {
            let result = Err(format!("The comparison could not be started: {e}"));
            let _ = self.done.0.send(Done::Behaviour { ticket, result });
        }
    }

    pub fn poll(&self) -> Option<Done> {
        self.done.1.try_recv().ok()
    }
}

fn run(jobs: &Receiver<Job>, done: &Sender<Done>, ctx: &egui::Context) {
    while let Ok(first) = jobs.recv() {
        let mut batch = vec![first];
        batch.extend(jobs.try_iter());
        // A newer comparison makes the older ones of its slot pointless.
        let newest = |slot: Slot| {
            batch.iter().rposition(|j| matches!(j, Job::Compare { slot: s, .. } if *s == slot)).unwrap_or(usize::MAX)
        };
        let keep = [newest(Slot::Whole), newest(Slot::Step)];
        // What is on the canvas comes before the cards of the chat.
        let (cards, rest): (Vec<_>, Vec<_>) =
            batch.into_iter().enumerate().partition(|(_, j)| matches!(j, Job::Card { .. }));
        for (i, job) in rest.into_iter().chain(cards) {
            let answer = match job {
                Job::Compare { .. } if !keep.contains(&i) => continue,
                Job::Compare { ticket, slot, before, after } => {
                    let comparison = Arc::new(Comparison::build(&before, &after));
                    Done::Compared { ticket, slot, comparison }
                }
                Job::Scene { circuit } => {
                    let scene = Box::new(Scene::build(&circuit, 0));
                    Done::Scene { circuit, scene }
                }
                Job::Renderer { device, format } => {
                    let samples = u32::from(crate::app::MSAA_SAMPLES);
                    Done::Renderer(Box::new(CanvasRenderer::new(&device, format, samples)))
                }
                Job::Card { before, after, reply } => {
                    let drawing = Arc::new(Drawing::build(&Comparison::build(&before, &after)));
                    let _ = reply.send(drawing);
                    ctx.request_repaint();
                    continue;
                }
                Job::Free(old) => {
                    drop(old);
                    continue;
                }
            };
            if done.send(answer).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    }
}

/// The truth tables of both versions compared, or why they cannot be.
pub fn behaviour(before: &Circuit, after: &Circuit) -> Result<BehaviourDiff, String> {
    if before.flat_size().max(after.flat_size()) > MAX_FLAT {
        return Err(format!("The circuit is too large: this works up to {MAX_FLAT} components."));
    }
    let limits = bw_control::TestLimits { rows: ROWS, time: TIME, ..Default::default() };
    bw_control::behaviour_diff(before, after, &limits).map(|a| a.data).map_err(|e| sentence(&e.message))
}

/// A message of `bw-control` as a sentence of its own.
fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
    let end = if message.ends_with('.') { "" } else { "." };
    format!("{first}{}{end}", chars.as_str())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::many_single_char_names, reason = "short test fixtures")]
    use super::*;
    use bw_core::{ComponentKind, GateOp, GridPos, PinRef, Rotation, SwitchMode};
    use std::time::Instant;

    fn wait(w: &Worker) -> Done {
        let start = Instant::now();
        loop {
            if let Some(d) = w.poll() {
                return d;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "no answer");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn two_switches(op: GateOp, clocked: bool) -> Circuit {
        let mut c = Circuit::new();
        let mut add = |kind, x, y| c.add_component(kind, GridPos::new(x, y), Rotation::R0).expect("room");
        let switch = ComponentKind::Switch { on: false, mode: SwitchMode::Toggle };
        let a = add(switch, 0, 0);
        let b = add(if clocked { ComponentKind::Clock { half_period: 2 } } else { switch }, 0, 10);
        let (g, l) = (add(ComponentKind::Gate { op, inputs: 2 }, 10, 0), add(ComponentKind::Led, 20, 0));
        let pin = |component, pin| PinRef { component, pin };
        for (from, to) in [(pin(a, 0), pin(g, 0)), (pin(b, 0), pin(g, 1)), (pin(g, 2), pin(l, 0))] {
            c.connect(from, to, vec![]).expect("free");
        }
        c
    }

    #[test]
    fn only_the_newest_comparison_is_made() {
        let ctx = egui::Context::default();
        let mut w = Worker::new(&ctx);
        assert!(!w.is_started());
        // Keeps the thread busy while the others arrive.
        let large = Arc::new(bw_core::stress::generate(20_000).expect("valid"));
        w.send(Job::Scene { circuit: large });
        let c = Arc::new(Circuit::new());
        for ticket in 1..=5 {
            let (before, after) = (Arc::clone(&c), Arc::clone(&c));
            w.send(Job::Compare { ticket, slot: Slot::Whole, before, after });
        }
        assert!(matches!(wait(&w), Done::Scene { .. }));
        let mut tickets = Vec::new();
        while tickets.last() != Some(&5) {
            if let Done::Compared { ticket, .. } = wait(&w) {
                tickets.push(ticket);
            }
        }
        assert!(tickets.len() <= 2, "{tickets:?}");
    }

    #[test]
    fn behaviour_gives_the_rows_that_differ_or_a_clear_reason() {
        let (and, or) = (two_switches(GateOp::And, false), two_switches(GateOp::Or, false));
        let d = behaviour(&and, &or).expect("comparable");
        assert_eq!((d.rows, d.changed.len()), (4, 2));
        assert_eq!(behaviour(&and, &and).expect("comparable").changed.len(), 0);
        let clocked = two_switches(GateOp::And, true);
        let e = behaviour(&and, &clocked).expect_err("clocked");
        assert!(e.starts_with(|c: char| c.is_uppercase()) && e.ends_with('.'), "{e}");
        let large = bw_core::stress::generate(30_000).expect("valid");
        assert!(behaviour(&large, &large).expect_err("large").contains("too large"));
    }
}
