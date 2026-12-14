//! Draws the messages and cards of the conversation.
//!
//! Text of the AI is plain text without a frame. Everything with a frame, an
//! icon or a button below a message comes from bitwerk itself.

use egui::{Align, Color32, FontId, Frame, Layout, Margin, Rect, RichText, Role, Sense, Stroke, Ui, WidgetInfo, vec2};

use super::Pictures;
use super::look::{Icon, Look, Tone, bold_label, button, ease_out, mix, progress_mark};
use super::markdown::{self, Line};
use super::model::{
    ChangeCard, ChangeId, Decision, Delivery, Entry, Item, Level, Loss, Offer, ProposalCard, ProposalId,
    ProposalOutcome, Status, TestCard, Verdict,
};
use super::rich::{LinkUse, Page, plain};

/// Height of a picture of a change.
const PICTURE: f32 = 124.0;
/// How long a new entry takes to appear, in seconds.
const APPEAR: f32 = 0.24;
/// Text appears at this speed, in characters per second, but never takes
/// longer than [`LONGEST_REVEAL`].
const REVEAL_SPEED: f32 = 420.0;
const LONGEST_REVEAL: f32 = 1.6;

/// What the window remembers about an entry.
#[derive(Debug, Default)]
pub struct Seen {
    /// When it was first drawn; `None` until then.
    pub born: Option<f64>,
    /// When its work ended, for the check mark.
    pub ended: Option<f64>,
    /// Characters of its text that are shown.
    shown: f32,
    revealed: bool,
    /// The raw command is shown.
    open: bool,
    /// The text in the version `.0`.
    lines: Option<(u32, Vec<Line>)>,
}

impl Seen {
    /// Something that was already there: it does not move.
    pub fn old() -> Self {
        Self { born: Some(f64::MIN), ended: Some(f64::MIN), revealed: true, ..Self::default() }
    }
}

/// What the user did in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    GoTo(String),
    Answer(String),
    Retry(u64),
    Offer(Offer),
    Keep(Vec<ChangeId>),
    Undo(Vec<ChangeId>),
    Compare(Vec<ChangeId>),
    Accept(ProposalId),
    Reject(ProposalId),
    /// Writes a message about a proposal.
    Discuss(ProposalId),
}

/// Everything the drawing needs, and what came back.
pub struct Cards<'a> {
    pub look: &'a Look,
    pub has_label: &'a dyn Fn(&str) -> bool,
    pub pictures: &'a mut dyn Pictures,
    pub time: f64,
    /// No animation.
    pub still: bool,
    /// The newest change of the current request, whose picture is shown.
    pub newest: Option<u64>,
    /// The program has a terminal that can be shown.
    pub terminal: bool,
    /// The AI can take an answer or another try.
    pub clicks: Vec<Click>,
    pub hovered: Option<String>,
    /// Something still moves.
    pub moving: bool,
}

/// A first guess of the height, before an entry was drawn.
pub fn estimate(entry: &Entry, width: f32) -> f32 {
    #[allow(clippy::cast_precision_loss, reason = "only a guess")]
    let text = |text: &str| {
        let per_line = (width / 6.6).max(10.0);
        text.lines().map(|line| (line.chars().count() as f32 / per_line).ceil().max(1.0) * 20.0).sum::<f32>()
    };
    match &entry.item {
        Item::User { text: t, .. } => text(t) + 18.0,
        Item::Ai { text: t, .. } => text(t),
        Item::Ask { text: t, options, .. } => text(t) + if options.is_empty() { 0.0 } else { 40.0 },
        Item::Change(_) => 60.0,
        Item::Test(_) => 40.0,
        Item::Proposal(_) => 230.0,
        Item::Review { .. } => 36.0,
        Item::Permission { .. } => 22.0,
        Item::Notice { text: t, .. } => text(t) + 24.0,
    }
}

