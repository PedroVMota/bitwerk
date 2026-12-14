//! The panel: header, conversation, input box and the other pages.

use egui::{
    Align, Color32, FontId, Frame, Id, Key, Layout, Margin, Panel, Popup, Rect, RichText, Role, Sense, Stroke, Ui,
    WidgetInfo, pos2, vec2,
};

use bw_agent::{AgentState, Answer, FailureReason, TerminalUse, Tool};
use bw_proto::MAX_CHAT_TEXT;

use super::cards::{Cards, Click, estimate, names, small};
use super::composer::{NEW_LINE, enter_sends};
use super::list::Row;
use super::look::{Icon, Look, Tone, bold_label, button, icon_button, mix, state_text};
use super::model::{Offer, now};
use super::queue::Hold;
use super::{Access, Asker, Chat, ChatAction, ChatContext, ListEdit, View};

/// The row below the last message while the AI works.
const WORKING_ROW: u64 = u64::MAX;
/// Time between two pictures of a slow, endless animation.
const SLOW_FRAME: std::time::Duration = std::time::Duration::from_millis(33);
/// A permission card ignores clicks for this long after it appears: the
/// user may have been about to click something else there.
const GUARD: f64 = 0.5;
const INPUT_HEIGHT: f32 = 150.0;

impl Chat {
    /// Draws the whole panel into `ui`.
    pub fn show(&mut self, ui: &mut Ui, cx: &mut ChatContext<'_>) -> Vec<ChatAction> {
        self.drawn = true;
        self.poll();
        let look = Look::new(ui.visuals(), cx.colors);
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        let mut hovered = None;
        let mut terminal_shown = false;

        self.header(ui, cx, &look);
        match self.view.clone() {
            View::Setup => self.setup_page(ui, &look),
            View::Chats => self.chats_page(ui, &look),
            View::Activity => self.activity_page(ui, &look),
            View::Terminal { reason, auto } => {
                terminal_shown = true;
                self.permission_dock(ui, &look);
                self.terminal_page(ui, &reason, auto, &look);
            }
            View::Talk => {
                if self.terminal_use() == TerminalUse::Always {
                    terminal_shown = true;
                    self.terminal_strip(ui, &look);
                }
                self.dock(ui, cx, &look);
                self.talk(ui, cx, &look, &mut hovered);
            }
        }
        self.show_terminal(terminal_shown);
        if hovered != self.hovered {
            self.hovered.clone_from(&hovered);
            self.actions.push(ChatAction::Highlight(hovered));
        }
        std::mem::take(&mut self.actions)
    }

    // ---- header ----------------------------------------------------------

