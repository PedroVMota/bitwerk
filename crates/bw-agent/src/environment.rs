//! Finding the AI program, and the environment it runs in.
//!
//! An application opened from Finder has almost no `PATH`, so the user's
//! login shell is asked for it, once.

use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::types::StartOptions;

const SHELL_LIMIT: Duration = Duration::from_secs(5);
/// Where installers usually put programs, below the home folder and at all.
const HOME_FOLDERS: [&str; 3] = [".local/bin", ".claude/local", "bin"];
const FOLDERS: [&str; 6] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"];
/// Most output read from a helper program.
const MAX_OUTPUT: u64 = 256 * 1024;

/// Variables of bitwerk's own terminal or of an AI session that started it.
/// They would describe the wrong terminal or session.
const FOREIGN: [&str; 10] = [
    "CLAUDECODE",
    "CLAUDE_EFFORT",
    "COLORFGBG",
    "COLUMNS",
    "LINES",
    "NO_COLOR",
    "STY",
    "TMUX",
    "TMUX_PANE",
    "WT_SESSION",
];
const FOREIGN_PREFIXES: [&str; 8] =
    ["BITWERK_", "CLAUDE_CODE_", "GHOSTTY_", "ITERM_", "KITTY_", "TERM", "VSCODE_", "WEZTERM_"];
/// The user's own long-lived login for the subscription.
const KEPT: [&str; 1] = ["CLAUDE_CODE_OAUTH_TOKEN"];
/// Variables that make Claude Code use, and charge, something other than the
/// subscription.
const BILLING_PREFIXES: [&str; 2] = ["ANTHROPIC_", "CLAUDE_CODE_USE_"];

/// The environment of a session.
#[derive(Debug, PartialEq, Eq)]
pub struct Environment {
    pub variables: Vec<(OsString, OsString)>,
    /// Names of the billing variables that were set and are not passed on.
    pub removed: Vec<String>,
}

impl Environment {
    /// `own` is the environment of bitwerk, `path` the folders to search.
    pub fn new(own: impl Iterator<Item = (OsString, OsString)>, path: &OsStr, options: &StartOptions) -> Self {
        let mut removed = Vec::new();
        let mut variables: Vec<(OsString, OsString)> = own
            .filter(|(name, _)| {
                let name = name.to_string_lossy();
                let starts = |prefixes: &[&str]| prefixes.iter().any(|p| name.starts_with(p));
                if KEPT.contains(&&*name) {
                    return true;
                }
                if starts(&BILLING_PREFIXES) {
                    removed.push(name.into_owned());
                    return false;
                }
                name != "PATH" && !FOREIGN.contains(&&*name) && !starts(&FOREIGN_PREFIXES)
            })
            .collect();
        removed.sort_unstable();
        let mut set = |name: &str, value: OsString| variables.push((name.into(), value));
        set("PATH", path.to_owned());
        set("TERM", "xterm-256color".into());
        set("COLORTERM", "truecolor".into());
        set(bw_proto::ENV_SOCKET, options.socket.clone().into());
        set(bw_proto::ENV_SESSION, options.session.clone().into());
        set(bw_proto::ENV_WORKSPACE, options.workspace.clone().into());
        // Without it, accented letters arrive broken.
        if !variables.iter().any(|(name, _)| name == "LANG" || name == "LC_ALL") {
            variables.push(("LANG".into(), "en_US.UTF-8".into()));
        }
        Self { variables, removed }
    }
}

