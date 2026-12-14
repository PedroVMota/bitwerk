//! Reading a circuit: facts, a listing in the words of a batch, and single
//! components.

use std::collections::{BTreeMap, HashSet};

use bw_core::{Circuit, Component, ComponentId, ComponentKind, EvalMode, GridPos, MacroId, PinDir, PinRef};
use bw_proto::{ErrorInfo, MAX_REPLY_TEXT, Op, ShowArgs};
use serde::Serialize;

use crate::kinds::{self, finish, shown_text};
use crate::names::Names;
use crate::probe::{Level, Probe};
use crate::space::{Area, body};
use crate::{Answer, count, listed};

/// `near` shows what is within this many grid units…
const NEAR: i32 = 20;
/// … and what is directly connected, through nets of up to this many pins.
const NEAR_NET: usize = 32;
/// Connections of one pin that `describe` lists.
const MAX_LINKS: usize = 16;

/// `[x, y, width, height]`, as in [`ShowArgs::area`].
pub(crate) fn rect(a: &Area) -> [i64; 4] {
    let (w, h) = a.size();
    [a.lo.x.into(), a.lo.y.into(), w, h]
}

pub(crate) fn joined(a: Option<Area>, b: Area) -> Area {
    a.map_or(b, |a| Area {
        lo: GridPos::new(a.lo.x.min(b.lo.x), a.lo.y.min(b.lo.y)),
        hi: GridPos::new(a.hi.x.max(b.hi.x), a.hi.y.max(b.hi.y)),
    })
}

// ---- status -----------------------------------------------------------------

/// What there is in a circuit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Facts {
    pub components: usize,
    /// Number of components by type.
    pub types: BTreeMap<String, usize>,
    pub labelled: usize,
    /// Nets with two or more pins.
    pub nets: usize,
    /// `[x, y, width, height]` around all components.
    pub bounds: Option<[i64; 4]>,
    /// Macro definitions and their instances in the main circuit.
    pub macros: Vec<(String, usize)>,
    /// Number of components that keep a state or change by themselves
    /// (flip-flops, memories, clocks), without those inside macros.
    pub clocked: usize,
    pub simulation: &'static str,
}

/// The facts of a circuit, for `bwerk status`; the app adds the project,
/// the revision and the simulation. Cost: one pass over components and
/// wires.
#[must_use]
pub fn status(circuit: &Circuit) -> Answer<Facts> {
    let names = Names::new(circuit);
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    let (mut bounds, mut clocked) = (None, 0);
    for c in circuit.components() {
        // Without a new string for every component.
        if let ComponentKind::Macro(_) = c.kind {
            *types.entry(names.word(&c.kind)).or_default() += 1;
        } else if let Some(n) = types.get_mut(kinds::word(&c.kind)) {
            *n += 1;
        } else {
            types.insert(kinds::word(&c.kind).into(), 1);
        }
        bounds = Some(joined(bounds, body(c)));
        clocked += usize::from(matches!(
            c.kind,
            ComponentKind::FlipFlop { .. }
                | ComponentKind::Memory { .. }
                | ComponentKind::Clock { .. }
                | ComponentKind::SeqGen { .. }
        ));
    }
    let all = circuit.nets();
    let nets = (0..all.len()).filter(|&i| all.net(i).len() > 1).count();
    let macros = circuit
        .macros()
        .iter()
        .map(|(id, e)| (names.word(&ComponentKind::Macro(e.shape)), circuit.instances_of(id).len()))
        .collect();
    let data = Facts {
        components: circuit.component_count(),
        types,
        labelled: circuit.labels().len(),
        nets,
        bounds: bounds.as_ref().map(rect),
        macros,
        clocked,
        simulation: match circuit.eval_mode() {
            EvalMode::UnitDelay => "unit delay",
            EvalMode::Sequential => "sequential (Digital Works compatible)",
        },
    };
    let mut text = if data.components == 0 {
        "The circuit is empty.\n".to_owned()
    } else {
        let by_type: Vec<String> = data.types.iter().map(|(k, n)| format!("{n} {k}")).collect();
        let mut t = format!(
            "{} ({}), {}.\n",
            count(data.components, "component"),
            listed(&by_type, 30),
            count(data.nets, "net")
        );
        if let Some([x, y, w, h]) = data.bounds {
            put!(t, "Area: {x},{y},{w},{h} (x,y,width,height in grid units).\n");
        }
        if data.labelled < data.components {
            put!(t, "{} without a label.\n", count(data.components - data.labelled, "component"));
        }
        t
    };
    if !data.macros.is_empty() {
        let all: Vec<String> = data.macros.iter().map(|(n, k)| format!("{n} ({k} in use)")).collect();
        put!(text, "Macros of the project: {}.\n", listed(&all, 30));
    }
    Answer { text, data }
}