    fn header(&mut self, ui: &mut Ui, cx: &ChatContext<'_>, look: &Look) {
        let frame = Frame::new().inner_margin(Margin { left: 14, right: 8, top: 6, bottom: 6 });
        frame.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_height(26.0);
                let back = matches!(self.view, View::Chats | View::Activity)
                    || (self.view == View::Setup && self.is_set_up() && self.unusable.is_none());
                if back && icon_button(ui, Icon::Back, "Back to the chat", look).clicked() {
                    self.view = View::Talk;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.view != View::Setup {
                        let menu = icon_button(ui, Icon::Dots, "Chat menu", look);
                        Popup::menu(&menu).show(|ui| self.menu(ui, cx, look));
                        let (text, color) = self.state_words(cx.paused, look);
                        if !text.is_empty() {
                            let right = pos2(ui.cursor().right(), ui.max_rect().center().y);
                            let rect = state_text(ui, right, text, color, look);
                            let response = ui.allocate_rect(rect, Sense::hover());
                            response.widget_info(|| WidgetInfo::labeled(Role::Status, true, text));
                        }
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let title = match self.view {
                            View::Chats => "Previous chats",
                            View::Activity => "Activity",
                            View::Setup => "Chat",
                            _ => self.header.as_ref().map_or("New chat", |h| h.title.as_str()),
                        };
                        let text = RichText::new(title).size(13.5).color(look.strong);
                        ui.add(egui::Label::new(text).truncate());
                    });
                });
            });
        });
        let line = ui.cursor().top() - ui.spacing().item_spacing.y * 0.5;
        ui.painter().hline(ui.max_rect().x_range(), line, Stroke::new(1.0, look.line));
    }

    fn state_words(&self, paused: bool, look: &Look) -> (&'static str, Color32) {
        let colors = look.colors;
        match self.state() {
            AgentState::Closed if self.starting => ("Starting", look.weak),
            AgentState::Closed if self.conversation.is_empty() => ("", look.weak),
            AgentState::Closed => ("Not running", look.weak),
            AgentState::Starting => ("Starting", look.weak),
            AgentState::NeedsSetup => ("Needs your help", colors.warning),
            AgentState::NeedsApproval => ("Needs your answer", colors.warning),
            AgentState::NeedsLogin => ("Login needed", colors.warning),
            AgentState::LimitReached => ("Limit reached", colors.warning),
            _ if paused => ("Changes paused", colors.warning),
            AgentState::Ready => ("Ready", colors.good),
            AgentState::Sending | AgentState::Working => ("Working", colors.accent),
        }
    }

    fn menu(&mut self, ui: &mut Ui, cx: &ChatContext<'_>, look: &Look) {
        ui.set_min_width(190.0);
        let busy = self.is_busy();
        let new = if busy { "New chat (stops the AI)" } else { "New chat" };
        if ui.add_enabled(!self.conversation.is_empty(), egui::Button::new(new)).clicked() {
            self.leave_chat();
            self.view = View::Talk;
            self.composer.focus = true;
        }
        if ui.button("Previous chats").clicked() {
            self.open_chats();
        }
        ui.separator();
        let mut paused = cx.paused;
        if ui.checkbox(&mut paused, "Pause AI").on_hover_text("Blocks all changes to the circuit at once.").changed() {
            self.actions.push(ChatAction::SetPaused(paused));
        }
        ui.menu_button(format!("Access: {}", cx.access.name()), |ui| self.access_menu(ui, cx.access, look));
        if ui.button("Activity").clicked() {
            self.view = View::Activity;
        }
        if self.terminal_use() == TerminalUse::Hidden && self.has_terminal() && ui.button("Show terminal").clicked() {
            self.open_terminal();
        }
        ui.separator();
        if ui.checkbox(&mut self.settings.reduce_motion, "Reduce motion").changed() {
            self.save_settings();
        }
        if ui.button("AI program…").clicked() {
            self.view = View::Setup;
        }
    }

    fn access_menu(&mut self, ui: &mut Ui, current: Access, look: &Look) {
        ui.set_min_width(230.0);
        for access in Access::ALL {
            let mut text = egui::text::LayoutJob::default();
            let format = |size, color| egui::TextFormat::simple(FontId::proportional(size), color);
            text.append(access.name(), 0.0, format(13.0, look.strong));
            text.append(&format!("\n{}", access.explain()), 0.0, format(11.5, look.weak));
            text.wrap.max_width = 250.0;
            if ui.radio(access == current, text).clicked() && access != current {
                self.actions.push(ChatAction::SetAccess(access));
                ui.close();
            }
        }
    }

    fn has_terminal(&self) -> bool {
        self.agent.as_ref().is_some_and(|agent| agent.terminal().is_some())
    }

    fn open_terminal(&mut self) {
        self.view = View::Terminal { reason: String::new(), auto: false };
        self.focus_terminal = true;
    }

    pub(super) fn open_chats(&mut self) {
        self.view = View::Chats;
        self.list_edit = None;
        if let Some(store) = &self.store {
            store.list();
        }
    }

    const fn is_set_up(&self) -> bool {
        self.settings.notice_seen && self.settings.tool.is_some()
    }

    // ---- the conversation ------------------------------------------------

    fn talk(&mut self, ui: &mut Ui, cx: &mut ChatContext<'_>, look: &Look, hovered: &mut Option<String>) {
        let working = matches!(self.state(), AgentState::Sending | AgentState::Working)
            || (matches!(self.state(), AgentState::Starting) || self.starting) && !self.queue.is_empty();
        if self.conversation.is_empty() && !working {
            self.welcome(ui, cx, look);
            return;
        }
        let still = self.settings.reduce_motion;
        let time = ui.input(|i| i.time);
        let width = ui.available_width() - 28.0;
        let entries = self.conversation.entries();
        let mut rows: Vec<Row> = entries.iter().map(|e| Row { id: e.id, estimate: estimate(e, width) }).collect();
        if working {
            rows.push(Row { id: WORKING_ROW, estimate: 20.0 });
        }
        let progress = match self.state() {
            AgentState::Starting | AgentState::Closed => "Starting the AI",
            _ => self.conversation.progress.as_deref().unwrap_or("Thinking"),
        };
        let area = ui.available_rect_before_wrap();
        let (conversation, seen) = (&self.conversation, &mut self.seen);
        let mut cards = Cards {
            look,
            has_label: cx.has_label,
            pictures: &mut *cx.pictures,
            time,
            still,
            newest: conversation.newest_change(),
            terminal: self.agent.as_ref().is_some_and(|a| a.terminal().is_some()),
            clicks: Vec::new(),
            hovered: None,
            moving: false,
        };
        let moving = self.list.show(ui, &rows, still, |ui, i| match entries.get(i) {
            Some(entry) => {
                let seen = seen.entry(entry.id).or_default();
                cards.show(ui, entry, conversation.is_live(entry), seen);
            }
            None => working_row(ui, progress, time, still, look),
        });
        *hovered = cards.hovered.take();
        let clicks = std::mem::take(&mut cards.clicks);
        if moving || cards.moving {
            ui.ctx().request_repaint();
        } else if working && !still {
            ui.ctx().request_repaint_after(SLOW_FRAME);
        }
        if self.list.at_end() {
            self.read = entries.len();
        } else {
            self.end_button(ui, area, look);
        }
        for click in clicks {
            self.clicked(click);
        }
    }

    /// New messages never move the view while the user reads older ones.
    fn end_button(&mut self, ui: &mut Ui, area: Rect, look: &Look) {
        let new = self.conversation.entries().len().saturating_sub(self.read);
        let text = match new {
            0 => String::new(),
            1 => "1 new message".into(),
            n => format!("{n} new messages"),
        };
        let galley = ui.painter().layout_no_wrap(text.clone(), FontId::proportional(12.0), look.strong);
        let width = if new == 0 { 30.0 } else { galley.size().x + 42.0 };
        let rect = Rect::from_center_size(pos2(area.center().x, area.bottom() - 24.0), vec2(width, 30.0));
        let response = ui.interact(rect, ui.scope_id().with("to the end"), Sense::click());
        let name = if new == 0 { "Go to the newest message".to_owned() } else { text };
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
        let fill = if response.hovered() { look.line } else { look.card };
        let edge = if new == 0 { look.line } else { look.colors.accent };
        ui.painter().rect(rect, 15.0, fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
        let icon = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(11.0, 11.0));
        Icon::ArrowDown.paint(ui.painter(), icon, look.strong);
        ui.painter().galley(pos2(rect.left() + 13.0, rect.center().y - galley.size().y * 0.5), galley, look.strong);
        if response.clicked() {
            self.list.go_to_end();
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn clicked(&mut self, click: Click) {
        match click {
            Click::GoTo(label) => self.actions.push(ChatAction::GoTo(label)),
            Click::Answer(text) => self.submit(text, Vec::new(), None),
            Click::Retry(entry) => self.retry(Some(entry)),
            Click::Keep(changes) => self.actions.push(ChatAction::Keep(changes)),
            Click::Undo(changes) => self.actions.push(ChatAction::Undo(changes)),
            Click::Compare(changes) => self.actions.push(ChatAction::Compare(changes)),
            Click::Accept(proposal) => self.actions.push(ChatAction::AcceptProposal(proposal)),
            Click::Reject(proposal) => self.actions.push(ChatAction::RejectProposal(proposal)),
            Click::Discuss(proposal) => {
                self.composer.note = Some(format!(
                    "The user wants changes to proposal {}. It is still open and was not applied.",
                    proposal.0
                ));
                self.composer.focus = true;
            }
            Click::Offer(offer) => match offer {
                Offer::Nothing => {}
                Offer::Retry => self.retry(None),
                Offer::Terminal => self.open_terminal(),
                Offer::Restart => {
                    self.queue.hold = None;
                    self.request_start();
                }
                Offer::NewChat => {
                    self.leave_chat();
                    self.composer.focus = true;
                }
                Offer::Setup => self.view = View::Setup,
            },
        }
    }

    /// An empty chat.
    fn welcome(&mut self, ui: &mut Ui, cx: &ChatContext<'_>, look: &Look) {
        const IDEAS: [&str; 3] =
            ["Build a half adder", "Explain how this circuit works", "Find mistakes in this circuit"];
        let recent: Vec<(String, String, u64)> = self
            .chats
            .iter()
            .flatten()
            .take(3)
            .map(|chat| (chat.id.clone(), chat.title.clone(), chat.updated))
            .collect();
        egui::ScrollArea::vertical().id_salt("welcome").auto_shrink(false).show(ui, |ui| {
            Frame::new().inner_margin(Margin::symmetric(18, 0)).show(ui, |ui| {
                ui.add_space((ui.available_height() * 0.16).min(70.0));
                let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                ui.painter().rect_filled(rect, 11.0, look.mine);
                Icon::Circuit.paint(ui.painter(), rect.shrink(9.0), look.colors.accent);
                ui.add_space(4.0);
                bold_label(ui, "What would you like to build?", 17.0, look.strong);
                let text = format!(
                    "Ask for a change or a question about “{}”. You see every change on the canvas and can undo it.",
                    cx.project
                );
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(look.weak)).wrap());
                ui.add_space(8.0);
                for idea in IDEAS {
                    if wide_row(ui, idea, None, look).clicked() {
                        self.composer.text = idea.into();
                        self.composer.to_end = true;
                        self.composer.focus = true;
                    }
                }
                if recent.is_empty() {
                    return;
                }
                ui.add_space(12.0);
                small(ui, "Previous chats", look);
                for (id, title, updated) in recent {
                    if wide_row(ui, &title, Some(&age(updated)), look).clicked()
                        && let Some(store) = &self.store
                    {
                        store.open(&id);
                    }
                }
            });
        });
    }

    // ---- below the conversation ------------------------------------------

    /// Permission, waiting messages and the input box.
    fn dock(&mut self, ui: &mut Ui, cx: &ChatContext<'_>, look: &Look) {
        let frame = Frame::new().inner_margin(Margin { left: 10, right: 10, top: 4, bottom: 10 });
        let panel = Panel::bottom("chat-input").resizable(false).show_separator_line(false).frame(frame);
        panel.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            self.permission(ui, look);
            if cx.paused {
                banner(ui, Icon::Warning, "You paused changes by the AI.", "Continue", look, || {
                    self.actions.push(ChatAction::SetPaused(false));
                });
            }
            self.waiting(ui, look);
            self.input(ui, cx, look);
        });
    }

    /// The same question, while the terminal is shown.
    fn permission_dock(&mut self, ui: &mut Ui, look: &Look) {
        if self.permissions.is_empty() {
            return;
        }
        let frame = Frame::new().inner_margin(Margin::same(10));
        let panel = Panel::bottom("chat-permission").resizable(false).show_separator_line(false).frame(frame);
        panel.show(ui, |ui| self.permission(ui, look));
    }

    /// The first open question. It is never part of the conversation, where
    /// the AI writes, so no message can look like it.
    fn permission(&mut self, ui: &mut Ui, look: &Look) {
        let count = self.permissions.len();
        let time = ui.input(|i| i.time);
        let tool = self.tool_name().to_owned();
        let Some(permission) = self.permissions.first_mut() else { return };
        let born = *permission.born.get_or_insert(time);
        let ready = time - born >= GUARD && permission.answer.is_none();
        if !ready && permission.answer.is_none() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        let color = look.colors.warning;
        let mut chosen = None;
        let frame = Frame::new()
            .fill(mix(look.card, color, 0.08))
            .stroke(Stroke::new(1.5, color))
            .corner_radius(10.0)
            .inner_margin(Margin::same(12));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                Icon::Shield.show(ui, 18.0, color);
                let who = match permission.from {
                    Asker::Ai(_) => format!("{tool} needs your permission"),
                    Asker::Bitwerk(_) => "The AI asks bitwerk to do this".to_owned(),
                };
                bold_label(ui, &who, 13.5, look.strong);
                if count > 1 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(format!("1 of {count}")).size(11.5).color(look.weak));
                    });
                }
            });
            ui.add(egui::Label::new(RichText::new(&permission.title).size(13.0).color(look.text)).wrap());
            if !permission.detail.is_empty() {
                let inner = Frame::new().fill(look.deep).corner_radius(6.0).inner_margin(Margin::symmetric(9, 7));
                inner.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(130.0).show(ui, |ui| {
                        let text = RichText::new(&permission.detail).font(FontId::monospace(12.0));
                        ui.add(egui::Label::new(text.color(look.strong)).wrap().selectable(true));
                    });
                });
            }
            if !permission.explanation.is_empty() {
                small(ui, &format!("The AI explains: “{}”", permission.explanation), look);
            }
            ui.add_enabled_ui(ready, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if deliberate(&button(ui, "Allow once", Tone::Main, look)) {
                        chosen = Some(Answer::AllowOnce);
                    }
                    if permission.in_chat && deliberate(&button(ui, "Allow in this chat", Tone::Normal, look)) {
                        chosen = Some(Answer::AllowInChat);
                    }
                    if deliberate(&button(ui, "Deny", Tone::Normal, look)) {
                        chosen = Some(Answer::Deny);
                    }
                });
            });
        });
        if let Some(answer) = chosen.filter(|_| ready) {
            let from = permission.from.clone();
            self.answer(&from, answer);
        }
    }

    /// Messages that were not sent yet.
    fn waiting(&mut self, ui: &mut Ui, look: &Look) {
        if self.queue.is_empty() {
            return;
        }
        let editing = self.queue.editing();
        let (mut edit, mut cancel, mut release) = (None, None, false);
        let frame = Frame::new()
            .fill(look.card)
            .stroke(Stroke::new(1.0, look.line))
            .corner_radius(8.0)
            .inner_margin(Margin::symmetric(10, 5));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.horizontal(|ui| {
                let text = match self.queue.hold {
                    None => "Sent when the AI is ready",
                    Some(Hold::Question) => "Waiting until you answer the question",
                    Some(Hold::Stopped) => "Waiting, because you stopped the AI",
                    Some(Hold::Failed) => "Waiting, because something went wrong",
                };
                ui.label(RichText::new(text).size(11.5).color(look.weak));
                if self.queue.hold.is_some() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        release = button(ui, "Send now", Tone::Normal, look).clicked();
                    });
                }
            });
            egui::ScrollArea::vertical().max_height(110.0).show(ui, |ui| {
                for message in self.queue.items() {
                    ui.horizontal(|ui| {
                        ui.set_min_height(24.0);
                        Icon::Clock.show(ui, 13.0, look.weak);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, Icon::Cross, "Do not send this message", look).clicked() {
                                cancel = Some(message.id);
                            }
                            if icon_button(ui, Icon::Pencil, "Change this message", look).clicked() {
                                edit = Some(message.id);
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let color = if editing == Some(message.id) { look.weak } else { look.text };
                                let text = message.text.replace('\n', " ");
                                ui.add(egui::Label::new(RichText::new(text).size(12.5).color(color)).truncate());
                            });
                        });
                    });
                }
            });
        });
        if let Some(id) = cancel {
            if editing == Some(id) {
                self.end_edit(None);
            }
            self.queue.cancel(id);
        }
        if let Some(id) = edit {
            self.end_edit(None);
            if let Some(text) = self.queue.edit(id) {
                self.composer.aside = std::mem::replace(&mut self.composer.text, text);
                self.composer.to_end = true;
                self.composer.focus = true;
            }
        }
        if release {
            self.release();
        }
    }

    /// Ends the change of a waiting message; `None` keeps the old text.
    fn end_edit(&mut self, text: Option<String>) {
        if self.queue.editing().is_some() {
            self.queue.edited(text);
            self.composer.text = std::mem::take(&mut self.composer.aside);
            self.composer.to_end = true;
        }
    }

    fn input(&mut self, ui: &mut Ui, cx: &ChatContext<'_>, look: &Look) {
        let id = Id::unique("bitwerk chat input");
        let editing = self.queue.editing().is_some();
        let focused = ui.memory(|m| m.has_focus(id));
        let mut send = false;
        if focused {
            let composing = &mut self.composer.composing;
            send = ui.input(|i| enter_sends(&i.events, composing));
        } else {
            self.composer.composing = false;
        }
        let edge = if focused { look.colors.accent } else { look.line };
        let frame = Frame::new()
            .fill(look.deep)
            .stroke(Stroke::new(if focused { 1.5 } else { 1.0 }, edge))
            .corner_radius(12.0)
            .inner_margin(Margin { left: 12, right: 8, top: 9, bottom: 7 });
        let area = frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            if editing {
                self.chip(ui, Icon::Pencil, "Changing a waiting message", "Keep it as it was", look);
            }
            let selection = self.mentioned(cx.selection);
            if !selection.is_empty() && !editing {
                let text = format!("{} selected", names(&selection));
                if self.chip(ui, Icon::Clip, &text, "Do not mention the selection", look) {
                    self.composer.dismissed = cx.selection.to_vec();
                }
            }
            if self.composer.note.is_some()
                && self.chip(ui, Icon::Circuit, "About the proposal", "Not about the proposal", look)
            {
                self.composer.note = None;
            }
            let hint = if self.composer.note.is_some() {
                "What should be different?"
            } else if self.conversation.open_question() {
                "Your answer…"
            } else if self.is_busy() {
                "Write the next message…"
            } else {
                "Ask for a change…"
            };
            if std::mem::take(&mut self.composer.to_end) {
                let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                let end = egui::text::CCursor::new(self.composer.text.chars().count());
                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                state.store(ui.ctx(), id);
            }
            egui::ScrollArea::vertical().id_salt("chat-text").max_height(INPUT_HEIGHT).show(ui, |ui| {
                let edit = egui::TextEdit::multiline(&mut self.composer.text)
                    .id(id)
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .font(FontId::proportional(13.5))
                    .text_color(look.strong)
                    .hint_text(RichText::new(hint).color(look.weak))
                    .frame(Frame::NONE)
                    .return_key(NEW_LINE);
                let response = ui.add(edit);
                if std::mem::take(&mut self.composer.focus) {
                    response.request_focus();
                }
            });
            ui.horizontal(|ui| self.input_buttons(ui, cx, editing, look)).inner
        });
        send |= area.inner;
        // The whole box looks like the input: a click beside the text counts.
        let around = area.response.rect;
        let beside =
            ui.input(|i| i.pointer.primary_pressed() && i.pointer.interact_pos().is_some_and(|p| around.contains(p)));
        if beside && !focused && ui.rect_contains_pointer(around) && !ui.ctx().egui_wants_keyboard_input() {
            self.composer.focus = true;
            ui.ctx().request_repaint();
        }
        if send {
            self.send_input(cx.selection);
        }
    }

    /// The row below the text. Returns whether to send.
    fn input_buttons(&mut self, ui: &mut Ui, cx: &ChatContext<'_>, editing: bool, look: &Look) -> bool {
        let length = self.composer.text.chars().count();
        let empty = self.composer.text.trim().is_empty();
        let access = chip_button(ui, cx.access.name(), "What the AI may do", look);
        Popup::menu(&access).show(|ui| self.access_menu(ui, cx.access, look));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut send = false;
            let stop = self.is_busy() && self.agent.as_ref().is_some_and(|a| a.capabilities().interrupt);
            if !stop || !empty {
                let name = match (editing, self.is_busy()) {
                    (true, _) => "Keep the change",
                    (_, true) => "Send when the AI is ready",
                    _ => "Send",
                };
                let icon = if editing { Icon::Check } else { Icon::ArrowUp };
                let ready = !empty && length <= MAX_CHAT_TEXT && (editing || !self.queue.is_full());
                send = round_button(ui, icon, name, ready, look).clicked();
            }
            if stop && round_button(ui, Icon::Stop, "Stop the AI", true, look).clicked() {
                self.stop();
            }
            if length * 10 > MAX_CHAT_TEXT * 9 {
                let color = if length > MAX_CHAT_TEXT { look.colors.bad } else { look.weak };
                ui.label(RichText::new(format!("{length} / {MAX_CHAT_TEXT}")).size(11.0).color(color));
            }
            send
        })
        .inner
    }

    /// A line above the text with a cross. Returns whether it was clicked.
    fn chip(&mut self, ui: &mut Ui, icon: Icon, text: &str, close: &str, look: &Look) -> bool {
        let mut clicked = false;
        ui.horizontal(|ui| {
            ui.set_min_height(24.0);
            icon.show(ui, 13.0, look.colors.accent);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clicked = icon_button(ui, Icon::Cross, close, look).clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(look.text)).truncate());
                });
            });
        });
        if clicked && icon == Icon::Pencil {
            self.end_edit(None);
        }
        clicked
    }

    /// The selection that goes with the next message.
    fn mentioned(&self, selection: &[String]) -> Vec<String> {
        if self.composer.dismissed == selection { Vec::new() } else { selection.to_vec() }
    }

    fn send_input(&mut self, selection: &[String]) {
        let length = self.composer.text.chars().count();
        if self.composer.text.trim().is_empty() || length > MAX_CHAT_TEXT {
            return;
        }
        if self.queue.editing().is_some() {
            let text = std::mem::take(&mut self.composer.text);
            self.end_edit(Some(text.trim().to_owned()));
            return;
        }
        if self.queue.is_full() {
            return;
        }
        let selection = self.mentioned(selection);
        let text = std::mem::take(&mut self.composer.text).trim().to_owned();
        let note = self.composer.note.take();
        self.composer.dismissed.clear();
        self.submit(text, selection, note);
    }

    // ---- other pages -----------------------------------------------------

    /// First use, and the choice of the AI program.
    fn setup_page(&mut self, ui: &mut Ui, look: &Look) {
        egui::ScrollArea::vertical().id_salt("setup").auto_shrink(false).show(ui, |ui| {
            Frame::new().inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                bold_label(ui, "Build circuits with an AI", 18.0, look.strong);
                let text =
                    "Write what you want. The AI changes the open circuit while you watch, and tests its own work.";
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(look.text)).wrap());
                ui.add_space(6.0);
                small(ui, "Choose the AI program", look);
                let chosen = self.chosen;
                for (i, tool) in self.tools.iter().enumerate() {
                    let about = match &tool.tool {
                        Tool::Custom(_) => {
                            "Runs any AI program for the command line, in a terminal that stays visible."
                        }
                        Tool::Scripted(_) => "Plays a fixed script, for development.",
                        Tool::Claude(_) => "Uses the program on this computer and your own login.",
                    };
                    if choice(ui, &tool.name, about, i == chosen, look).clicked() {
                        self.chosen = i;
                        self.unusable = None;
                    }
                }
                let Some(tool) = self.tool() else { return };
                if let Some(reason) = self.unusable {
                    self.missing(ui, &tool, reason, look);
                } else {
                    let program = self.settings.programs.get(&tool.id);
                    if let Some(program) = program {
                        small(ui, &format!("Program: {}", program.display()), look);
                    }
                    if (matches!(tool.tool, Tool::Custom(_)) || program.is_some())
                        && button(ui, "Choose program…", Tone::Normal, look).clicked()
                    {
                        self.actions.push(ChatAction::ChooseProgram);
                    }
                }
                ui.add_space(6.0);
                let frame = Frame::new()
                    .fill(look.card)
                    .stroke(Stroke::new(1.0, look.line))
                    .corner_radius(8.0)
                    .inner_margin(Margin::symmetric(12, 10));
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        Icon::Info.show(ui, 16.0, look.colors.accent);
                        bold_label(ui, "What leaves this computer", 13.0, look.strong);
                    });
                    let text = "Your messages and the parts of the circuit that the AI reads are sent to the \
                                company that provides the AI. bitwerk itself sends nothing, and never sees your login.";
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(look.text)).wrap());
                });
                // Then, the notice above has the buttons.
                if self.unusable.is_some() {
                    return;
                }
                ui.add_space(4.0);
                let custom = matches!(&tool.tool, Tool::Custom(c) if c.program.as_os_str().is_empty());
                let name = if self.is_set_up() { "Use this program" } else { "I understand, start" };
                ui.add_enabled_ui(!custom, |ui| {
                    if button(ui, name, Tone::Main, look).clicked() {
                        self.finish_setup(&tool.id);
                    }
                });
            });
        });
    }

    /// The program was not found or cannot be used.
    fn missing(&mut self, ui: &mut Ui, tool: &bw_agent::Profile, reason: FailureReason, look: &Look) {
        let color = look.colors.warning;
        let frame = Frame::new()
            .fill(mix(look.card, color, 0.08))
            .stroke(Stroke::new(1.0, mix(look.line, color, 0.5)))
            .corner_radius(8.0)
            .inner_margin(Margin::symmetric(12, 10));
        frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let old = reason == FailureReason::TooOld;
            let name = &tool.name;
            let title = if old { format!("{name} is too old") } else { format!("{name} was not found") };
            ui.horizontal(|ui| {
                Icon::Warning.show(ui, 16.0, color);
                bold_label(ui, &title, 13.5, look.strong);
            });
            let steps = if old {
                format!("1. Update {name}.\n2. Come back here and look again.")
            } else {
                format!(
                    "1. Install {name} on this computer.\n2. Come back here and look again.\n\
                         If it is already installed, choose the program file yourself."
                )
            };
            ui.add(egui::Label::new(RichText::new(steps).size(12.5).color(look.text)).wrap());
            ui.horizontal_wrapped(|ui| {
                if let Some(url) = tool.install.as_ref().filter(|url| super::markdown::is_web(url))
                    && button(ui, "Open the instructions", Tone::Normal, look).on_hover_text(url).clicked()
                {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
                if self.is_set_up() && button(ui, "Look again", Tone::Normal, look).clicked() {
                    self.finish_setup(&tool.id);
                }
                if button(ui, "Choose program…", Tone::Normal, look).clicked() {
                    self.actions.push(ChatAction::ChooseProgram);
                }
            });
        });
    }

    fn finish_setup(&mut self, tool: &str) {
        let other = self.settings.tool.as_deref() != Some(tool);
        self.settings.tool = Some(tool.to_owned());
        self.settings.notice_seen = true;
        self.save_settings();
        if other {
            // The old program does not belong to the new choice.
            self.end_agent();
        }
        self.unusable = None;
        self.view = View::Talk;
        self.composer.focus = true;
        // Starting now finds out at once whether it is installed and needs
        // a login, not only after the first message.
        self.queue.hold = None;
        self.request_start();
    }

    fn chats_page(&mut self, ui: &mut Ui, look: &Look) {
        let Some(chats) = &self.chats else {
            let text =
                if self.store.is_some() { "Looking for chats…" } else { "Chats of this project are not saved." };
            notice_page(ui, text, look);
            return;
        };
        if chats.is_empty() {
            notice_page(ui, "There are no earlier chats for this project.", look);
            return;
        }
        let Some(store) = &self.store else { return };
        let current = self.header.as_ref().map(|h| h.id.clone());
        let mut edit = self.list_edit.take();
        let mut leave = false;
        egui::ScrollArea::vertical().id_salt("chats").auto_shrink(false).show(ui, |ui| {
            Frame::new().inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| {
                for chat in chats {
                    ui.push_id(&chat.id, |ui| match &mut edit {
                        Some(ListEdit::Rename { id, title, focus }) if *id == chat.id => {
                            let response = ui.add(egui::TextEdit::singleline(title).desired_width(f32::INFINITY));
                            if std::mem::take(focus) {
                                response.request_focus();
                            }
                            if response.lost_focus() {
                                if ui.input(|i| i.key_pressed(Key::Enter)) && !title.trim().is_empty() {
                                    store.rename(id, title);
                                }
                                edit = None;
                            }
                        }
                        Some(ListEdit::Delete { id }) if *id == chat.id => {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Delete this chat for good?").size(13.0).color(look.text));
                                if button(ui, "Delete", Tone::Main, look).clicked() {
                                    store.delete(&chat.id);
                                    leave |= current.as_ref() == Some(&chat.id);
                                    edit = None;
                                } else if button(ui, "Keep", Tone::Normal, look).clicked() {
                                    edit = None;
                                }
                            });
                        }
                        _ => {
                            let note =
                                if current.as_ref() == Some(&chat.id) { "open".into() } else { age(chat.updated) };
                            let response = wide_row(ui, &chat.title, Some(&note), look);
                            if response.clicked() {
                                store.open(&chat.id);
                            }
                            response.context_menu(|ui| {
                                if ui.button("Rename").clicked() {
                                    let title = chat.title.clone();
                                    edit = Some(ListEdit::Rename { id: chat.id.clone(), title, focus: true });
                                }
                                if ui.button("Delete").clicked() {
                                    edit = Some(ListEdit::Delete { id: chat.id.clone() });
                                }
                            });
                            let place =
                                Rect::from_min_size(response.rect.right_top() + vec2(-28.0, 4.0), vec2(24.0, 24.0));
                            let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(place));
                            let menu = icon_button(&mut corner, Icon::Dots, "Rename or delete", look);
                            Popup::menu(&menu).show(|ui| {
                                if ui.button("Rename").clicked() {
                                    let title = chat.title.clone();
                                    edit = Some(ListEdit::Rename { id: chat.id.clone(), title, focus: true });
                                }
                                if ui.button("Delete").clicked() {
                                    edit = Some(ListEdit::Delete { id: chat.id.clone() });
                                }
                            });
                        }
                    });
                }
            });
        });
        self.list_edit = edit;
        if leave {
            self.leave_chat();
        }
    }

    fn activity_page(&mut self, ui: &mut Ui, look: &Look) {
        if self.activity.is_empty() {
            notice_page(ui, "The AI has not used any command yet.", look);
            return;
        }
        let rows = self.activity.len();
        let area = egui::ScrollArea::vertical().id_salt("activity").auto_shrink(false).stick_to_bottom(true);
        area.show_rows(ui, 18.0, rows, |ui, range| {
            for line in self.activity.range(range.start.min(rows)..range.end.min(rows)) {
                ui.horizontal(|ui| {
                    ui.set_height(18.0);
                    ui.add_space(12.0);
                    let (icon, color) =
                        if line.good { (Icon::Check, look.colors.good) } else { (Icon::Cross, look.colors.bad) };
                    icon.show(ui, 12.0, color);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(12.0);
                        ui.label(RichText::new(age(line.at)).size(11.0).color(look.weak));
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let text = RichText::new(&line.text).size(12.5).color(look.text);
                            ui.add(egui::Label::new(text).truncate());
                        });
                    });
                });
            }
        });
    }

    /// The terminal instead of the conversation.
    fn terminal_page(&mut self, ui: &mut Ui, reason: &str, auto: bool, look: &Look) {
        let Some(terminal) = self.agent.as_ref().and_then(super::Agent::terminal) else {
            notice_page(ui, "The terminal is not open.", look);
            if !auto {
                self.view = View::Talk;
            }
            return;
        };
        let state = self.state();
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 6, bottom: 10 }).show(ui, |ui| {
            let title = match state {
                AgentState::NeedsSetup => "One step before you can chat",
                AgentState::NeedsLogin => "Log in to go on",
                _ if auto => "The AI program needs you",
                _ => "Terminal of the AI program",
            };
            bold_label(ui, title, 14.5, look.strong);
            let text = if reason.is_empty() {
                "This is the program behind the chat. You normally do not need it."
            } else {
                reason
            };
            ui.add(egui::Label::new(RichText::new(text).size(12.5).color(look.text)).wrap());
            if state == AgentState::NeedsSetup {
                small(ui, "Click the terminal and answer with the keyboard. The chat comes back by itself.", look);
            }
            ui.horizontal_wrapped(|ui| {
                if state == AgentState::NeedsLogin && button(ui, "Logged in, send again", Tone::Main, look).clicked() {
                    self.view = View::Talk;
                    self.retry(None);
                }
                if state != AgentState::NeedsSetup && button(ui, "Back to the chat", Tone::Normal, look).clicked() {
                    self.view = View::Talk;
                    self.composer.focus = true;
                }
                if button(ui, "Copy text", Tone::Normal, look).clicked() {
                    ui.copy_text(terminal.text());
                }
            });
            let response = self.term.show(ui, &terminal, "Terminal of the AI program");
            if std::mem::take(&mut self.focus_terminal) {
                response.request_focus();
            }
        });
    }

    /// For programs that bitwerk does not know: their terminal stays above
    /// the conversation.
    fn terminal_strip(&mut self, ui: &mut Ui, look: &Look) {
        let Some(terminal) = self.agent.as_ref().and_then(super::Agent::terminal) else { return };
        let height = ui.available_height() * 0.45;
        let panel = Panel::top("chat-terminal").resizable(true).default_size(height).min_size(90.0);
        panel.frame(Frame::new().inner_margin(Margin::symmetric(8, 4))).show(ui, |ui| {
            small(ui, "bitwerk does not know this program, so its terminal stays visible.", look);
            self.term.show(ui, &terminal, "Terminal of the AI program");
        });
    }
}

