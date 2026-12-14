//! Plays the application: server, events and folders.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use bw_agent::{AgentBackend, AgentEvent, AgentState, ApprovalId, HookPort, HookReply, StartOptions, Wake};
use bw_proto::{Command, Reply, VERSION};

const LIMIT: Duration = Duration::from_secs(20);

type Requests = Arc<Mutex<Vec<Command>>>;

/// The server is shared: sockets are named after the process. Each session
/// has its own hooks and its own list of other commands, as in the app.
struct Server {
    server: bw_ipc::Server,
    sessions: Sessions,
}

type Sessions = Arc<Mutex<HashMap<String, (HookPort, Requests)>>>;

static SERVER: LazyLock<Server> = LazyLock::new(|| {
    let (server, requests) = bw_ipc::Server::start(|| {}).unwrap();
    let sessions = Sessions::default();
    let known = Arc::clone(&sessions);
    std::thread::spawn(move || {
        for incoming in requests {
            let session = incoming.request.session.unwrap_or_default();
            let (hooks, commands) = known.lock().unwrap()[&session].clone();
            let reply = incoming.reply;
            match incoming.request.command {
                Command::Hook { event } => {
                    hooks.deliver(event, HookReply::new(move |result| reply.send(answer("", result))));
                }
                command => {
                    commands.lock().unwrap().push(command);
                    reply.send(answer("ok", serde_json::Value::Null));
                }
            }
        }
    });
    Server { server, sessions }
});

fn answer(text: &str, result: serde_json::Value) -> Reply {
    Reply {
        v: VERSION,
        id: String::new(),
        ok: true,
        workspace: None,
        rev: None,
        text: text.into(),
        result,
        user_changes: 0,
        error: None,
    }
}

pub struct Rig {
    pub backend: Box<dyn AgentBackend>,
    pub options: StartOptions,
    /// Contains the fake programs and their `log`.
    pub tools: PathBuf,
    /// Removed at the end.
    root: PathBuf,
    commands: Requests,
    /// Every event so far.
    pub events: Vec<AgentEvent>,
}

pub fn silent() -> Wake {
    Arc::new(|| {})
}

impl Rig {
    /// A folder with the fake programs; `create` gets its path.
    pub fn new(create: impl FnOnce(&Path) -> Box<dyn AgentBackend>) -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("bw-agent-{name}"));
        let tools = root.join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        for (name, text) in [("bwerk", include_str!("bwerk.pl")), ("claude", include_str!("claude.pl"))] {
            let file = tools.join(name);
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let options = StartOptions {
            session: format!("s{name}"),
            workspace: "w1".into(),
            socket: SERVER.server.path().to_owned(),
            data_dir: root.join("data"),
            bwerk_dir: tools.clone(),
            resume: None,
            instructions: String::new(),
        };
        let backend = create(&tools);
        let commands = Requests::default();
        let entry = (backend.hooks(), Arc::clone(&commands));
        SERVER.sessions.lock().unwrap().insert(options.session.clone(), entry);
        Self { backend, options, tools, root, commands, events: Vec::new() }
    }

    pub fn start(&mut self) {
        self.backend.start(self.options.clone()).unwrap();
    }

    /// Reads events until one fits, and returns it.
    pub fn wait(&mut self, what: &str, fits: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
        self.wait_at_most(LIMIT, what, fits)
    }

    pub fn wait_at_most(&mut self, limit: Duration, what: &str, fits: impl Fn(&AgentEvent) -> bool) -> AgentEvent {
        let end = Instant::now() + limit;
        while let Ok(event) = self.backend.events().recv_deadline(end) {
            self.events.push(event.clone());
            if fits(&event) {
                return event;
            }
        }
        let screen = self.backend.terminal().map(|t| t.text()).unwrap_or_default();
        panic!("no {what}; events: {:#?}\nscreen:\n{screen}", self.events);
    }

    pub fn wait_state(&mut self, state: AgentState) {
        self.wait(&format!("{state:?}"), |e| *e == AgentEvent::StateChanged(state));
    }

    pub fn wait_approval(&mut self) -> (ApprovalId, bw_agent::ActionSummary) {
        match self.wait("approval", |e| matches!(e, AgentEvent::ApprovalNeeded { .. })) {
            AgentEvent::ApprovalNeeded { id, action } => (id, action),
            _ => unreachable!(),
        }
    }

    /// Commands other than hooks that arrived at the server.
    pub fn commands(&self) -> Vec<Command> {
        self.commands.lock().unwrap().clone()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.tools.join("log")).unwrap_or_default()
    }

    pub fn has(&self, fits: impl Fn(&AgentEvent) -> bool) -> bool {
        self.events.iter().any(fits)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.backend.stop();
        if self.backend.state() != AgentState::Closed {
            let end = Instant::now() + LIMIT;
            while let Ok(event) = self.backend.events().recv_deadline(end) {
                if matches!(event, AgentEvent::Exited { .. }) {
                    break;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
