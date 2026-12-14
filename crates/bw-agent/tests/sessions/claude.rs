//! `ClaudeTerminal` with the imitation in `claude.pl`.

use std::path::Path;
use std::time::Duration;

use bw_agent::{
    AgentBackend, AgentEvent, AgentState, Answer, ApprovalOutcome, Claude, ClaudeTerminal, FailureReason, SendFailure,
    UserMessage,
};
use bw_proto::Command;
use bw_term::{Key, Modifiers};

use crate::rig::{Rig, silent};

fn claude(tools: &Path) -> Box<dyn AgentBackend> {
    let claude = Claude { program: Some(tools.join("claude")), model: None };
    Box::new(ClaudeTerminal::new(claude, silent()))
}

fn rig(mode: &str) -> Rig {
    let rig = Rig::new(claude);
    std::fs::write(rig.tools.join("mode"), mode).unwrap();
    rig
}

fn ready() -> Rig {
    let mut rig = rig("");
    rig.start();
    rig.wait_state(AgentState::Ready);
    rig
}

fn finished(interrupted: bool) -> impl Fn(&AgentEvent) -> bool {
    move |e| *e == AgentEvent::TurnFinished { interrupted }
}

#[test]
fn a_conversation_with_context() {
    let mut rig = ready();
    // The first session only checked the main folder.
    let data = rig.options.data_dir.display().to_string();
    let starts = format!("start new {data}/workspaces\nstart new {data}/workspaces/w1\n");
    assert!(rig.log().replace("end\n", "").starts_with(&starts), "{}", rig.log());

    let text = "say olá 日本!\n\n\t/help \\";
    let mut message = UserMessage::new(text);
    message.selection = vec!["U1".into()];
    message.revision = Some(41);
    let id = rig.backend.send(message).unwrap();
    rig.wait("accepted", |e| *e == AgentEvent::MessageAccepted { id });
    rig.wait("text", |e| *e == AgentEvent::FinalText { text: "done".into() });
    rig.wait("turn", finished(false));
    rig.wait_state(AgentState::Ready);
    let log = rig.log();
    let sent = r#"message "Message from the bitwerk chat:\nsay olá 日本!\n\n    /help \\ ""#;
    assert!(log.contains(sent), "{log}");
    assert!(log.contains("Selected on the canvas: U1\nCircuit revision: 41\n"), "{log}");
    assert_eq!(rig.commands(), [Command::Say { text: "working".into(), show: Vec::new() }]);

    // Nothing is left of the first message.
    rig.backend.send(UserMessage::new("exit")).unwrap();
    rig.wait("turn", finished(false));
    assert!(rig.log().contains(r#"message "Message from the bitwerk chat:\nexit""#));

    rig.backend.stop();
    rig.wait("exit", |e| *e == AgentEvent::Exited { code: Some(143) });
    assert!(!rig.has(|e| matches!(e, AgentEvent::Failed { .. })));
    assert!(rig.backend.terminal().is_none());
    // Claude could still report its end.
    assert!(rig.log().ends_with("end\n"));
}

#[test]
fn the_user_accepts_the_folder_once() {
    let mut rig = rig("trust");
    rig.start();
    rig.wait_state(AgentState::NeedsSetup);
    rig.wait("terminal", |e| matches!(e, AgentEvent::TerminalNeeded { .. }));
    assert!(rig.backend.send(UserMessage::new("hi")).is_err());
    std::thread::sleep(Duration::from_secs(1));
    assert!(!rig.log().contains("accepted"), "nobody accepted it");
    let terminal = rig.backend.terminal().unwrap();
    assert!(terminal.text().contains("trust this folder"));
    terminal.key(Key::Char('y'), Modifiers::default()).unwrap();
    rig.wait_state(AgentState::Ready);
    let main = rig.options.data_dir.join("workspaces").display().to_string();
    assert!(rig.log().contains(&format!("accepted {main}\n")), "{}", rig.log());
    assert!(rig.log().contains(&format!("start new {main}/w1\n")));
    rig.backend.stop();
    rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));

    // The next start goes directly to the workspace.
    std::fs::remove_file(rig.tools.join("log")).unwrap();
    rig.start();
    rig.wait_state(AgentState::Ready);
    assert_eq!(rig.log(), format!("start new {main}/w1\n"));
    rig.backend.stop();
    rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));

    // Taken back: the question moves to the main folder.
    std::fs::remove_file(rig.tools.join("accepted")).unwrap();
    rig.start();
    rig.wait_state(AgentState::NeedsSetup);
    assert!(rig.log().ends_with(&format!("start new {main}\n")), "{}", rig.log());
}

#[test]
fn refusing_the_folder_ends_the_session() {
    let mut rig = rig("trust");
    rig.start();
    rig.wait_state(AgentState::NeedsSetup);
    let terminal = rig.backend.terminal().unwrap();
    terminal.key(Key::Enter, Modifiers::default()).unwrap();
    let failed = rig.wait("failure", |e| matches!(e, AgentEvent::Failed { .. }));
    let AgentEvent::Failed { reason, detail } = failed else { unreachable!() };
    assert_eq!(reason, FailureReason::NotTrusted);
    assert!(detail.contains("isn't trusted"));
    rig.wait("exit", |e| *e == AgentEvent::Exited { code: Some(1) });
}