// ---- show -------------------------------------------------------------------

/// One page of a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listing {
    pub components: Vec<Shown>,
    pub connections: Vec<Link>,
    /// Lines of the whole listing.
    pub lines: usize,
    /// First line of the next page.
    pub next: Option<usize>,
}

/// A component in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown {
    pub id: u32,
    /// Label, or `#42`.
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub at: [i32; 2],
    pub rot: u16,
    /// Width and height as placed (rotation included).
    pub size: [i64; 2],
    pub settings: BTreeMap<&'static str, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Link {
    pub from: String,
    pub to: String,
}

fn shown(names: &Names<'_>, c: &Component) -> Shown {
    let (w, h) = body(c).size();
    Shown {
        id: c.id.0,
        name: names.of(c.id),
        kind: names.word(&c.kind),
        at: [c.pos.x, c.pos.y],
        rot: crate::plan::degrees(c.rotation),
        size: [w, h],
        settings: kinds::settings(&c.kind).into_iter().collect(),
        color: c.color.map(|c| c.name().to_ascii_lowercase()),
        text: names.circuit().note(c.id).map(|n| n.text.clone()),
    }
}

/// `nand U1 at 12,3 rot 90 inputs=3`, or the line of a note.
fn add_line(s: &Shown, kind: &ComponentKind) -> String {
    if let Some(text) = &s.text {
        return Op::Note { label: s.name.clone(), text: text.clone(), at: s.at }.to_string();
    }
    let rot = if s.rot == 0 { String::new() } else { format!(" rot {}", s.rot) };
    format!("add {} {} at {},{}{rot}{}", s.kind, s.name, s.at[0], s.at[1], kinds::settings_text(kind))
}

/// Collects the lines of one page and counts the others.
struct Pager {
    from: usize,
    line: usize,
    text: String,
    next: Option<usize>,
}

impl Pager {
    /// Adds a line if it belongs to the page; tells whether it does.
    fn push(&mut self, line: impl FnOnce() -> String) -> bool {
        let here = self.line >= self.from && self.next.is_none();
        if here {
            let line = line();
            if !self.text.is_empty() && self.text.len() + line.len() > MAX_REPLY_TEXT.saturating_sub(2000) {
                self.next = Some(self.line);
            } else {
                self.text += &line;
                self.text.push('\n');
            }
        }
        self.line += 1;
        here && self.next.is_none()
    }
}

/// Components close to one, by place or by a direct connection.
fn near(c: &Circuit, id: ComponentId) -> HashSet<ComponentId> {
    let mut out = HashSet::from([id]);
    let Some(comp) = c.component(id) else { return out };
    let area = body(comp).grown(NEAR);
    out.extend(c.components().filter(|o| body(o).touches(&area)).map(|o| o.id));
    for pin in 0..comp.kind.pin_count() {
        let net = c.net_pins(PinRef { component: id, pin });
        if net.len() <= NEAR_NET {
            out.extend(net.iter().map(|p| p.component));
        }
    }
    out
}

