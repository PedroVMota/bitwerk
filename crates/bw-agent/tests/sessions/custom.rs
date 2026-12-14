use std::path::PathBuf;

use bw_agent::{AgentEvent, AgentState, CustomTool, FailureReason, TerminalOnly, TerminalUse, UserMessage};

use crate::rig::{Rig, silent};

fn rig(program: &str, args: &[&str]) -> Rig {
    let mut tool = CustomTool::new(PathBuf::from(program));
    tool.args = args.iter().map(ToString::to_string).collect();
    Rig::new(|_| Box::new(TerminalOnly::new(tool, silent())))
}

#[test]
fn any_program_gets_instructions_and_environment() {
    let script = "head -1 AGENTS.md; tail -1 AGENTS.md; command -v bwerk; \
                  while read -r line; do echo \"<$line>\"; done";
    let mut rig = rig("sh", &["-c", script]);
    rig.options.instructions = "Use only NAND gates.".into();
    rig.start();
    rig.wait("terminal", |e| matches!(e, AgentEvent::TerminalNeeded { .. }));
    rig.wait_state(AgentState::Ready);
    assert_eq!(rig.backend.capabilities().terminal, TerminalUse::Always);
    let id = rig.backend.send(UserMessage::new("hello")).unwrap();
    rig.wait("typed", |e| *e == AgentEvent::MessageAccepted { id });
    let terminal = rig.backend.terminal().unwrap();
    let start = std::time::Instant::now();
    while !terminal.text().contains("<hello>") {
        assert!(start.elapsed().as_secs() < 10, "{}", terminal.text());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let text = terminal.text();
    assert!(text.contains("You are the assistant inside bitwerk"), "{text}");
    assert!(text.contains("Use only NAND gates."), "{text}");
    assert!(text.replace('\n', "").contains(&rig.tools.join("bwerk").display().to_string()));
    rig.backend.stop();
    rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));
}

#[test]
fn a_missing_program_is_reported() {
    let mut rig = rig("bitwerk-no-such-program", &[]);
    rig.start();
    rig.wait("failure", |e| matches!(e, AgentEvent::Failed { reason: FailureReason::NotInstalled, .. }));
}
