//! Native macOS menu bar (muda). On other platforms the egui toolbar is the
//! only menu.

use bw_core::EvalMode;
use bw_render::SymbolStyle;
use crossbeam_channel::Receiver;

/// Actions the menu bar can trigger.
#[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "only the macOS menu bar emits these"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    New,
    Open,
    Save,
    SaveAs,
    Quit,
    Run,
    Stop,
    Undo,
    Redo,
    ToggleHistory,
    Pause,
    Step,
    StressTest,
    ToggleContinuousRepaint,
    Style(SymbolStyle),
    /// View → Component Labels.
    ToggleLabels,
    /// View → AI Chat.
    ToggleChat,
    /// View → Allow External Control.
    ToggleExternal,
    CreateMacro,
    NewMacro,
    EditMacro,
    UpLevel,
    PartsCentre,
    ImportMacro,
    StressMacros,
    /// File → Import Digital Works… (`.dwm`).
    ImportDw,
    /// File → Import Digital Works Folder to Library…
    ImportDwFolder,
    /// File → Export as Digital Works… (`.dwm`).
    ExportDw,
    /// Circuit → simulation mode.
    EvalMode(EvalMode),
}

#[cfg(target_os = "macos")]
const ITEMS: &[(&str, MenuAction)] = &[
    ("file.new", MenuAction::New),
    ("file.open", MenuAction::Open),
    ("file.save", MenuAction::Save),
    ("file.save_as", MenuAction::SaveAs),
    ("app.quit", MenuAction::Quit),
    ("circuit.run", MenuAction::Run),
    ("circuit.stop", MenuAction::Stop),
    ("edit.undo", MenuAction::Undo),
    ("edit.redo", MenuAction::Redo),
    ("edit.history", MenuAction::ToggleHistory),
    ("circuit.pause", MenuAction::Pause),
    ("circuit.step", MenuAction::Step),
    ("debug.stress", MenuAction::StressTest),
    ("debug.repaint", MenuAction::ToggleContinuousRepaint),
    ("view.ansi", MenuAction::Style(SymbolStyle::Ansi)),
    ("view.iec", MenuAction::Style(SymbolStyle::Iec)),
    ("view.labels", MenuAction::ToggleLabels),
    ("view.chat", MenuAction::ToggleChat),
    ("view.external", MenuAction::ToggleExternal),
    ("macro.create", MenuAction::CreateMacro),
    ("macro.new", MenuAction::NewMacro),
    ("macro.edit", MenuAction::EditMacro),
    ("macro.up", MenuAction::UpLevel),
    ("macro.parts", MenuAction::PartsCentre),
    ("macro.import", MenuAction::ImportMacro),
    ("debug.stress_macros", MenuAction::StressMacros),
    ("file.import_dw", MenuAction::ImportDw),
    ("file.import_dw_folder", MenuAction::ImportDwFolder),
    ("file.export_dw", MenuAction::ExportDw),
    ("circuit.unit_delay", MenuAction::EvalMode(EvalMode::UnitDelay)),
    ("circuit.sequential", MenuAction::EvalMode(EvalMode::Sequential)),
];

pub struct NativeMenu {
    #[cfg(target_os = "macos")]
    _menu: muda::Menu,
    /// View → symbol style check items (ANSI, IEC).
    #[cfg(target_os = "macos")]
    style_items: (muda::CheckMenuItem, muda::CheckMenuItem),
    /// View → Component Labels.
    #[cfg(target_os = "macos")]
    labels_item: muda::CheckMenuItem,
    /// View → Allow External Control.
    #[cfg(target_os = "macos")]
    external_item: muda::CheckMenuItem,
    /// Circuit → simulation mode check items (unit delay, sequential).
    #[cfg(target_os = "macos")]
    eval_items: (muda::CheckMenuItem, muda::CheckMenuItem),
    rx: Receiver<MenuAction>,
}

impl NativeMenu {
    /// Installs the menu bar. Returns `None` (and logs) if that fails or the
    /// platform is not macOS.
    pub fn install(ctx: &egui::Context) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            match build(ctx) {
                Ok(m) => Some(m),
                Err(e) => {
                    tracing::warn!("native menu unavailable: {e}");
                    None
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = ctx;
            None
        }
    }

