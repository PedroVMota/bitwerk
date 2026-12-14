//! AI sessions as the circuit side sees them: an id that `bwerk` commands
//! carry, a name for the History, and the message being worked on. The
//! program itself belongs to the chat ([`crate::chat`]).

use std::path::PathBuf;

use bw_agent::{HookPort, StartOptions};

use super::Control;
use super::gate::EXTERNAL;
use crate::app::BitwerkApp;

/// One AI session. It belongs to the workspace it was started in.
#[derive(Debug)]
pub struct Session {
    /// Every `bwerk` command carries it.
    pub id: String,
    /// Shown in the History.
    pub name: String,
    /// The message of the user that the AI works on; changes are grouped by
    /// it.
    pub request: Option<String>,
}

impl Control {
    /// A message of the user went to the AI: later changes belong to it.
    pub(super) fn begin_request(&mut self, session: &str, request: String) {
        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == session) {
            s.request = Some(request);
        }
    }

    /// The folder that contains `bwerk`: the one of this program, in the
    /// bundle as well as in `target`.
    ///
    /// # Errors
    /// It is missing; the text says what to do.
    fn bwerk_dir(&self) -> Result<PathBuf, String> {
        if let Some(dir) = &self.bwerk_dir {
            return Ok(dir.clone());
        }
        let own = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
        let dir = own.parent().map_or_else(PathBuf::new, PathBuf::from);
        if dir.join(if cfg!(windows) { "bwerk.exe" } else { "bwerk" }).is_file() {
            return Ok(dir);
        }
        let build = if cfg!(debug_assertions) {
            "Build it with `cargo build -p bw-cli`."
        } else {
            "Install bitwerk again, or build all of it with `make release`."
        };
        Err(format!("The AI needs the `bwerk` program to talk to bitwerk, but it is not in {}. {build}", dir.display()))
    }
}

impl BitwerkApp {
    /// Registers a new session of the AI tool called `name` in the open
    /// workspace and says how to start it. `resume` continues an earlier
    /// one.
    ///
    /// # Errors
    /// A text for the user.
    pub(super) fn new_session(
        &mut self,
        name: &str,
        hooks: Option<HookPort>,
        resume: Option<String>,
    ) -> Result<StartOptions, String> {
        let bwerk_dir = self.control.bwerk_dir()?;
        self.open_workspace()?;
        let data = self.control.data.clone().ok_or("bitwerk has no folder for its data (is HOME set?)")?;
        let (Some(workspace), Some(socket)) =
            (self.control.workspace.as_ref().map(|w| w.id.clone()), self.control.socket())
        else {
            return Err("the control server is not running".into());
        };
        let id = super::workspace::new_id("s");
        // Known before it starts: it may send its first event at once.
        self.control.gate.open_session(&id, &workspace, hooks);
        // A proposal outlives the session that made it, for example when the
        // AI program stopped: the next one goes on with it.
        let sessions = &self.control.sessions;
        if let Some(d) = &mut self.control.draft
            && d.session != EXTERNAL
            && sessions.iter().all(|s| s.id != d.session)
        {
            d.session.clone_from(&id);
            self.draft_changed();
        }
        self.control.sessions.push(Session { id: id.clone(), name: name.into(), request: None });
        Ok(StartOptions {
            session: id,
            workspace,
            socket,
            data_dir: data.join("ai"),
            bwerk_dir,
            resume,
            instructions: String::new(),
        })
    }

    /// The session is over: its commands are refused from now on. The user
    /// can still decide about its proposal.
    pub(super) fn end_session(&mut self, id: &str) {
        self.control.gate.close_session(id);
        self.control.sessions.retain(|s| s.id != id);
        self.control.seen.remove(id);
        self.offer_draft(id);
        self.control.stop_server_if_unused();
    }
}
