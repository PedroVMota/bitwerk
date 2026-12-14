//! The whole panel without a window: real egui passes and the scripted AI.
//!
//! `BW_UI_PNG=<dir> cargo test -p bw-app chat_pictures` renders the main
//! states offscreen on the GPU and writes PNG files, to look at a change.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bw_agent::{FailureReason, Profile, Reaction, Script, Step};
use egui::{Event, ImeEvent, Key, Modifiers, PointerButton, Pos2, Rect, vec2};

use super::demo::{self, SamplePictures};
use super::model::{Delivery, Item, Loss};
use super::*;

const SIZE: egui::Vec2 = vec2(416.0, 760.0);

/// One chat on a screen of its own.
struct Rig {
    ctx: egui::Context,
    chat: Chat,
    access: Access,
    paused: bool,
    selection: Vec<String>,
    size: egui::Vec2,
    scale: f32,
    time: f64,
    actions: Vec<ChatAction>,
    sessions: usize,
    textures: egui::TexturesDelta,
    /// Names and places of what screen readers see.
    nodes: Vec<(String, egui::Role, Rect)>,
    repaint: Duration,
    /// Created for the first picture; it keeps the textures.
    gpu: Option<egui_wgpu::RenderState>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.textures.clear();
        self.chat.close();
    }
}

impl Rig {
    /// Before the first use.
    fn fresh(tools: Vec<Profile>) -> Self {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let chat = Chat::new(&ctx, ChatConfig { tools, settings_file: None });
        Self {
            ctx,
            chat,
            access: Access::Edit,
            paused: false,
            selection: Vec::new(),
            size: SIZE,
            scale: 1.0,
            time: 1.0,
            actions: Vec::new(),
            sessions: 0,
            textures: egui::TexturesDelta::default(),
            nodes: Vec::new(),
            repaint: Duration::MAX,
            gpu: None,
        }
    }

    /// Ready to write the first message.
    fn new(turns: Vec<Vec<Step>>) -> Self {
        let script = Script { start: Vec::new(), turns: turns.into_iter().map(Reaction::Work).collect() };
        let mut rig = Self::fresh(vec![Profile::scripted(script)]);
        rig.chat.settings.tool = Some("scripted".into());
        rig.chat.settings.notice_seen = true;
        rig.chat.view = View::Talk;
        rig.chat.open_workspace("w1", None);
        rig
    }

    fn pass(&mut self, events: Vec<Event>) -> Vec<egui::epaint::ClippedShape> {
        self.time += 1.0 / 60.0;
        let mut actions = self.chat.update(7);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            time: Some(self.time),
            events,
            focused: true,
            ..Default::default()
        };
        let mut input = input;
        if let Some(viewport) = input.viewports.get_mut(&egui::ViewportId::ROOT) {
            viewport.native_pixels_per_point = Some(self.scale);
        }
        let (chat, selection) = (&mut self.chat, &self.selection);
        let (access, paused) = (self.access, self.paused);
        let mut output = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(ui.visuals().panel_fill)).show(ui, |ui| {
                let has_label = |label: &str| ["A", "B", "S", "C", "U1", "U2"].contains(&label);
                let mut context = ChatContext {
                    project: "Half adder",
                    selection,
                    access,
                    paused,
                    has_label: &has_label,
                    colors: None,
                    pictures: &mut SamplePictures,
                };
                actions.extend(chat.show(ui, &mut context));
            });
        });
        self.textures.append(std::mem::take(&mut output.textures_delta));
        self.repaint = output.viewport_output.values().map(|v| v.repaint_delay).min().unwrap_or(Duration::MAX);
        if let Some(update) = output.platform_output.accesskit_update {
            self.nodes = update
                .nodes
                .iter()
                .filter_map(|(_, node)| {
                    let name = node.label().or_else(|| node.value())?;
                    let b = node.bounds()?;
                    #[allow(clippy::cast_possible_truncation, reason = "a small screen")]
                    let rect =
                        Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32));
                    Some((name.to_owned(), node.role(), rect))
                })
                .collect();
        }
        for action in actions {
            if let ChatAction::Start { resume } = &action {
                self.sessions += 1;
                self.chat.start(demo::options(&format!("s{}", self.sessions), "w1", resume.clone()));
            }
            self.actions.push(action);
        }
        output.shapes
    }

    /// Frames until `ready`.
    fn until(&mut self, what: &str, ready: impl Fn(&Chat) -> bool) {
        let start = Instant::now();
        while !ready(&self.chat) {
            assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
            self.pass(vec![]);
            std::thread::sleep(Duration::from_millis(1));
        }
        self.settle();
    }

    /// Frames until all animations ended.
    fn settle(&mut self) {
        for _ in 0..150 {
            self.pass(vec![]);
        }
    }

    fn place(&self, name: &str) -> Option<Rect> {
        self.nodes.iter().find(|(n, _, _)| n == name).map(|(_, _, rect)| *rect)
    }

    /// All places with this name, from top to bottom.
    fn places(&self, name: &str) -> Vec<Rect> {
        let mut places: Vec<Rect> = self.nodes.iter().filter(|n| n.0 == name).map(|n| n.2).collect();
        places.sort_by(|a, b| a.top().total_cmp(&b.top()));
        places
    }

    fn sees(&self, text: &str) -> bool {
        self.nodes.iter().any(|(name, _, _)| name.contains(text))
    }

    fn click_at(&mut self, pos: Pos2) {
        self.pass(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let modifiers = Modifiers::NONE;
            self.pass(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }]);
        }
        self.pass(vec![]);
    }

    fn click(&mut self, name: &str) {
        self.pass(vec![]);
        let place = self.place(name).unwrap_or_else(|| panic!("no {name:?} in {:#?}", self.nodes));
        self.click_at(place.center());
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.pass(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
        }
    }

    /// Writes and sends a message like a person.
    fn write(&mut self, text: &str) {
        self.chat.focus_input();
        self.pass(vec![]);
        self.pass(vec![Event::Text(text.into())]);
        self.key(Key::Enter, Modifiers::NONE);
    }

    fn kinds(&self) -> Vec<&'static str> {
        let kind = |item: &Item| match item {
            Item::User { delivery: Delivery::Lost(_), .. } => "lost",
            Item::User { .. } => "user",
            Item::Ai { fallback, .. } => {
                if *fallback {
                    "final"
                } else {
                    "ai"
                }
            }
            Item::Ask { .. } => "ask",
            Item::Change(_) => "change",
            Item::Test(_) => "test",
            Item::Proposal(_) => "proposal",
            Item::Review { .. } => "review",
            Item::Permission { .. } => "permission",
            Item::Notice { .. } => "notice",
        };
        self.chat.conversation.entries().iter().map(|e| kind(&e.item)).collect()
    }
}