#[test]
fn approvals_wait_for_the_user() {
    let mut rig = ready();
    let mut ask = |text: &str, answer, outcome, decision: &str| {
        rig.backend.send(UserMessage::new(text)).unwrap();
        let (id, action) = rig.wait_approval();
        assert_eq!(format!("approve {}", action.detail), text);
        rig.backend.answer(id, answer).unwrap();
        rig.wait("outcome", |e| *e == AgentEvent::ApprovalClosed { id, outcome });
        rig.wait("turn", finished(false));
        assert!(rig.log().ends_with(&format!("decision {decision}\n")));
    };
    ask("approve touch a", Answer::AllowOnce, ApprovalOutcome::Allowed, "allow");
    ask("approve touch a", Answer::Deny, ApprovalOutcome::Denied, "deny");
    ask("approve touch b", Answer::AllowInChat, ApprovalOutcome::Allowed, "allow");
    rig.events.clear();
    rig.backend.send(UserMessage::new("approve touch b")).unwrap();
    rig.wait("turn", finished(false));
    assert!(!rig.has(|e| matches!(e, AgentEvent::ApprovalNeeded { .. })));

    // Stop refuses the question and ends the turn.
    rig.backend.send(UserMessage::new("approve touch c")).unwrap();
    rig.wait_approval();
    rig.wait_state(AgentState::NeedsApproval);
    rig.backend.interrupt().unwrap();
    rig.wait("turn", finished(true));
    assert!(rig.log().ends_with("decision deny\n"));
}

#[test]
fn stopping_and_going_on() {
    let mut rig = ready();
    rig.backend.send(UserMessage::new("long")).unwrap();
    rig.wait_state(AgentState::Working);
    rig.backend.interrupt().unwrap();
    rig.wait("turn", finished(true));
    // Stopped at once: the message is put back into the input line, and must
    // not become part of the next one.
    rig.backend.send(UserMessage::new("back\nsecond line")).unwrap();
    rig.backend.interrupt().unwrap_or_default();
    let stopped = rig.wait("end", |e| matches!(e, AgentEvent::TurnFinished { .. } | AgentEvent::MessageFailed { .. }));
    if matches!(stopped, AgentEvent::MessageFailed { .. }) {
        rig.backend.send(UserMessage::new("back\nsecond line")).unwrap();
        rig.wait_state(AgentState::Working);
        rig.backend.interrupt().unwrap();
        rig.wait("turn", finished(true));
    }
    rig.wait_state(AgentState::Ready);
    rig.backend.send(UserMessage::new("next")).unwrap();
    rig.wait("turn", finished(false));
    assert!(rig.log().ends_with("message \"Message from the bitwerk chat:\\nnext\"\n"));
}

#[test]
fn lost_messages_limits_and_crashes() {
    let mut rig = ready();
    let id = rig.backend.send(UserMessage::new("lost")).unwrap();
    rig.wait("loss", |e| *e == AgentEvent::MessageFailed { id, why: SendFailure::NotConfirmed });
    rig.wait("terminal", |e| matches!(e, AgentEvent::TerminalNeeded { .. }));
    assert_eq!(rig.log().matches("lost a message").count(), 1);
    rig.wait_state(AgentState::Ready);
    rig.backend.send(UserMessage::new("limit")).unwrap();
    rig.wait("limit", |e| {
        let (reason, detail) = (FailureReason::UsageLimit, "Resets at 6pm".into());
        *e == AgentEvent::Failed { reason, detail }
    });
    rig.wait_state(AgentState::LimitReached);
    rig.backend.send(UserMessage::new("crash")).unwrap();
    rig.wait("crash", |e| {
        let (reason, detail) = (FailureReason::Crashed, "fatal: something broke".into());
        *e == AgentEvent::Failed { reason, detail }
    });
    rig.wait("exit", |e| *e == AgentEvent::Exited { code: Some(3) });
}

#[test]
fn closing_while_a_question_is_open() {
    let mut rig = ready();
    rig.backend.send(UserMessage::new("approve touch a")).unwrap();
    rig.wait_approval();
    rig.backend.stop();
    rig.wait("outcome", |e| matches!(e, AgentEvent::ApprovalClosed { outcome: ApprovalOutcome::Cancelled, .. }));
    rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));
    assert_eq!(rig.backend.state(), AgentState::Closed);
}

#[test]
fn problems_before_the_start_are_explained() {
    let failure = |rig: &mut Rig| {
        rig.start();
        let failed = rig.wait("failure", |e| matches!(e, AgentEvent::Failed { .. }));
        rig.wait("exit", |e| matches!(e, AgentEvent::Exited { .. }));
        let AgentEvent::Failed { reason, detail } = failed else { unreachable!() };
        (reason, detail)
    };
    let (reason, detail) = failure(&mut rig("old"));
    assert_eq!(reason, FailureReason::TooOld);
    assert!(detail.contains("2.1.100") && detail.contains("2.1.335"));

    let mut forgotten = rig("forgotten");
    forgotten.options.resume = Some("0000".into());
    let (reason, detail) = failure(&mut forgotten);
    assert_eq!(reason, FailureReason::CannotResume);
    assert!(detail.contains("No conversation found"));

    let mut missing = rig("");
    std::fs::remove_file(missing.tools.join("claude")).unwrap();
    assert_eq!(failure(&mut missing).0, FailureReason::NotInstalled);
    std::fs::remove_file(missing.tools.join("bwerk")).unwrap();
    assert_eq!(failure(&mut missing).0, FailureReason::MissingHelper);
}

#[test]
fn resuming_uses_the_same_id() {
    let mut rig = rig("");
    rig.options.resume = Some("11111111-2222-4333-8444-555555555555".into());
    rig.start();
    let id = rig.options.resume.clone();
    rig.wait("start", |e| *e == AgentEvent::Started { resume: id.clone() });
    let folder = rig.options.data_dir.join("workspaces/w1").display().to_string();
    assert!(rig.log().contains(&format!("start resume {folder}\n")));
}
