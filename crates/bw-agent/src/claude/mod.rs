//! Claude Code in a hidden terminal.
//!
//! - [`launch`] prepares the files and options;
//! - [`machine`] decides what everything means, without doing anything;
//! - [`input`] types messages, [`hook`] and [`screen`] read what Claude says;
//! - this file does what the machine asks for.
//!
//! Nothing here accepts a question of Claude for the user: trust and login
//! are answered in the terminal, and approvals in the chat.

mod hook;
mod input;
mod launch;
mod machine;
mod screen;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bw_term::{Signal, Size, SpawnOptions, Terminal};
use crossbeam_channel::RecvTimeoutError;

pub use input::FIRST_LINE;
pub use launch::MINIMUM_VERSION;

use crate::backend::{Backend, Command, Driver, Session};
use crate::hooks::HookReply;
use crate::types::{AgentEvent, Capabilities, FailureReason, TerminalUse};
use hook::HookEvent;
use input::{Progress, Typing};
use launch::Launcher;
use machine::{Effect, HookId, Input, Launch, Machine};
use screen::ScreenView;

/// Size until the terminal is shown.
const SIZE: Size = Size { cols: 120, rows: 40 };
const SCROLLBACK: usize = 2000;
/// How often time limits and the screen are checked while they matter.
const WATCH_TICK: Duration = Duration::from_millis(250);
const IDLE_TICK: Duration = Duration::from_secs(5);
/// Claude shows a moving sign while it works, so silence means that the end
/// of a turn got lost.
const QUIET_LIMIT: Duration = Duration::from_secs(30);
/// Everything that belongs to a closed terminal ends within this time.
const CLOSE_LIMIT: Duration = Duration::from_secs(6);

/// Settings of Claude Code that apply to every session.
#[derive(Debug, Clone, Default)]
pub struct Claude {
    /// The program the user chose; otherwise it is searched.
    pub program: Option<PathBuf>,
    /// Model name or alias; otherwise the user's default.
    pub model: Option<String>,
}

/// The backend for Claude Code.
pub type ClaudeTerminal = Backend<Claude>;

impl Driver for Claude {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status_events: true,
            approvals: true,
            interrupt: true,
            resume: true,
            images: false,
            terminal: TerminalUse::Hidden,
        }
    }

    fn run(self, session: Session) -> Option<u32> {
        let link = &session.link;
        let prepared =
            Launcher::prepare(self.program.as_deref(), self.model.as_deref(), &session.options, &|| link.stopping());
        let launcher = match prepared {
            Ok(launcher) => launcher,
            Err((reason, detail)) => {
                link.emit(AgentEvent::Failed { reason, detail });
                return None;
            }
        };
        if link.stopping() {
            return None;
        }
        let names = launcher.environment.removed.clone();
        if !names.is_empty() {
            link.emit(AgentEvent::VariablesRemoved { names });
        }
        Running::new(&session, &launcher).run()
    }
}

/// One session of Claude Code while it runs.
struct Running<'a> {
    session: &'a Session,
    launcher: &'a Launcher,
    machine: Machine,
    terminal: Option<Arc<Terminal>>,
    /// Replaced terminals that are still closing.
    old: Vec<Arc<Terminal>>,
    /// Whether the thread wants to hear about every change of the screen.
    watching: Arc<AtomicBool>,
    typing: Option<Typing>,
    replies: HashMap<HookId, HookReply>,
    last_hook: HookId,
    /// Last change of the screen, and when it was noticed; `None` once the
    /// silence after it was reported.
    seen: (u64, Option<Instant>),
    exit_code: Option<u32>,
    /// A start failed for good.
    ended: bool,
}

impl<'a> Running<'a> {
    fn new(session: &'a Session, launcher: &'a Launcher) -> Self {
        let now = Instant::now();
        Self {
            session,
            launcher,
            machine: Machine::new(launcher.first(), now),
            terminal: None,
            old: Vec::new(),
            watching: Arc::new(AtomicBool::new(true)),
            typing: None,
            replies: HashMap::new(),
            last_hook: 0,
            seen: (0, Some(now)),
            exit_code: None,
            ended: false,
        }
    }