/// The folders to search for programs, `first` before all others. The login
/// shell is only asked when bitwerk's own `PATH` does not have `program`.
pub fn search_path(first: &Path, program: &str, stopped: &dyn Fn() -> bool) -> OsString {
    static SHELL: OnceLock<Option<OsString>> = OnceLock::new();

    let own = std::env::var_os("PATH").unwrap_or_default();
    let shell = if find(program, &own).is_some() {
        None
    } else if let Some(known) = SHELL.get() {
        known.clone()
    } else {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
        let answer = ask_shell(&shell, stopped);
        // Stopped is not an answer; ask again next time.
        if !stopped() {
            let _ = SHELL.set(answer.clone());
        }
        answer
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    join(first, shell.as_deref(), &own, home.as_deref())
}

fn join(first: &Path, shell: Option<&OsStr>, own: &OsStr, home: Option<&Path>) -> OsString {
    let mut folders = vec![first.to_owned()];
    let known = std::env::split_paths(shell.unwrap_or_default()).chain(std::env::split_paths(own));
    let usual = home.into_iter().flat_map(|home| HOME_FOLDERS.map(|f| home.join(f)));
    for folder in known.chain(usual).chain(FOLDERS.map(PathBuf::from)) {
        // A relative folder would mean a different one for the AI.
        if folder.is_absolute() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    // Fails for a folder with a colon in its name, which cannot be expressed.
    std::env::join_paths(&folders).unwrap_or_else(|_| own.to_owned())
}

/// The first program with this name.
pub fn find(program: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(program))
        .find(|file| is_program(file))
}

pub fn is_program(file: &Path) -> bool {
    let Ok(data) = file.metadata() else { return false };
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&data.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = true;
    data.is_file() && runs
}

/// `PATH` as the user's terminal has it. Most people set it in a file that
/// only interactive shells read.
fn ask_shell(shell: &OsStr, stopped: &dyn Fn() -> bool) -> Option<OsString> {
    const MARK: &str = "bitwerk-path";
    let mut command = Command::new(shell);
    // Start files print whatever they like, so the answer is between marks.
    // `printenv` gives the same form in every shell.
    let ask = format!("echo {MARK}; /usr/bin/printenv PATH; echo {MARK}");
    command.arg("-ilc").arg(ask);
    let output = run_limited(command, SHELL_LIMIT, stopped);
    if output.is_none() {
        tracing::warn!("the login shell did not tell its PATH");
    }
    let output = output?;
    let path = output.split(MARK).nth(1)?.trim();
    (!path.is_empty() && !path.contains('\n')).then(|| path.into())
}

/// Output of a short helper program, or `None` when it fails, takes too long
/// or `stopped` becomes true.
pub fn run_limited(mut command: Command, limit: Duration, stopped: &dyn Fn() -> bool) -> Option<String> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // Its own group: it cannot take keys from a terminal that bitwerk was
    // started from.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().ok()?;
    let output = child.stdout.take()?;
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let reader = std::thread::Builder::new().name("agent-helper".into()).spawn(move || {
        let mut text = Vec::new();
        let _ = output.take(MAX_OUTPUT).read_to_end(&mut text);
        let _ = sender.send(text);
    });
    let end = Instant::now() + limit;
    let mut status = None;
    while reader.is_ok() && status.is_none() && Instant::now() < end && !stopped() {
        status = child.try_wait().ok().flatten();
        if status.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    // A background program can keep the output open; what matters was
    // written before.
    let text = receiver.recv_timeout(Duration::from_millis(500)).ok()?;
    status.filter(std::process::ExitStatus::success).map(|_| String::from_utf8_lossy(&text).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> StartOptions {
        StartOptions {
            session: "s1".into(),
            workspace: "w1".into(),
            socket: "/tmp/b.sock".into(),
            data_dir: "/data".into(),
            bwerk_dir: "/app".into(),
            resume: None,
            instructions: String::new(),
        }
    }

    #[test]
    fn billing_and_foreign_variables_are_removed() {
        let own = [
            ("HOME", "/home/a"),
            ("PATH", "/old"),
            ("ANTHROPIC_API_KEY", "secret"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("CLAUDE_CODE_OAUTH_TOKEN", "login"),
            ("CLAUDE_CODE_SESSION_ID", "x"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CONFIG_DIR", "/cfg"),
            ("TERM_PROGRAM", "iTerm.app"),
            ("TMUX", "x"),
            ("BITWERK_SESSION", "other"),
            ("HTTPS_PROXY", "p"),
        ];
        let own = own.into_iter().map(|(k, v)| (k.into(), v.into()));
        let env = Environment::new(own, OsStr::new("/app:/usr/bin"), &options());
        assert_eq!(env.removed, ["ANTHROPIC_API_KEY", "CLAUDE_CODE_USE_BEDROCK"]);
        let mut names: Vec<_> = env.variables.iter().map(|(k, v)| format!("{}={}", k.display(), v.display())).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "BITWERK_SESSION=s1",
                "BITWERK_SOCKET=/tmp/b.sock",
                "BITWERK_WORKSPACE=w1",
                "CLAUDE_CODE_OAUTH_TOKEN=login",
                "CLAUDE_CONFIG_DIR=/cfg",
                "COLORTERM=truecolor",
                "HOME=/home/a",
                "HTTPS_PROXY=p",
                "LANG=en_US.UTF-8",
                "PATH=/app:/usr/bin",
                "TERM=xterm-256color",
            ]
        );
    }

    // Unix paths: elsewhere they are not absolute and `:` does not separate.
    #[cfg(unix)]
    #[test]
    fn our_folder_comes_first_and_no_folder_twice() {
        let path = join(
            Path::new("/app"),
            Some(OsStr::new("/shell:/usr/bin:relative")),
            OsStr::new("/usr/bin:/own:/app"),
            Some(Path::new("/home/a")),
        );
        let path = path.to_str().unwrap();
        assert!(path.starts_with("/app:/shell:/usr/bin:/own:/home/a/.local/bin:"), "{path}");
        assert_eq!(path.matches("/app").count(), 1);
        assert!(!path.contains("relative"));
    }

    #[cfg(unix)]
    #[test]
    fn helpers_are_limited() {
        let sh = |script: &str| {
            let mut command = Command::new("/bin/sh");
            command.arg("-c").arg(script);
            command
        };
        let run = |script, limit| run_limited(sh(script), limit, &|| false);
        let long = Duration::from_secs(10);
        assert_eq!(run("echo hi", long).as_deref(), Some("hi\n"));
        assert_eq!(run("echo hi; exit 1", long), None);
        let start = Instant::now();
        assert_eq!(run("sleep 20", Duration::from_millis(50)), None);
        assert_eq!(run_limited(sh("sleep 20"), long, &|| true), None);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn the_shell_may_print_other_things() {
        use std::os::unix::fs::PermissionsExt as _;

        let file = std::env::temp_dir().join(format!("bw-agent-shell-{}", std::process::id()));
        let script = "#!/bin/sh\necho Welcome\nPATH=/one:/two\neval \"$2\"\necho Bye\n";
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(ask_shell(file.as_os_str(), &|| false), Some("/one:/two".into()));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(ask_shell(OsStr::new("/nowhere/sh"), &|| false), None);
    }

    /// As when opened from Finder. Run the test program with
    /// `env -i HOME="$HOME" SHELL="$SHELL" PATH=/usr/bin:/bin`.
    #[test]
    #[ignore = "needs an installed Claude Code and the environment above"]
    fn finds_claude_without_a_path() {
        assert_eq!(std::env::var("PATH").unwrap(), "/usr/bin:/bin");
        let start = Instant::now();
        let path = search_path(Path::new("/app"), "claude", &|| false);
        println!("{:?}, {} folders", start.elapsed(), std::env::split_paths(&path).count());
        assert!(find("claude", &path).is_some());
        let shell = std::env::var_os("SHELL").unwrap();
        assert!(ask_shell(&shell, &|| false).is_some());
    }

    #[test]
    fn finds_only_programs() {
        let path = OsStr::new("/nowhere:/usr/bin:/bin");
        if cfg!(unix) {
            assert!(find("sh", path).is_some());
        }
        assert_eq!(find("bitwerk-no-such-program", path), None);
        assert!(!is_program(Path::new("/")));
    }
}