/// A press of Enter never gives permission: it may have been meant for the
/// input box.
fn deliberate(response: &egui::Response) -> bool {
    response.clicked() && !response.ctx.input(|i| i.key_pressed(Key::Enter))
}

/// `Thinking`, with light moving over it.
fn working_row(ui: &mut Ui, text: &str, time: f64, still: bool, look: &Look) {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = ui.available_width() - 24.0;
    job.wrap.max_rows = 2;
    let format = |color| egui::TextFormat::simple(FontId::proportional(13.0), color);
    #[allow(clippy::cast_possible_truncation, reason = "a position in the text")]
    let light = ((time * 0.55).fract() * 1.6 - 0.3) as f32;
    #[allow(clippy::cast_precision_loss, reason = "a short text")]
    let length = text.chars().count().max(1) as f32;
    if still {
        job.append(text, 0.0, format(look.weak));
    } else {
        let mut place = 0.0;
        for c in text.chars() {
            let distance = (place / length - light) * 4.5;
            let part = (-distance * distance).exp();
            job.append(c.encode_utf8(&mut [0; 4]), 0.0, format(mix(look.weak, look.strong, part)));
            place += 1.0;
        }
    }
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
        // A small clock signal that runs past.
        let wave = |x: f32| {
            #[allow(clippy::cast_possible_truncation, reason = "below 1")]
            let phase = if still { 0.0 } else { (time * 0.9).fract() as f32 };
            if (x * 1.5 + 1.0 - phase).fract() < 0.5 { rect.top() + 5.0 } else { rect.bottom() - 5.0 }
        };
        let mut points = Vec::with_capacity(34);
        for i in 0_u8..=32 {
            let x = f32::from(i) / 32.0;
            let y = wave(x);
            if let Some(last) = points.last().copied().filter(|last: &egui::Pos2| (last.y - y).abs() > 1.0) {
                points.push(pos2(rect.left() + x * rect.width(), last.y));
            }
            points.push(pos2(rect.left() + x * rect.width(), y));
        }
        ui.painter().add(egui::Shape::line(points, Stroke::new(1.4, look.colors.accent)));
        let galley = ui.painter().layout_job(job);
        let (place, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Status, true, text));
        ui.painter().galley(place.min, galley, look.weak);
    });
}

