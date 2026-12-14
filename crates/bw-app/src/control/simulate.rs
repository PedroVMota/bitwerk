//! The visible simulation: run, pause, step, switches and live values.
//!
//! A command is answered when the simulator has carried it out: its number
//! (see [`bw_sim::SimHandle::submit`]) is reached in a snapshot. Values are
//! read the same way, so they include everything that was done before.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_control::Names;
use bw_control::probe::Level;
use bw_core::{Circuit, ComponentId, ComponentKind};
use bw_proto::{ErrorCode, ErrorInfo, SimAction};
use bw_sim::{Command, RunState, SimError, Snapshot, engine};
use serde_json::json;

use super::gate::Ticket;
use super::{Control, Waiting, off_thread};
use crate::app::BitwerkApp;

/// Most components named in a message.
const MAX_NAMES: usize = 6;
/// Longest wait for the first tick after `run`.
const FIRST_TICK: Duration = Duration::from_millis(400);

/// Gets the command back with the simulator's state after it.
type Then = Box<dyn FnOnce(&mut BitwerkApp, Ticket, &Arc<Snapshot>)>;

/// A command that waits for the simulator.
pub(super) struct SimWait {
    /// Number of the command that must have taken effect.
    number: u64,
    /// The main circuit must be the one that is mapped (see `SetView`).
    root: bool,
    /// After `run`: the first tick shows most mistakes of a circuit, so the
    /// reply waits for it, until then at the latest.
    first_tick: Option<(u64, Instant)>,
    ticket: Ticket,
    then: Then,
}

impl SimWait {
    pub(super) fn is_over(&self) -> bool {
        self.ticket.cancelled()
    }
}

/// `U3`, or `NAND #2 inside U3` for a place within a macro instance.
fn place(names: &Names<'_>, path: &[ComponentId]) -> String {
    let Some((first, inner)) = path.split_first() else { return "an unknown place".into() };
    match inner.last() {
        None => names.of(*first),
        Some(last) => format!("#{} inside {}", last.0, names.of(*first)),
    }
}

/// Why the simulation stopped, with the names the AI knows.
fn explain(circuit: &Circuit, e: &SimError) -> String {
    let names = Names::new(circuit);
    match e {
        SimError::RaceCondition { path, .. } => format!(
            "the circuit keeps changing and never settles, at {}; look for a loop without a flip-flop",
            place(&names, path)
        ),
        SimError::BusContention { drivers, .. } => {
            let mut who: Vec<String> = drivers.iter().take(MAX_NAMES).map(|p| place(&names, p)).collect();
            who.dedup();
            if drivers.len() > MAX_NAMES {
                who.push(format!("{} more", drivers.len() - MAX_NAMES));
            }
            format!("bus conflict: {} drive the same net at the same time", who.join(", "))
        }
        SimError::TooLarge => "the circuit is too large to simulate".into(),
    }
}

/// `running, tick 12`, or why it stopped.
pub(super) fn state_text(circuit: &Circuit, snap: &Snapshot) -> String {
    match (&snap.error, snap.state) {
        (Some(e), _) => {
            format!("stopped by an error: {}. After fixing it, start it with `bwerk sim run`", explain(circuit, e))
        }
        (None, RunState::Stopped) => "stopped".into(),
        (None, RunState::Running) => format!("running, tick {}", snap.tick),
        (None, RunState::Paused) => format!("paused at tick {}", snap.tick),
        (None, RunState::Halted) => "halted; start it with `bwerk sim run`".into(),
    }
}

fn word(state: RunState) -> &'static str {
    match state {
        RunState::Stopped => "stopped",
        RunState::Running => "running",
        RunState::Paused => "paused",
        RunState::Halted => "halted",
    }
}

fn data(snap: &Snapshot) -> serde_json::Value {
    json!({ "state": word(snap.state), "tick": snap.tick, "error": snap.error.as_ref().map(ToString::to_string) })
}

/// Level of every output that drives a net. Cost: all nets.
fn levels(snap: &Snapshot) -> HashMap<(ComponentId, u8), u8> {
    let mut levels = HashMap::with_capacity(snap.net_map.pins.len());
    for (net, range) in snap.net_map.start.windows(2).enumerate() {
        let pins = match *range {
            [from, to] => snap.net_map.pins.get(from as usize..to as usize),
            _ => None,
        };
        for pin in pins.unwrap_or_default() {
            levels.insert(*pin, snap.level(net));
        }
    }
    levels
}