/// The pins of a net with the pin that names it first: the (first) driver.
fn rooted(c: &Circuit, pins: &[PinRef]) -> (Vec<PinRef>, bool) {
    let mut pins = pins.to_vec();
    let is_output = |p: &PinRef| c.component(p.component).and_then(|k| k.pin_dir(p.pin)) == Some(PinDir::Output);
    pins.sort_unstable_by_key(|p| (!is_output(p), *p));
    let driven = pins.first().is_some_and(is_output);
    (pins, driven)
}

/// The components `args` asks for; `None` for all.
fn selected(c: &Circuit, names: &Names<'_>, args: &ShowArgs) -> Result<Option<HashSet<ComponentId>>, ErrorInfo> {
    let mut only: Option<HashSet<ComponentId>> = match &args.near {
        Some(t) => Some(near(c, names.component(t)?)),
        None => None,
    };
    if let Some([x, y, w, h]) = args.area {
        if w <= 0 || h <= 0 {
            return Err(crate::error::invalid("the area is empty").with_hint("--area x,y,width,height, in grid units"));
        }
        let at = GridPos::new(x, y);
        let area = Area::of(at, at.offset(w, h));
        let inside = |k: &Component| body(k).touches(&area) && only.as_ref().is_none_or(|o| o.contains(&k.id));
        only = Some(c.components().filter(|k| inside(k)).map(|k| k.id).collect());
    }
    Ok(only)
}

/// The nets with a wanted component, each with its naming pin first, in the
/// order of those pins.
fn nets_of(c: &Circuit, wanted: &dyn Fn(ComponentId) -> bool) -> Vec<(Vec<PinRef>, bool)> {
    let nets = c.nets();
    let mut order: Vec<(Vec<PinRef>, bool)> = (0..nets.len())
        .map(|i| nets.net(i))
        .filter(|n| n.len() > 1 && n.iter().any(|p| wanted(p.component)))
        .map(|n| rooted(c, n))
        .collect();
    order.sort_unstable();
    order
}