/// A row as wide as the panel that can be clicked, with a note at its end.
fn wide_row(ui: &mut Ui, text: &str, note: Option<&str>, look: &Look) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, text));
    let hot = response.hovered() || response.has_focus();
    let fill = if hot { mix(look.card, look.line, 0.6) } else { look.card };
    let edge = if response.has_focus() { look.colors.accent } else { look.line };
    ui.painter().rect(rect, 8.0, fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    let mut room = rect.width() - 22.0;
    if let Some(note) = note {
        let right = pos2(rect.right() - 32.0, rect.center().y);
        let font = FontId::proportional(11.0);
        let note = ui.painter().text(right, egui::Align2::RIGHT_CENTER, note, font, look.weak);
        room = note.left() - rect.left() - 20.0;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), FontId::proportional(13.0), look.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room.max(20.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(pos2(rect.left() + 11.0, rect.center().y - galley.size().y * 0.5), galley, look.text);
    response
}

/// One AI program to choose.
fn choice(ui: &mut Ui, name: &str, about: &str, chosen: bool, look: &Look) -> egui::Response {
    let width = ui.available_width();
    let about = ui.painter().layout(about.to_owned(), FontId::proportional(12.0), look.weak, width - 52.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, about.size().y + 38.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, chosen, name));
    let edge = if chosen || response.has_focus() { look.colors.accent } else { look.line };
    let fill = if chosen { mix(look.card, look.colors.accent, 0.08) } else { look.card };
    let painter = ui.painter();
    painter.rect(rect, 8.0, fill, Stroke::new(if chosen { 1.5 } else { 1.0 }, edge), egui::StrokeKind::Inside);
    let dot = pos2(rect.left() + 18.0, rect.top() + 20.0);
    painter.circle_stroke(dot, 6.5, Stroke::new(1.3, edge));
    if chosen {
        painter.circle_filled(dot, 3.5, look.colors.accent);
    }
    let title = painter.layout_no_wrap(name.to_owned(), FontId::proportional(13.5), look.strong);
    super::look::bold(painter, pos2(rect.left() + 36.0, rect.top() + 11.0), &title, look.strong);
    painter.galley(pos2(rect.left() + 36.0, rect.top() + 29.0), about, look.weak);
    response
}