fn wait(milliseconds: u64) -> Step {
    Step::Wait(Duration::from_millis(milliseconds))
}

const READY: fn(&Chat) -> bool = |c| c.state() == AgentState::Ready;
const WORKING: fn(&Chat) -> bool = |c| c.state() == AgentState::Working;

#[test]
fn the_first_message_starts_the_ai_and_is_sent() {
    let mut rig = Rig::new(vec![vec![Step::FinalText("Hello from the script.".into())]]);
    rig.selection = vec!["U1".into()];
    rig.pass(vec![]);
    assert!(rig.sees("What would you like to build?") && rig.sees("U1 selected"));
    rig.write("Hi");
    rig.until("the answer", |c| c.conversation.entries().len() == 2 && READY(c));
    assert_eq!(rig.kinds(), ["user", "final"]);
    assert!(rig.sees("Hello from the script."));
    let Item::User { selection, delivery, .. } = &rig.chat.conversation.entries()[0].item else { panic!() };
    assert_eq!((selection.as_slice(), *delivery), (&["U1".to_owned()][..], Delivery::Sent));
    assert!(rig.actions.iter().any(|a| matches!(a, ChatAction::RequestStarted { text, .. } if text == "Hi")));
    assert_eq!(rig.chat.session(), Some("s1"));
    assert_eq!(rig.chat.attention(), None, "already on the screen");
}

#[test]
fn messages_wait_can_be_changed_and_are_sent_in_order() {
    // Long enough to still be at work after all the frames below.
    let mut rig = Rig::new(vec![vec![wait(6_000)], vec![], vec![]]);
    rig.write("one");
    rig.until("work", WORKING);
    rig.write("two");
    rig.write("three");
    rig.write("four");
    rig.settle();
    assert_eq!(rig.chat.queue.items().len(), 3);
    assert!(rig.sees("Sent when the AI is ready"));
    // The second waiting message: changed in the input box, then kept.
    let pencils = rig.places("Change this message");
    rig.chat.composer.text = "a draft".into();
    rig.click_at(pencils[1].center());
    assert_eq!(rig.chat.composer.text, "three");
    rig.pass(vec![]);
    rig.pass(vec![Event::Text("!".into())]);
    rig.key(Key::Enter, Modifiers::NONE);
    assert_eq!(rig.chat.composer.text, "a draft");
    rig.settle();
    let crosses = rig.places("Do not send this message");
    rig.click_at(crosses[2].center());
    rig.until("both answers", |c| c.queue.is_empty() && READY(c));
    let sent: Vec<_> = rig
        .chat
        .conversation
        .entries()
        .iter()
        .filter_map(|e| if let Item::User { text, .. } = &e.item { Some(text.clone()) } else { None })
        .collect();
    assert_eq!(sent, ["one", "two", "three!"]);
}

