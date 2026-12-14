//! Closing everything before the application ends. In its own file, because
//! `finish_closing` waits for every session of the process.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bw_agent::{AgentBackend as _, AgentEvent, AgentState, CustomTool, StartOptions, TerminalOnly, finish_closing};

#[test]
fn nothing_is_left_after_closing() {
    let root = std::env::temp_dir().join(format!("bw-agent-closing-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let helper = root.join("bwerk");
    std::fs::write(&helper, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut tool = CustomTool::new("sh");
    tool.args = vec!["-c".into(), "trap '' TERM HUP; while :; do sleep 1; done".into()];
    let mut backend = TerminalOnly::new(tool, Arc::new(|| {}));
    let options = StartOptions {
        session: "s1".into(),
        workspace: "w1".into(),
        socket: root.join("no.sock"),
        data_dir: root.join("data"),
        bwerk_dir: root.clone(),
        resume: None,
        instructions: String::new(),
    };
    backend.start(options).unwrap();
    while backend.events().recv_timeout(Duration::from_secs(10)).unwrap() != AgentEvent::StateChanged(AgentState::Ready)
    {
    }
    let pid = backend.terminal().unwrap().pid().unwrap().to_string();
    let runs = || {
        let ps = std::process::Command::new("/bin/ps").args(["-o", "pid=", "-p", &pid]).output();
        !ps.unwrap().stdout.is_empty()
    };
    assert!(runs());
    assert!(!finish_closing(Duration::from_millis(50)), "it still runs");
    let start = Instant::now();
    drop(backend);
    assert!(start.elapsed() < Duration::from_millis(100), "dropping must not wait");
    assert!(finish_closing(Duration::from_secs(6)));
    assert!(!runs());
    std::fs::remove_dir_all(&root).unwrap();
}
