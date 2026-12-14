//! The chat alone in a window, for development: `bitwerk --chat-demo`.
//!
//! The AI is the scripted one of `bw-agent`, so no program, login or file is
//! needed. This file plays the part of the server: it adds the messages and
//! cards that real `bwerk` commands would. `--light` uses the light theme.

use std::time::Duration;

use bw_agent::{ActionSummary, FailureReason, Profile, Script, StartOptions, Step, Tool};
use egui::{Color32, Pos2, Rect, Stroke, vec2};

use super::{
    Access, ChangeCard, ChangeId, Chat, ChatAction, ChatConfig, ChatContext, Counts, Decision, PermissionRequest,
    Pictures, ProposalCard, ProposalId, ProposalOutcome, RequestId, Status, TestCard, TestId,
};

/// Labels of the circuit that the demonstration pretends to have.
const LABELS: [&str; 6] = ["A", "B", "S", "C", "U1", "U2"];

const LONG: &str = "# How the counter works\n\nThe counter has **four flip-flops**, [U1] to [U4]. \
Each one changes when the one before it goes from `1` to `0`:\n\n\
1. [U1] follows the clock.\n2. [U2] changes *half as often*.\n   - So its output is the second bit.\n   \
- The same is true for the others.\n3. After **15**, it starts again at 0.\n\n\
## Values\n\n| Step | Q3 | Q2 | Q1 | Q0 |\n|-----:|----|----|----|----|\n| 0 | 0 | 0 | 0 | 0 |\n\
| 1 | 0 | 0 | 0 | 1 |\n| 9 | 1 | 0 | 0 | 1 |\n\n\
### Reading it yourself\n\n```sh\nbwerk read Q0 Q1 Q2 Q3\nbwerk table --in A,B --out S,C --expect 0110,0001 # a longer line that scrolls\n```\n\n\
> A ripple counter is simple, but slow: every stage waits for the one before it.\n\n\
- [x] Build the counter\n- [ ] Add a reset → `R`\n\n\
See [the explanation](https://en.wikipedia.org/wiki/Counter_(digital)) for more. ~~Not this.~~";

/// A picture of a half adder, drawn by hand.
pub struct SamplePictures;

impl Pictures for SamplePictures {
    fn has(&mut self, _: &ChangeId) -> bool {
        true
    }

    fn paint(&mut self, painter: &egui::Painter, _: &ChangeId, area: Rect) {
        let scale = (area.width() / 26.0).min(area.height() / 11.0);
        let at = |x: f32, y: f32| area.center() + vec2(x - 13.0, y - 5.5) * scale;
        let wire = Stroke::new(1.5, Color32::from_rgb(120, 140, 165));
        let path = |points: &[Pos2]| {
            painter.add(egui::Shape::line(points.to_vec(), wire));
        };
        path(&[at(3.0, 2.0), at(10.0, 2.0)]);
        path(&[at(3.0, 8.0), at(6.0, 8.0), at(6.0, 4.0), at(10.0, 4.0)]);
        path(&[at(6.0, 8.0), at(10.0, 8.0)]);
        path(&[at(8.0, 2.0), at(8.0, 7.0), at(10.0, 7.0)]);
        path(&[at(15.0, 3.0), at(22.0, 3.0)]);
        path(&[at(15.0, 7.5), at(22.0, 7.5)]);
        let added = Stroke::new(1.5, Color32::from_rgb(110, 200, 130));
        let part = |x: f32, y: f32, w: f32, h: f32| {
            let rect = Rect::from_min_max(at(x, y), at(x + w, y + h));
            painter.rect(rect, 3.0, added.color.gamma_multiply(0.15), added, egui::StrokeKind::Inside);
        };
        for (x, y, w, h) in [(1.0, 1.0, 2.0, 2.0), (1.0, 7.0, 2.0, 2.0), (10.0, 1.2, 5.0, 3.6), (10.0, 6.0, 5.0, 3.2)] {
            part(x, y, w, h);
        }
        for y in [3.0, 7.5] {
            painter.circle(at(23.0, y), scale, added.color.gamma_multiply(0.15), added);
        }
    }
}

