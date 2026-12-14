//! Files, options and checks before Claude Code starts. Claude's own
//! configuration is neither read nor changed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::hook;
use super::machine::Launch;
use crate::environment::{self, Environment};
use crate::types::{FailureReason, StartOptions};
use crate::{files, prompt};

/// Oldest version with everything bitwerk needs: the `Interrupt` hook.
pub const MINIMUM_VERSION: [u32; 3] = [2, 1, 335];

const VERSION_LIMIT: Duration = Duration::from_secs(10);

/// Why Claude cannot start, with a detail for the user.
pub type Problem = (FailureReason, String);

/// Everything that stays the same when Claude starts again in another folder.
#[derive(Debug)]
pub struct Launcher {
    program: PathBuf,
    pub environment: Environment,
    model: Option<String>,
    resume: Option<String>,
    settings: PathBuf,
    prompt: PathBuf,
    /// Contains all workspace folders.
    main_folder: PathBuf,
    folder: PathBuf,
    /// Written after the user accepted the main folder.
    trusted: PathBuf,
}

impl Launcher {
    pub fn prepare(
        program: Option<&Path>,
        model: Option<&str>,
        options: &StartOptions,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Self, Problem> {
        if environment::find("bwerk", options.bwerk_dir.as_os_str()).is_none() {
            return Err((FailureReason::MissingHelper, String::new()));
        }
        let path = environment::search_path(&options.bwerk_dir, "claude", stopped);
        let program = match program {
            Some(chosen) if environment::is_program(chosen) => Some(chosen.to_owned()),
            Some(chosen) => {
                return Err((FailureReason::NotInstalled, chosen.display().to_string()));
            }
            None => environment::find("claude", &path),
        };
        let program = program.ok_or((FailureReason::NotInstalled, String::new()))?;
        let environment = Environment::new(std::env::vars_os(), &path, options);

        let data = &options.data_dir;
        let launcher = Self {
            program,
            environment,
            model: model.map(str::to_owned),
            resume: options.resume.clone(),
            settings: data.join("claude-settings.json"),
            prompt: data.join("prompts").join(format!("{}.md", options.workspace)),
            main_folder: data.join("workspaces"),
            folder: data.join("workspaces").join(&options.workspace),
            trusted: data.join("claude-trusted"),
        };
        launcher.write_files(&options.instructions).map_err(|e| (FailureReason::CannotStart, e.to_string()))?;
        launcher.check_version(stopped)?;
        Ok(launcher)
    }

    fn write_files(&self, instructions: &str) -> std::io::Result<()> {
        files::create_folder(&self.folder)?;
        if let Some(prompts) = self.prompt.parent() {
            files::create_folder(prompts)?;
        }
        files::write(&self.settings, &format!("{:#}\n", settings()))?;
        files::write(&self.prompt, &prompt::claude(instructions))
    }

    fn check_version(&self, stopped: &dyn Fn() -> bool) -> Result<(), Problem> {
        let mut command = Command::new(&self.program);
        command.arg("--version").current_dir(&self.main_folder).env_clear();
        command.envs(self.environment.variables.iter().map(|(k, v)| (k, v)));
        let output = environment::run_limited(command, VERSION_LIMIT, stopped);
        let Some(version) = output.as_deref().and_then(version) else {
            if stopped() {
                return Ok(());
            }
            // Strange, but the start itself will tell more.
            tracing::warn!("the version of Claude Code is unknown");
            return Ok(());
        };
        if version < MINIMUM_VERSION {
            let text = |v: [u32; 3]| v.map(|n| n.to_string()).join(".");
            let detail = format!(
                "Claude Code {} is installed; {} or newer is needed. Run `claude update`.",
                text(version),
                text(MINIMUM_VERSION)
            );
            return Err((FailureReason::TooOld, detail));
        }
        Ok(())
    }

    /// Where to start first: in the main folder until the user accepted it.
    pub fn first(&self) -> Launch {
        let known = std::fs::read(&self.trusted).unwrap_or_default();
        if known == self.main_folder.as_os_str().as_encoded_bytes() { self.workspace() } else { Launch::Trust }
    }

    pub const fn workspace(&self) -> Launch {
        Launch::Workspace { resumed: self.resume.is_some() }
    }

    /// Remembers that the user accepted the main folder, so that Claude is
    /// not started there again only to ask.
    pub fn set_trusted(&self, trusted: bool) {
        let result = if trusted {
            std::fs::write(&self.trusted, self.main_folder.as_os_str().as_encoded_bytes())
        } else {
            std::fs::remove_file(&self.trusted)
        };
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("cannot remember that the folder is trusted: {e}");
        }
    }

