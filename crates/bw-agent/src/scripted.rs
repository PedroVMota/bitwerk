//! A fake AI that plays a script: for tests and development, without login
//! or cost. It runs real `bwerk` commands, so the whole path from the AI to
//! the circuit and the chat can be tested.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, bounded};

use crate::backend::{Backend, Command, Driver, Session, lock};
use crate::environment::{self, Environment};
use crate::types::{
    ActionSummary, AgentEvent, AgentState, Answer, ApprovalId, ApprovalOutcome, Capabilities, FailureReason, MessageId,
    SendFailure, TerminalUse,
};

/// How long the fake AI takes to not confirm a message.
const IGNORE_AFTER: Duration = Duration::from_millis(100);
const POLL: Duration = Duration::from_millis(5);

/// One thing that the fake AI does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Wait(Duration),
    /// Runs `bwerk` with these arguments and this standard input.
    Bwerk {
        args: Vec<String>,
        input: String,
    },
    /// Asks the user and goes on with one of the two lists.
    Approval {
        action: ActionSummary,
        allowed: Vec<Self>,
        denied: Vec<Self>,
    },
    /// Text at the end of the turn, as a real AI has without `bwerk`.
    FinalText(String),
    TerminalNeeded(String),
    /// Ends the turn with an error.
    Fail {
        reason: FailureReason,
        detail: String,
    },
    /// Ends the session as if the program had stopped.
    Exit(u32),
}

impl Step {
    /// A `bwerk` command without input.
    pub fn bwerk<const N: usize>(args: [&str; N]) -> Self {
        Self::Bwerk { args: args.map(str::to_owned).to_vec(), input: String::new() }
    }
}

/// What the fake AI does with one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reaction {
    /// The message gets lost, as when a question covers the input.
    Ignore,
    Work(Vec<Step>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Script {
    /// Before it is ready.
    pub start: Vec<Step>,
    /// One reaction for each message; later messages only get a short text.
    pub turns: Vec<Reaction>,
}

impl Script {
    /// A short conversation that shows most of what a chat must handle.
    #[must_use]
    pub fn demo() -> Self {
        let pause = || Step::Wait(Duration::from_millis(800));
        let build = "add switch A at 0,0\nadd switch B at 0,6\nadd xor U1 at 12,0\n\
                     add and U2 at 12,6\nadd led S at 24,0\nadd led C at 24,6\n\
                     connect A.out U1.in0\nconnect B.out U1.in1\nconnect A.out U2.in0\n\
                     connect B.out U2.in1\nconnect U1.out S.in0\nconnect U2.out C.in0\n";
        let apply = Step::Bwerk { args: vec!["apply".into(), "Build a half adder".into()], input: build.into() };
        let first = vec![
            pause(),
            Step::bwerk(["say", "I'll build a half adder from two gates."]),
            pause(),
            apply,
            Step::bwerk(["progress", "Testing the half adder"]),
            pause(),
            Step::bwerk(["table", "--in", "A,B", "--out", "S,C"]),
            Step::bwerk(["done", "Done. [S] is the sum and [C] the carry."]),
        ];
        let action = ActionSummary {
            title: "Run a command".into(),
            detail: "bwerk show > circuit.txt".into(),
            explanation: "Save the circuit as text".into(),
        };
        let second = vec![
            pause(),
            Step::Approval {
                action,
                allowed: vec![Step::bwerk(["done", "I saved the circuit as text."])],
                denied: vec![Step::bwerk(["done", "I did not save anything."])],
            },
        ];
        let third = vec![pause(), Step::FinalText("This text did not use `bwerk`.".into())];
        let fourth =
            vec![Step::Fail { reason: FailureReason::UsageLimit, detail: "Your limit resets at 18:00.".into() }];
        Self { start: Vec::new(), turns: [first, second, third, fourth].map(Reaction::Work).to_vec() }
    }
}

/// What a command of the script printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub args: Vec<String>,
    /// `None` when it could not run or was stopped.
    pub code: Option<i32>,
    pub output: String,
    pub errors: String,
}

