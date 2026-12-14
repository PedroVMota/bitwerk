//! `bwerk save`, `open`, `new`, `import` and `export`: only after the user
//! allowed exactly that in bitwerk.
//!
//! The request waits as a card in the chat (or a window without one) that
//! shows the full path and what will happen. There is no file dialog here:
//! it would block the UI thread.

use std::path::{Path, PathBuf};
use std::time::Instant;

use bw_proto::{ErrorCode, ErrorInfo, FileAction};

use super::gate::Ticket;
use super::{Access, Note, off_thread};
use crate::app::{BitwerkApp, PROJECT_EXT};
use crate::dwexport::DWM_EXT;

/// A file action that waits for the user.
pub struct FileRequest {
    pub id: u64,
    pub action: FileAction,
    /// The complete path, links resolved; `None` for a new project.
    pub path: Option<PathBuf>,
    /// `Save the project`, `Open another project`…
    pub title: &'static str,
    /// What the user should know before deciding.
    pub warnings: Vec<String>,
    pub(super) ticket: Ticket,
}

fn refused(code: ErrorCode, message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new(code, message)
}

/// The path as it really is: links in its folder are followed, so that the
/// user sees where the file goes.
fn real(path: &Path) -> Result<PathBuf, ErrorInfo> {
    let invalid = || refused(ErrorCode::Invalid, format!("{} is not a usable path", path.display()));
    if let Ok(p) = std::fs::canonicalize(path) {
        return Ok(p);
    }
    let (folder, name) = path.parent().zip(path.file_name()).ok_or_else(invalid)?;
    let folder = std::fs::canonicalize(folder)
        .map_err(|_| refused(ErrorCode::NotFound, format!("the folder {} does not exist", folder.display())))?;
    Ok(folder.join(name))
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// Gives a path without extension the right one.
fn with_ext(mut path: PathBuf, ext: &str) -> Result<PathBuf, ErrorInfo> {
    if path.extension().is_none() {
        path.set_extension(ext);
    }
    if has_ext(&path, ext) {
        return Ok(path);
    }
    let message = format!("{} does not end in .{ext}", path.display());
    Err(refused(ErrorCode::Invalid, message))
}

impl BitwerkApp {
    /// `bwerk` makes paths complete from its own folder. For an AI session
    /// that is a hidden folder of bitwerk, but the project's is meant.
    fn meant_path(&self, path: &Path) -> Result<PathBuf, ErrorInfo> {
        let hidden = self.control.data.as_ref().map(|d| d.join("ai"));
        let inside = hidden.as_ref().and_then(|h| {
            let real = std::fs::canonicalize(h).unwrap_or_else(|_| h.clone());
            path.strip_prefix(h).or_else(|_| path.strip_prefix(&real)).ok()
        });
        // `workspaces/<id>/counter.bitwerk`
        let Some(name) = inside.map(|p| p.components().skip(2).collect::<PathBuf>()) else { return Ok(path.into()) };
        let home = || std::env::home_dir().map(|h| if h.join("Documents").is_dir() { h.join("Documents") } else { h });
        match self.project_dir().or_else(home) {
            Some(folder) if !name.as_os_str().is_empty() => Ok(folder.join(name)),
            _ => Err(refused(ErrorCode::Invalid, "give the complete path of the file")),
        }
    }

    pub(super) fn file_request(&mut self, ticket: Ticket, action: FileAction, path: Option<&str>) {
        if self.control.paused {
            let error = refused(ErrorCode::Denied, "the user paused the AI");
            return ticket.refuse(error.with_hint("nothing was done; end your turn and wait for the user"));
        }
        if self.control.access() == Access::View {
            return ticket.refuse(refused(ErrorCode::Denied, "the user allows only looking (View only)"));
        }
        if !self.control.files.is_empty() {
            let error = refused(ErrorCode::Busy, "the user has not decided about another file yet");
            return ticket.refuse(error.with_hint("ask for one file at a time"));
        }
        match self.prepare_file(action, path.map(Path::new)) {
            Err(e) => ticket.refuse(e),
            Ok((path, title, warnings)) => {
                self.control.file_count += 1;
                let id = self.control.file_count;
                self.control.files.push(FileRequest { id, action, path, title, warnings, ticket });
                self.tell(Note::FileAsked { id });
                if !self.chat_is_open() {
                    self.status = format!("The AI asks: {title}. Open the AI chat to answer");
                }
                self.egui_ctx.request_repaint();
            }
        }
    }

    /// The path, the title and the warnings of the card.
    #[allow(clippy::type_complexity, reason = "used once")]
    fn prepare_file(
        &self,
        action: FileAction,
        path: Option<&Path>,
    ) -> Result<(Option<PathBuf>, &'static str, Vec<String>), ErrorInfo> {
        let path = path.map(|p| self.meant_path(p)).transpose()?;
        let mut warnings = Vec::new();
        let replaces = matches!(action, FileAction::Open | FileAction::New | FileAction::Import)
            && !path.as_ref().is_some_and(|p| has_ext(p, bw_io::bwmacro::MACRO_EXT));
        if replaces && self.dirty {
            let error = refused(ErrorCode::Denied, "the open project has unsaved changes, which would be lost");
            return Err(error.with_hint("ask the user to save it, or run `bwerk save` first"));
        }
        if replaces {
            warnings.push("It takes the place of the open project, which ends this chat.".into());
        }
        let existing = |p: PathBuf| {
            if p.is_file() {
                Ok(p)
            } else {
                Err(refused(ErrorCode::NotFound, format!("there is no file {}", p.display())))
            }
        };
        let (path, title) = match (action, path) {
            (FileAction::New, _) => (None, "Start a new project"),
            (FileAction::Save, None) => {
                let own = self.path.clone().ok_or_else(|| {
                    refused(ErrorCode::Invalid, "the project has no file yet")
                        .with_hint("give a path: `bwerk save NAME.bitwerk`")
                })?;
                (Some(own), "Save the project")
            }
            (FileAction::Save, Some(p)) => {
                let p = real(&with_ext(p, PROJECT_EXT)?)?;
                let own = self.path.as_deref().and_then(|o| std::fs::canonicalize(o).ok());
                if own.as_ref() == Some(&p) {
                    (self.path.clone(), "Save the project")
                } else {
                    if p.exists() {
                        warnings.push("This file exists already and will be replaced.".into());
                    }
                    (Some(p), "Save the project as a new file")
                }
            }
            (FileAction::Export, p) => {
                let p = p.or_else(|| self.path.as_ref().map(|p| p.with_extension(DWM_EXT))).ok_or_else(|| {
                    refused(ErrorCode::Invalid, "the project has no file yet")
                        .with_hint("give a path: `bwerk export NAME.dwm`")
                })?;
                let p = real(&with_ext(p, DWM_EXT)?)?;
                if p.exists() {
                    warnings.push("This file exists already and will be replaced.".into());
                }
                (Some(p), "Export as Digital Works circuit")
            }
            (FileAction::Open, Some(p)) => (Some(existing(real(&with_ext(p, PROJECT_EXT)?)?)?), "Open another project"),
            (FileAction::Import, Some(p)) if has_ext(&p, bw_io::bwmacro::MACRO_EXT) => {
                (Some(existing(real(&p)?)?), "Import a macro into the project")
            }
            (FileAction::Import, Some(p)) if has_ext(&p, DWM_EXT) => {
                (Some(existing(real(&p)?)?), "Import a Digital Works circuit")
            }
            (FileAction::Import, Some(p)) => {
                let error = refused(ErrorCode::Unsupported, format!("{} cannot be imported", p.display()));
                return Err(error.with_hint("bitwerk imports .dwm circuits and .bwmacro macros"));
            }
            (FileAction::Open | FileAction::Import, None) => {
                return Err(refused(ErrorCode::BadRequest, "a path is needed"));
            }
        };
        if let Some(p) = &path
            && self.project_dir().and_then(|d| std::fs::canonicalize(d).ok()).is_none_or(|d| !p.starts_with(d))
        {
            warnings.push(if self.path.is_some() {
                "It is outside the folder of this project.".into()
            } else {
                "The project has no folder of its own yet: check the place.".into()
            });
        }
        Ok((path, title, warnings))
    }

    /// The user decided about a file request.
    pub fn answer_file(&mut self, id: u64, allow: bool) {
        let Some(at) = self.control.files.iter().position(|f| f.id == id) else { return };
        let FileRequest { action, path, mut ticket, .. } = self.control.files.remove(at);
        // Too late: the AI was told that nothing happened.
        let allow = allow && !ticket.cancelled();
        if !allow {
            let error = refused(ErrorCode::Denied, "the user refused it");
            return ticket.refuse(error.with_hint("nothing was done; do not look for another way"));
        }
        let shown = path.as_ref().map_or_else(String::new, |p| p.display().to_string());
        let done: Result<String, String> = match (action, path) {
            (FileAction::Save, Some(p)) => self.save_to(p).map(|()| format!("Saved {shown}.")),
            (FileAction::Export, Some(p)) => {
                let session = ticket.session.clone();
                return self.export_for(ticket, &session, &p);
            }
            (FileAction::Import, Some(p)) if has_ext(&p, bw_io::bwmacro::MACRO_EXT) => {
                let before = self.journal.rev();
                self.import_macro_path(&p);
                self.history_commit();
                if self.journal.rev() == before { Err(self.status.clone()) } else { Ok(format!("Imported {shown}.")) }
            }
            // The answer first: the project of this chat closes.
            (FileAction::New, _) => {
                ticket.ok("A new project is open. The project of this chat is closed; end your turn.");
                return self.new_project();
            }
            (FileAction::Open, Some(p)) => match bw_io::load_from_path(&p) {
                Err(e) => Err(format!("{shown} cannot be opened: {e}")),
                Ok(project) => {
                    ticket.ok(format!("Opened {shown}. The project of this chat is closed; end your turn."));
                    return self.show_project(project, p);
                }
            },
            (FileAction::Import, Some(p)) => {
                ticket.ok(format!("Importing {shown}. The project of this chat is closed; end your turn."));
                return self.import_dw_path(&p);
            }
            (_, None) => Err("there is no path".into()),
        };
        self.stamp(&mut ticket);
        match done {
            Ok(text) => ticket.ok(text),
            Err(e) => ticket.refuse(refused(ErrorCode::Invalid, e)),
        }
    }

    /// Exports on a worker thread and answers when the file is there.
    fn export_for(&mut self, ticket: Ticket, session: &str, path: &Path) {
        let job = crate::dwexport::circuit_job(self);
        let (path, session, post) = (path.to_owned(), session.to_owned(), self.postbox());
        off_thread(move || {
            let result = crate::dwexport::run(&job, &path);
            let text = match &result {
                Ok(report) => format!("Exported {}, with {} remarks.", path.display(), report.notes.len()),
                Err(e) => e.clone(),
            };
            let failed = result.is_err();
            let status = text.clone();
            post(Box::new(move |app| {
                app.status = status;
                tracing::info!(session, "export for an AI session");
            }));
            if failed { ticket.refuse(refused(ErrorCode::Invalid, text)) } else { ticket.ok(text) }
        });
    }

    /// Requests that nobody waits for any more lose their card.
    pub(super) fn drop_expired_files(&mut self) {
        let mut gone = Vec::new();
        self.control.files.retain(|f| {
            let over = f.ticket.cancelled();
            if over {
                gone.push(f.id);
            }
            !over
        });
        for id in gone {
            self.tell(Note::FileExpired { id });
        }
        if let Some(next) = self.control.files.iter().map(|f| f.ticket.deadline).min() {
            self.egui_ctx.request_repaint_after(next.saturating_duration_since(Instant::now()));
        }
    }
}