#[test]
fn enter_while_composing_does_not_send() {
    let mut rig = Rig::new(vec![vec![]]);
    rig.chat.focus_input();
    rig.pass(vec![]);
    rig.pass(vec![]);
    let preedit = |text: &str| Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None });
    rig.pass(vec![Event::Text("caf".into())]);
    rig.pass(vec![preedit("´")]);
    rig.key(Key::Enter, Modifiers::NONE);
    assert!(rig.chat.conversation.is_empty() && rig.chat.queue.is_empty());
    rig.pass(vec![preedit(""), Event::Ime(ImeEvent::Commit("é".into()))]);
    assert_eq!(rig.chat.composer.text, "café");
    rig.key(Key::Enter, Modifiers::SHIFT);
    rig.pass(vec![Event::Text("à".into())]);
    assert_eq!(rig.chat.composer.text, "café\nà");
    rig.key(Key::Enter, Modifiers::NONE);
    assert_eq!(rig.chat.composer.text, "");
    rig.until("the message", |c| !c.conversation.is_empty());
}

#[test]
fn a_permission_needs_a_deliberate_click() {
    let ask = Step::Approval {
        action: demo::permission(),
        allowed: vec![Step::FinalText("Allowed.".into())],
        denied: vec![Step::FinalText("Denied.".into())],
    };
    let mut rig = Rig::new(vec![vec![ask]]);
    rig.write("save it");
    let start = Instant::now();
    while rig.chat.permissions.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(20));
        rig.pass(vec![]);
    }
    rig.pass(vec![]);
    assert_eq!(rig.chat.attention(), Some(Attention::Permission));
    assert!(rig.sees("bwerk show > circuit.txt"));
    assert!(rig.ctx.memory(egui::Memory::focused).is_some(), "the input box keeps the keyboard");
    // Enter in the input box, and on the button itself.
    rig.key(Key::Enter, Modifiers::NONE);
    let allow = rig.place("Allow once").unwrap().center();
    rig.click_at(allow);
    assert_eq!(rig.chat.permissions[0].answer, None, "a click right after it appeared");
    rig.settle();
    // Backwards from the input box: Deny, Allow in this chat, Allow once.
    rig.chat.focus_input();
    rig.pass(vec![]);
    rig.pass(vec![]);
    for _ in 0..3 {
        rig.key(Key::Tab, Modifiers::SHIFT);
        rig.key(Key::Enter, Modifiers::NONE);
        assert!(rig.chat.permissions.first().is_some_and(|p| p.answer.is_none()), "Enter never answers");
    }
    rig.click("Allow in this chat");
    rig.until("the end", |c| READY(c) && c.conversation.entries().len() == 3);
    assert_eq!(rig.kinds(), ["user", "permission", "final"]);
    assert!(rig.sees("You allowed in this chat: Run a command"));
}

#[test]
fn bitwerks_own_questions_are_answered_to_the_application() {
    let mut rig = Rig::new(vec![]);
    let ask = |id: &str| PermissionRequest {
        id: RequestId(id.into()),
        title: "Save the project".into(),
        detail: "/tmp/\u{202e}x.bitwerk".into(),
        in_chat: false,
    };
    rig.chat.ask_permission(ask("a"));
    rig.chat.ask_permission(ask("b"));
    rig.settle();
    assert!(rig.sees("/tmp/\\u{202e}x.bitwerk") && rig.sees("1 of 2"));
    assert!(rig.place("Allow in this chat").is_none());
    rig.click("Deny");
    let answer = ChatAction::Permission { request: RequestId("a".into()), answer: Answer::Deny };
    assert!(rig.actions.contains(&answer));
    rig.chat.withdraw_permission(&RequestId("b".into()));
    rig.pass(vec![]);
    assert!(rig.chat.permissions.is_empty());
}

#[test]
fn a_question_is_answered_with_a_button_or_in_words() {
    let mut rig = Rig::new(vec![vec![wait(1_500)], vec![], vec![], vec![]]);
    rig.write("count");
    rig.until("work", WORKING);
    rig.chat.ask("Stop at 9 or 15?", &["9".into(), "15".into()]);
    rig.write("and make it green");
    rig.until("the end of the turn", READY);
    // A message from before the question is not its answer.
    assert_eq!(rig.chat.queue.hold, Some(queue::Hold::Question));
    rig.click("15");
    rig.until("the rest", |c| c.queue.is_empty() && READY(c));
    let texts: Vec<_> = rig
        .chat
        .conversation
        .entries()
        .iter()
        .filter_map(|e| if let Item::User { text, .. } = &e.item { Some(text.as_str()) } else { None })
        .collect();
    assert_eq!(texts, ["count", "15", "and make it green"]);
    assert!(rig.sees("You chose 15"));
}

