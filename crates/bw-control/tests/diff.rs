//! Differences, and undoing only one side's changes.

#![allow(
    clippy::unwrap_used,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::format_push_string,
    clippy::format_collect,
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    clippy::panic_in_result_fn,
    clippy::unwrap_in_result,
    reason = "short circuits written as text"
)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use bw_control::diff::What;
use bw_control::{ChangeSet, Names, diff, diff_macro, inverse_for};
use bw_core::{Circuit, ComponentId, Edit, GridPos, PinRef, SegmentId};
use common::{EXAMPLES, HALF_ADDER, Rng, batch, build, example, extend, random_circuit, random_op};

fn summary(before: &str, change: &str) -> (Circuit, Circuit, ChangeSet) {
    let a = build(before);
    let b = extend(&a, change);
    let d = diff(&a, &b);
    (a, b, d)
}

/// Loads the circuit again from its file form: other wire ids, same content.
fn reloaded(c: &Circuit) -> Circuit {
    let text = bw_io::save_to_string(&bw_io::Project { name: "x".into(), circuit: c.clone() }).unwrap();
    bw_io::load_from_bytes(text.as_bytes()).unwrap().circuit
}

#[test]
fn nothing_changed() {
    for name in EXAMPLES {
        let c = example(name);
        let d = diff(&c, &c);
        assert!(d.is_empty() && d.summary == "Nothing changed" && d.area.is_none(), "{name}");
        assert!(diff(&c, &reloaded(&c)).is_empty(), "{name}");
    }
}

#[test]
fn each_kind_of_change() {
    let (_, _, d) = summary("add led Z at 90,90", HALF_ADDER);
    assert_eq!(d.summary, "Added 6 components and 6 connections");
    assert!(d.components.iter().all(|c| c.what == What::Added) && d.wires.iter().all(|w| w.added && !w.rerouted));

    let (_, _, d) = summary(HALF_ADDER, "disconnect S.in0");
    assert_eq!(d.summary, "Removed 1 connection");
    assert_eq!((d.connections[0].from.as_str(), d.connections[0].to.as_str()), ("X1.out", "S.in0"));
    assert!(d.components.is_empty() && d.wires.iter().all(|w| !w.added && !w.rerouted));

    let (_, _, d) = summary(HALF_ADDER, "move U1 to 12,20");
    assert_eq!(d.summary, "Moved 1 component");
    assert!(d.connections.is_empty() && !d.wires.is_empty() && d.wires.iter().all(|w| w.rerouted));
    let f = &d.components[0].fields;
    assert_eq!((f[0].name, f[0].before.as_str(), f[0].after.as_str()), ("at", "12,8", "12,20"));
    assert_eq!((d.components[0].old_area, d.components[0].new_area), (Some([12, 8, 4, 4]), Some([12, 20, 4, 4])));

    // The output gets another number, but is the same pin.
    let (_, _, d) = summary(HALF_ADDER, "set U1 inputs=3 type=nor");
    assert_eq!(d.summary, "Changed 1 component");
    assert!(d.connections.is_empty(), "{:?}", d.connections);
    let fields: Vec<&str> = d.components[0].fields.iter().map(|f| f.name).collect();
    assert_eq!(fields, ["type", "inputs"]);

    let (_, _, d) = summary(HALF_ADDER, "delete U1");
    assert_eq!(d.summary, "Removed 1 component and 3 connections");
    assert_eq!((d.components[0].what, d.components[0].name.as_str()), (What::Removed, "U1"));

    let (_, _, d) = summary(HALF_ADDER, "label S SUM\ncolor C red\nrotate C 90");
    assert_eq!(d.summary, "Moved 1 component, changed 2 components");
    let (_, _, d) = summary("note N \"a\" at 0,0", "set N text=b bold=1");
    assert_eq!(d.components[0].fields.len(), 2);
    let (_, _, d) = summary("add rom R at 0,0", "mem R 0x02 1 2 3");
    assert_eq!((d.memories[0].words, &d.memories[0].first[0]), (3, &(2, 0, 1)));
    assert_eq!(d.summary, "Changed 1 component");
    let (_, _, d) = summary("add led L at 0,0", "add half-adder H at 9,9");
    assert_eq!((d.macros.len(), d.macros[0].what), (1, What::Added));
}

