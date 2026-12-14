use std::time::Duration;

use bw_agent::{
    ActionSummary, AgentError, AgentEvent, AgentState, Answer, ApprovalOutcome, FailureReason, Reaction, Script,
    Scripted, ScriptedTool, SendFailure, Step, UserMessage,
};
use bw_proto::Command;

use crate::rig::{Rig, silent};

fn rig(script: Script) -> (Rig, ScriptedTool) {
    let tool = ScriptedTool::new(script);
    let backend = Box::new(Scripted::new(tool.clone(), silent()));
    let mut rig = Rig::new(|_| backend);
    rig.start();
    (rig, tool)
}

fn turns<const N: usize>(turns: [Vec<Step>; N]) -> Script {
    Script { start: Vec::new(), turns: turns.map(Reaction::Work).to_vec() }
}

#[test]
fn runs_real_commands() {
    let hook = Step::Bwerk { args: vec!["hook".into()], input: r#"{"hook_event_name":"Stop"}"#.into() };
    let steps = vec![Step::bwerk(["say", "hello"]), hook, Step::FinalText("OK".into())];
    let (mut rig, tool) = rig(turns([steps]));
    rig.wait_state(AgentState::Ready);
    let id = rig.backend.send(UserMessage::new("hi")).unwrap();
    assert_eq!(rig.backend.send(UserMessage::new("again")), Err(AgentError::Busy));
    rig.wait("turn", |e| *e == AgentEvent::TurnFinished { interrupted: false });
    assert!(rig.has(|e| *e == AgentEvent::MessageAccepted { id }));
    assert_eq!(rig.commands(), [Command::Say { text: "hello".into(), show: Vec::new() }]);
    let results = tool.results();
    assert_eq!((results[0].code, results[0].output.as_str()), (Some(0), "ok\n"));
    assert_eq!((results[1].code, results[1].output.as_str()), (Some(0), ""));
}

#[test]
fn approvals_failures_and_lost_messages() {
    let approval = || Step::Approval {
        action: ActionSummary::default(),
        allowed: vec![Step::FinalText("yes".into())],
        denied: vec![Step::FinalText("no".into())],
    };
    let mut script = turns([
        vec![approval()],
        vec![approval()],
        vec![Step::Fail { reason: FailureReason::UsageLimit, detail: "6pm".into() }],
    ]);
    script.turns.push(Reaction::Ignore);
    script.turns.push(Reaction::Work(vec![Step::Exit(4)]));
    let (mut rig, _) = rig(script);
    rig.wait_state(AgentState::Ready);
    for (answer, outcome, text) in
        [(Answer::AllowOnce, ApprovalOutcome::Allowed, "yes"), (Answer::Deny, ApprovalOutcome::Denied, "no")]
    {
        rig.backend.send(UserMessage::new("go")).unwrap();
        let (id, _) = rig.wait_approval();
        rig.wait_state(AgentState::NeedsApproval);
        rig.backend.answer(id, answer).unwrap();
        rig.wait("outcome", |e| *e == AgentEvent::ApprovalClosed { id, outcome });
        rig.wait("text", |e| *e == AgentEvent::FinalText { text: text.into() });
        rig.wait_state(AgentState::Ready);
    }
    rig.backend.send(UserMessage::new("go")).unwrap();
    rig.wait_state(AgentState::LimitReached);
    let id = rig.backend.send(UserMessage::new("go")).unwrap();
    rig.wait("loss", |e| *e == AgentEvent::MessageFailed { id, why: SendFailure::NotConfirmed });
    rig.wait_state(AgentState::Ready);
    rig.backend.send(UserMessage::new("go")).unwrap();
    rig.wait("exit", |e| *e == AgentEvent::Exited { code: Some(4) });
    assert_eq!(rig.backend.send(UserMessage::new("go")), Err(AgentError::NotRunning));
    // It can start again at once.
    rig.start();
    rig.wait_state(AgentState::Ready);
}

#[test]
fn work_can_be_stopped() {
    let long = Step::Wait(Duration::from_mins(10));
    let (mut rig, _) = rig(turns([vec![long.clone()], vec![long]]));
    rig.wait_state(AgentState::Ready);
    assert_eq!(rig.backend.interrupt(), Err(AgentError::NotWorking));
    rig.backend.send(UserMessage::new("go")).unwrap();
    rig.wait_state(AgentState::Working);
    rig.backend.interrupt().unwrap();
    rig.wait("turn", |e| *e == AgentEvent::TurnFinished { interrupted: true });
    rig.wait_state(AgentState::Ready);
    rig.backend.send(UserMessage::new("go")).unwrap();
    rig.wait_state(AgentState::Working);
    rig.backend.stop();
    rig.wait("exit", |e| *e == AgentEvent::Exited { code: None });
}