pub fn change(id: &str, status: Status) -> ChangeCard {
    let done = status == Status::Done;
    ChangeCard {
        id: ChangeId(id.into()),
        title: "Build a half adder".into(),
        status,
        counts: if done { Counts { added: 6, connected: 6, ..Counts::default() } } else { Counts::default() },
        summary: String::new(),
        raw: "$ bwerk apply \"Build a half adder\"\nadd switch A at 0,0\nadd switch B at 0,6\nadd xor U1 at 12,0\n\
              add and U2 at 12,6\nconnect A.out U1.in0\n…\n\nAdded 6 components, 6 connections. Revision 42."
            .into(),
    }
}

pub fn test(id: &str, passed: usize) -> TestCard {
    TestCard {
        id: TestId(id.into()),
        title: "A, B → S, C".into(),
        status: if passed == 4 { Status::Done } else { Status::Failed },
        passed,
        total: 4,
        raw: "A B | S C\n0 0 | 0 0\n0 1 | 1 0\n1 0 | 1 0\n1 1 | 0 1".into(),
    }
}

pub fn proposal() -> ProposalCard {
    ProposalCard {
        id: ProposalId("p1".into()),
        title: "Replace both gates with NAND gates".into(),
        counts: Counts { added: 5, removed: 2, changed: 1, connected: 12, disconnected: 6 },
        summary: "U1 and U2 are removed.".into(),
        change: ChangeId("p1".into()),
        outcome: None,
    }
}

pub fn permission() -> ActionSummary {
    ActionSummary {
        title: "Run a command".into(),
        detail: "bwerk show > circuit.txt".into(),
        explanation: "Save the circuit as text".into(),
    }
}

/// What the server adds during one request, and when.
type Timeline = Vec<Moment>;
type Moment = (f64, Box<dyn FnOnce(&mut Chat)>);

fn at(time: f64, what: impl FnOnce(&mut Chat) + 'static) -> Moment {
    (time, Box::new(what))
}

/// The scripted AI only keeps the time; [`timeline`] has the content.
fn script() -> Script {
    let wait = |seconds| Step::Wait(Duration::from_secs(seconds));
    let turns = [
        vec![wait(8)],
        vec![wait(2)],
        vec![
            wait(1),
            Step::Approval {
                action: permission(),
                allowed: vec![wait(1), Step::FinalText("I saved the circuit as text.".into())],
                denied: vec![Step::FinalText("I did not save anything.".into())],
            },
        ],
        vec![wait(3)],
        vec![wait(2)],
        vec![wait(1), Step::Fail { reason: FailureReason::UsageLimit, detail: "Your limit resets at 18:00.".into() }],
    ];
    Script { start: vec![wait(1)], turns: turns.map(bw_agent::Reaction::Work).to_vec() }
}

fn timeline(request: usize) -> Timeline {
    match request {
        0 => vec![
            at(1.0, |c| c.say("I'll build a **half adder** from two gates: one for the sum, one for the carry.")),
            at(2.0, |c| c.circuit(change("c1", Status::Running))),
            at(3.2, |c| c.circuit(change("c1", Status::Done))),
            at(3.4, |c| c.progress("Testing the half adder")),
            at(4.0, |c| c.test(TestCard { status: Status::Running, ..test("t1", 4) })),
            at(5.5, |c| c.test(test("t1", 4))),
            at(7.0, |c| c.done("Done. [S] is the sum and [C] the carry. All four cases are correct.")),
        ],
        1 => vec![at(1.5, |c| {
            c.ask("Should the counter stop at 9 or at 15?", &["9".into(), "15".into()]);
        })],
        3 => vec![at(2.0, |c| c.proposal(proposal())), at(2.2, |c| c.say("This uses only one kind of gate."))],
        4 => vec![at(1.5, |c| c.done(LONG))],
        _ => Vec::new(),
    }
}

/// Options that pass all checks; nothing is ever written there.
pub fn options(session: &str, workspace: &str, resume: Option<String>) -> StartOptions {
    let folder = std::env::temp_dir().join("bitwerk-chat-demo");
    StartOptions {
        session: session.into(),
        workspace: workspace.into(),
        socket: folder.join("none.sock"),
        data_dir: folder.clone(),
        bwerk_dir: folder,
        resume,
        instructions: String::new(),
    }
}

struct Demo {
    chat: Chat,
    access: Access,
    paused: bool,
    selection: Vec<String>,
    requests: usize,
    sessions: usize,
    timeline: Timeline,
    log: Vec<String>,
}

