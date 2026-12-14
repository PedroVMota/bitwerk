//! The AI tools that bitwerk can offer.

use std::path::PathBuf;

use crate::backend::AgentBackend;
use crate::claude::{Claude, ClaudeTerminal};
use crate::scripted::{Script, Scripted, ScriptedTool};
use crate::terminal_only::{CustomTool, TerminalOnly};
use crate::types::Wake;

/// A tool as the user sees it in a list.
#[derive(Debug, Clone)]
pub struct Profile {
    /// Stays the same between versions, for the settings file.
    pub id: String,
    pub name: String,
    /// How to install it, if it is not found.
    pub install: Option<String>,
    pub tool: Tool,
}

#[derive(Debug, Clone)]
pub enum Tool {
    Claude(Claude),
    /// Any program, always with its terminal.
    Custom(CustomTool),
    Scripted(Script),
}

impl Profile {
    /// The tools that need no settings.
    #[must_use]
    pub fn builtin() -> Vec<Self> {
        vec![Self::claude(Claude::default())]
    }

    #[must_use]
    pub fn claude(claude: Claude) -> Self {
        Self {
            id: "claude".into(),
            name: "Claude Code".into(),
            install: Some("https://code.claude.com/docs/en/setup".into()),
            tool: Tool::Claude(claude),
        }
    }

    /// A program of the user's own choice.
    pub fn custom(name: impl Into<String>, program: impl Into<PathBuf>) -> Self {
        Self { id: "custom".into(), name: name.into(), install: None, tool: Tool::Custom(CustomTool::new(program)) }
    }

    /// A fake AI for development.
    #[must_use]
    pub fn scripted(script: Script) -> Self {
        Self { id: "scripted".into(), name: "Test script".into(), install: None, tool: Tool::Scripted(script) }
    }

    /// A backend that is ready to start.
    #[must_use]
    pub fn create(&self, wake: Wake) -> Box<dyn AgentBackend> {
        match &self.tool {
            Tool::Claude(claude) => Box::new(ClaudeTerminal::new(claude.clone(), wake)),
            Tool::Custom(tool) => Box::new(TerminalOnly::new(tool.clone(), wake)),
            Tool::Scripted(script) => Box::new(Scripted::new(ScriptedTool::new(script.clone()), wake)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AgentState, TerminalUse};

    #[test]
    fn every_profile_creates_its_backend() {
        let mut profiles = Profile::builtin();
        profiles.push(Profile::custom("Mine", "/bin/cat"));
        profiles.push(Profile::scripted(Script::demo()));
        let terminals: Vec<_> = profiles
            .iter()
            .map(|profile| {
                let backend = profile.create(std::sync::Arc::new(|| {}));
                assert_eq!(backend.state(), AgentState::Closed);
                backend.capabilities().terminal
            })
            .collect();
        assert_eq!(terminals, [TerminalUse::Hidden, TerminalUse::Always, TerminalUse::None]);
    }
}