#[test]
fn only_rerouted() {
    let a = build("add switch A at 0,0\nadd led L at 20,0\nconnect A L via 2,1 5,1 5,9 9,9 9,1 20,1");
    let mut b = a.clone();
    let (s, _) = a.segments().find(|&(s, _)| a.segment_ends(s).is_some_and(|(p, q)| p.y == 9 && q.y == 9)).unwrap();
    b.apply(&Edit::DragSegment(s, 3)).unwrap();
    let d = diff(&a, &b);
    assert_eq!(d.summary, "Rerouted wires");
    assert!(d.counts.rerouted == d.wires.len() && d.connections.is_empty());
    let lines: BTreeSet<_> = d.wires.iter().map(|w| (w.added, (w.a.x, w.a.y), (w.b.x, w.b.y))).collect();
    assert_eq!(
        lines,
        BTreeSet::from([
            (false, (5, 9), (9, 9)),
            (true, (5, 9), (5, 12)),
            (true, (5, 12), (9, 12)),
            (true, (9, 9), (9, 12))
        ])
    );
}

#[test]
fn inside_macros() {
    let a = example("macros-demo");
    let (id, e) = a.macros().iter().next().unwrap();
    let mut def = (*e.def).clone();
    let moved = def.body.components().next().unwrap().id;
    def.body.apply(&Edit::MoveComponent(moved, GridPos::new(-50, -50))).unwrap();
    let mut b = a.clone();
    b.apply(&Edit::DefineMacro { id, def: std::sync::Arc::new(def) }).unwrap();
    let d = diff(&a, &b);
    assert!(d.macros.iter().any(|m| m.id == id && m.what == What::Changed));
    let inner = diff_macro(&a, &b, id).unwrap();
    assert_eq!(inner.summary, "Moved 1 component");
    assert!(diff_macro(&a, &Circuit::new(), id).is_err());
}

/// Nets as sets of pin names.
fn nets(c: &Circuit) -> BTreeSet<BTreeSet<PinRef>> {
    let nets = c.nets();
    (0..nets.len()).map(|i| nets.net(i).iter().copied().collect()).collect()
}

/// All unit pieces of wire drawn.
fn drawn(c: &Circuit) -> BTreeSet<(GridPos, bool)> {
    let mut out = BTreeSet::new();
    for s in (0..c.segment_id_bound()).map(|i| SegmentId(u32::try_from(i).unwrap())) {
        let Some((a, b)) = c.segment_ends(s) else { continue };
        for x in a.x.min(b.x)..a.x.max(b.x) {
            out.insert((GridPos::new(x, a.y), true));
        }
        for y in a.y.min(b.y)..a.y.max(b.y) {
            out.insert((GridPos::new(a.x, y), false));
        }
    }
    out
}

fn links(d: &ChangeSet) -> BTreeSet<(bool, [PinRef; 2])> {
    d.connections.iter().map(|c| (c.added, c.pins)).collect()
}

/// A diff must say exactly what is different: checked against a direct
/// comparison of components, connections and drawn lines.
fn verify(a: &Circuit, b: &Circuit) {
    let d = diff(a, b);
    let same = a.components().eq(b.components()) && a.labels().eq(b.labels());
    let changed: BTreeSet<ComponentId> = d.components.iter().map(|c| c.id).collect();
    for id in a.components().chain(b.components()).map(|c| c.id) {
        let equal = a.component(id) == b.component(id)
            && a.label(id) == b.label(id)
            && a.note(id) == b.note(id)
            && a.memory(id) == b.memory(id);
        assert_eq!(!equal, changed.contains(&id), "component {id:?}");
    }
    assert!(!same || d.components.iter().all(|c| !c.is_moved()));
    // Lines: what is drawn in one only, with the same total length.
    let (old, new) = (drawn(a), drawn(b));
    let mut lines: BTreeMap<bool, BTreeSet<(GridPos, bool)>> = BTreeMap::new();
    for w in &d.wires {
        let flat = w.a.y == w.b.y;
        let length = if flat { w.b.x - w.a.x } else { w.b.y - w.a.y };
        assert!(length > 0);
        for i in 0..length {
            let at = if flat { w.a.offset(i, 0) } else { w.a.offset(0, i) };
            assert!(lines.entry(w.added).or_default().insert((at, flat)), "listed twice");
        }
    }
    assert_eq!(lines.remove(&true).unwrap_or_default(), new.difference(&old).copied().collect());
    assert_eq!(lines.remove(&false).unwrap_or_default(), old.difference(&new).copied().collect());
    // Connections: applied to the old nets they give the new ones.
    let renumbered = d
        .components
        .iter()
        .any(|c| c.fields.iter().any(|f| matches!(f.name, "inputs" | "type" | "data" | "bits" | "preset_clear")));
    if !renumbered {
        assert_eq!(d.connections.is_empty(), nets(a) == nets(b));
        let mut net: BTreeMap<PinRef, usize> = BTreeMap::new();
        let removed = d.connections.iter().filter(|c| !c.added).count();
        let added = d.connections.iter().filter(|c| c.added).count();
        // Every net both sides agree on, cut as finely as either wants.
        let (old_nets, new_nets) = (nets(a), nets(b));
        let mut common = 0;
        for x in &old_nets {
            let mut groups = BTreeSet::new();
            let mut alone = 0;
            for p in x {
                match new_nets.iter().position(|y| y.contains(p)) {
                    Some(i) => {
                        net.insert(*p, i);
                        groups.insert(i);
                    }
                    None => alone += 1,
                }
            }
            common += groups.len() + alone - 1;
        }
        assert_eq!(removed, common);
        let mut joined = 0;
        for y in &new_nets {
            let groups: BTreeSet<_> = y.iter().filter_map(|p| old_nets.iter().position(|x| x.contains(p))).collect();
            let alone = y.iter().filter(|p| !old_nets.iter().any(|x| x.contains(p))).count();
            joined += groups.len() + alone - 1;
        }
        assert_eq!(added, joined);
    }
    // Other ids for the wires change nothing.
    let mut e = diff(a, &reloaded(b));
    e.macros.clone_from(&d.macros);
    e.counts.macros = d.counts.macros;
    e.summary.clone_from(&d.summary);
    assert_eq!(links(&d), links(&e));
    assert_eq!(d.wires, e.wires);
    assert_eq!(d.components, e.components);
}

