//! Hierarchy navigation and edit routing.
//!
//! The canvas shows either the root circuit or, after opening a macro
//! instance (double-click / "Edit Macro"), the body of its definition, in
//! place. Opening goes one level down per step; the breadcrumb bar shows
//! `root › Counter#3 › …` with "Up one level".
//!
//! * Edits made inside apply to the **definition**: the edit is applied to a
//!   working copy of the body (patching the body's scene, so it is visible
//!   in the same frame), then the whole definition is stored with
//!   [`Edit::DefineMacro`] on the root, which updates every instance (and the
//!   simulator, which recompiles off the UI thread). If the definition is
//!   refused (a cycle, a size limit) the body edit is dropped.
//! * The root's render scene is kept (and patched by every root-level
//!   change, e.g. instances that changed shape) while inside, so going back
//!   up is instant.
//! * The simulator is told which instance path is shown
//!   ([`bw_sim::Command::SetView`]), so while running the inside view shows
//!   the live nets of *that* instance.
//! * Component numbers inside a definition are not reused within a session
//!   either: undo and library updates bring back bodies with an older
//!   counter, so the highest one seen per definition is remembered and every
//!   working copy starts from it (`open_body`). Storing the definition
//!   carries the counter to the simulator.

use std::sync::Arc;

use bw_core::{Applied, Circuit, CircuitError, ComponentId, ComponentKind, Edit, MacroId, SwitchMode};
use bw_render::{Camera, Scene};
use bw_sim::Command;

use crate::app::BitwerkApp;
use crate::journal::{Origin, Phrase};

/// One level below the root.
pub struct Level {
    pub def: MacroId,
    /// The instance opened (in the level above); `None` when a definition
    /// is edited on its own (no live state).
    pub inst: Option<ComponentId>,
    /// Working copy of the definition's body.
    pub body: Arc<Circuit>,
    /// Scene and camera of the level above, restored when going up.
    pub parent_scene: Box<Scene>,
    pub parent_camera: Camera,
}

impl BitwerkApp {
    /// The circuit on the canvas: the root, or the body being edited.
    #[must_use]
    pub fn shown(&self) -> &Circuit {
        self.levels.last().map_or(&*self.circuit, |l| &*l.body)
    }

    /// Instance path of the shown level (`Some([])` at the root), or `None`
    /// when a definition is open without an instance.
    #[must_use]
    pub fn view_path(&self) -> Option<Vec<ComponentId>> {
        self.levels.iter().map(|l| l.inst).collect()
    }

    /// Definition being edited, if inside one.
    #[must_use]
    pub fn current_def(&self) -> Option<MacroId> {
        self.levels.last().map(|l| l.def)
    }

    /// Breadcrumb labels: `root`, then `Name#id` per level.
    #[must_use]
    pub fn breadcrumbs(&self) -> Vec<String> {
        let mut v = vec!["root".to_string()];
        for l in &self.levels {
            let name = self.circuit.macros().def(l.def).map_or("?", |d| d.name.as_str()).to_string();
            v.push(match l.inst {
                Some(i) => format!("{name}#{}", i.0),
                None => format!("{name} (definition)"),
            });
        }
        v
    }

    pub(crate) fn send_view(&self) {
        // A path that cannot exist makes the simulator report "no view".
        let path = self.view_path().unwrap_or_else(|| vec![ComponentId(u32::MAX)]);
        self.sim.send(Command::SetView(path));
    }

    /// A working copy of a definition's body, numbering new components after
    /// every one the definition had in this session.
    fn open_body(&self, def: MacroId) -> Option<Arc<Circuit>> {
        let mut body = self.circuit.macros().def(def)?.body.clone();
        if let Some(&next) = self.body_ids.get(&def) {
            body.reserve_ids(next);
        }
        Some(Arc::new(body))
    }

    /// Remembers how far every definition has numbered its components. Call
    /// before definitions are replaced by other versions of themselves.
    pub(crate) fn remember_body_ids(&mut self) {
        for (id, e) in self.circuit.macros().iter() {
            let seen = self.body_ids.entry(id).or_insert(ComponentId(0));
            *seen = (*seen).max(e.def.body.next_id());
        }
    }

    fn push_level(&mut self, def: MacroId, inst: Option<ComponentId>) {
        let Some(body) = self.open_body(def) else { return };
        let scene = Box::new(Scene::build(&body, self.revision));
        let parent_scene = std::mem::replace(&mut self.scene, scene);
        let parent_camera = self.camera;
        self.levels.push(Level { def, inst, body, parent_scene, parent_camera });
        self.clear_selection();
        self.wire_draft = None;
        self.drag = None;
        self.hover_net = None;
        self.fit_pending = true;
        self.send_view();
        let n = self.circuit.total_instances(def);
        self.status = format!(
            "Editing macro '{}': changes apply to the definition ({n} instance{} in this design)",
            self.circuit.macros().def(def).map_or("?", |d| d.name.as_str()),
            if n == 1 { "" } else { "s" }
        );
    }

