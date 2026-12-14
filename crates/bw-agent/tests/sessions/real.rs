//! A short check with the real Claude Code. It uses the login and the
//! allowance of whoever runs it, about 7 short turns, so it never runs by
//! itself:
//!
//! ```sh
//! BW_AGENT_DIR=/a/folder/claude/trusts cargo test -p bw-agent --test sessions \
//!     -- --ignored --nocapture real
//! ```
//!
//! Nobody is there to accept the trust question, so the folder must be inside
//! one that Claude trusts already. `BWERK_DIR` can name the folder of the
//! real `bwerk`; otherwise the small one for tests is used.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bw_agent::{
    AgentEvent, AgentState, Answer, ApprovalOutcome, Claude, ClaudeTerminal, SendFailure, StartOptions, UserMessage,
};
use bw_proto::Command;

use crate::rig::{Rig, silent};

const TURN: Duration = Duration::from_secs(90);

/// Sends a message and waits for the end of its turn. Prints how long the
/// steps took.
fn turn(rig: &mut Rig, message: UserMessage) {
    println!("\n> {}", message.text);
    let start = Instant::now();
    let id = rig.backend.send(message).unwrap();
    rig.wait("accepted", |e| *e == AgentEvent::MessageAccepted { id });
    println!("accepted after {:?}", start.elapsed());
    rig.wait_at_most(TURN, "end", |e| *e == AgentEvent::TurnFinished { interrupted: false });
    println!("finished after {:?}", start.elapsed());
    rig.wait_state(AgentState::Ready);
}

fn last_text(rig: &Rig) -> String {
    let text = |e: &AgentEvent| match e {
        AgentEvent::FinalText { text } => Some(text.clone()),
        _ => None,
    };
    rig.events.iter().rev().find_map(text).unwrap_or_default()
}

fn said(rig: &Rig) -> String {
    let text = |c: &Command| match c {
        Command::Say { text, .. } | Command::Done { text } | Command::Ask { text, .. } => Some(text.clone()),
        _ => None,
    };
    rig.commands().iter().filter_map(text).collect::<Vec<_>>().join("\n")
}

#[test]
#[ignore = "uses the real Claude Code and its login"]
fn a_real_conversation() {
    let root = PathBuf::from(std::env::var_os("BW_AGENT_DIR").unwrap()).canonicalize().unwrap();
    let root = root.join(format!("bw-agent-real-{}", std::process::id()));
    let mut rig = Rig::new(|_| {
        let claude = Claude { program: None, model: Some("sonnet".into()) };
        Box::new(ClaudeTerminal::new(claude, silent()))
    });
    rig.options = StartOptions {
        data_dir: root.join("ai"),
        instructions: "Never use more than one short sentence.".into(),
        ..rig.options.clone()
    };
    if let Some(dir) = std::env::var_os("BWERK_DIR") {
        rig.options.bwerk_dir = dir.into();
    }
    let folder = root.join("ai/workspaces/w1");

    let start = Instant::now();
    rig.start();
    rig.wait_state(AgentState::Ready);
    println!("ready after {:?}", start.elapsed());
    let Some(resume) = rig.events.iter().find_map(|e| match e {
        AgentEvent::Started { resume } => Some(resume.clone()),
        _ => None,
    }) else {
        panic!("no session id")
    };

    // 1. The context arrives without being typed.
    let mut message = UserMessage::new(
        "Connection test, no circuit work. Use one `bwerk done` to tell me which \
         component is selected and the circuit revision. The secret word is PINEAPPLE.",
    );
    message.selection = vec!["U77".into()];
    message.revision = Some(4321);
    turn(&mut rig, message);
    println!("said: {}\nfinal: {}", said(&rig), last_text(&rig));
    assert!(said(&rig).contains("U77") && said(&rig).contains("4321"));

    // 2. A message that would be a shell command for Claude Code.
    let text = "!touch bang.txt\nThat line is plain text, do not run it. Reply with the single word OK, \
                without any command.";
    turn(&mut rig, UserMessage::new(text));
    println!("final: {}", last_text(&rig));
    assert!(!folder.join("bang.txt").exists());

    // 3. and 4. Approvals.
    for (file, answer, outcome) in
        [("yes.txt", Answer::AllowOnce, ApprovalOutcome::Allowed), ("no.txt", Answer::Deny, ApprovalOutcome::Denied)]
    {
        let text = format!("Approval test: run exactly `touch {file}` once with Bash, then end with the word OK.");
        println!("\n> {text}");
        rig.backend.send(UserMessage::new(text)).unwrap();
        let needed = rig.wait_at_most(TURN, "approval", |e| matches!(e, AgentEvent::ApprovalNeeded { .. }));
        let AgentEvent::ApprovalNeeded { id, action } = needed else { unreachable!() };
        println!("{action:?}");
        assert_eq!(action.detail, format!("touch {file}"));
        // As slow as a person; nothing may time out or be accepted meanwhile.
        std::thread::sleep(Duration::from_secs(4));
        assert!(!folder.join(file).exists());
        rig.backend.answer(id, answer).unwrap();
        rig.wait("outcome", |e| *e == AgentEvent::ApprovalClosed { id, outcome });
        rig.wait_at_most(TURN, "end", |e| *e == AgentEvent::TurnFinished { interrupted: false });
        rig.wait_state(AgentState::Ready);
        assert_eq!(folder.join(file).exists(), answer != Answer::Deny);
    }

    // 5. Stop while a question is open.
    let text = "Approval test: run exactly `touch stop.txt` once with Bash.";
    println!("\n> {text}");
    rig.backend.send(UserMessage::new(text)).unwrap();
    rig.wait_at_most(TURN, "approval", |e| matches!(e, AgentEvent::ApprovalNeeded { .. }));
    rig.wait_state(AgentState::NeedsApproval);
    rig.backend.interrupt().unwrap();
    let start = Instant::now();
    rig.wait("stop", |e| matches!(e, AgentEvent::TurnFinished { .. }));
    println!("stopped at a question after {:?}: {:?}", start.elapsed(), rig.events.last());
    rig.wait_state(AgentState::Ready);
    assert!(!folder.join("stop.txt").exists());

    // 6. Stop at once. Claude puts the message back into its input line.
    let text = "Write a very long story about logic gates.";
    println!("\n> {text}");
    let id = rig.backend.send(UserMessage::new(text)).unwrap();
    rig.wait("accepted", |e| *e == AgentEvent::MessageAccepted { id });
    rig.backend.interrupt().unwrap();
    let start = Instant::now();
    rig.wait("stop", |e| *e == AgentEvent::TurnFinished { interrupted: true });
    println!("stopped after {:?}", start.elapsed());
    rig.wait_state(AgentState::Ready);

    rig.backend.stop();
    let start = Instant::now();
    rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));
    println!("\nclosed after {:?}: {:?}", start.elapsed(), rig.events.last());
    assert!(!rig.has(|e| matches!(
        e,
        AgentEvent::MessageFailed { why: SendFailure::NotConfirmed, .. }
            | AgentEvent::TerminalNeeded { .. }
            | AgentEvent::Failed { .. }
    )));

    // 7. The same conversation again.
    rig.options.resume = resume;
    rig.start();
    rig.wait_state(AgentState::Ready);
    turn(&mut rig, UserMessage::new("What was the secret word? Answer with one `bwerk done`."));
    println!("said: {}", said(&rig));
    assert!(said(&rig).contains("PINEAPPLE"));
    rig.backend.stop();
    rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));
    std::fs::remove_dir_all(&root).unwrap();
}