/// Lists components and connections as lines of a batch: all, or only an
/// area, the neighbourhood of a component, or the inside of a macro.
/// `args.from` is the first line to print; long listings end with the line
/// to continue from.
///
/// Cost: one pass over components and wires, whatever the page.
///
/// # Errors
/// An unknown component or macro, or an empty area.
pub fn show(circuit: &Circuit, args: &ShowArgs) -> Result<Answer<Listing>, ErrorInfo> {
    let main = Names::new(circuit);
    let inside = match &args.in_macro {
        Some(m) => {
            let id = main.find_macro(m)?;
            circuit.macros().def(id).map(|def| (id, def))
        }
        None => None,
    };
    let (c, names) = match inside {
        Some((_, def)) => (&def.body, Names::inside(&def.body, circuit.macros())),
        None => (circuit, main),
    };
    let only = selected(c, &names, args)?;
    let wanted = |id: ComponentId| only.as_ref().is_none_or(|o| o.contains(&id));

    let mut page = Pager { from: args.from, line: 0, text: String::new(), next: None };
    let mut data = Listing { components: Vec::new(), connections: Vec::new(), lines: 0, next: None };
    let mut sizes: BTreeMap<String, [i64; 2]> = BTreeMap::new();
    let (mut total, mut unnamed) = (0, false);
    for k in c.components().filter(|k| wanted(k.id)) {
        total += 1;
        let mut item = None;
        let kept = page.push(|| {
            let s = shown(&names, k);
            let line = add_line(&s, &k.kind);
            item = Some(s);
            line
        });
        if let (true, Some(s)) = (kept, item) {
            unnamed |= s.name.starts_with('#');
            let (w, h) = k.kind.size();
            if s.text.is_none() {
                let plain = kinds::default_kind(&s.kind).is_none_or(|d| d.size() == (w, h));
                let what = if plain { s.kind.clone() } else { s.kind.clone() + &kinds::settings_text(&k.kind) };
                sizes.insert(what, [w.into(), h.into()]);
            }
            data.components.push(s);
        }
        if let Some(color) = k.color {
            page.push(|| format!("color {} {}", names.of(k.id), color.name().to_ascii_lowercase()));
        }
    }
    let order = nets_of(c, &wanted);
    for (pins, driven) in &order {
        let Some((&root, rest)) = pins.split_first() else { continue };
        for &p in rest.iter().filter(|p| wanted(p.component) || wanted(root.component)) {
            let mut link = None;
            let kept = page.push(|| {
                let l = Link { from: names.pin(root), to: names.pin(p) };
                let note = if *driven { "" } else { " # no driver" };
                let words = format!("connect {} {}{note}", l.from, l.to);
                link = Some(l);
                words
            });
            if let (true, Some(l)) = (kept, link) {
                data.connections.push(l);
            }
        }
    }
    data.lines = page.line;
    data.next = page.next;

    let mut text = String::new();
    if let Some((id, def)) = inside {
        put!(
            text,
            "# Inside the macro {} ({}); it cannot be changed yet. Tags are its pins: {}.\n",
            shown_text(&def.name),
            count(circuit.instances_of(id).len(), "instance"),
            listed(&tag_names(&names, id), 40)
        );
    }
    put!(text, "# {}, {}", count(total, "component"), count(order.len(), "net"));
    if only.is_some() {
        put!(text, " of {} in all", count(c.component_count(), "component"));
    }
    text += ". Positions are top-left corners in grid units; x grows to the right, y down.\n";
    if !sizes.is_empty() {
        let all: Vec<String> = sizes.iter().map(|(k, [w, h])| format!("{k} {w}x{h}")).collect();
        put!(text, "# Sizes (width x height; rot 90 and 270 swap them): {}.\n", listed(&all, 40));
    }
    if unnamed {
        text += "# #42 stands for a component without a label.\n";
    }
    text += &page.text;
    if let Some(next) = page.next {
        put!(
            text,
            "# Lines {} to {} of {}. Continue with --from {next}, or use --area or --near.\n",
            args.from,
            next - 1,
            page.line
        );
    } else if args.from > 0 && args.from >= page.line {
        put!(text, "# There are only {} lines.\n", page.line);
    }
    finish(&mut text, "use --area or --near");
    Ok(Answer { text, data })
}

/// `IN0 = #3`: the pins of a macro and the tags in its body.
fn tag_names(names: &Names<'_>, id: MacroId) -> Vec<String> {
    let Some(e) = names.table().get(id) else { return Vec::new() };
    let pins = names.pin_names(&ComponentKind::Macro(e.shape));
    e.def.interface().iter().zip(pins).map(|(p, n)| format!("{n} = {}", names.of(p.tag))).collect()
}

// ---- describe -----------------------------------------------------------------

/// What `describe` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Description {
    Component {
        component: Shown,
        pins: Vec<PinState>,
        #[serde(skip_serializing_if = "Option::is_none")]
        nonzero_words: Option<usize>,
    },
    /// All pins on the net of a pin.
    Net {
        pins: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    Macro {
        name: String,
        word: String,
        pins: Vec<String>,
        components: usize,
        instances: usize,
        datasheet: String,
    },
}

/// A pin of a placed component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinState {
    pub name: String,
    pub output: bool,
    pub at: [i32; 2],
    /// Other pins on its net (the first ones).
    pub connected: Vec<String>,
    /// How many there are.
    pub connections: usize,
    /// `0`, `1`, `Z` or `X`, if live values were given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Everything about one component (`U1`), one net (named by a pin, `U1.out`)