    /// Opens a macro instance of the shown circuit.
    pub fn enter_instance(&mut self, id: ComponentId) {
        if let Some(ComponentKind::Macro(s)) = self.shown().component(id).map(|c| c.kind) {
            self.push_level(s.def, Some(id));
        }
    }

    /// Opens a definition on its own (no instance, no live state).
    pub fn enter_def(&mut self, def: MacroId) {
        self.push_level(def, None);
    }

    /// Goes up until `depth` levels remain (0 = root).
    pub fn go_to_depth(&mut self, depth: usize) {
        while self.levels.len() > depth {
            let Some(l) = self.levels.pop() else { break };
            let mut scene = l.parent_scene;
            // A parent body may have changed while we were inside (its
            // instances of the edited macro were re-shaped): refresh it.
            if let Some(top) = self.levels.len().checked_sub(1)
                && self.refresh_body(top)
            {
                scene = Box::new(Scene::build(&self.levels[top].body, self.revision));
            }
            let old = std::mem::replace(&mut self.scene, scene);
            self.scene_worker.retire(old);
            self.camera = l.parent_camera;
        }
        self.clear_selection();
        self.wire_draft = None;
        self.drag = None;
        self.hover_net = None;
        self.send_view();
        self.status = if self.levels.is_empty() { "Root circuit".into() } else { "Up one level".into() };
    }

    pub fn go_up(&mut self) {
        if !self.levels.is_empty() {
            self.go_to_depth(self.levels.len() - 1);
        }
    }

    /// Goes up from levels whose definition no longer exists. Returns
    /// whether it did.
    pub(crate) fn leave_missing_levels(&mut self) -> bool {
        let Some(i) = self.levels.iter().position(|l| self.circuit.macros().def(l.def).is_none()) else { return false };
        self.go_to_depth(i);
        true
    }

    /// Leaves every level (the root circuit is being replaced).
    pub(crate) fn drop_levels(&mut self) {
        while let Some(l) = self.levels.pop() {
            let old = std::mem::replace(&mut self.scene, l.parent_scene);
            self.scene_worker.retire(old);
            self.camera = l.parent_camera;
        }
        self.send_view();
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.selected_segment = None;
        self.multi.clear();
    }

    /// The root circuit's render scene (stashed while inside a macro).
    pub(crate) fn root_scene_mut(&mut self) -> &mut Box<Scene> {
        match self.levels.first_mut() {
            Some(l) => &mut l.parent_scene,
            None => &mut self.scene,
        }
    }

    /// Small circuits: shows a replaced root circuit in this very frame
    /// instead of waiting for the scene worker.
    pub(crate) fn build_small_scene(&mut self) {
        if self.circuit.component_count() + self.circuit.segment_count() <= 4000 {
            let scene = Box::new(Scene::build(&self.circuit, self.revision));
            let old = std::mem::replace(self.root_scene_mut(), scene);
            self.scene_worker.retire(old);
        }
    }

    /// Applies an edit to the **root** circuit (definitions, or ordinary
    /// edits at the root): UI copy, simulator copy and the root scene.
    ///
    /// # Errors
    /// The model rejected the edit; nothing changed.
    pub fn apply_root_edit(&mut self, edit: Edit) -> Result<Applied, CircuitError> {
        let phrase = Phrase::of(&edit, &self.circuit, "");
        let applied = self.root_edit(&edit)?;
        self.root_edits_done();
        self.history.note_edit(&edit);
        self.journal.record_edit(&Origin::User, phrase.applied(&edit, &applied, &self.circuit));
        let revision = self.revision;
        self.sim.send(Command::Edit { edit, revision });
        Ok(applied)
    }

    /// The part of a root edit every path shares: the UI's circuit, the root
    /// scene and the unsaved state. The caller tells the simulator, the
    /// history and the change log, and ends with [`Self::root_edits_done`].
    pub(crate) fn root_edit(&mut self, edit: &Edit) -> Result<Applied, CircuitError> {
        self.history.absorb_switches(&self.circuit);
        let applied = self.circuit_mut().apply(edit)?;
        self.revision += 1;
        let revision = self.revision;
        if !self.full_build_pending {
            let circuit = Arc::clone(&self.circuit);
            self.root_scene_mut().apply(&circuit, &applied, revision);
        }
        if !self.levels.is_empty() {
            self.scene.set_revision(revision);
        }
        self.mark_dirty();
        Ok(applied)
    }