#[test]
fn stop_holds_the_waiting_messages() {
    let mut rig = Rig::new(vec![vec![wait(60_000)], vec![]]);
    rig.write("long work");
    rig.until("work", WORKING);
    rig.write("next");
    rig.click("Stop the AI");
    rig.until("the stop", READY);
    assert_eq!(rig.kinds(), ["user", "notice"]);
    assert_eq!(rig.chat.queue.items().len(), 1);
    rig.click("Send now");
    rig.until("the message", |c| c.queue.is_empty() && READY(c));
    assert_eq!(rig.kinds()[..3], ["user", "notice", "user"]);
}

#[test]
fn failures_are_explained_and_can_be_tried_again() {
    let limit = Step::Fail { reason: FailureReason::UsageLimit, detail: "Resets at 18:00.".into() };
    let mut rig = Rig::new(vec![vec![limit], vec![Step::FinalText("Now it works.".into())], vec![Step::Exit(3)]]);
    rig.write("go");
    rig.until("the limit", |c| c.state() == AgentState::LimitReached);
    assert!(rig.sees("You reached the usage limit") && rig.sees("Resets at 18:00."));
    rig.click("Try again");
    rig.until("the answer", READY);
    assert_eq!(rig.kinds(), ["user", "notice", "final"], "no second copy of the message");
    rig.write("crash");
    rig.until("the end", |c| c.state() == AgentState::Closed);
    assert!(rig.sees("code 3"));
    assert!(rig.actions.contains(&ChatAction::SessionEnded { session: "s1".into() }));
    rig.click("Start again");
    rig.until("the new session", READY);
    let resumed = rig.actions.iter().rev().find_map(|a| match a {
        ChatAction::Start { resume } => resume.clone(),
        _ => None,
    });
    assert_eq!(resumed.as_deref(), Some("s1"), "the conversation goes on");
}

#[test]
fn a_lost_message_can_be_sent_again() {
    let script = Script { start: vec![], turns: vec![Reaction::Ignore, Reaction::Work(vec![])] };
    let mut rig = Rig::new(vec![]);
    rig.chat.tools = vec![Profile::scripted(script)];
    rig.write("hello");
    rig.until("the failure", |c| {
        c.conversation
            .entries()
            .iter()
            .any(|e| matches!(e.item, Item::User { delivery: Delivery::Lost(Loss::NotConfirmed), .. }))
    });
    assert!(rig.sees("The AI did not confirm this message."));
    rig.click("Try again");
    rig.until("the second try", READY);
    assert_eq!(rig.kinds()[0], "user");
}

#[test]
fn changes_are_kept_undone_or_compared_by_the_application() {
    let mut rig = Rig::new(vec![vec![wait(1_500)]]);
    rig.write("build");
    rig.until("work", WORKING);
    rig.chat.circuit(demo::change("c1", Status::Running));
    rig.pass(vec![]);
    assert!(rig.repaint < Duration::from_millis(40), "the mark turns");
    rig.chat.circuit(demo::change("c1", Status::Done));
    rig.chat.done("Built: [S] and [gone].");
    rig.until("the end", READY);
    assert_eq!(rig.kinds(), ["user", "change", "ai", "review"]);
    assert!(rig.sees("Added 6 components, made 6 connections"));
    assert!(rig.sees("Built: S and [gone]."), "only labels that exist are links");
    // The cursor of the input box would still blink.
    rig.ctx.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
    rig.settle();
    assert!(rig.repaint > Duration::from_secs(1), "nothing moves: {:?}", rig.repaint);
    let changes = vec![ChangeId("c1".into())];
    rig.click("Compare");
    rig.click("Undo");
    assert!(rig.actions.contains(&ChatAction::Compare(changes.clone())));
    assert!(rig.actions.contains(&ChatAction::Undo(changes.clone())));
    rig.pass(vec![]);
    assert!(rig.place("Keep").is_some(), "until the application confirms");
    rig.chat.decided(&changes, Decision::Undone);
    rig.settle();
    assert!(rig.sees("Changes undone") && rig.place("Keep").is_none());
}

#[test]
fn component_links_highlight_and_go() {
    let mut rig = Rig::new(vec![vec![]]);
    rig.write("hi");
    rig.until("ready", READY);
    rig.chat.say("Look at [U1].");
    rig.settle();
    let link = rig.place("Go to U1").expect("a link").center();
    rig.pass(vec![Event::PointerMoved(link)]);
    rig.pass(vec![]);
    assert_eq!(rig.actions.last(), Some(&ChatAction::Highlight(Some("U1".into()))));
    rig.click_at(link);
    assert!(rig.actions.contains(&ChatAction::GoTo("U1".into())));
    rig.pass(vec![Event::PointerMoved(Pos2::new(5.0, 400.0))]);
    rig.pass(vec![]);
    assert_eq!(rig.actions.last(), Some(&ChatAction::Highlight(None)));
}

