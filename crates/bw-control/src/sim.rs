//! A private copy to test on, and what an output depends on.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use bw_core::{Circuit, ComponentId, ComponentKind, Edit, MemoryType, PinRef, SwitchMode};
use bw_proto::{ErrorCode, ErrorInfo};
use bw_sim::flatten::{Flat, FlattenCache, Local, NO_HANDLE};
use bw_sim::{CompileStats, Netlist, SimError, SimState};

use crate::error::{invalid, too_large};
use crate::names::Names;

/// Limits of `table`, `bench` and `behaviour_diff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TestLimits {
    /// Rows of a truth table.
    pub rows: usize,
    /// Time for the whole test. Looked at between rows and ticks, and after
    /// the circuit is compiled.
    pub time: Duration,
    /// Outputs read.
    pub outputs: usize,
    /// Clock ticks of a bench, all steps together.
    pub ticks: u64,
    /// Steps of a bench.
    pub steps: usize,
}

impl Default for TestLimits {
    fn default() -> Self {
        Self { rows: 4096, time: Duration::from_secs(5), outputs: 64, ticks: 1_000_000, steps: 10_000 }
    }
}

/// Stops a test that takes too long.
pub(crate) struct Deadline {
    start: Instant,
    time: Duration,
}

impl Deadline {
    pub(crate) fn new(limits: &TestLimits) -> Self {
        Self { start: Instant::now(), time: limits.time }
    }

    pub(crate) fn check(&self, doing: impl FnOnce() -> String) -> Result<(), ErrorInfo> {
        if self.start.elapsed() <= self.time {
            return Ok(());
        }
        let seconds = self.time.as_secs_f32();
        Err(ErrorInfo::new(
            ErrorCode::Timeout,
            format!("the test took longer than {seconds} s and was stopped {}", doing()),
        ))
    }
}

/// `U3`, or `NAND #2 inside U3` for a place within a macro instance.
fn place(names: &Names<'_>, path: &[ComponentId]) -> String {
    let Some((first, inner)) = path.split_first() else { return "an unknown place".into() };
    let outer = names.of(*first);
    let Some(last) = inner.last() else { return outer };
    // Walk down to name the component like its own macro does.
    let mut level = names.circuit().component(*first).map(|c| c.kind);
    for id in inner {
        let Some(ComponentKind::Macro(s)) = level else { break };
        level = names.table().def(s.def).and_then(|d| d.body.component(*id)).map(|c| c.kind);
    }
    let what = level.map_or("component", |k| k.label());
    format!("{what} #{} inside {outer}", last.0)
}

/// A simulation that stopped, with the names the AI knows.
pub(crate) fn explain_sim(names: &Names<'_>, e: &SimError) -> ErrorInfo {
    match e {
        SimError::RaceCondition { path, .. } => {
            invalid(format!("the circuit keeps changing and never settles, at {}", place(names, path)))
                .with_hint("a signal feeds back into itself; look for a loop without a flip-flop")
        }
        SimError::BusContention { drivers, .. } => {
            let mut who: Vec<String> = drivers.iter().map(|p| place(names, p)).collect();
            who.dedup();
            invalid(format!("bus conflict: {} drive the same net at the same time", crate::listed(&who, 6)))
                .with_hint("only one tri-state output of a net may be enabled at a time")
        }
        SimError::TooLarge => too_large("the circuit is too large to simulate"),
    }
}

/// Compiles and resets. Cost: the whole circuit with its macros expanded.
pub(crate) fn start(circuit: &Circuit) -> Result<SimState, SimError> {
    let mut sim = SimState::new(Netlist::compile(circuit)?, circuit);
    sim.reset()?;
    Ok(sim)
}

/// Everything some outputs depend on.
#[derive(Debug, Default)]
pub(crate) struct Cone {
    /// Components of the main circuit in it.
    pub components: BTreeSet<ComponentId>,
    /// Switches of the main circuit in it.
    pub switches: BTreeSet<ComponentId>,
    /// Something that remembers or changes by itself.
    pub sequential: Option<String>,
    /// Components of the main circuit on a feedback loop.
    pub feedback: Vec<String>,
}