#[test]
fn random_edits_are_reported_exactly() {
    for seed in 0..15 {
        let mut r = Rng(1000 + seed);
        let a = random_circuit(&mut r, 60);
        let mut b = a.clone();
        for _ in 0..=r.below(12) {
            if let Ok(p) = batch(&b, &random_op(&mut r, &b, false)) {
                b = p.circuit;
            }
            verify(&a, &b);
        }
        verify(&b, &a);
    }
}

// ---- undo ---------------------------------------------------------------------

/// Same components (by label), settings and connections; numbers may differ.
fn assert_like(a: &Circuit, b: &Circuit) {
    let (m, n) = (Names::new(a), Names::new(b));
    let parts = |c: &Circuit, names: &Names<'_>| -> BTreeMap<String, _> {
        c.components()
            .map(|k| {
                let key = c.label(k.id).map_or_else(|| format!("{:?} {:?}", k.pos, k.kind), str::to_owned);
                (key, (k.kind, k.pos, k.rotation, k.color, c.note(k.id).cloned(), c.memory(k.id), names.word(&k.kind)))
            })
            .collect()
    };
    assert_eq!(parts(a, &m), parts(b, &n));
    let nets = |c: &Circuit, names: &Names<'_>| -> BTreeSet<BTreeSet<String>> {
        let all = c.nets();
        (0..all.len()).map(|i| all.net(i).iter().map(|&p| names.pin(p)).collect()).collect()
    };
    assert_eq!(nets(a, &m), nets(b, &n));
}

const AI: &str = "delete U1\nset X1 inputs=3\nmove A to 0,-6\nlabel S SUM\ncolor SUM green\nadd not N at 12,20\n\
                  connect A.out N.in0\ndisconnect C.in0\nconnect N.out C.in0";

fn undo(before: &Circuit, after: &Circuit, now: &Circuit) -> Result<Circuit, String> {
    let u = inverse_for(before, after, now).map_err(|e| e.message)?;
    let mut replay = now.clone();
    for e in &u.edits {
        replay.apply(e).unwrap();
    }
    assert!(replay.content_eq(&u.circuit));
    u.circuit.check().unwrap();
    Ok(u.circuit)
}

#[test]
fn undo_without_user_changes_restores_everything() {
    let a = build(HALF_ADDER);
    // U1 is gone, so C is not connected any more.
    let b = extend(&a, &AI.replace("disconnect C.in0\n", ""));
    let u = undo(&a, &b, &b).unwrap();
    assert_like(&a, &u);
    assert_eq!(drawn(&a), drawn(&u), "the wires are where they were");
    assert!(undo(&a, &a, &b).unwrap().content_eq(&b), "nothing to undo");
}

