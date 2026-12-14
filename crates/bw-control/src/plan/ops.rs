//! One operation at a time.

use std::collections::BTreeSet;

use bw_core::{Color, ComponentId, ComponentKind, Edit, GridPos, Note, Rotation, memenc};
use bw_proto::{ErrorInfo, Op, Param};

use super::Planner;
use crate::error::{bad_label, invalid, shown, too_large, unsupported};
use crate::kinds;
use crate::space::body;

/// More words than this replace the whole contents in one edit.
const SINGLE_WORDS: usize = 16;

fn rotation(degrees: u16) -> Result<Rotation, ErrorInfo> {
    Ok(match degrees {
        0 => Rotation::R0,
        90 => Rotation::R90,
        180 => Rotation::R180,
        270 => Rotation::R270,
        _ => return Err(invalid(format!("a rotation of {degrees} is not possible")).with_hint("use 0, 90, 180 or 270")),
    })
}

pub(crate) const fn degrees(r: Rotation) -> u16 {
    match r {
        Rotation::R0 => 0,
        Rotation::R90 => 90,
        Rotation::R180 => 180,
        Rotation::R270 => 270,
    }
}

/// Kinds that are drawn in a colour of choice.
const fn has_color(kind: &ComponentKind) -> bool {
    matches!(
        kind,
        ComponentKind::Led
            | ComponentKind::Clock { .. }
            | ComponentKind::SeqGen { .. }
            | ComponentKind::SevenSeg { .. }
            | ComponentKind::Numeric { .. }
            | ComponentKind::Text { .. }
    )
}