#[test]
fn a_proposal_is_decided_and_the_ai_is_told() {
    let mut rig = Rig::new(vec![vec![], vec![]]);
    rig.write("rebuild");
    rig.until("ready", READY);
    rig.chat.proposal(demo::proposal());
    rig.settle();
    rig.click("Accept");
    assert!(rig.actions.contains(&ChatAction::AcceptProposal(ProposalId("p1".into()))));
    rig.chat.proposal_settled(&ProposalId("p1".into()), ProposalOutcome::Accepted);
    rig.until("the message", |c| READY(c) && c.conversation.request() == 2);
    assert!(rig.sees("You accepted this") && rig.sees("I accepted the proposal"));
}

#[test]
fn first_use_needs_the_notice_and_explains_a_missing_program() {
    let missing = Profile::custom("Some AI", "/nowhere/some-ai");
    let mut rig = Rig::fresh(vec![missing]);
    rig.chat.open_workspace("w1", None);
    rig.pass(vec![]);
    assert!(rig.sees("What leaves this computer") && rig.place("Send").is_none());
    assert!(rig.actions.is_empty(), "nothing starts by itself");
    rig.size.y = 900.0;
    rig.pass(vec![]);
    rig.click("I understand, start");
    rig.until("the failure", |c| c.view == View::Setup || !c.conversation.is_empty());
    // Without `bwerk` beside it, the session fails before it looks for the
    // program; a real missing program leads back to this screen.
    rig.chat.failed_for_test(FailureReason::NotInstalled);
    rig.pass(vec![]);
    assert!(rig.sees("Some AI was not found"));
    rig.click("Choose program…");
    assert!(rig.actions.contains(&ChatAction::ChooseProgram));
    rig.chat.set_program(Path::new("/bin/cat"));
    rig.pass(vec![]);
    assert!(rig.sees("Program: /bin/cat"));
}

#[test]
fn a_thousand_messages_build_only_what_is_visible() {
    let mut rig = Rig::new(vec![]);
    for i in 0..1_000 {
        let text = if i % 7 == 0 { demo::long_text().to_owned() } else { format!("Message {i} about [U1].") };
        rig.chat.say(&text);
    }
    rig.settle();
    assert!(rig.sees("Message 999") && !rig.sees("Message 500"));
    assert!(rig.chat.list.built < 25, "{}", rig.chat.list.built);
    let start = Instant::now();
    for _ in 0..60 {
        rig.pass(vec![]);
    }
    let frame = start.elapsed() / 60;
    println!("a frame with 1,000 messages: {frame:?}");
    // Generous, for a debug build on a busy computer.
    assert!(frame < Duration::from_millis(60), "{frame:?}");

    // Scroll up: new messages do not move the view.
    let scroll = |y| Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, y),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    };
    rig.pass(vec![Event::PointerMoved(Pos2::new(200.0, 300.0))]);
    for _ in 0..20 {
        rig.pass(vec![scroll(300.0)]);
    }
    rig.settle();
    assert!(!rig.chat.list.at_end());
    let place = |rig: &Rig| {
        let node = rig.nodes.iter().find(|n| n.0.starts_with("Message ") && n.2.top() > 200.0).unwrap();
        (node.0.clone(), node.2)
    };
    let before = place(&rig);
    rig.chat.say("A new one.");
    rig.settle();
    assert_eq!(place(&rig), before);
    rig.click("1 new message");
    rig.settle();
    assert!(rig.chat.list.at_end() && rig.sees("A new one."));
}

#[test]
fn text_appears_at_once_after_a_click_or_without_motion() {
    let mut rig = Rig::new(vec![]);
    let moves = |rig: &Rig| rig.repaint < Duration::from_millis(20);
    rig.chat.say(demo::long_text());
    for _ in 0..20 {
        rig.pass(vec![]);
    }
    assert!(moves(&rig), "still being revealed");
    rig.click_at(Pos2::new(200.0, 300.0));
    // The scroll bar fades in; the text alone would need twice as long.
    for _ in 0..25 {
        rig.pass(vec![]);
    }
    assert!(!moves(&rig), "{:?}", rig.repaint);
    rig.chat.settings.reduce_motion = true;
    rig.chat.say("Another message.");
    rig.chat.circuit(demo::change("c1", Status::Running));
    for _ in 0..25 {
        rig.pass(vec![]);
    }
    assert!(!moves(&rig), "{:?}", rig.repaint);
    assert!(rig.sees("Another message."));
}