/// The tool behind [`Scripted`].
#[derive(Debug, Clone)]
pub struct ScriptedTool {
    script: Arc<Script>,
    results: Arc<Mutex<Vec<CommandResult>>>,
}

impl ScriptedTool {
    #[must_use]
    pub fn new(script: Script) -> Self {
        Self { script: Arc::new(script), results: Arc::default() }
    }

    /// The commands that ran so far.
    #[must_use]
    pub fn results(&self) -> Vec<CommandResult> {
        lock(&self.results).clone()
    }
}

/// The backend that plays a [`Script`].
pub type Scripted = Backend<ScriptedTool>;

impl Driver for ScriptedTool {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            status_events: true,
            approvals: true,
            interrupt: true,
            resume: true,
            images: false,
            terminal: TerminalUse::None,
        }
    }

    fn run(self, session: Session) -> Option<u32> {
        let mut player = Player { tool: &self, session: &session, approvals: 0 };
        match player.play() {
            Err(End::Exit(code)) => Some(code),
            _ => None,
        }
    }
}

/// Why a list of steps did not reach its end.
enum End {
    Interrupted,
    /// The turn failed; the state that follows.
    Failed(AgentState),
    Exit(u32),
    Stopped,
}

struct Player<'a> {
    tool: &'a ScriptedTool,
    session: &'a Session,
    approvals: u64,
}