    pub fn poll(&self) -> impl Iterator<Item = MenuAction> + '_ {
        self.rx.try_iter()
    }

    /// Shows which symbol style is active (radio-like check marks).
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_self))]
    pub fn sync_style(&self, style: SymbolStyle) {
        #[cfg(target_os = "macos")]
        {
            self.style_items.0.set_checked(style == SymbolStyle::Ansi);
            self.style_items.1.set_checked(style == SymbolStyle::Iec);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = style;
    }

    /// Shows whether component labels are drawn.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_self))]
    pub fn sync_labels(&self, shown: bool) {
        #[cfg(target_os = "macos")]
        self.labels_item.set_checked(shown);
        #[cfg(not(target_os = "macos"))]
        let _ = shown;
    }

    /// Shows whether other programs may use `bwerk`.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_self))]
    pub fn sync_external(&self, on: bool) {
        #[cfg(target_os = "macos")]
        self.external_item.set_checked(on);
        #[cfg(not(target_os = "macos"))]
        let _ = on;
    }

    /// Shows which simulation mode is active.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_self))]
    pub fn sync_eval_mode(&self, mode: EvalMode) {
        #[cfg(target_os = "macos")]
        {
            self.eval_items.0.set_checked(mode == EvalMode::UnitDelay);
            self.eval_items.1.set_checked(mode == EvalMode::Sequential);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = mode;
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_lines, reason = "one menu after the other")]
fn build(ctx: &egui::Context) -> Result<NativeMenu, muda::Error> {
    use muda::accelerator::Accelerator;
    use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

    let accel = |s: &str| s.parse::<Accelerator>().ok();
    let item = |id: &str, text: &str, acc: Option<&str>| MenuItem::with_id(id, text, true, acc.and_then(accel));

    let app_menu = Submenu::with_items(
        "bitwerk",
        true,
        &[
            &PredefinedMenuItem::about(Some("About bitwerk"), None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::separator(),
            &item("app.quit", "Quit bitwerk", Some("CmdOrCtrl+Q")),
        ],
    )?;
    let file = Submenu::with_items(
        "File",
        true,
        &[
            &item("file.new", "New", Some("CmdOrCtrl+N")),
            &item("file.open", "Open…", Some("CmdOrCtrl+O")),
            &PredefinedMenuItem::separator(),
            &item("file.save", "Save", Some("CmdOrCtrl+S")),
            &item("file.save_as", "Save As…", Some("CmdOrCtrl+Shift+S")),
            &PredefinedMenuItem::separator(),
            &item("file.import_dw", "Import Digital Works…", Some("CmdOrCtrl+I")),
            &item("file.import_dw_folder", "Import Digital Works Folder to Library…", None),
            &item("file.export_dw", "Export as Digital Works 3.0.5 (.dwm)…", None),
        ],
    )?;
    let edit = Submenu::with_items(
        "Edit",
        true,
        &[
            &item("edit.undo", "Undo", Some("CmdOrCtrl+Z")),
            &item("edit.redo", "Redo", Some("CmdOrCtrl+Shift+Z")),
            &PredefinedMenuItem::separator(),
            &item("edit.history", "Show / Hide History", Some("CmdOrCtrl+H")),
        ],
    )?;
    let unit = CheckMenuItem::with_id("circuit.unit_delay", "Unit Delay Simulation", true, true, None);
    let seq = CheckMenuItem::with_id(
        "circuit.sequential",
        "Sequential Simulation (Digital Works Compatible)",
        true,
        false,
        None,
    );
    let circuit = Submenu::with_items(
        "Circuit",
        true,
        &[
            &item("circuit.run", "Run", Some("F9")),
            &item("circuit.stop", "Stop", Some("F10")),
            &item("circuit.pause", "Pause / Resume", Some("F11")),
            &item("circuit.step", "Step", Some("F12")),
            &PredefinedMenuItem::separator(),
            &unit,
            &seq,
        ],
    )?;
    let macros = Submenu::with_items(
        "Macro",
        true,
        &[
            &item("macro.create", "Create Macro from Selection…", Some("CmdOrCtrl+Shift+M")),
            &item("macro.new", "New Macro", None),
            &item("macro.edit", "Edit Macro", Some("CmdOrCtrl+E")),
            &item("macro.up", "Up One Level", Some("CmdOrCtrl+Up")),
            &PredefinedMenuItem::separator(),
            &item("macro.parts", "Parts Centre", Some("CmdOrCtrl+Shift+P")),
            &item("macro.import", "Import .bwmacro…", None),
        ],
    )?;
    let ansi = CheckMenuItem::with_id("view.ansi", "ANSI Symbols (distinctive shapes)", true, true, None);
    let iec = CheckMenuItem::with_id("view.iec", "IEC Symbols (rectangular)", true, false, None);
    let labels = CheckMenuItem::with_id("view.labels", "Component Labels", true, true, None);
    let chat = item("view.chat", "Show / Hide AI Chat", Some("CmdOrCtrl+L"));
    let external = CheckMenuItem::with_id("view.external", "Allow External Control (bwerk)", true, false, None);
    let separator = PredefinedMenuItem::separator;
    let view =
        Submenu::with_items("View", true, &[&ansi, &iec, &separator(), &labels, &separator(), &chat, &external])?;
    let debug = Submenu::with_items(
        "Debug",
        true,
        &[
            &item("debug.stress", "Spawn Stress Test (100k components)", Some("CmdOrCtrl+Shift+T")),
            &item("debug.stress_macros", "Spawn Macro Stress Test (2 500 nested cells)", None),
            &CheckMenuItem::with_id("debug.repaint", "Continuous Repaint", true, false, None),
        ],
    )?;
    let menu = Menu::with_items(&[&app_menu, &file, &edit, &view, &circuit, &macros, &debug])?;
    menu.init_for_nsapp();

    let (tx, rx) = crossbeam_channel::unbounded();
    let ctx = ctx.clone();
    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        if let Some((_, action)) = ITEMS.iter().find(|(id, _)| ev.id.0 == *id) {
            let _ = tx.send(*action);
            ctx.request_repaint();
        }
    }));
    Ok(NativeMenu {
        _menu: menu,
        style_items: (ansi, iec),
        labels_item: labels,
        external_item: external,
        eval_items: (unit, seq),
        rx,
    })
}