#[test]
fn the_terminal_goes_away_when_the_problem_is_solved() {
    let mut rig = Rig::new(vec![]);
    rig.write("hi");
    rig.until("ready", READY);
    rig.chat.view = View::Terminal { reason: "Trust the folder".into(), auto: true };
    rig.chat.state_changed_for_test(AgentState::NeedsSetup);
    assert!(matches!(rig.chat.view, View::Terminal { .. }));
    rig.chat.state_changed_for_test(AgentState::Ready);
    assert_eq!(rig.chat.view, View::Talk);
    // Opened by the user: it stays.
    rig.chat.view = View::Terminal { reason: String::new(), auto: false };
    rig.chat.state_changed_for_test(AgentState::Working);
    assert!(matches!(rig.chat.view, View::Terminal { .. }));
}

#[test]
fn chats_are_saved_and_opened_again() {
    let dir = std::env::temp_dir().join(format!("bw-chat-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut rig = Rig::new(vec![vec![Step::FinalText("First answer.".into())]]);
    rig.chat.open_workspace("w1", Some(&dir));
    rig.write("Build a half adder");
    rig.until("the answer", |c| READY(c) && c.conversation.entries().len() == 2);
    rig.chat.leave_chat();
    rig.chat.open_chats();
    rig.until("the list", |c| c.chats.as_ref().is_some_and(|l| l.len() == 1));
    rig.click("Build a half adder");
    rig.until("the chat", |c| c.conversation.entries().len() == 2);
    assert!(rig.sees("First answer."));
    rig.write("go on");
    rig.until("the new session", READY);
    let resumed = rig.actions.iter().rev().find_map(|a| match a {
        ChatAction::Start { resume } => Some(resume.clone()),
        _ => None,
    });
    assert_eq!(resumed, Some(Some("s1".into())));
    drop(rig);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_terminal_gets_every_key_and_nothing_else_does() {
    use bw_term::{Size, SpawnOptions, Terminal};
    let options = SpawnOptions {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "stty raw -echo; printf ready; exec cat -v".into()],
        env: vec![("PATH".into(), "/usr/bin:/bin".into()), ("TERM".into(), "xterm-256color".into())],
        cwd: std::env::temp_dir(),
        size: Size { cols: 80, rows: 24 },
        scrollback: 10,
    };
    let terminal = Terminal::spawn(&options, Arc::new(|_| {})).unwrap();
    let shows = |text: &str| {
        let start = Instant::now();
        while !terminal.text().contains(text) {
            assert!(start.elapsed() < Duration::from_secs(10), "no {text:?} in {:?}", terminal.text());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    shows("ready");
    let ctx = egui::Context::default();
    let mut view = TermView::default();
    let mut left = Vec::new();
    let mut pass = |events: Vec<Event>, focus: bool| {
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 300.0)));
        let input = egui::RawInput { screen_rect, events, focused: true, ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            let response = view.show(ui, &terminal, "Terminal");
            if focus {
                response.request_focus();
            }
            left = ui.input(|i| i.events.clone());
        });
        output.textures_delta.clear();
        (left.len(), ctx.egui_wants_keyboard_input())
    };
    pass(vec![], true);
    pass(vec![], false);
    let key = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
    let keys = [Key::Tab, Key::ArrowUp, Key::Escape, Key::Delete].map(key).to_vec();
    assert_eq!(pass(keys, false), (0, true), "taken, and the keyboard stays here");
    pass(vec![Event::Text("ção".into()), Event::Paste("a\tb".into())], false);
    // As `cat -v` writes them; the tab itself moves the cursor.
    shows("^[[A^[^[[3~");
    shows("M-CM-'M-CM-#oa");
    terminal.close();
    assert!(terminal.wait_closed(Duration::from_secs(6)));
}

// ---- pictures --------------------------------------------------------------

/// Runs a future that needs no reactor (wgpu's set-up on native systems).
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            return result;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn gpu() -> Option<egui_wgpu::RenderState> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let configuration = egui_wgpu::WgpuConfiguration::default();
    block_on(egui_wgpu::RenderState::create(&configuration, &instance, None, egui_wgpu::RendererOptions::default()))
        .ok()
}