impl Cards<'_> {
    pub fn show(&mut self, ui: &mut Ui, entry: &Entry, live: bool, seen: &mut Seen) {
        let born = *seen.born.get_or_insert(self.time);
        #[allow(clippy::cast_possible_truncation, reason = "seconds since it appeared")]
        let age = (self.time - born).min(1e6) as f32;
        let appear = if self.still { 1.0 } else { ease_out(age / APPEAR) };
        if appear < 1.0 {
            self.moving = true;
            ui.multiply_opacity(appear);
            // The place in the list stays; only the drawing moves.
            let shift = (1.0 - appear) * 14.0;
            let rect = ui.max_rect().translate(vec2(0.0, shift));
            let mut moved = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            self.item(&mut moved, entry, live, seen, age);
            ui.allocate_rect(moved.min_rect().translate(vec2(0.0, -shift)), Sense::hover());
        } else {
            self.item(ui, entry, live, seen, age);
        }
    }

    fn item(&mut self, ui: &mut Ui, entry: &Entry, live: bool, seen: &mut Seen, age: f32) {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        match &entry.item {
            Item::User { text, selection, delivery } => self.user(ui, entry.id, text, selection, *delivery, live),
            Item::Ai { text, .. } => self.written(ui, entry, text, seen, age),
            Item::Ask { text, options, answer } => {
                self.written(ui, entry, text, seen, age);
                self.options(ui, options, answer.as_deref(), live && seen.revealed);
            }
            Item::Change(card) => self.change(ui, entry, card, seen),
            Item::Test(card) => self.test(ui, card, seen),
            Item::Proposal(card) => self.proposal(ui, card, live),
            Item::Review { changes, decision } => self.review(ui, changes, *decision, live),
            Item::Permission { title, detail, verdict } => self.permission(ui, title, detail, *verdict),
            Item::Notice { level, text, detail, offer } => self.notice(ui, *level, text, detail, *offer, live),
        }
    }

    // ---- text ------------------------------------------------------------

    fn user(&mut self, ui: &mut Ui, id: u64, text: &str, selection: &[String], delivery: Delivery, live: bool) {
        let look = self.look;
        let widest = ui.available_width() * 0.86;
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            let pad = vec2(12.0, 8.0);
            let mut job = plain(ui, text, 13.5, look.strong);
            job.wrap.max_width = widest - 2.0 * pad.x;
            let galley = ui.painter().layout_job(job);
            let (bubble, _) = ui.allocate_exact_size(galley.size() + 2.0 * pad, Sense::hover());
            let faint = if delivery == Delivery::Sending { 0.55 } else { 1.0 };
            ui.painter().rect_filled(bubble, 12.0, look.mine.gamma_multiply(faint));
            let inside = egui::UiBuilder::new().max_rect(bubble.shrink2(pad)).layout(Layout::top_down(Align::Min));
            let mut inside = ui.new_child(inside);
            inside.multiply_opacity(faint);
            inside.add(egui::Label::new(galley).selectable(true));
            if !selection.is_empty() {
                let about = format!("About {}", names(selection));
                ui.label(RichText::new(about).size(11.0).color(look.weak));
            }
            match delivery {
                Delivery::Sending => {
                    ui.label(RichText::new("Sending…").size(11.0).color(look.weak));
                }
                Delivery::Sent => {
                    // A small check beside the message.
                    let corner = bubble.left_bottom() + vec2(-16.0, -14.0);
                    Icon::Check.paint(ui.painter(), Rect::from_min_size(corner, vec2(10.0, 10.0)), look.weak);
                }
                Delivery::Lost(why) => self.lost(ui, id, why, live),
            }
        });
    }

    fn lost(&mut self, ui: &mut Ui, id: u64, why: Loss, live: bool) {
        let look = self.look;
        ui.label(RichText::new(why.explain()).size(12.0).color(look.colors.warning));
        if !live {
            return;
        }
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, "Try again", Tone::Normal, look).clicked() {
                    self.clicks.push(Click::Retry(id));
                }
                if self.terminal && button(ui, "Show terminal", Tone::Normal, look).clicked() {
                    self.clicks.push(Click::Offer(Offer::Terminal));
                }
            });
        });
    }

    /// Text of the AI, which appears quickly from its start to its end.
    fn written(&mut self, ui: &mut Ui, entry: &Entry, text: &str, seen: &mut Seen, age: f32) {
        if seen.lines.as_ref().is_none_or(|(version, _)| *version != entry.version) {
            seen.lines = Some((entry.version, markdown::parse(text)));
        }
        #[allow(clippy::cast_precision_loss, reason = "at most some thousand characters")]
        let length = text.chars().count() as f32;
        if !seen.revealed {
            let speed = REVEAL_SPEED.max(length / LONGEST_REVEAL);
            seen.shown = age * speed;
            // The last characters fade in, so they need a little longer.
            seen.revealed = self.still || seen.shown > length + 20.0;
            self.moving |= !seen.revealed;
        }
        let shown = if seen.revealed { f32::INFINITY } else { seen.shown };
        let mut page = Page { look: self.look, has_label: self.has_label, shown, links: Vec::new(), drawn: 0.0 };
        let lines = seen.lines.as_ref().map_or(&[][..], |(_, lines)| lines);
        let body = ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            page.show(ui, lines);
        });
        for link in page.links {
            match link {
                LinkUse::Hover(label) => self.hovered = Some(label),
                LinkUse::Open(label) => self.clicks.push(Click::GoTo(label)),
            }
        }
        let pressed = ui.input(|i| i.pointer.primary_clicked());
        if !seen.revealed && pressed && ui.rect_contains_pointer(body.response.rect) {
            seen.revealed = true;
            ui.ctx().request_repaint();
        }
    }

    fn options(&mut self, ui: &mut Ui, options: &[String], answer: Option<&str>, ready: bool) {
        let look = self.look;
        if options.is_empty() {
            return;
        }
        if let Some(answer) = answer {
            // What was chosen stays visible; the others are gone.
            if options.iter().any(|o| o == answer) {
                ui.label(RichText::new(format!("You chose {answer}")).size(12.0).color(look.weak));
            }
            return;
        }
        ui.add_enabled_ui(ready, |ui| {
            ui.horizontal_wrapped(|ui| {
                for option in options {
                    if button(ui, option, Tone::Normal, look).clicked() {
                        self.clicks.push(Click::Answer(option.clone()));
                    }
                }
            });
        });
        if ready {
            ui.label(RichText::new("Or write your own answer below.").size(11.5).color(look.weak));
        }
    }

    // ---- cards -----------------------------------------------------------

    /// The mark and the title. Returns whether the details are open.
    fn head(&mut self, ui: &mut Ui, status: Status, title: &str, seen: &mut Seen, details: bool) -> bool {
        let look = self.look;
        if status == Status::Running {
            seen.ended = None;
            self.moving = !self.still;
        }
        let done = match status {
            Status::Running => None,
            Status::Done => Some(true),
            Status::Failed => Some(false),
        };
        let ended = if done.is_some() { *seen.ended.get_or_insert(self.time) } else { self.time };
        #[allow(clippy::cast_possible_truncation, reason = "seconds")]
        let since = if self.still { 1.0 } else { (self.time - ended).min(1e6) as f32 };
        self.moving |= since < 0.3 && done.is_some();
        ui.horizontal(|ui| {
            let (mark, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
            let mark = Rect::from_center_size(mark.center(), vec2(15.0, 15.0));
            progress_mark(ui.painter(), mark, done, if self.still { 0.15 } else { self.time }, since, look);
            // A failed step stays visible but quiet: the AI often recovers.
            let color = if status == Status::Failed { look.weak } else { look.strong };
            let room = ui.available_width() - if details { 22.0 } else { 0.0 };
            ui.scope(|ui| {
                ui.set_max_width(room);
                let title = plain(ui, title, 13.0, color);
                ui.add(egui::Label::new(title).wrap());
            });
            if details {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (rect, response) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                    let name = if seen.open { "Hide details" } else { "Show details" };
                    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
                    let color = if response.hovered() || response.has_focus() { look.strong } else { look.weak };
                    let icon = if seen.open { Icon::Open } else { Icon::Closed };
                    icon.paint(ui.painter(), rect.shrink(4.0), color);
                    if response.clicked() {
                        seen.open = !seen.open;
                    }
                });
            }
        });
        details && seen.open
    }

    fn picture(&mut self, ui: &mut Ui, change: &ChangeId) {
        if !self.pictures.has(change) {
            return;
        }
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), PICTURE), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Picture of the change. Click to compare."));
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 5.0, self.look.deep);
        self.pictures.paint(&painter, change, rect.shrink(4.0));
        if response.hovered() {
            painter.rect_stroke(rect, 5.0, Stroke::new(1.0, self.look.weak), egui::StrokeKind::Inside);
        }
        if response.on_hover_text("Compare before and after").clicked() {
            self.clicks.push(Click::Compare(vec![change.clone()]));
        }
    }

    fn change(&mut self, ui: &mut Ui, entry: &Entry, card: &ChangeCard, seen: &mut Seen) {
        let look = *self.look;
        framed(ui, &look, |ui| {
            let counts = card.counts.describe();
            let title = match (&counts, card.status) {
                (Some(counts), Status::Done) => counts.as_str(),
                (_, Status::Running) if card.title.is_empty() => "Changing the circuit",
                _ if card.title.is_empty() => "Change to the circuit",
                _ => card.title.as_str(),
            };
            let open = self.head(ui, card.status, title, seen, !card.raw.is_empty());
            // Bitwerk's numbers are the title; the AI's own words come below.
            let below = if title == card.title { "" } else { card.title.as_str() };
            for text in [below, card.summary.as_str()].into_iter().filter(|t| !t.is_empty()) {
                small(ui, text, &look);
            }
            if card.status == Status::Done && (self.newest == Some(entry.id) || open) {
                self.picture(ui, &card.id);
            }
            if open {
                raw(ui, &card.raw, &look);
            }
        });
    }

    fn test(&mut self, ui: &mut Ui, card: &TestCard, seen: &mut Seen) {
        let look = *self.look;
        framed(ui, &look, |ui| {
            let title = match card.status {
                Status::Running => "Testing…".to_owned(),
                _ if card.total == 0 && card.status == Status::Done => "Tested the circuit".to_owned(),
                _ if card.total == 0 => "The test could not run".to_owned(),
                _ if card.passed >= card.total => format!("Tested: all {} cases passed", card.total),
                _ => format!("Tested: {} of {} cases passed", card.passed, card.total),
            };
            let open = self.head(ui, card.status, &title, seen, !card.raw.is_empty());
            if !card.title.is_empty() {
                small(ui, &card.title, &look);
            }
            if open {
                raw(ui, &card.raw, &look);
            }
        });
    }

    fn proposal(&mut self, ui: &mut Ui, card: &ProposalCard, live: bool) {
        let look = *self.look;
        let open = live && card.outcome.is_none();
        let frame = card_frame(&look).stroke(Stroke::new(1.0, if open { look.colors.accent } else { look.line }));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                Icon::Circuit.show(ui, 16.0, look.colors.accent);
                bold_label(ui, "Proposed change", 13.0, look.strong);
            });
            let title = plain(ui, &card.title, 13.0, look.text);
            ui.add(egui::Label::new(title).wrap());
            let counts = card.counts.describe_plan();
            for text in [counts.as_deref().unwrap_or_default(), &card.summary].into_iter().filter(|t| !t.is_empty()) {
                small(ui, text, &look);
            }
            if card.outcome.is_none() {
                self.picture(ui, &card.change);
            }
            match card.outcome {
                Some(outcome) => {
                    let (icon, text, color) = match outcome {
                        ProposalOutcome::Accepted => (Icon::Check, "You accepted this", look.colors.good),
                        ProposalOutcome::Rejected => (Icon::Cross, "You rejected this", look.weak),
                        ProposalOutcome::Withdrawn => (Icon::Cross, "No longer available", look.weak),
                    };
                    status_line(ui, icon, text, color, &look);
                }
                None if live => {
                    ui.horizontal_wrapped(|ui| {
                        if button(ui, "Accept", Tone::Main, &look).clicked() {
                            self.clicks.push(Click::Accept(card.id.clone()));
                        }
                        if button(ui, "Reject", Tone::Normal, &look).clicked() {
                            self.clicks.push(Click::Reject(card.id.clone()));
                        }
                        if button(ui, "Ask for changes", Tone::Normal, &look).clicked() {
                            self.clicks.push(Click::Discuss(card.id.clone()));
                        }
                    });
                    small(ui, "The circuit stays as it is until you accept.", &look);
                }
                None => small(ui, "Not answered", &look),
            }
        });
    }

    fn review(&mut self, ui: &mut Ui, changes: &[ChangeId], decision: Option<Decision>, live: bool) {
        let look = *self.look;
        match decision {
            Some(Decision::Kept) => status_line(ui, Icon::Check, "Changes kept", look.weak, &look),
            Some(Decision::Undone) => status_line(ui, Icon::Back, "Changes undone", look.weak, &look),
            None if live => {
                ui.horizontal_wrapped(|ui| {
                    if button(ui, "Keep", Tone::Main, &look).clicked() {
                        self.clicks.push(Click::Keep(changes.to_vec()));
                    }
                    if button(ui, "Undo", Tone::Normal, &look).clicked() {
                        self.clicks.push(Click::Undo(changes.to_vec()));
                    }
                    if button(ui, "Compare", Tone::Normal, &look).clicked() {
                        self.clicks.push(Click::Compare(changes.to_vec()));
                    }
                });
            }
            None => {}
        }
    }

    fn permission(&mut self, ui: &mut Ui, title: &str, detail: &str, verdict: Verdict) {
        let look = *self.look;
        let (icon, text) = match verdict {
            Verdict::Allowed => (Icon::Check, "You allowed"),
            Verdict::AllowedInChat => (Icon::Check, "You allowed in this chat"),
            Verdict::Denied => (Icon::Cross, "You denied"),
            Verdict::TimedOut => (Icon::Clock, "Refused, because nobody answered"),
            Verdict::Cancelled => (Icon::Cross, "No longer asked"),
        };
        let what = if detail.is_empty() { title } else { detail };
        let mut line = what.lines().next().unwrap_or_default().to_owned();
        if line.chars().count() > 80 || what.lines().nth(1).is_some() {
            line = line.chars().take(80).collect::<String>() + "…";
        }
        ui.horizontal_top(|ui| {
            Icon::Shield.show(ui, 14.0, look.weak);
            icon.show(ui, 12.0, look.weak);
            ui.vertical(|ui| {
                small(ui, &format!("{text}: {title}"), &look);
                let text = RichText::new(line).font(FontId::monospace(11.0)).color(look.weak);
                ui.add(egui::Label::new(text).wrap());
            });
        });
    }

    fn notice(&mut self, ui: &mut Ui, level: Level, text: &str, detail: &str, offer: Offer, live: bool) {
        let look = *self.look;
        let (icon, color) = match level {
            Level::Info => (Icon::Info, look.weak),
            Level::Warning => (Icon::Warning, look.colors.warning),
            Level::Error => (Icon::Warning, look.colors.bad),
        };
        let fill = if level == Level::Info { look.card } else { mix(look.card, color, 0.1) };
        let stroke = Stroke::new(1.0, if level == Level::Info { look.line } else { mix(look.line, color, 0.45) });
        card_frame(&look).fill(fill).stroke(stroke).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                icon.show(ui, 16.0, color);
                ui.vertical(|ui| {
                    let text = plain(ui, text, 13.0, look.text);
                    ui.add(egui::Label::new(text).wrap().selectable(true));
                    if !detail.is_empty() {
                        small(ui, &format!("The AI program said: {detail}"), &look);
                    }
                    let name = match offer {
                        Offer::Retry => "Try again",
                        Offer::Terminal if self.terminal => "Show terminal",
                        Offer::Nothing | Offer::Terminal => return,
                        Offer::Restart => "Start again",
                        Offer::NewChat => "New chat",
                        Offer::Setup => "Choose the AI program",
                    };
                    if live && button(ui, name, Tone::Normal, &look).clicked() {
                        self.clicks.push(Click::Offer(offer));
                    }
                });
            });
        });
    }
}