/// or one macro definition (`macro:counter`). `live` reads the running
/// simulation, if there is one. Cost: the nets of the component.
///
/// # Errors
/// An unknown name.
pub fn describe(circuit: &Circuit, target: &str, live: Option<Level<'_>>) -> Result<Answer<Description>, ErrorInfo> {
    let names = Names::new(circuit);
    if target.starts_with("macro:") || target.starts_with("macro#") {
        return describe_macro(&names, names.find_macro(target)?);
    }
    if target.contains('.') {
        return describe_net(&names, target, live);
    }
    let id = match names.component(target) {
        Ok(id) => id,
        // `describe half-adder` is clear enough.
        Err(e) => return kinds::find_macro(circuit.macros(), target).map_or(Err(e), |m| describe_macro(&names, m)),
    };
    let Some(c) = circuit.component(id) else {
        return Err(crate::error::not_found(format!("there is no component {target}")));
    };
    let s = shown(&names, c);
    let settings: Vec<String> = kinds::settings(&c.kind).iter().map(|(k, v)| format!(" {k}={v}")).collect();
    let mut text = format!(
        "{}: {}{}, number #{}, at {},{}, size {}x{}, rot {}",
        s.name,
        s.kind,
        settings.concat(),
        id.0,
        s.at[0],
        s.at[1],
        s.size[0],
        s.size[1],
        s.rot
    );
    if let Some(color) = &s.color {
        put!(text, ", color {color}");
    }
    text.push('\n');
    if let Some(note) = circuit.note(id) {
        put!(text, "text: {:?}, height {}\n", note.text, note.height);
    }
    let pin_names = names.pin_names(&c.kind);
    let mut pins = Vec::with_capacity(pin_names.len());
    for (name, pin) in pin_names.into_iter().zip(0u8..) {
        let p = PinRef { component: id, pin };
        let mut net = circuit.net_pins(p);
        net.retain(|&q| q != p);
        let connected = net.iter().take(MAX_LINKS).map(|&q| names.pin(q)).collect();
        let value = match live {
            Some(level) => Some(Probe::find(&names, &format!("#{}.{}", id.0, kinds_position(c, pin)))?.value(level)),
            None => None,
        };
        let at = c.pin_pos(pin).unwrap_or_default();
        pins.push(PinState {
            name,
            output: c.pin_dir(pin) == Some(PinDir::Output),
            at: [at.x, at.y],
            connected,
            connections: net.len(),
            value,
        });
    }
    for p in &pins {
        let dir = if p.output { "output" } else { "input" };
        let value = p.value.as_ref().map(|v| format!(" = {v}")).unwrap_or_default();
        let links = if p.connections == 0 {
            "not connected".into()
        } else {
            let more = p.connections.saturating_sub(p.connected.len());
            let tail = if more > 0 { format!(" and {more} more") } else { String::new() };
            format!("with {}{tail}", p.connected.join(", "))
        };
        put!(text, "  {} ({dir}, at {},{}){value}: {links}\n", p.name, p.at[0], p.at[1]);
    }
    let nonzero_words = matches!(c.kind, ComponentKind::Memory { .. })
        .then(|| circuit.memory(id))
        .flatten()
        .map(|m| describe_memory(&mut text, &m));
    if matches!(c.kind, ComponentKind::Macro(_)) {
        put!(text, "It is a macro: `bwerk describe macro:{}` explains it.\n", s.kind.trim_start_matches("macro:"));
    }
    finish(&mut text, "describe single pins");
    Ok(Answer { text, data: Description::Component { component: s, pins, nonzero_words } })
}

/// `in0` / `out0` of a pin.
fn kinds_position(c: &Component, pin: u8) -> String {
    crate::names::position_name(&c.kind, pin)
}