impl Cone {
    /// Refuses circuits whose outputs depend on more than their inputs.
    pub(crate) fn check_combinational(&self) -> Result<(), ErrorInfo> {
        let why = if let Some(s) = &self.sequential {
            format!("the outputs depend on {s}, so the same inputs can give different outputs")
        } else if !self.feedback.is_empty() {
            format!("there is a feedback loop through {}, which can remember a value", crate::listed(&self.feedback, 6))
        } else {
            return Ok(());
        };
        Err(ErrorInfo::new(ErrorCode::Unsupported, format!("a truth table is not possible: {why}"))
            .with_hint("use `bwerk bench` with set, tick and expect steps"))
    }
}

/// Follows signals back from these outputs (component, output number) of
/// the main circuit, through macros. Cost: the whole circuit with its
/// macros expanded (like a compilation).
pub(crate) fn cone(names: &Names<'_>, outputs: &[(ComponentId, u8)]) -> Result<Cone, ErrorInfo> {
    let mut flat = Flat::expand(names.circuit(), &mut FlattenCache::default(), &mut CompileStats::default())
        .map_err(|e| explain_sim(names, &e))?;
    // Which primitives drive each net.
    let mut drivers: HashMap<u32, Vec<u32>> = HashMap::new();
    for i in 0..u32::try_from(flat.prims.len()).unwrap_or(u32::MAX) {
        let Some(kind) = flat.prims.get(i as usize).map(|p| p.kind) else { continue };
        for pin in kind.input_count()..kind.pin_count() {
            if let Some(net) = net_of(&mut flat, i, pin) {
                drivers.entry(net).or_default().push(i);
            }
        }
    }
    let state = vec![State::New; flat.prims.len()];
    let mut s = Search { names, flat, drivers, state, cone: Cone::default() };
    s.keep_through();
    for &(id, k) in outputs {
        for root in s.drivers_of_output(id, k) {
            s.follow(root);
        }
    }
    Ok(s.cone)
}

/// The net of a pin of a primitive, if it is wired.
fn net_of(flat: &mut Flat, prim: u32, pin: u8) -> Option<u32> {
    let first = *flat.pin_start.get(prim as usize)? as usize;
    let handle = *flat.pin_handle.get(first + usize::from(pin))?;
    (handle != NO_HANDLE).then(|| flat.find(handle))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    /// On the path being followed.
    Open,
    Done,
}

/// A primitive on the path being followed.
struct Step {
    prim: u32,
    /// The component of the main circuit it is or belongs to.
    outer: ComponentId,
    /// Drivers of its inputs still to follow.
    next: Vec<u32>,
}

struct Search<'n> {
    names: &'n Names<'n>,
    flat: Flat,
    /// Primitives that drive each net.
    drivers: HashMap<u32, Vec<u32>>,
    state: Vec<State>,
    cone: Cone,
}