fn not_for_drafts() -> ErrorInfo {
    ErrorInfo::new(ErrorCode::Unsupported, "a proposal is open, and only the real circuit is simulated")
        .with_hint("test the proposal with `bwerk table` or `bwerk bench`")
}

impl Control {
    fn has_draft(&self, session: &str) -> bool {
        self.draft.as_ref().is_some_and(|d| d.session == session)
    }
}

impl BitwerkApp {
    /// Goes on with `then` when the simulator has carried out everything
    /// sent so far and, with `root`, maps the main circuit.
    fn when_simulated(
        &mut self,
        ticket: Ticket,
        number: u64,
        root: bool,
        then: impl FnOnce(&mut Self, Ticket, &Arc<Snapshot>) + 'static,
    ) {
        let wait = SimWait { number, root, first_tick: None, ticket, then: Box::new(then) };
        self.control.waiting.push(Waiting::Sim(wait));
        // It may have been faster than we are.
        self.egui_ctx.request_repaint();
    }

    /// Carries on if the simulator is there. Gives the wait back if not.
    pub(super) fn sim_ready(&mut self, mut wait: SimWait) -> Option<SimWait> {
        let snap = self.sim.snapshot();
        if snap.processed < wait.number {
            return Some(wait);
        }
        if let Some((tick, until)) = wait.first_tick
            && snap.state == RunState::Running
            && snap.tick <= tick
        {
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                self.egui_ctx.request_repaint_after(left);
                return Some(wait);
            }
        }
        if wait.root && snap.view.as_ref().is_none_or(|v| !v.is_empty()) {
            // The user looks inside a macro. Ask for the main circuit, only
            // until the values were read.
            wait.number = self.sim.submit(Command::SetView(Vec::new()));
            return Some(wait);
        }
        if wait.root && !self.levels.is_empty() {
            self.send_view();
        }
        self.stamp(&mut wait.ticket);
        (wait.then)(self, wait.ticket, &snap);
        None
    }

    /// The number of a command that changes nothing: what was sent before it
    /// has taken effect when it has.
    fn sim_barrier(&self) -> u64 {
        self.sim.submit(Command::SetTickRate(self.tick_rate()))
    }

    pub(super) fn sim_request(&mut self, ticket: Ticket, action: SimAction) {
        if let Some(e) = self.may_change(&ticket.session) {
            return ticket.refuse(e);
        }
        let state = self.sim.snapshot().state;
        let command = match action {
            SimAction::Run => Command::Run,
            SimAction::Pause if state != RunState::Running => {
                let error =
                    ErrorInfo::new(ErrorCode::Invalid, format!("the simulation is {}, not running", word(state)));
                return ticket.refuse(error);
            }
            SimAction::Pause => Command::SetPaused(true),
            SimAction::Stop => Command::Stop,
            SimAction::Step { .. } if state == RunState::Running => {
                let error = ErrorInfo::new(ErrorCode::Invalid, "the simulation is running");
                return ticket.refuse(error.with_hint("pause it first: `bwerk sim pause`"));
            }
            SimAction::Step { ticks } if ticks == 0 || ticks > engine::MAX_STEP_TICKS => {
                let message = format!("a step has 1 to {} ticks", engine::MAX_STEP_TICKS);
                return ticket.refuse(ErrorInfo::new(ErrorCode::Invalid, message));
            }
            SimAction::Step { ticks } => Command::StepTicks(ticks),
            SimAction::Speed { hz } => {
                self.set_tick_rate(f64::from(hz));
                Command::SetTickRate(self.tick_rate())
            }
        };
        let tick = self.sim.snapshot().tick;
        let number = self.sim.submit(command);
        self.when_simulated(ticket, number, false, move |app, ticket, snap| {
            let mut text = format!("Simulation: {}", state_text(&app.circuit, snap));
            if let SimAction::Speed { .. } = action {
                text = format!("Speed: {} ticks per second. {text}", app.tick_rate());
            }
            ticket.answer(text, data(snap));
        });
        if action == SimAction::Run
            && let Some(Waiting::Sim(wait)) = self.control.waiting.last_mut()
        {
            wait.first_tick = Some((tick, Instant::now() + FIRST_TICK));
        }
    }

    pub(super) fn switch_request(&mut self, mut ticket: Ticket, target: &str, on: bool) {
        if let Some(e) = self.may_change(&ticket.session) {
            return ticket.refuse(e);
        }
        if self.control.has_draft(&ticket.session) {
            return ticket.refuse(not_for_drafts());
        }
        if self.control.access() == super::Access::Review {
            return ticket.refuse(
                ErrorInfo::new(ErrorCode::Denied, "the user wants to review every change first")
                    .with_hint("test on a private copy with `bwerk table` or `bwerk bench`"),
            );
        }
        let names = Names::new(&self.circuit);
        let found = names.component(target).and_then(|id| match self.circuit.component(id).map(|c| c.kind) {
            Some(ComponentKind::Switch { on, mode }) => Ok((id, on, mode)),
            Some(k) => {
                Err(ErrorInfo::new(ErrorCode::Invalid, format!("{target} is a {}, not a switch", names.word(&k))))
            }
            None => Err(ErrorInfo::new(ErrorCode::NotFound, format!("there is no component {target}"))),
        });
        let (id, was, mode) = match found {
            Ok(found) => found,
            Err(e) => return ticket.refuse(e),
        };
        if ticket.cancelled() {
            return;
        }
        if was != on {
            let origin = self.origin_of_session(&ticket.session);
            self.recovery_note_ai_edit();
            if let Err(e) = self.toggle_root_switch_as(id, on, mode, &origin) {
                return ticket.refuse(ErrorInfo::new(ErrorCode::Invalid, e.to_string()));
            }
        }
        let target = target.to_owned();
        self.stamp(&mut ticket);
        let number = self.sim_barrier();
        self.when_simulated(ticket, number, false, move |app, ticket, snap| {
            let state = state_text(&app.circuit, snap);
            ticket.answer(format!("{target} is {}. Simulation: {state}", if on { "on" } else { "off" }), data(snap));
        });
    }

    /// Calls `f` on a worker thread with the values of the simulation, or
    /// without if there are none (it is stopped, or a proposal is open).
    pub(super) fn when_values_are_known(
        &mut self,
        ticket: Ticket,
        f: impl FnOnce(Ticket, Arc<Circuit>, Option<Level<'_>>) + Send + 'static,
    ) {
        if self.control.has_draft(&ticket.session) || self.sim.snapshot().state == RunState::Stopped {
            let circuit = self.circuit_for(&ticket.session);
            return off_thread(move || f(ticket, circuit, None));
        }
        let number = self.sim_barrier();
        self.when_simulated(ticket, number, true, move |app, ticket, snap| {
            let (circuit, snap) = (Arc::clone(&app.circuit), Arc::clone(snap));
            off_thread(move || {
                let levels = levels(&snap);
                f(ticket, circuit, Some(&|id, k| levels.get(&(id, k)).copied()));
            });
        });
    }

    pub(super) fn read_request(&mut self, ticket: Ticket, targets: Vec<String>) {
        if self.control.has_draft(&ticket.session) {
            return ticket.refuse(not_for_drafts());
        }
        let stopped = || {
            ErrorInfo::new(ErrorCode::Invalid, "the simulation is stopped, so there are no values")
                .with_hint("test with `bwerk table` or `bwerk bench`, or start it with `bwerk sim run`")
        };
        if let Some(e) = &self.sim.snapshot().error {
            let message = format!("the simulation was stopped by an error: {}", explain(&self.circuit, e));
            let error = ErrorInfo::new(ErrorCode::Invalid, message);
            return ticket.refuse(error.with_hint("after fixing it, start it with `bwerk sim run`"));
        }
        self.when_values_are_known(ticket, move |ticket, circuit, live| {
            let Some(live) = live else { return ticket.refuse(stopped()) };
            match bw_control::read(&circuit, &targets, live) {
                Ok(a) => {
                    let result = a.json();
                    ticket.answer(a.text, result);
                }
                Err(e) => ticket.refuse(e),
            }
        });
    }
}