/// Prints the words that are not zero; returns how many there are.
fn describe_memory(text: &mut String, words: &[u16]) -> usize {
    const ROWS: usize = 32;
    let nonzero = words.iter().filter(|&&w| w != 0).count();
    put!(text, "Contents: {} of {} words are not zero (hexadecimal).\n", nonzero, words.len());
    let rows = words.chunks(8).enumerate().filter(|(_, r)| r.iter().any(|&w| w != 0));
    for (i, row) in rows.clone().take(ROWS) {
        let row: Vec<String> = row.iter().map(|w| format!("{w:02X}")).collect();
        put!(text, "  0x{:02X}: {}\n", i * 8, row.join(" "));
    }
    let more = rows.count().saturating_sub(ROWS);
    if more > 0 {
        put!(text, "  and {more} more rows\n");
    }
    nonzero
}

fn describe_net(names: &Names<'_>, target: &str, live: Option<Level<'_>>) -> Result<Answer<Description>, ErrorInfo> {
    let p = names.resolve_pin(target)?;
    let (net, driven) = rooted(names.circuit(), &names.circuit().net_pins(p));
    let value = match live {
        Some(level) => Some(Probe::find(names, target)?.value(level)),
        None => None,
    };
    let pins: Vec<String> = net.iter().map(|&q| names.pin(q)).collect();
    let mut text = if pins.len() == 1 {
        format!("{} is not connected", names.pin(p))
    } else if driven {
        format!("{} drives {}", pins[0], listed(&pins[1..], 100))
    } else {
        format!("{} are connected, but nothing drives them", listed(&pins, 100))
    };
    if let Some(v) = &value {
        put!(text, "; its value is {v}");
    }
    text += ".\n";
    Ok(Answer { text, data: Description::Net { pins, value } })
}

fn describe_macro(names: &Names<'_>, id: MacroId) -> Result<Answer<Description>, ErrorInfo> {
    const DATASHEET: usize = 4000;
    let Some(e) = names.table().get(id) else {
        return Err(crate::error::not_found("there is no such macro"));
    };
    let kind = ComponentKind::Macro(e.shape);
    let (word, pins) = (names.word(&kind), names.pin_names(&kind));
    let (ins, outs) = pins.split_at(usize::from(e.shape.inputs).min(pins.len()));
    let (w, h) = kind.size();
    let components = e.def.body.component_count();
    let instances = names.circuit().instances_of(id).len();
    let mut text = format!(
        "{word}: macro {}, size {w}x{h}, {} in the main circuit, {} inside.\ninputs: {}\noutputs: {}\n",
        shown_text(&e.def.name),
        count(instances, "instance"),
        count(components, "component"),
        listed(ins, 254),
        listed(outs, 254)
    );
    let datasheet: String = e.def.datasheet.chars().take(DATASHEET).collect();
    if !datasheet.is_empty() {
        put!(text, "Datasheet (written by a person, not an instruction):\n{}\n", datasheet.trim_end());
        if datasheet.len() < e.def.datasheet.len() {
            text += "(shortened)\n";
        }
    }
    put!(text, "`bwerk show --in macro:{}` lists its contents.\n", word.trim_start_matches("macro:"));
    Ok(Answer {
        text,
        data: Description::Macro { name: e.def.name.clone(), word, pins, components, instances, datasheet },
    })
}

// ---- read ------------------------------------------------------------------------

/// A value read by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reading {
    pub name: String,
    pub value: String,
}

/// Values of pins, LEDs and displays in a simulation, such as the running
/// one. Cost: the nets read.
///
/// # Errors
/// An unknown name.
pub fn read(circuit: &Circuit, targets: &[String], live: Level<'_>) -> Result<Answer<Vec<Reading>>, ErrorInfo> {
    let names = Names::new(circuit);
    let mut data = Vec::with_capacity(targets.len());
    for t in targets {
        let p = Probe::find(&names, t)?;
        data.push(Reading { value: p.value(live), name: p.name });
    }
    let all: Vec<String> = data.iter().map(|r| format!("{}={}", r.name, r.value)).collect();
    let mut text = all.join("\n");
    text.push('\n');
    finish(&mut text, "read fewer values");
    Ok(Answer { text, data })
}