#[test]
fn undo_keeps_the_users_work() {
    let a = build(&format!("{HALF_ADDER}add switch D at 0,40\nadd led E at 20,40\n"));
    let b = extend(
        &a,
        "add not N at 12,20\nconnect A.out N.in0\nadd led M at 24,20\nconnect N.out M\nset U1 type=or\ndisconnect S.in0",
    );
    let now = extend(&b, "move C to 30,9\nconnect D E\nadd led MINE at 40,0\nlabel B BEE");
    let u = undo(&a, &b, &now).unwrap();
    assert_like(&extend(&a, "move C to 30,9\nconnect D E\nadd led MINE at 40,0\nlabel B BEE"), &u);
    // A library part that was added goes away with its definition.
    let b = extend(&a, "add full-adder F at 40,40\nconnect A F.A");
    let u = undo(&a, &b, &extend(&b, "move D to 0,50")).unwrap();
    assert!(u.macros().is_empty());
    let mine = extend(&b, "add half-adder H at 60,60");
    let u = inverse_for(&a, &b, &mine).unwrap();
    assert_eq!(u.circuit.macros().len(), 1);
    assert!(u.notes.iter().any(|n| n.contains("Half adder stays")), "{:?}", u.notes);
}

#[test]
fn undo_explains_conflicts() {
    let a = build(&format!("{HALF_ADDER}add switch D at 0,40\n"));
    let b = extend(&a, "add led N at 12,20\nconnect A.out N\nmove U1 to 12,30\ndisconnect S.in0\ndelete C");
    for (user, reason) in [
        ("move N to 50,50", "you changed N, which the AI added"),
        ("move U1 to 50,50", "you also changed the position of U1"),
        ("connect D S", "you connected S.in0, which the AI had disconnected"),
        ("add led C at 60,60", "the label C is now used by #8"),
        ("add led Q at 24,9", "Q is now where C was"),
        ("add led Q at 60,60\nconnect A Q", "you connected Q.in0 to a net the AI changed"),
        ("disconnect N.in0", "you disconnected part of the net of A.out"),
    ] {
        let e = inverse_for(&a, &b, &extend(&b, user)).unwrap_err();
        assert!(e.message.contains(reason), "{user}: {e}");
        assert!(e.hint.is_some());
    }
}

/// Random requests and random user edits: undoing either works, and then
/// leaves what the user's edits alone would have given, or says why not.
#[test]
fn random_undo_is_right_or_refused() {
    let (mut undone, mut compared, mut refused) = (0, 0, 0);
    for seed in 0..60 {
        let mut r = Rng(5000 + seed);
        let grow = |r: &mut Rng, c: &Circuit, n: usize| {
            let (mut c, mut done) = (c.clone(), Vec::new());
            for _ in 0..n {
                let op = random_op(r, &c, false);
                if let Ok(p) = batch(&c, &op) {
                    c = p.circuit;
                    done.push(op);
                }
            }
            (c, done)
        };
        let a = grow(&mut r, &Circuit::new(), 50).0;
        let b = grow(&mut r, &a, 4).0;
        // With no user changes it must always work.
        let back = undo(&a, &b, &b).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert!(same_content(&a, &back), "seed {seed}");
        let (now, user) = grow(&mut r, &b, 3);
        match undo(&a, &b, &now) {
            Ok(u) => {
                undone += 1;
                let alone = user.iter().try_fold(a.clone(), |c, op| batch(&c, op).map(|p| p.circuit));
                if let Ok(alone) = alone {
                    compared += 1;
                    assert!(same_content(&alone, &u), "seed {seed}: {user:?}\n{}", diff(&alone, &u).answer().text);
                }
            }
            Err(e) => {
                refused += 1;
                assert!(e.contains("cannot be undone on their own"), "{e}");
            }
        }
    }
    assert!(compared > 15 && refused > 3, "{undone} undone, {compared} compared, {refused} refused");
}

/// Equal apart from the numbers of components that were deleted and came
/// back.
fn same_content(a: &Circuit, b: &Circuit) -> bool {
    let key = |c: &Circuit| {
        let mut v: Vec<String> = c
            .components()
            .map(|k| format!("{:?}", (k.kind, k.pos, k.rotation, k.color, c.label(k.id), c.memory(k.id))))
            .collect();
        v.sort_unstable();
        v
    };
    let nets = |c: &Circuit| {
        let all = c.nets();
        let place = |p: &PinRef| (c.component(p.component).unwrap().pos, p.pin);
        let mut v: Vec<Vec<_>> = (0..all.len())
            .map(|i| {
                let mut n: Vec<_> = all.net(i).iter().map(place).collect();
                n.sort_unstable();
                n
            })
            .collect();
        v.sort_unstable();
        v
    };
    key(a) == key(b) && nets(a) == nets(b)
}