impl Rig {
    /// Renders the screen at twice its size and saves it.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small screen")]
    fn picture(&mut self, path: &Path) {
        let shapes = self.pass(vec![]);
        if self.gpu.is_none() {
            self.gpu = gpu();
        }
        let Some(gpu) = &self.gpu else { return };
        // Rows of a buffer copy must be padded to 256 bytes.
        let (w, h) = ((self.size.x * self.scale) as u32, (self.size.y * self.scale) as u32);
        assert_eq!(w % 64, 0);
        let (device, queue) = (&gpu.device, &gpu.queue);
        let jobs = self.ctx.tessellate(shapes, self.scale);
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [w, h], pixels_per_point: self.scale };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: gpu.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut renderer = gpu.renderer.write();
        for (id, deltas) in std::mem::take(&mut self.textures.set) {
            for delta in &deltas {
                renderer.update_texture(device, queue, id, delta);
            }
        }
        let extra = renderer.update_buffers(device, queue, &mut encoder, &jobs, &screen);
        {
            let attachment = wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            };
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(attachment)],
                    ..Default::default()
                })
                .forget_lifetime();
            renderer.render(&mut pass, &jobs, &screen);
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(w * h * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit(extra.into_iter().chain([encoder.finish()]));
        buffer.slice(..).map_async(wgpu::MapMode::Read, |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mut pixels = buffer.slice(..).get_mapped_range().unwrap().to_vec();
        if gpu.target_format == wgpu::TextureFormat::Bgra8Unorm {
            pixels.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        }
        image::RgbaImage::from_raw(w, h, pixels).unwrap().save(path).unwrap();
    }
}

/// A chat with some history, waiting for the next message.
fn conversation(turn: Vec<Step>) -> Rig {
    let mut rig = Rig::new(vec![vec![wait(150)], turn, vec![], vec![]]);
    rig.write("Build a half adder");
    rig.until("work", WORKING);
    rig.chat.say("I'll build it from two gates: **XOR** for the sum and **AND** for the carry.");
    rig.chat.circuit(demo::change("c1", Status::Done));
    rig.chat.test(demo::test("t1", 4));
    rig.chat.done("Done. [S] is the sum and [C] the carry. All four cases are correct.");
    rig.until("the end", READY);
    rig
}

/// See the module documentation. Does nothing unless `BW_UI_PNG` is set.
#[test]
fn chat_pictures() {
    let Some(dir) = std::env::var_os("BW_UI_PNG").map(PathBuf::from) else { return };
    for (theme, name) in [(egui::Theme::Dark, "dark"), (egui::Theme::Light, "light")] {
        let save = |rig: &mut Rig, scene: &str| {
            rig.ctx.set_theme(theme);
            rig.scale = 2.0;
            rig.settle();
            // Nothing is under the pointer.
            rig.pass(vec![Event::PointerGone]);
            rig.settle();
            rig.picture(&dir.join(format!("chat-{scene}-{name}.png")));
        };

        let mut first = Rig::fresh(vec![
            Profile { name: "Claude Code".into(), ..Profile::claude(bw_agent::Claude::default()) },
            Profile::custom("Another program", ""),
        ]);
        first.chat.open_workspace("w1", None);
        save(&mut first, "first-use");
        first.chat.settings.tool = Some("claude".into());
        first.chat.settings.notice_seen = true;
        first.chat.failed_for_test(FailureReason::NotInstalled);
        save(&mut first, "missing");

        let mut empty = Rig::new(vec![]);
        empty.selection = vec!["U1".into(), "U2".into()];
        empty.chat.chats = Some(vec![
            Summary { id: "1".into(), title: "Build a 4-bit counter".into(), updated: model::now() - 7_000 },
            Summary { id: "2".into(), title: "Why does the output stay red?".into(), updated: model::now() - 90_000 },
        ]);
        save(&mut empty, "empty");

        let mut cards = conversation(vec![wait(60_000)]);
        save(&mut cards, "cards");
        cards.selection = vec!["U1".into()];
        cards.write("Now use only NAND gates, and keep the inputs where they are.");
        cards.until("work", WORKING);
        cards
            .chat
            .circuit(ChangeCard { title: "Replace U1 by NAND gates".into(), ..demo::change("c2", Status::Running) });
        cards.chat.progress("Replacing the gates");
        cards.write("Also label the outputs, please.");
        save(&mut cards, "working");
        cards.chat.circuit(ChangeCard {
            summary: "Line 5: U1 has no pin in7 (pins: in0, in1, out). Nothing was changed.".into(),
            title: "Replace U1 by NAND gates".into(),
            ..demo::change("c2", Status::Failed)
        });
        cards.chat.test(demo::test("t2", 3));
        cards.settle();
        let last = cards.places("Show details").pop().unwrap();
        cards.click_at(last.center());
        save(&mut cards, "details");

        let ask = Step::Approval { action: demo::permission(), allowed: vec![], denied: vec![] };
        let mut approval = conversation(vec![ask]);
        approval.write("Save the circuit as text");
        approval.until("the question", |c| !c.permissions.is_empty());
        save(&mut approval, "approval");

        let mut question = conversation(vec![wait(100)]);
        question.write("Build a counter");
        question.until("work", WORKING);
        question.chat.ask("Should the counter stop at **9** or at **15**?", &["9".into(), "15".into()]);
        question.until("the end", READY);
        save(&mut question, "ask");
        question.write("15");
        question.until("the next turn", READY);
        question.chat.proposal(demo::proposal());
        save(&mut question, "proposal");

        let limit = Step::Fail { reason: FailureReason::UsageLimit, detail: "Your limit resets at 18:00.".into() };
        let mut failure = conversation(vec![limit]);
        failure.write("Make it faster");
        failure.until("the limit", |c| c.state() == AgentState::LimitReached);
        failure.paused = true;
        failure.chat.conversation.push(Item::User {
            text: "Are you there?".into(),
            selection: vec![],
            delivery: Delivery::Lost(Loss::NotConfirmed),
        });
        save(&mut failure, "failure");

        let mut long = Rig::new(vec![vec![]]);
        long.size.y = 1_300.0;
        long.write("How does the counter work?");
        long.until("ready", READY);
        long.chat.say(demo::long_text());
        save(&mut long, "markdown");
        long.ctx.set_theme(theme);
        long.chat.say(demo::long_text());
        for _ in 0..40 {
            long.pass(vec![]);
        }
        long.picture(&dir.join(format!("chat-reveal-{name}.png")));

        #[cfg(unix)]
        {
            let mut setup = Rig::new(vec![]);
            let screen = setup_screen();
            let program = dir.join("setup-screen.sh");
            std::fs::write(&program, screen).unwrap();
            setup.terminal_picture(&program);
            save(&mut setup, "setup");
            let _ = std::fs::remove_file(&program);
        }
    }
}