    pub fn folder(&self, launch: Launch) -> &Path {
        match launch {
            Launch::Trust => &self.main_folder,
            Launch::Workspace { .. } => &self.folder,
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn arguments(&self, launch: Launch) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "--append-system-prompt-file".into(),
            self.prompt.clone().into(),
            "--settings".into(),
            self.settings.clone().into(),
        ];
        // The user's personal settings, instructions, plugins and online
        // connectors are not for this chat.
        args.extend(
            [
                "--permission-mode",
                "manual",
                "--tools",
                "Bash,Read",
                "--allowedTools",
                "Bash(bwerk *)",
                "--strict-mcp-config",
                "--setting-sources",
                "",
                "--no-chrome",
                "--disallowedTools",
                "mcp__*",
            ]
            .map(OsString::from),
        );
        if let Some(model) = &self.model {
            args.extend(["--model".into(), model.into()]);
        }
        match (&self.resume, launch) {
            (Some(id), Launch::Workspace { .. }) => args.extend(["--resume".into(), id.into()]),
            _ => args.extend(["--session-id".into(), new_id().into()]),
        }
        args
    }
}

/// `2.1.346 (Claude Code)`
fn version(output: &str) -> Option<[u32; 3]> {
    let mut numbers = output.split_whitespace().next()?.split('.').map(str::parse::<u32>);
    let version = [numbers.next()?.ok()?, numbers.next()?.ok()?, numbers.next()?.ok()?];
    Some(version)
}

fn settings() -> Value {
    let hooks: Map<String, Value> = hook::HOOKS
        .into_iter()
        .map(|(name, limit)| {
            let mut command = json!({ "type": "command", "command": "bwerk hook" });
            if let Some(limit) = limit {
                command["timeout"] = limit.into();
            }
            (name.to_owned(), json!([{ "hooks": [command] }]))
        })
        .collect();
    json!({ "hooks": hooks, "autoMemoryEnabled": false })
}

/// A random UUID. It only has to be unique, not secret, so the random keys of
/// the standard hash maps are good enough.
fn new_id() -> String {
    use std::hash::{BuildHasher as _, RandomState};

    let random = || u128::from(RandomState::new().hash_one(std::process::id()));
    let bits = (random() << 64) | random();
    // Version 4, variant 1.
    let bits = bits & !(0xf << 76) & !(0x3 << 62) | (0x4 << 76) | (0x2 << 62);
    let hex = format!("{bits:032x}");
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launcher(resume: Option<&str>) -> Launcher {
        Launcher {
            program: "/bin/claude".into(),
            environment: Environment { variables: Vec::new(), removed: Vec::new() },
            model: Some("sonnet".into()),
            resume: resume.map(str::to_owned),
            settings: "/data/claude-settings.json".into(),
            prompt: "/data/prompts/w1.md".into(),
            main_folder: "/data/workspaces".into(),
            folder: "/data/workspaces/w1".into(),
            trusted: "/data/claude-trusted".into(),
        }
    }

    fn arguments(launcher: &Launcher, launch: Launch) -> Vec<String> {
        launcher.arguments(launch).into_iter().map(|a| a.into_string().unwrap()).collect()
    }

    #[test]
    fn arguments_keep_personal_settings_out() {
        let launcher = launcher(None);
        let args = arguments(&launcher, launcher.workspace());
        let value = |name: &str| {
            let at = args.iter().position(|a| a == name).unwrap_or_else(|| panic!("no {name}"));
            args[at + 1].as_str()
        };
        assert_eq!(value("--permission-mode"), "manual");
        assert_eq!(value("--tools"), "Bash,Read");
        assert_eq!(value("--allowedTools"), "Bash(bwerk *)");
        assert_eq!(value("--setting-sources"), "");
        assert_eq!(value("--disallowedTools"), "mcp__*");
        assert_eq!(value("--model"), "sonnet");
        assert_eq!(value("--session-id").len(), 36);
        for flag in ["--strict-mcp-config", "--no-chrome"] {
            assert!(args.iter().any(|a| a == flag));
        }
        assert!(!args.iter().any(|a| a.contains("dangerously") || a.contains("bypass")));
    }

    #[test]
    fn resuming_replaces_the_new_id_only_in_the_workspace() {
        let launcher = launcher(Some("abc"));
        let args = arguments(&launcher, launcher.workspace());
        assert_eq!(args[args.len() - 2..], ["--resume", "abc"]);
        assert!(!args.iter().any(|a| a == "--session-id"));
        assert!(!arguments(&launcher, Launch::Trust).iter().any(|a| a == "--resume"));
    }

    #[test]
    fn settings_have_every_hook() {
        let settings = settings();
        for (name, _) in hook::HOOKS {
            assert_eq!(settings["hooks"][name][0]["hooks"][0]["command"], "bwerk hook");
        }
        assert_eq!(settings["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"], 600);
        assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0].get("timeout"), None);
        assert_eq!(settings["autoMemoryEnabled"], false);
    }

    #[test]
    fn versions_are_compared_as_numbers() {
        assert_eq!(version("2.1.346 (Claude Code)\n"), Some([2, 1, 346]));
        assert_eq!(version("claude"), None);
        assert!([2, 1, 99] < MINIMUM_VERSION && [2, 2, 0] > MINIMUM_VERSION);
    }

    #[test]
    fn ids_are_valid_and_different() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        assert_eq!((a.len(), &a[14..15]), (36, "4"));
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }
}