impl Search<'_> {
    /// Ports of the macro instance `id` of the main circuit: their nets.
    fn ports(&mut self, id: ComponentId) -> Vec<u32> {
        let scope = self.flat.child.get(&(0, id)).and_then(|&s| self.flat.scopes.get(s as usize));
        let handles = scope.map(|s| s.ports.clone()).unwrap_or_default();
        handles.into_iter().map(|h| self.flat.find(h)).collect()
    }

    /// Instances with an input wired straight to an output are part of a
    /// net rather than of a path, so they always stay.
    fn keep_through(&mut self) {
        let Some(instances) = self.flat.scopes.first().map(|s| s.template.insts.clone()) else { return };
        for inst in instances {
            let ports = self.ports(inst.id);
            let (ins, outs) = ports.split_at(usize::from(inst.inputs).min(ports.len()));
            let ins: HashSet<u32> = ins.iter().copied().collect();
            if outs.iter().any(|o| ins.contains(o)) {
                self.cone.components.insert(inst.id);
            }
        }
    }

    /// Everything that drives the net of an output: that output, and the
    /// others if it is a bus.
    fn drivers_of_output(&mut self, id: ComponentId, k: u8) -> Vec<u32> {
        let local = self.flat.scopes.first().and_then(|s| s.template.local.get(&id).copied());
        match local {
            Some(Local::Prim(i)) => {
                let pin = self.flat.prims.get(i as usize).and_then(|p| p.kind.input_count().checked_add(k));
                let wired = pin.and_then(|pin| net_of(&mut self.flat, i, pin));
                wired.and_then(|n| self.drivers.get(&n)).cloned().unwrap_or_else(|| vec![i])
            }
            Some(Local::Inst(_)) => {
                self.cone.components.insert(id);
                let inputs = match self.names.circuit().component(id).map(|c| c.kind) {
                    Some(ComponentKind::Macro(s)) => s.inputs,
                    _ => return Vec::new(),
                };
                let net = self.ports(id).get(usize::from(inputs) + usize::from(k)).copied();
                net.and_then(|n| self.drivers.get(&n)).cloned().unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// Depth first from `root`, remembering the path to find loops.
    fn follow(&mut self, root: u32) {
        let mut path: Vec<Step> = Vec::new();
        let mut enter = Some(root);
        loop {
            match enter.take().map(|i| (i, self.state.get(i as usize).copied().unwrap_or(State::Done))) {
                Some((i, State::New)) => path.extend(self.open(i)),
                Some((i, State::Open)) if self.cone.feedback.is_empty() => {
                    let from = path.iter().position(|s| s.prim == i).unwrap_or(0);
                    let mut on_loop: Vec<ComponentId> = path.iter().skip(from).map(|s| s.outer).collect();
                    on_loop.dedup();
                    self.cone.feedback = on_loop.iter().map(|&id| self.names.of(id)).collect();
                }
                _ => {}
            }
            // Go on with the next driver of the innermost primitive.
            let Some(step) = path.last_mut() else { return };
            enter = step.next.pop();
            if enter.is_none() {
                if let Some(s) = self.state.get_mut(step.prim as usize) {
                    *s = State::Done;
                }
                path.pop();
            }
        }
    }

    /// Adds a primitive to the cone and lists what drives it.
    fn open(&mut self, i: u32) -> Option<Step> {
        *self.state.get_mut(i as usize)? = State::Open;
        let prim = self.flat.prims.get(i as usize)?;
        let (kind, in_main, id) = (prim.kind, prim.scope == 0, prim.id);
        let outer = if in_main { id } else { *self.flat.prim_path(i as usize).first()? };
        self.cone.components.insert(outer);
        let remembers = match kind {
            ComponentKind::FlipFlop { .. } => Some("a flip-flop"),
            ComponentKind::Memory { ty: MemoryType::Ram, .. } => Some("a ram"),
            ComponentKind::Clock { .. } | ComponentKind::SeqGen { .. } => Some("a clock"),
            ComponentKind::Switch { mode: SwitchMode::Pulse, .. } => Some("a pulse input"),
            _ => None,
        };
        let mut next = Vec::new();
        if let Some(what) = remembers {
            // This ends the search here: the answer is no anyway.
            let name = self.names.of(outer);
            let place = if in_main { format!("{what} ({name})") } else { format!("{what} inside {name}") };
            self.cone.sequential.get_or_insert(place);
        } else {
            for pin in 0..kind.input_count() {
                let wired = net_of(&mut self.flat, i, pin);
                next.extend(wired.and_then(|n| self.drivers.get(&n)).into_iter().flatten());
            }
            next.sort_unstable();
            next.dedup();
        }
        if in_main && matches!(kind, ComponentKind::Switch { .. }) {
            self.cone.switches.insert(id);
        }
        Some(Step { prim: i, outer, next })
    }
}

/// The same circuit with only these components, so that a fault elsewhere
/// does not stop a test. What they have in common stays connected, also
/// where the wires ran through a pin of a component that is gone. Cost: a
/// pass over the circuit.
pub(crate) fn only(circuit: &Circuit, keep: &BTreeSet<ComponentId>) -> Circuit {
    let mut c = circuit.clone();
    let gone: Vec<ComponentId> = c.components().map(|k| k.id).filter(|id| !keep.contains(id)).collect();
    for id in gone {
        // Exists: it was just listed.
        let _ = c.apply(&Edit::RemoveComponent(id));
    }
    let nets = circuit.nets();
    for i in 0..nets.len() {
        let mut pins = nets.net(i).iter().copied().filter(|p| keep.contains(&p.component));
        let Some(first) = pins.next() else { continue };
        let mut joined: HashSet<PinRef> = c.net_pins(first).into_iter().collect();
        for p in pins {
            if !joined.contains(&p) {
                // Were on one net before, so this is allowed.
                let _ = c.connect(first, p, Vec::new());
                joined.extend(c.net_pins(p));
            }
        }
    }
    c
}

/// Sets a switch of a private copy before it is compiled.
pub(crate) fn preset_switch(c: &mut Circuit, id: ComponentId, level: bool) {
    if let Some(ComponentKind::Switch { mode, .. }) = c.component(id).map(|k| k.kind) {
        let _ = c.apply(&Edit::SetKind(id, ComponentKind::Switch { on: level, mode }));
    }
}