impl Demo {
    fn new(ctx: &egui::Context) -> Self {
        // The first-use screen must show a name, not a test.
        let tools = vec![Profile { name: "Demo AI".into(), ..Profile::scripted(script()) }];
        debug_assert!(matches!(tools.first().map(|t| &t.tool), Some(Tool::Scripted(_))));
        let mut chat = Chat::new(ctx, ChatConfig { tools, settings_file: None });
        let chats = std::env::temp_dir().join("bitwerk-chat-demo").join("chats");
        chat.open_workspace("demo", Some(&chats));
        Self {
            chat,
            access: Access::Edit,
            paused: false,
            selection: vec!["U1".into(), "U2".into()],
            requests: 0,
            sessions: 0,
            timeline: Vec::new(),
            log: Vec::new(),
        }
    }

    fn act(&mut self, action: ChatAction, now: f64) {
        self.log.push(format!("{action:?}"));
        match action {
            ChatAction::Start { resume } => {
                self.sessions += 1;
                self.chat.start(options(&format!("demo-{}", self.sessions), "demo", resume));
            }
            ChatAction::RequestStarted { .. } => {
                self.timeline = timeline(self.requests);
                for (time, _) in &mut self.timeline {
                    *time += now;
                }
                self.requests += 1;
            }
            ChatAction::Keep(changes) => self.chat.decided(&changes, Decision::Kept),
            ChatAction::Undo(changes) => self.chat.decided(&changes, Decision::Undone),
            ChatAction::AcceptProposal(id) => self.chat.proposal_settled(&id, ProposalOutcome::Accepted),
            ChatAction::RejectProposal(id) => self.chat.proposal_settled(&id, ProposalOutcome::Rejected),
            ChatAction::SetAccess(access) => self.access = access,
            ChatAction::SetPaused(paused) => self.paused = paused,
            _ => {}
        }
    }
}

impl eframe::App for Demo {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let now = ctx.input(|i| i.time);
        for action in self.chat.update(42) {
            self.act(action, now);
        }
        while self.timeline.first().is_some_and(|(time, _)| *time <= now) {
            let (_, step) = self.timeline.remove(0);
            step(&mut self.chat);
            self.chat.activity("bwerk command of the demonstration", true);
        }
        if let Some((time, _)) = self.timeline.first() {
            ctx.request_repaint_after(Duration::from_secs_f64((time - now).clamp(0.0, 1.0)));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let now = ui.input(|i| i.time);
        let mut actions = Vec::new();
        egui::Panel::right("chat").resizable(true).default_size(380.0).min_size(280.0).frame(egui::Frame::new()).show(
            ui,
            |ui| {
                let has_label = |label: &str| LABELS.contains(&label);
                let mut context = ChatContext {
                    project: "Half adder",
                    selection: &self.selection,
                    access: self.access,
                    paused: self.paused,
                    has_label: &has_label,
                    colors: None,
                    pictures: &mut SamplePictures,
                };
                actions = self.chat.show(ui, &mut context);
            },
        );
        for action in actions {
            self.act(action, now);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Chat without a circuit");
            ui.label("Write anything: each message plays the next part of the demonstration.");
            ui.horizontal(|ui| {
                if ui.button("Clear the selection").clicked() {
                    self.selection.clear();
                }
                if ui.button("Select U1").clicked() {
                    self.selection = vec!["U1".into()];
                }
                if ui.button("Ask to save the file").clicked() {
                    self.chat.ask_permission(PermissionRequest {
                        id: RequestId("save".into()),
                        title: "Save the project".into(),
                        detail: "~/Documents/half-adder.bitwerk".into(),
                        in_chat: false,
                    });
                }
            });
            ui.label(format!("Attention: {:?}", self.chat.attention()));
            ui.separator();
            for line in self.log.iter().rev().take(30) {
                ui.label(line);
            }
        });
    }

    fn on_exit(&mut self) {
        self.chat.close();
        bw_agent::finish_closing(Duration::from_secs(6));
    }
}

/// Opens the demonstration.
pub fn run() -> eframe::Result {
    let light = std::env::args().any(|arg| arg == "--light");
    let viewport = egui::ViewportBuilder::default().with_title("bitwerk chat").with_inner_size([1000.0, 760.0]);
    let options = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Wgpu, ..Default::default() };
    eframe::run_native(
        "bitwerk-chat",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
            Ok(Box::new(Demo::new(&cc.egui_ctx)))
        }),
    )
}

/// A long answer with every kind of text.
#[cfg(test)]
pub const fn long_text() -> &'static str {
    LONG
}