/// Looks like the folder trust question of Claude Code.
#[cfg(unix)]
fn setup_screen() -> String {
    let text = "\x1b[38;5;173m╭──────────────────────────────────────────╮\r\n\
                │\x1b[0m \x1b[1mDo you trust the files in this folder?\x1b[0m   \x1b[38;5;173m│\r\n\
                ╰──────────────────────────────────────────╯\x1b[0m\r\n\r\n\
                  /Users/me/bitwerk/ai/workspaces\r\n\r\n\
                \x1b[2m  The AI may read and run files here.\x1b[0m\r\n\r\n\
                \x1b[38;5;110m❯ 1. Yes, proceed\x1b[0m\r\n  2. No, exit\r\n\r\n\
                \x1b[32m⏺\x1b[0m Bash(bwerk status)\r\n  ⎿  Half adder, revision 42\r\n\r\n\
                \x1b[38;5;173m✻ Thinking…\x1b[0m ✓ ✗ ☐ ☒ ⏵⏵ ⏸ ● ○ → ↑ ⠋⠙⠹ ·\r\n\
                ┌─┬─┐ ╔═╦═╗ ┏━┳━┓ ▁▂▃▄▅▆▇█ ▏▎▍▌▋▊▉\r\n\
                ├─┼─┤ ╠═╬═╣ ┣━╋━┫ ▖▗▘▝▞▚▙▟▛▜ ░▒▓\r\n\
                └─┴─┘ ╚═╩═╝ ┗━┻━┛ \x1b[7m inverse \x1b[0m \x1b[4munder\x1b[0m \x1b[9mgone\x1b[0m 日本\r\n";
    format!("#!/bin/sh\nstty raw -echo\nprintf '%s' '{text}'\nexec cat\n")
}

#[cfg(unix)]
impl Rig {
    /// Shows this program in the terminal, as if the AI needed the user.
    fn terminal_picture(&mut self, program: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bin = program.with_extension("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // The custom tool checks that `bwerk` is there.
        std::fs::copy(program, bin.join("bwerk")).unwrap();
        self.chat.tools = vec![Profile::custom("Claude Code", program)];
        self.chat.request_start();
        self.chat.start(bw_agent::StartOptions {
            bwerk_dir: bin.clone(),
            data_dir: bin.clone(),
            ..demo::options("s1", "w1", None)
        });
        self.until("the terminal", |c| c.agent.as_ref().is_some_and(|a| a.terminal().is_some()));
        self.until("its text", |c| {
            c.agent.as_ref().and_then(Agent::terminal).is_some_and(|t| t.text().contains("inverse"))
        });
        if let Some(agent) = &mut self.chat.agent {
            agent.state = AgentState::NeedsSetup;
        }
        let reason = "Claude Code asks whether you trust bitwerk's own folder for AI chats. \
                      Choose Yes to continue. This is needed only once.";
        self.chat.view = View::Terminal { reason: reason.into(), auto: true };
        self.chat.focus_terminal = true;
        self.settle();
        let _ = std::fs::remove_dir_all(&bin);
    }
}