    /// After one or more [`Self::root_edit`]: has the scene built again if a
    /// build is under way (it would be out of date) or too many slots are
    /// free. Once for all of them: while the worker holds the circuit, every
    /// edit has to copy it.
    pub(crate) fn root_edits_done(&mut self) {
        let compact = self.levels.is_empty() && self.scene.free_ratio() > 0.5 && self.scene.slot_count() > 50_000;
        if self.full_build_pending || compact {
            self.scene_worker.request(Arc::clone(&self.circuit), self.revision);
            self.full_build_pending = true;
        }
    }

    /// Toggles a switch of the root circuit. The geometry does not change:
    /// the simulator updates its copy and the level arrives with the next
    /// snapshot. Not a history step, but a change of the document.
    pub(crate) fn toggle_root_switch(
        &mut self,
        id: ComponentId,
        on: bool,
        mode: SwitchMode,
    ) -> Result<(), CircuitError> {
        self.toggle_root_switch_as(id, on, mode, &Origin::User)
    }

    /// [`Self::toggle_root_switch`] on behalf of `origin`.
    pub(crate) fn toggle_root_switch_as(
        &mut self,
        id: ComponentId,
        on: bool,
        mode: SwitchMode,
        origin: &Origin,
    ) -> Result<(), CircuitError> {
        self.circuit_mut().set_kind(id, ComponentKind::Switch { on, mode })?;
        self.history.note_switch();
        self.sim.send(Command::SetSwitch(id, on));
        let name = crate::journal::component_name(&self.circuit, id);
        self.journal.record_switch(origin, &name, on);
        self.mark_dirty();
        Ok(())
    }

    /// Applies an edit to the body of the definition being edited and
    /// stores the definition (all instances follow).
    pub(crate) fn apply_body_edit(&mut self, edit: &Edit) -> Result<Applied, CircuitError> {
        let Some(level) = self.levels.last() else { return Err(CircuitError::NotRoot) };
        let def_id = level.def;
        let mut body = (*level.body).clone();
        let mut def = (**self.circuit.macros().def(def_id).ok_or(CircuitError::NoSuchMacro(def_id))?).clone();
        let phrase = Phrase::of(edit, &body, &format!(" in macro '{}'", def.name));
        let applied = body.apply(edit)?;
        let phrase = phrase.applied(edit, &applied, &body);
        def.body = body.clone();
        def.sync_pins();
        let define = Edit::DefineMacro { id: def_id, def: Arc::new(def) };
        self.root_edit(&define)?;
        self.root_edits_done();
        // The step should say what was done inside, not "Edit macro".
        self.history.note_edit(edit);
        self.journal.record_edit(&Origin::User, phrase);
        let revision = self.revision;
        self.sim.send(Command::Edit { edit: define, revision });
        if let Some(level) = self.levels.last_mut() {
            level.body = Arc::new(body);
            self.scene.apply(&level.body, &applied, revision);
        }
        Ok(applied)
    }

    /// Stores a changed definition (properties editor, library update).
    ///
    /// # Errors
    /// Refused definition.
    pub fn redefine(&mut self, id: MacroId, def: bw_core::MacroDef) -> Result<Applied, CircuitError> {
        self.remember_body_ids();
        let a = self.apply_root_edit(Edit::DefineMacro { id, def: Arc::new(def) })?;
        // An open level showing this definition follows.
        self.refresh_levels();
        Ok(a)
    }

    /// Gives level `i` a new working copy if its definition has another
    /// body now. Returns whether it did.
    fn refresh_body(&mut self, i: usize) -> bool {
        let stale = self
            .levels
            .get(i)
            .is_some_and(|l| self.circuit.macros().def(l.def).is_some_and(|d| !d.body.content_eq(&l.body)));
        if stale && let Some(body) = self.open_body(self.levels[i].def) {
            self.levels[i].body = body;
            return true;
        }
        false
    }

    /// Brings the open levels up to date after definitions changed under
    /// them. Returns whether the circuit on the canvas is another one now.
    pub(crate) fn refresh_levels(&mut self) -> bool {
        let Some(top) = self.levels.len().checked_sub(1) else { return false };
        let mut shown = false;
        for i in 0..=top {
            shown = self.refresh_body(i);
        }
        if shown {
            let scene = Box::new(Scene::build(&self.levels[top].body, self.revision));
            let old = std::mem::replace(&mut self.scene, scene);
            self.scene_worker.retire(old);
        }
        shown
    }
}
