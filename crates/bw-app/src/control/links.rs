//! Web links in the chat. The AI writes them, so the complete address is
//! shown before the browser gets it: it could carry data out, or look like
//! another one.

use egui::OutputCommand;

use crate::app::BitwerkApp;

/// Longer addresses are not opened.
const MAX_URL: usize = 2_000;

/// Opens an address in the user's browser, without a shell.
fn open(url: &str) -> std::io::Result<()> {
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program).arg(url).spawn().map(drop)
}

/// Only plain web addresses: nothing that a system could take for a file,
/// an option or another kind of link.
fn is_safe(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    url.len() <= MAX_URL && rest.is_some_and(|r| !r.is_empty()) && url.bytes().all(|b| b.is_ascii_graphic())
}

impl BitwerkApp {
    /// Takes the links that were clicked in this pass and asks about them.
    pub(crate) fn link_window(&mut self, ctx: &egui::Context) {
        let clicked = ctx.output_mut(|o| {
            let (links, others) =
                std::mem::take(&mut o.commands).into_iter().partition(|c| matches!(c, OutputCommand::OpenUrl(_)));
            o.commands = others;
            links
        });
        if let Some(OutputCommand::OpenUrl(link)) = Vec::into_iter(clicked).next_back() {
            if is_safe(&link.url) {
                self.control.link = Some(link.url);
            } else {
                self.status = "This link is not a plain web address, so it was not opened".into();
            }
        }
        let Some(url) = self.control.link.clone() else { return };
        let (mut go, mut copy, mut cancel) = (false, false, false);
        egui::Window::new("Open this address in your browser?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                ui.add(egui::Label::new(egui::RichText::new(&url).monospace()).wrap());
                ui.horizontal(|ui| {
                    go = ui.button("Open").clicked();
                    copy = ui.button("Copy").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if go && let Err(e) = open(&url) {
            self.status = format!("The browser could not be opened: {e}");
        }
        if copy {
            ctx.copy_text(url);
        }
        if go || copy || cancel {
            self.control.link = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::Headless;

    #[test]
    fn only_web_addresses_are_opened_and_never_without_asking() {
        assert!(is_safe("https://example.org/a?b=c"));
        for bad in ["file:///etc/passwd", "https://", "-a Calculator", "https://a b", "https://b\u{e9}", "javascript:1"]
        {
            assert!(!is_safe(bad), "{bad}");
        }
        let mut h = Headless::new();
        h.ctx.open_url(egui::OpenUrl::new_tab("https://example.org"));
        let ctx = h.ctx.clone();
        h.app.link_window(&ctx);
        assert_eq!(h.app.control.link.as_deref(), Some("https://example.org"));
        h.app.control.link = None;
        h.ctx.open_url(egui::OpenUrl::new_tab("file:///etc/passwd"));
        h.app.link_window(&ctx);
        assert_eq!(h.app.control.link, None);
    }
}