impl Player<'_> {
    fn emit(&self, event: AgentEvent) {
        self.session.link.emit(event);
    }

    fn state(&self, state: AgentState) {
        self.emit(AgentEvent::StateChanged(state));
    }

    fn play(&mut self) -> Result<(), End> {
        self.steps(&self.tool.script.start)?;
        let resume = self.session.options.resume.clone();
        let resume = resume.unwrap_or_else(|| self.session.options.session.clone());
        self.emit(AgentEvent::Started { resume: Some(resume) });
        self.state(AgentState::Ready);
        let mut turns: VecDeque<&Reaction> = self.tool.script.turns.iter().collect();
        loop {
            match self.session.commands.recv() {
                Ok(Command::Send { id, .. }) => self.message(id, turns.pop_front())?,
                Ok(Command::Stop) | Err(_) => return Err(End::Stopped),
                Ok(_) => {}
            }
        }
    }

    fn message(&mut self, id: MessageId, reaction: Option<&Reaction>) -> Result<(), End> {
        self.state(AgentState::Sending);
        let last = [Step::FinalText("The test script has ended.".into())];
        let steps = match reaction {
            Some(Reaction::Work(steps)) => steps.as_slice(),
            None => &last,
            Some(Reaction::Ignore) => {
                let why = match self.wait(IGNORE_AFTER) {
                    Err(End::Interrupted) => SendFailure::Cancelled,
                    other => {
                        other?;
                        SendFailure::NotConfirmed
                    }
                };
                self.emit(AgentEvent::MessageFailed { id, why });
                self.state(AgentState::Ready);
                return Ok(());
            }
        };
        self.emit(AgentEvent::MessageAccepted { id });
        self.state(AgentState::Working);
        let (interrupted, next) = match self.steps(steps) {
            Ok(()) => (false, AgentState::Ready),
            Err(End::Interrupted) => (true, AgentState::Ready),
            Err(End::Failed(next)) => (false, next),
            Err(end) => return Err(end),
        };
        self.emit(AgentEvent::TurnFinished { interrupted });
        self.state(next);
        Ok(())
    }

    fn steps(&mut self, steps: &[Step]) -> Result<(), End> {
        for step in steps {
            match step {
                Step::Wait(time) => self.wait(*time)?,
                Step::Bwerk { args, input } => self.bwerk(args, input)?,
                Step::Approval { action, allowed, denied } => {
                    if self.approval(action)? {
                        self.steps(allowed)?;
                    } else {
                        self.steps(denied)?;
                    }
                }
                Step::FinalText(text) => self.emit(AgentEvent::FinalText { text: text.clone() }),
                Step::TerminalNeeded(reason) => {
                    self.emit(AgentEvent::TerminalNeeded { reason: reason.clone() });
                }
                Step::Fail { reason, detail } => {
                    self.emit(AgentEvent::Failed { reason: *reason, detail: detail.clone() });
                    return Err(End::Failed(match reason {
                        FailureReason::UsageLimit => AgentState::LimitReached,
                        FailureReason::LoginNeeded => AgentState::NeedsLogin,
                        _ => AgentState::Ready,
                    }));
                }
                Step::Exit(code) => return Err(End::Exit(*code)),
            }
        }
        Ok(())
    }

    /// Passes time, but notices when the user stops the work.
    fn wait(&self, time: Duration) -> Result<(), End> {
        let end = Instant::now() + time;
        loop {
            match self.session.commands.recv_deadline(end) {
                Ok(Command::Interrupt) => return Err(End::Interrupted),
                Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(End::Stopped);
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return Ok(()),
            }
        }
    }

    fn approval(&mut self, action: &ActionSummary) -> Result<bool, End> {
        self.approvals += 1;
        let id = ApprovalId(self.approvals);
        self.emit(AgentEvent::ApprovalNeeded { id, action: action.clone() });
        self.state(AgentState::NeedsApproval);
        let answer = loop {
            match self.session.commands.recv() {
                Ok(Command::Answer { id: to, answer }) if to == id => break Ok(answer),
                Ok(Command::Interrupt) => break Err(End::Interrupted),
                Ok(Command::Stop) | Err(_) => break Err(End::Stopped),
                Ok(_) => {}
            }
        };
        let outcome = match answer {
            Ok(Answer::AllowOnce | Answer::AllowInChat) => ApprovalOutcome::Allowed,
            Ok(Answer::Deny) => ApprovalOutcome::Denied,
            Err(_) => ApprovalOutcome::Cancelled,
        };
        self.emit(AgentEvent::ApprovalClosed { id, outcome });
        self.state(AgentState::Working);
        answer.map(|answer| answer != Answer::Deny)
    }

    fn bwerk(&self, args: &[String], input: &str) -> Result<(), End> {
        let options = &self.session.options;
        let path = environment::search_path(&options.bwerk_dir, "bwerk", &|| false);
        let environment = Environment::new(std::env::vars_os(), &path, options);
        let program = environment::find("bwerk", options.bwerk_dir.as_os_str());
        let mut result =
            CommandResult { args: args.to_vec(), code: None, output: String::new(), errors: String::new() };
        let mut end = Ok(());
        let child = program.ok_or_else(|| "bwerk was not found".to_owned()).and_then(|program| {
            std::process::Command::new(program)
                .args(args)
                .env_clear()
                .envs(environment.variables)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())
        });
        match child {
            Ok(mut child) => {
                let (output, errors) = connect(&mut child, input);
                let status = loop {
                    match child.try_wait() {
                        Ok(None) => {}
                        Ok(Some(status)) => break status.code(),
                        Err(_) => break None,
                    }
                    end = self.wait(POLL);
                    if end.is_err() {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                };
                result.code = status;
                let text = |from: &Receiver<String>| from.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
                result.output = text(&output);
                result.errors = text(&errors);
            }
            Err(e) => result.errors = e,
        }
        tracing::debug!(code = ?result.code, "scripted bwerk command");
        lock(&self.tool.results).push(result);
        end
    }
}

/// Feeds the input and collects both outputs, each in its own thread, so that
/// no full pipe can block the others.
fn connect(child: &mut Child, input: &str) -> (Receiver<String>, Receiver<String>) {
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_owned();
        // The command may end without reading it.
        let write = move || drop(stdin.write_all(input.as_bytes()));
        let _ = helper().spawn(write);
    }
    (collect(child.stdout.take()), collect(child.stderr.take()))
}

fn collect(from: Option<impl std::io::Read + Send + 'static>) -> Receiver<String> {
    let (sender, receiver) = bounded(1);
    let read = move || {
        let mut bytes = Vec::new();
        if let Some(from) = from {
            let _ = from.take(1024 * 1024).read_to_end(&mut bytes);
        }
        let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
    };
    let _ = helper().spawn(read);
    receiver
}

fn helper() -> std::thread::Builder {
    std::thread::Builder::new().name("agent-script".into())
}