fn card_frame(look: &Look) -> Frame {
    Frame::new()
        .fill(look.card)
        .stroke(Stroke::new(1.0, look.line))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(10, 8))
}

fn framed(ui: &mut Ui, look: &Look, add: impl FnOnce(&mut Ui)) {
    card_frame(look).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}

/// The command and its result.
fn raw(ui: &mut Ui, raw: &str, look: &Look) {
    let frame = Frame::new().fill(look.deep).corner_radius(5.0).inner_margin(Margin::symmetric(8, 6));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::ScrollArea::both().max_height(180.0).show(ui, |ui| {
            let text = RichText::new(raw).font(FontId::monospace(11.0)).color(look.text);
            ui.add(egui::Label::new(text).extend().selectable(true));
        });
    });
}

pub fn small(ui: &mut Ui, text: &str, look: &Look) {
    let text = plain(ui, text, 12.0, look.weak);
    ui.add(egui::Label::new(text).wrap());
}

fn status_line(ui: &mut Ui, icon: Icon, text: &str, color: Color32, look: &Look) {
    ui.horizontal(|ui| {
        icon.show(ui, 13.0, color);
        small(ui, text, look);
    });
}

/// `U1, U2 and 3 more`.
pub fn names(labels: &[String]) -> String {
    const MOST: usize = 4;
    let shown = labels.get(..MOST.min(labels.len())).unwrap_or_default().join(", ");
    match labels.len().saturating_sub(MOST) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}
