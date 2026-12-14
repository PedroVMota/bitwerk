//! A scrolling list that builds only the rows on the screen.
//!
//! Rows have very different heights, which are only known after drawing
//! them. Until then they are estimated; when a row above the view turns out
//! to be different, the view moves with it, so what the user reads stays
//! where it is.

use std::collections::HashMap;

use egui::{Rect, Ui, UiBuilder, pos2, vec2};

/// Space between rows.
const GAP: f32 = 12.0;
/// Empty space above the first and below the last row.
const EDGE: f32 = 12.0;
const SIDE: f32 = 14.0;
/// Rows this far outside the view are drawn too.
const MARGIN: f32 = 60.0;

#[derive(Debug, Clone, Copy)]
pub struct Row {
    /// Never changes and never belongs to another row.
    pub id: u64,
    /// Used until the row was drawn once.
    pub estimate: f32,
}

#[derive(Debug, Default)]
pub struct List {
    heights: HashMap<u64, f32>,
    /// The view was moved away from the end by the user.
    away: bool,
    /// How far the view still is from the end, while it moves there.
    lag: f32,
    offset: f32,
    /// Correction for rows above the view that changed their height.
    nudge: f32,
    max: f32,
    /// Rows that were built in the last frame.
    pub built: usize,
}

impl List {
    /// Does the view stay at the end when rows are added?
    pub const fn at_end(&self) -> bool {
        !self.away
    }

    /// Moves to the end, smoothly.
    pub const fn go_to_end(&mut self) {
        self.away = false;
        self.lag = (self.max - self.offset).max(0.0);
    }

    /// For another conversation.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Draws the rows; `draw` gets the place in `rows`. Returns whether the
    /// view is still moving.
    pub fn show(&mut self, ui: &mut Ui, rows: &[Row], still: bool, mut draw: impl FnMut(&mut Ui, usize)) -> bool {
        let view = ui.available_height();
        let height = |heights: &HashMap<u64, f32>, row: &Row| heights.get(&row.id).map_or(row.estimate, |h| *h);
        let total = |heights: &HashMap<u64, f32>| -> f32 {
            2.0 * EDGE + rows.iter().map(|r| height(heights, r) + GAP).sum::<f32>()
        };
        let before = total(&self.heights);
        let max = (before - view).max(0.0);
        let grown = max - self.max;
        self.max = max;

        let mut forced = None;
        if self.away {
            if self.nudge != 0.0 {
                forced = Some((self.offset + self.nudge).clamp(0.0, max));
            }
        } else {
            let dt = ui.input(|i| i.stable_dt).min(0.05);
            self.lag = if still { 0.0 } else { (self.lag + grown.max(0.0)).min(view) * (-dt * 16.0).exp() };
            if self.lag < 0.5 {
                self.lag = 0.0;
            }
            forced = Some(max - self.lag);
        }
        self.nudge = 0.0;

        let mut area = egui::ScrollArea::vertical().id_salt("messages").auto_shrink(false).content_margin(0);
        if let Some(offset) = forced {
            area = area.vertical_scroll_offset(offset);
        }
        self.built = 0;
        let output = area.show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            let width = (ui.max_rect().width() - 2.0 * SIDE).max(60.0);
            ui.set_height(before);
            let mut y = EDGE;
            for (i, row) in rows.iter().enumerate() {
                let old = height(&self.heights, row);
                let visible = y + old >= viewport.min.y - MARGIN && y <= viewport.max.y + MARGIN;
                if visible {
                    let place = Rect::from_min_size(pos2(origin.x + SIDE, origin.y + y), vec2(width, old.max(1.0)));
                    let mut child = ui.new_child(UiBuilder::new().max_rect(place).id_salt(row.id));
                    draw(&mut child, i);
                    let new = child.min_rect().height();
                    self.built += 1;
                    if (new - old).abs() > 0.5 || !self.heights.contains_key(&row.id) {
                        self.heights.insert(row.id, new);
                        if y < viewport.min.y {
                            self.nudge += new - old;
                        }
                    }
                }
                y += old + GAP;
            }
        });
        let after = total(&self.heights);
        let changed = (after - before).abs() > 0.5;
        if changed {
            ui.ctx().request_discard("chat rows have other heights");
        }
        let now = output.state.clamped_offset().y;
        self.offset = now;
        if let Some(forced) = forced.filter(|_| !self.away) {
            // The scroll area moved up from where it was put: by the user.
            if !changed && now < forced - 0.1 {
                self.away = true;
            }
        } else if !changed && now >= max - 1.0 {
            self.away = false;
            self.lag = 0.0;
        }
        if self.heights.len() > rows.len() + 64 {
            let known: std::collections::HashSet<u64> = rows.iter().map(|r| r.id).collect();
            self.heights.retain(|id, _| known.contains(id));
        }
        self.lag > 0.0
    }
}