    fn run(mut self) -> Option<u32> {
        self.launch(self.launcher.first());
        while !self.ended {
            match self.session.commands.recv_timeout(self.tick()) {
                Ok(command) => self.command(command),
                Err(RecvTimeoutError::Timeout) => {}
                // Cannot happen: the session holds a sender itself.
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.type_on();
            self.look();
            self.check_exit();
        }
        self.session.link.set_terminal(None);
        for terminal in self.old.iter().chain(&self.terminal) {
            terminal.close();
        }
        for terminal in self.old.iter().chain(&self.terminal) {
            if !terminal.wait_closed(CLOSE_LIMIT) {
                tracing::warn!("a terminal did not close in time");
            }
        }
        self.exit_code
    }

    fn tick(&self) -> Duration {
        let mut tick = if self.machine.watches_screen() { WATCH_TICK } else { IDLE_TICK };
        if let Some(typing) = &self.typing {
            tick = tick.min(typing.next().saturating_duration_since(Instant::now()));
        }
        tick
    }

    /// Starts Claude, in place of the terminal that runs now.
    fn launch(&mut self, launch: Launch) {
        self.typing = None;
        if let Some(terminal) = self.terminal.take() {
            terminal.close();
            self.old.push(terminal);
        }
        let watching = Arc::clone(&self.watching);
        let wake = self.session.link.terminal_wake(self.session.own.clone(), move |signal| {
            signal == Signal::Exited || watching.load(Ordering::Acquire)
        });
        let options = SpawnOptions {
            program: self.launcher.program().to_owned(),
            args: self.launcher.arguments(launch),
            env: self.launcher.environment.variables.clone(),
            cwd: self.launcher.folder(launch).to_owned(),
            size: SIZE,
            scrollback: SCROLLBACK,
        };
        match Terminal::spawn(&options, wake) {
            Ok(terminal) => {
                let terminal = Arc::new(terminal);
                self.session.link.set_terminal(Some(Arc::clone(&terminal)));
                self.terminal = Some(terminal);
                self.seen = (0, Some(Instant::now()));
            }
            Err(e) => {
                let (reason, detail) = (FailureReason::CannotStart, e.to_string());
                self.session.link.emit(AgentEvent::Failed { reason, detail });
                self.ended = true;
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Send { id, message } => {
                let context = message.context();
                self.step(Input::Send { id, text: message.text, context });
            }
            Command::Interrupt => self.step(Input::Interrupt),
            Command::Answer { id, answer } => self.step(Input::Answer { id, answer }),
            Command::Hook { event, reply } => {
                self.last_hook += 1;
                let id = self.last_hook;
                self.replies.insert(id, reply);
                self.step(Input::Hook { id, event: HookEvent::parse(&event) });
            }
            Command::Look => {}
            Command::Stop => {
                // Keep running until Claude ended: it still reports to its
                // hooks and waits for their answers.
                self.step(Input::Stop);
                if let Some(terminal) = &self.terminal {
                    terminal.close();
                }
            }
        }
    }

    fn step(&mut self, input: Input) {
        let effects = self.machine.step(input, Instant::now());
        self.apply(effects);
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        let mut effects = VecDeque::from(effects);
        while let Some(effect) = effects.pop_front() {
            let now = Instant::now();
            match effect {
                Effect::Emit(event) => self.session.link.emit(event),
                Effect::Reply { id, output } => {
                    if let Some(reply) = self.replies.remove(&id) {
                        reply.send(output);
                    }
                }
                Effect::Type(text) => self.typing = Some(Typing::message(&text, now)),
                Effect::StopTyping => self.typing = None,
                Effect::ClearInput => self.typing = Some(Typing::clear(now)),
                Effect::Escape => {
                    if let Some(terminal) = &self.terminal {
                        // Fails only when Claude ended, which is noticed.
                        let _ = terminal.write(b"\x1b".to_vec());
                    }
                }
                Effect::Trusted => {
                    self.launcher.set_trusted(true);
                    let launch = self.launcher.workspace();
                    self.launch(launch);
                    effects.extend(self.machine.relaunched(launch, now));
                }
                Effect::AskTrust => {
                    self.launcher.set_trusted(false);
                    self.launch(Launch::Trust);
                    effects.extend(self.machine.relaunched(Launch::Trust, now));
                }
            }
        }
        self.watching.store(self.machine.watches_screen(), Ordering::Release);
    }

    fn type_on(&mut self) {
        let (Some(typing), Some(terminal)) = (&mut self.typing, &self.terminal) else { return };
        match typing.step(terminal, Instant::now()) {
            Ok(Progress::More) => {}
            Ok(Progress::Submitted) => {
                self.typing = None;
                self.step(Input::Submitted);
            }
            Ok(Progress::Cleared) => self.typing = None,
            Err(why) => {
                self.typing = None;
                self.step(Input::NotTyped(why));
            }
        }
    }

    /// Reads the screen when it matters, and notices silence.
    fn look(&mut self) {
        let Some(terminal) = &self.terminal else { return };
        let generation = terminal.generation();
        if generation != self.seen.0 {
            self.seen = (generation, Some(Instant::now()));
        }
        let quiet = self.machine.is_working() && self.seen.1.is_some_and(|since| since.elapsed() >= QUIET_LIMIT);
        if !quiet && !self.machine.watches_screen() {
            return;
        }
        let view = ScreenView::read(&terminal.text());
        self.step(Input::Screen(view));
        if quiet {
            self.seen.1 = None;
            self.step(Input::Quiet);
        }
    }

    fn check_exit(&mut self) {
        let Some(terminal) = &self.terminal else { return };
        let Some(exit) = terminal.exit() else { return };
        // The last output may still be on its way to the screen.
        std::thread::sleep(Duration::from_millis(50));
        let screen = terminal.text();
        self.exit_code = Some(exit.code);
        self.ended = true;
        self.step(Input::Exited { code: exit.code, screen });
    }
}