impl Planner<'_> {
    pub(super) fn run(&mut self, op: &Op) -> Result<(), ErrorInfo> {
        match op {
            Op::Add { kind, label, at, rot, params } => self.add(kind, label, *at, *rot, params),
            Op::Connect { from, to, via } => self.connect(from, to, via),
            Op::Disconnect { pin } => self.disconnect(pin),
            Op::Delete { targets } => self.delete(targets),
            Op::Move { target, to } => self.relocate(target, *to),
            Op::Rotate { target, rot } => self.rotate(target, *rot),
            Op::Set { target, params } => self.set(target, params),
            Op::Label { target, label } => self.label(target, label),
            Op::Color { target, color } => self.color(target, color),
            Op::Note { label, text, at } => self.text(label, text, *at),
            Op::Mem { target, addr, words } => self.mem(target, *addr, words),
        }
    }

    /// The component a name means, with its kind.
    fn target(&self, name: &str) -> Result<(ComponentId, ComponentKind), ErrorInfo> {
        let id = self.names().component(name)?;
        match self.work.component(id) {
            Some(c) => Ok((id, c.kind)),
            None => Err(crate::error::not_found(format!("there is no component `{}`", shown(name)))),
        }
    }

    pub(super) fn point(&self, [x, y]: [i32; 2]) -> Result<GridPos, ErrorInfo> {
        let max = self.limits.coordinate;
        if (-max..=max).contains(&x) && (-max..=max).contains(&y) {
            return Ok(GridPos::new(x, y));
        }
        Err(invalid(format!("position {x},{y} is too far away"))
            .with_hint(format!("use -{max} to {max}, in grid units")))
    }

    fn free_label(&self, label: &str) -> Result<(), ErrorInfo> {
        if !bw_core::is_valid_label(label) {
            return Err(bad_label(label));
        }
        match self.work.find_label(label) {
            None => Ok(()),
            Some(owner) => {
                let e = bw_core::CircuitError::DuplicateLabel { label: label.into(), owner };
                Err(crate::explain(&self.names(), &e))
            }
        }
    }

    /// Adds a component and gives it its label.
    fn place(
        &mut self,
        kind: ComponentKind,
        label: &str,
        pos: GridPos,
        rotation: Rotation,
    ) -> Result<ComponentId, ErrorInfo> {
        self.free_label(label)?;
        if self.work.component_count() >= self.limits.components {
            return Err(too_large(format!("a circuit has at most {} components", self.limits.components)));
        }
        let applied = self.apply(Edit::AddComponent { kind, pos, rotation })?;
        let Some(id) = applied.component() else { return Err(invalid("the component was not added")) };
        self.apply(Edit::SetLabel(id, Some(label.into())))?;
        self.placed.insert(id);
        self.tally.added += 1;
        Ok(id)
    }

    fn add(&mut self, word: &str, label: &str, at: [i32; 2], rot: u16, params: &[Param]) -> Result<(), ErrorInfo> {
        let pos = self.point(at)?;
        let rotation = rotation(rot)?;
        // Before a library part changes the list of macros.
        self.free_label(label)?;
        let kind = if let Some(kind) = kinds::default_kind(word) {
            if matches!(kind, ComponentKind::Tag { .. }) {
                return Err(unsupported(format!(
                    "{word} exists only inside macro definitions, which cannot be changed yet"
                ))
                .with_hint("use a switch for an input and a led for an output"));
            }
            kinds::with_settings(kind, params)?
        } else if matches!(word, "note" | "text") {
            return Err(invalid("a note is not placed with `add`").with_hint(format!(
                "note {} \"text\" at {},{}",
                shown(label),
                at[0],
                at[1]
            )));
        } else {
            let kind = self.macro_kind(word)?;
            if let Some(p) = params.first() {
                return Err(invalid(format!("{word} is a macro and has no setting `{}`", shown(&p.key))));
            }
            kind
        };
        if matches!(kind, ComponentKind::Memory { .. }) {
            self.count_memory()?;
        }
        self.place(kind, label, pos, rotation).map(|_| ())
    }

    /// A macro of the project, or of the library (added to the project).
    fn macro_kind(&mut self, word: &str) -> Result<ComponentKind, ErrorInfo> {
        let table = self.work.macros();
        if let Some(e) = kinds::find_macro(table, word).and_then(|id| table.get(id)) {
            return Ok(ComponentKind::Macro(e.shape));
        }
        let Some(part) = kinds::find_part(self.parts, word) else {
            return Err(kinds::unknown_kind(word, &self.work, self.parts));
        };
        let (defs, id) = table.import_plan(part.table, part.root).map_err(|e| crate::explain(&self.names(), &e))?;
        let new = !defs.is_empty();
        for (id, def) in defs {
            self.apply(Edit::DefineMacro { id, def })?;
        }
        let Some(e) = self.work.macros().get(id) else {
            return Err(invalid(format!("the library part {} could not be added", part.key)));
        };
        let (shape, name) = (e.shape, kinds::shown_text(&e.def.name));
        if new {
            self.note(format!("the library part {name} was added to the project's macros"));
        }
        Ok(ComponentKind::Macro(shape))
    }

    fn text(&mut self, label: &str, text: &str, at: [i32; 2]) -> Result<(), ErrorInfo> {
        let pos = self.point(at)?;
        let note = Note::new(text);
        let id = self.place(note.kind(), label, pos, Rotation::R0)?;
        self.apply(Edit::SetNote { id, note }).map(|_| ())
    }

    fn relocate(&mut self, target: &str, to: [i32; 2]) -> Result<(), ErrorInfo> {
        let (id, _) = self.target(target)?;
        let pos = self.point(to)?;
        if self.work.component(id).is_some_and(|c| c.pos == pos) {
            self.note(format!("{} already is at {},{}", self.names().of(id), pos.x, pos.y));
            return Ok(());
        }
        self.apply(Edit::MoveComponent(id, pos))?;
        self.placed.insert(id);
        self.tally.moved.insert(id);
        Ok(())
    }

    fn rotate(&mut self, target: &str, rot: u16) -> Result<(), ErrorInfo> {
        let (id, _) = self.target(target)?;
        let rotation = rotation(rot)?;
        if self.work.component(id).is_some_and(|c| c.rotation == rotation) {
            self.note(format!("{} already has rotation {rot}", self.names().of(id)));
            return Ok(());
        }
        self.apply(Edit::SetRotation(id, rotation))?;
        self.placed.insert(id);
        self.tally.moved.insert(id);
        Ok(())
    }

    fn label(&mut self, target: &str, label: &str) -> Result<(), ErrorInfo> {
        let (id, _) = self.target(target)?;
        if self.work.label(id) == Some(label) {
            self.note(format!("{label} already has this label"));
            return Ok(());
        }
        self.free_label(label)?;
        self.apply(Edit::SetLabel(id, Some(label.into())))?;
        self.tally.changed.insert(id);
        Ok(())
    }

    fn color(&mut self, target: &str, color: &str) -> Result<(), ErrorInfo> {
        let (id, kind) = self.target(target)?;
        let new = if color.eq_ignore_ascii_case("default") {
            None
        } else {
            let found = Color::ALL.into_iter().find(|c| c.name().eq_ignore_ascii_case(color));
            Some(found.ok_or_else(|| {
                let all = Color::ALL.map(|c| c.name().to_ascii_lowercase()).join(", ");
                invalid(format!("there is no color `{}`", shown(color))).with_hint(format!("colors: {all}, default"))
            })?)
        };
        if !has_color(&kind) {
            return Err(invalid(format!("{} is a {} and has no color", self.names().of(id), self.names().word(&kind)))
                .with_hint("led, clock, seq, sevenseg, numeric and notes have a color"));
        }
        self.apply(Edit::SetColor(id, new))?;
        self.tally.changed.insert(id);
        Ok(())
    }

    fn mem(&mut self, target: &str, addr: u32, words: &[u16]) -> Result<(), ErrorInfo> {
        let (id, kind) = self.target(target)?;
        let name = self.names().of(id);
        let (ComponentKind::Memory { data_bits, .. }, Some(image)) = (kind, self.work.memory(id)) else {
            return Err(invalid(format!("{name} is a {}, not a memory", self.names().word(&kind)))
                .with_hint("only ram and rom components have contents"));
        };
        let size = kind.memory_words();
        let start = usize::try_from(addr).unwrap_or(usize::MAX);
        let Some(end) = start.checked_add(words.len()).filter(|&end| end <= size) else {
            return Err(invalid(format!("{} from 0x{addr:X} do not fit in {name}", crate::count(words.len(), "word")))
                .with_hint(format!("its last address is 0x{:X}", size.saturating_sub(1))));
        };
        let mask = memenc::width_mask(data_bits);
        if let Some(w) = words.iter().find(|&&w| w & !mask != 0) {
            return Err(invalid(format!("the value {w:X} does not fit in {data_bits} bits"))
                .with_hint(format!("{name} takes values up to {mask:X} (hexadecimal)")));
        }
        if words.len() <= SINGLE_WORDS {
            for (addr, &value) in (addr..).zip(words) {
                self.apply(Edit::SetMemoryWord { id, addr, value })?;
            }
        } else {
            let mut all = image.to_vec();
            if let Some(part) = all.get_mut(start..end) {
                part.copy_from_slice(words);
            }
            self.apply(Edit::SetMemory { id, words: all.into() })?;
        }
        self.tally.changed.insert(id);
        Ok(())
    }

    fn delete(&mut self, targets: &[String]) -> Result<(), ErrorInfo> {
        let mut ids = BTreeSet::new();
        for t in targets {
            ids.insert(self.target(t)?.0);
        }
        let pins: Vec<_> = ids
            .iter()
            .filter_map(|&id| self.work.component(id))
            .flat_map(|c| (0..c.kind.pin_count()).map(move |pin| bw_core::PinRef { component: c.id, pin }))
            .collect();
        let rest = self.nets_to_keep(&pins);
        for &id in &ids {
            if matches!(self.work.component(id).map(|c| c.kind), Some(ComponentKind::Memory { .. })) {
                self.memories = self.memories.map(|n| n.saturating_sub(1));
            }
            self.apply(Edit::RemoveComponent(id))?;
            self.placed.remove(&id);
            self.tally.moved.remove(&id);
            self.tally.changed.remove(&id);
            self.tally.removed += 1;
        }
        for pins in rest {
            self.join(&pins)?;
        }
        Ok(())
    }

    fn set(&mut self, target: &str, params: &[Param]) -> Result<(), ErrorInfo> {
        let (id, old) = self.target(target)?;
        let name = self.names().of(id);
        if params.is_empty() {
            return Err(invalid(format!("no setting given for {name}")));
        }
        match old {
            ComponentKind::Text { .. } => return self.set_note(id, params),
            ComponentKind::Macro(_) => {
                return Err(unsupported(format!(
                    "{name} is a macro; it has no settings and its definition cannot be changed yet"
                ))
                .with_hint("build what you need beside it with ordinary components"));
            }
            _ => {}
        }
        // `type=nor` turns a component into another kind.
        let (types, rest): (Vec<Param>, Vec<Param>) =
            params.iter().cloned().partition(|p| p.key.eq_ignore_ascii_case("type"));
        let base = match types.last() {
            None => old,
            Some(p) => self.other_type(&old, &p.value)?,
        };
        let new = kinds::with_settings(base, &rest)?;
        if new == old {
            self.note(format!("{name} already has these settings"));
            return Ok(());
        }
        if matches!(new, ComponentKind::Memory { .. }) && !matches!(old, ComponentKind::Memory { .. }) {
            self.count_memory()?;
        }
        let before = self.work.component(id).map(body);
        self.change_kind(id, &old, new)?;
        if self.work.component(id).map(body) != before {
            self.placed.insert(id);
        }
        self.tally.changed.insert(id);
        Ok(())
    }

    /// Another built-in kind that keeps the settings both have.
    fn other_type(&self, old: &ComponentKind, word: &str) -> Result<ComponentKind, ErrorInfo> {
        let Some(mut new) = kinds::default_kind(word).filter(|k| !matches!(k, ComponentKind::Tag { .. })) else {
            let e = kinds::unknown_kind(word, &self.work, &[]);
            return Err(
                e.with_hint("type= takes a built-in type; to use a macro, delete the component and add the macro")
            );
        };
        for (key, value) in kinds::settings(old) {
            if let Ok(kind) = kinds::with_settings(new, &[Param { key: key.into(), value }]) {
                new = kind;
            }
        }
        Ok(new)
    }

    fn set_note(&mut self, id: ComponentId, params: &[Param]) -> Result<(), ErrorInfo> {
        let mut note = self.work.note(id).cloned().unwrap_or_default();
        for p in params {
            let flag = match p.value.as_str() {
                "1" | "true" | "on" => Some(true),
                "0" | "false" | "off" => Some(false),
                _ => None,
            };
            let ok = match (p.key.as_str(), flag) {
                ("text", _) => {
                    note.text.clone_from(&p.value);
                    true
                }
                ("height", _) => {
                    let range = bw_core::note::MIN_NOTE_HEIGHT..=bw_core::note::MAX_NOTE_HEIGHT;
                    p.value.parse().ok().filter(|h| range.contains(h)).map(|h| note.height = h).is_some()
                }
                ("bold", Some(v)) => {
                    note.bold = v;
                    true
                }
                ("italic", Some(v)) => {
                    note.italic = v;
                    true
                }
                ("overbar", Some(v)) => {
                    note.overbar = v;
                    true
                }
                _ => false,
            };
            if !ok {
                return Err(invalid(format!("a note cannot have {}={}", shown(&p.key), shown(&p.value)))
                    .with_hint("settings: text, height=4..120, bold=0|1, italic=0|1, overbar=0|1"));
            }
        }
        self.apply(Edit::SetNote { id, note })?;
        self.placed.insert(id);
        self.tally.changed.insert(id);
        Ok(())
    }
}