fn banner(ui: &mut Ui, icon: Icon, text: &str, action: &str, look: &Look, act: impl FnOnce()) {
    let color = look.colors.warning;
    let frame = Frame::new()
        .fill(mix(look.card, color, 0.1))
        .stroke(Stroke::new(1.0, mix(look.line, color, 0.5)))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(10, 5));
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            icon.show(ui, 14.0, color);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, action, Tone::Normal, look).clicked() {
                    act();
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(look.text)).wrap());
                });
            });
        });
    });
}

/// A small outlined button that opens a menu.
fn chip_button(ui: &mut Ui, text: &str, name: &str, look: &Look) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(11.5), look.weak);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(28.0, 8.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{name}: {text}")));
    let hot = response.hovered() || response.has_focus();
    let edge = if response.has_focus() { look.colors.accent } else { look.line };
    let fill = if hot { look.line } else { Color32::TRANSPARENT };
    ui.painter().rect(rect, rect.height() * 0.5, fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    let arrow = Rect::from_center_size(pos2(rect.right() - 11.0, rect.center().y), vec2(9.0, 9.0));
    Icon::Open.paint(ui.painter(), arrow, look.weak);
    ui.painter().galley(rect.min + vec2(9.0, 4.0), galley, look.weak);
    response.on_hover_text(name)
}

/// Send and Stop.
fn round_button(ui: &mut Ui, icon: Icon, name: &str, ready: bool, look: &Look) -> egui::Response {
    let sense = if ready { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(28.0, 28.0), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ready, name));
    let (fill, color) = if !ready {
        (look.line, look.weak)
    } else if icon == Icon::Stop {
        (look.strong, look.deep)
    } else {
        (look.colors.accent, if look.dark { Color32::from_gray(12) } else { Color32::WHITE })
    };
    let fill = if ready && response.hovered() { mix(fill, look.strong, 0.18) } else { fill };
    ui.painter().circle_filled(rect.center(), 14.0, fill);
    if response.has_focus() {
        ui.painter().circle_stroke(rect.center(), 15.5, Stroke::new(1.5, look.strong));
    }
    icon.paint(ui.painter(), rect.shrink(if icon == Icon::Stop { 6.5 } else { 7.5 }), color);
    response.on_hover_text(name)
}

fn notice_page(ui: &mut Ui, text: &str, look: &Look) {
    Frame::new().inner_margin(Margin::same(18)).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(look.weak)).wrap());
    });
}

/// How long ago, in words.
fn age(at: u64) -> String {
    let seconds = now().saturating_sub(at);
    let (n, unit) = match seconds {
        0..60 => return "just now".into(),
        60..3_600 => return format!("{} min ago", seconds / 60),
        3_600..86_400 => (seconds / 3_600, "hour"),
        86_400..604_800 => (seconds / 86_400, "day"),
        604_800..5_184_000 => (seconds / 604_800, "week"),
        _ => (seconds / 2_592_000, "month"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_in_words() {
        let ago = |seconds| age(now() - seconds);
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(125), "2 min ago");
        assert_eq!(ago(3_700), "1 hour ago");
        assert_eq!(ago(200_000), "2 days ago");
        assert_eq!(age(u64::MAX), "just now", "a clock that went back");
    }
}
