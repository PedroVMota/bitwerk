//! Batches: every operation and error, all or nothing, exact replay.

#![allow(
    clippy::unwrap_used,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::format_push_string,
    clippy::format_collect,
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    reason = "short circuits written as text"
)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bw_control::{Limits, Names, plan, show};
use bw_core::{Circuit, Color, ComponentKind, Edit, GridPos, PinRef, Rotation, SwitchMode};
use bw_proto::ErrorCode::{self, Invalid, NotFound, Unsupported};
use bw_proto::{ErrorInfo, Line, MAX_OPS, Op, ShowArgs};
use common::{EXAMPLES, HALF_ADDER, Rng, batch, build, example, extend, library, random_circuit, random_op};

/// Are these two pins on one net?
fn joined(c: &Circuit, a: &str, b: &str) -> bool {
    let names = Names::new(c);
    c.net_pins(names.resolve_pin(a).unwrap()).contains(&names.resolve_pin(b).unwrap())
}

fn kind(c: &Circuit, name: &str) -> ComponentKind {
    c.component(c.find_label(name).unwrap()).unwrap().kind
}

fn pos(c: &Circuit, name: &str) -> GridPos {
    c.component(c.find_label(name).unwrap()).unwrap().pos
}

/// The batch must fail in this line with this code; the message and hint
/// must contain these words.
fn fails(c: &Circuit, text: &str, line: u32, code: ErrorCode, words: &[&str]) -> ErrorInfo {
    let e = batch(c, text).unwrap_err();
    assert_eq!((e.line, e.code), (Some(line), code), "{text}: {e}");
    let all = format!("{} {}", e.message, e.hint.clone().unwrap_or_default());
    for w in words {
        assert!(all.contains(w), "{text}: `{all}` does not mention `{w}`");
    }
    e
}

#[test]
fn builds_a_half_adder() {
    let p = batch(&Circuit::new(), HALF_ADDER).unwrap();
    assert_eq!(p.summary, "Added 6 components and 6 connections");
    assert_eq!(p.title, p.summary, "without a title");
    assert!(p.notes.is_empty(), "{:?}", p.notes);
    let c = &p.circuit;
    for (a, b) in [("A.out", "X1.in0"), ("A.out", "U1.in0"), ("X1.out", "S"), ("U1.out", "C.in0")] {
        assert!(joined(c, a, b), "{a} {b}");
    }
    assert_eq!(c.nets().len(), 4);
    assert!(bw_control::check(c).data.findings.is_empty());
}

#[test]
fn add_with_settings_and_rotation() {
    let c = build(
        "add nand U1 at 12,-3 rot 90 inputs=3\nadd button P at 0,0\nadd jkff F at 30,0 trigger=falling preset_clear=0",
    );
    let u = c.component(c.find_label("U1").unwrap()).unwrap();
    assert_eq!((u.pos, u.rotation, u.kind.input_count()), (GridPos::new(12, -3), Rotation::R90, 3));
    assert_eq!(kind(&c, "P"), ComponentKind::Switch { on: false, mode: SwitchMode::Momentary });
    assert_eq!(kind(&c, "F").pin_count(), 5);
}

#[test]
fn add_errors() {
    let c = build("add and U1 at 0,0");
    fails(&c, "add led L at 9,9\nadd nandd U2 at 0,9", 2, NotFound, &["nandd", "did you mean nand"]);
    fails(&c, "add and U1 at 9,9", 1, Invalid, &["U1", "already used by #0 (and)"]);
    fails(&c, "add and 1U at 9,9", 1, Invalid, &["1U", "letter"]);
    fails(&c, "add and U2 at 9,9 inputs=9", 1, Invalid, &["inputs=9", "2..8"]);
    fails(&c, "add and U2 at 9,9 width=9", 1, Invalid, &["no setting", "inputs=2..8"]);
    fails(&c, "add in-tag U2 at 9,9", 1, Unsupported, &["macro"]);
    fails(&c, "add note N at 9,9", 1, Invalid, &["note N \"text\""]);
    fails(&c, "add half-adder H at 9,9 inputs=2", 1, Invalid, &["no setting"]);
    fails(&c, "add and U2 at 1000001,0", 1, Invalid, &["too far away"]);
    let op = Op::Add { kind: "and".into(), label: "U2".into(), at: [0, 0], rot: 45, params: vec![] };
    let e = plan(&c, "", &[Line { line: 7, op }], &Limits::default(), &[]).unwrap_err();
    assert_eq!((e.line, e.code), (Some(7), Invalid));
}

#[test]
fn library_parts_and_macros() {
    let p =
        batch(&Circuit::new(), "add half-adder H1 at 0,0\nadd builtin/half-adder H2 at 0,10\nadd full-adder F at 20,0")
            .unwrap();
    // The full adder uses the half adder, which is there already.
    assert_eq!(p.circuit.macros().len(), 2);
    assert!(p.notes.iter().any(|n| n.contains("Half adder")), "{:?}", p.notes);
    let c = extend(&p.circuit, "connect H1.S F.CI\nconnect H1.out1 F.in0\nadd macro:half-adder H3 at 0,20");
    assert!(joined(&c, "H1.out0", "F.in2") && joined(&c, "H1.C", "F.A"));
    assert_eq!(c.macros().len(), 2);
    fails(&c, "set H1 inputs=3", 1, Unsupported, &["definition"]);
    fails(&c, "connect H1.X F.A", 1, NotFound, &["pins: A, B, S, C"]);
}

#[test]
fn connect_errors_and_remarks() {
    let c = build(
        "add switch A at 0,0\nadd switch B at 0,9\nadd and U1 at 12,0\nadd led Y at 24,0\nconnect A.out U1.in0\nconnect U1.out Y",
    );
    let e = fails(&c, "connect B.out U1.in0", 1, Invalid, &["A.out and B.out would drive the same net"]);
    assert_eq!(e.hint.unwrap(), "U1.in0 is already driven by A.out; to drive it from B.out, `disconnect U1.in0` first");
    fails(&c, "connect A.out B.out", 1, Invalid, &["A.out and B.out would drive the same net", "tristate"]);
    fails(&c, "connect A.out A.out", 1, Invalid, &["itself"]);
    fails(&c, "connect A.out U1.in7", 1, NotFound, &["U1 has no pin in7 (pins: in0, in1, out)"]);
    fails(&c, "connect A.out U1", 1, NotFound, &["several pins", "in0, in1, out"]);
    fails(&c, "connect A.out U2.in0", 1, NotFound, &["U2", "labels: A, B, U1, Y"]);
    fails(&c, "connect A.out U1.in1 via 2000000,0", 1, Invalid, &["too far"]);
    let p = batch(&c, "connect U1.in0 A").unwrap();
    assert!(p.edits.is_empty() && p.notes[0].contains("already connected"), "{:?}", p.notes);
    assert_eq!(p.summary, "Nothing changed");
    let points = vec![[0, 0]; 257];
    let op = Op::Connect { from: "B.out".into(), to: "U1.in1".into(), via: points };
    let e = plan(&c, "", &[Line { line: 1, op }], &Limits::default(), &[]).unwrap_err();
    assert_eq!(e.code, ErrorCode::TooLarge);
}

#[test]
fn via_is_followed() {
    let c = build("add switch A at 0,0\nadd and U1 at 20,0\nconnect A.out U1.in1 via 5,1 5,9 15,9 15,3");
    let bends: BTreeSet<(i32, i32)> = c.nodes().filter(|(_, n)| n.is_free()).map(|(_, n)| (n.pos.x, n.pos.y)).collect();
    assert_eq!(bends, BTreeSet::from([(5, 1), (5, 9), (15, 9), (15, 3)]));
}

#[test]
fn disconnect_keeps_the_rest_of_the_net() {
    // A wire that runs through U1.in0 to U2.in0.
    let c = build("add switch A at 0,0\nadd and U1 at 12,0\nadd and U2 at 12,10");
    let names = Names::new(&c);
    let [a, p, q] = ["A.out", "U1.in0", "U2.in0"].map(|n| names.resolve_pin(n).unwrap());
    let mut c = c.clone();
    c.connect(a, p, vec![]).unwrap();
    c.connect(p, q, vec![GridPos::new(8, 1), GridPos::new(8, 11)]).unwrap();
    for text in ["disconnect U1.in0", "delete U1"] {
        let after = extend(&c, text);
        assert!(joined(&after, "A.out", "U2.in0"), "{text}");
        assert_eq!(after.net_pins(a).len(), 2);
    }
    let after = extend(&c, "disconnect A.out");
    assert_eq!(after.net_pins(a), vec![a]);
    fails(&c, "disconnect U2.in1", 1, Invalid, &["U2.in1 is not connected"]);
    fails(&c, "delete U9 U1", 1, NotFound, &["U9"]);
}

#[test]
fn move_rotate_label_color() {
    let c = build(HALF_ADDER);
    let p = batch(&c, "move U1 to 12,20\nrotate X1 270\nlabel S SUM\ncolor SUM GREEN\ncolor C default").unwrap();
    let d = &p.circuit;
    assert_eq!(pos(d, "U1"), GridPos::new(12, 20));
    assert_eq!(d.component(d.find_label("X1").unwrap()).unwrap().rotation, Rotation::R270);
    assert_eq!(d.component(d.find_label("SUM").unwrap()).unwrap().color, Some(Color::Green));
    assert_eq!(p.summary, "Moved 2 components, changed 2 components");
    assert_eq!(d.nets().len(), 4);
    let p = batch(&c, "move U1 to 12,8\nrotate U1 0\nlabel U1 U1").unwrap();
    assert!(p.edits.is_empty() && p.notes.len() == 3);
    fails(&c, "label U1 X1", 1, Invalid, &["X1 is already used"]);
    fails(&c, "label U1 a.b", 1, Invalid, &["valid label"]);
    fails(&c, "color U1 red", 1, Invalid, &["no color", "led"]);
    fails(&c, "color S pink", 1, Invalid, &["pink", "purple"]);
    fails(&c, "move U1.in0 to 0,0", 1, NotFound, &["is a pin", "`U1`"]);
    fails(&c, "move 3 to 0,0", 1, NotFound, &["`#3`"]);
    // Labels can change places within a batch.
    let d = extend(&c, "label A T\nlabel B A\nlabel T B");
    assert_eq!((pos(&d, "B"), pos(&d, "A")), (pos(&c, "A"), pos(&c, "B")));
}

#[test]
fn numbers_work_as_names() {
    let mut c = Circuit::new();
    for x in [0, 10] {
        c.add_component(ComponentKind::Not, GridPos::new(x, 0), Rotation::R0).unwrap();
    }
    let d = extend(&c, "connect #0.out #1.in\nlabel #1 N");
    assert!(joined(&d, "#0.out0", "N.in0"));
    fails(&c, "delete #7", 1, NotFound, &["#7"]);
}

#[test]
fn notes() {
    let c = build("note N1 \"say \\\"hi\\\"\\nthere\" at 0,-4");
    let id = c.find_label("N1").unwrap();
    assert_eq!(c.note(id).unwrap().text, "say \"hi\"\nthere");
    let d = extend(&c, "set N1 text=Hello bold=1 height=20\ncolor N1 blue");
    let note = d.note(id).unwrap();
    assert_eq!((note.text.as_str(), note.bold, note.height), ("Hello", true, 20));
    fails(&c, "set N1 height=3", 1, Invalid, &["height=4..120"]);
    fails(&c, &format!("note N2 \"{}\" at 0,0", "x".repeat(2000)), 1, Invalid, &["1024 bytes"]);
    fails(&c, "connect N1 N1.in0", 1, NotFound, &["note"]);
}

#[test]
fn memory_contents() {
    let c = build("add ram M at 0,0 addr=4 data=4\nmem M 0x0E F 1");
    let id = c.find_label("M").unwrap();
    assert_eq!(c.memory(id).unwrap()[14..], [15, 1]);
    let d = extend(&c, &format!("add rom R at 30,0\nmem R 0x10 {}", "AB ".repeat(40)));
    let r = d.memory(d.find_label("R").unwrap()).unwrap();
    assert_eq!((r[15], r[16], r[55], r[56]), (0, 0xab, 0xab, 0));
    fails(&c, "mem M 0x0F 1 2", 1, Invalid, &["2 words from 0xF", "last address is 0xF"]);
    fails(&c, "mem M 0xFFFFFFFF 1", 1, Invalid, &["last address"]);
    fails(&c, "mem M 0x00 1F", 1, Invalid, &["4 bits"]);
    fails(&c, "add led L at 0,50\nmem L 0x00 1", 2, Invalid, &["not a memory"]);
}

#[test]
fn set_keeps_the_wires_that_still_make_sense() {
    let c = build(HALF_ADDER);
    let d = extend(&c, "set U1 inputs=4\nset X1 type=nor");
    assert_eq!(kind(&d, "U1").input_count(), 4);
    for (a, b) in [("A.out", "U1.in0"), ("B.out", "U1.in1"), ("U1.out", "C.in0"), ("X1.out", "S.in0")] {
        assert!(joined(&d, a, b), "{a} {b}");
    }
    // Pins that did not move keep exactly their wires.
    let lines = |c: &Circuit, pin: &str| {
        let mut v = Vec::new();
        let start = c.pin_node(Names::new(c).resolve_pin(pin).unwrap()).unwrap();
        c.visit_net(start, |_, n| v.push(n.pos), |_| {});
        v.sort_unstable();
        v
    };
    assert_eq!(lines(&c, "A.out"), lines(&d, "A.out"));
    assert_eq!(lines(&c, "B.out"), lines(&d, "B.out"));
    let e = extend(&d, "set U1 inputs=2");
    assert!(joined(&e, "U1.out", "C.in0"));
    let wide = extend(&d, "connect A.out U1.in3");
    let e = fails(&wide, "set U1 inputs=2", 1, Invalid, &["U1.in3 is connected"]);
    assert_eq!(e.hint.unwrap(), "`disconnect U1.in3` first");
    // Both inputs tied together, and an output fed back.
    let c = build(
        "add and U1 at 10,0\nadd switch A at 0,0\nconnect A.out U1.in0\nconnect U1.in0 U1.in1\nadd not N at 20,10\nconnect U1.out N.in0",
    );
    let d = extend(&c, "set U1 inputs=3");
    assert!(joined(&d, "U1.in0", "U1.in1") && joined(&d, "A.out", "U1.in1") && joined(&d, "U1.out", "N.in0"));
}

#[test]
fn set_on_other_kinds() {
    let c = build(
        "add dff F at 0,0\nadd switch P at -10,-5\nadd ram M at 30,0 addr=4 data=4\nadd switch D at 10,20\nconnect D.out M.DI0\nconnect P.out F.CLR\nconnect P.out F.D",
    );
    fails(&c, "set F preset_clear=0", 1, Invalid, &["F.CLR is connected"]);
    let d = extend(&c, "disconnect F.CLR\nset F preset_clear=0");
    assert!(joined(&d, "P.out", "F.D"));
    let d = extend(&c, "set M addr=6 data=8\nset P on=1");
    assert!(joined(&d, "D.out", "M.DI0") && d.component_count() == c.component_count());
    assert!(matches!(kind(&d, "P"), ComponentKind::Switch { on: true, .. }));
    fails(&c, "set P type=led", 1, Invalid, &["P.out is connected"]);
    fails(&c, "set P type=half-adder", 1, NotFound, &["built-in type"]);
    fails(&c, "set P on=maybe", 1, Invalid, &["on=0|1"]);
    let p = batch(&c, "set P on=0").unwrap();
    assert!(p.edits.is_empty() && p.notes[0].contains("already has these settings"));
}

#[test]
fn limits_are_enforced() {
    let ops = |text: &str| bw_proto::lines::parse(text).unwrap();
    let c = build(HALF_ADDER);
    let run = |text: &str, limits: Limits| plan(&c, "t", &ops(text), &limits, &library()).map(|_| ()).unwrap_err();
    let base = Limits::default();
    assert_eq!(run("add led L at 50,50", Limits { components: 6, ..base }).code, ErrorCode::TooLarge);
    assert_eq!(run("add led L at 50,50", Limits { coordinate: 49, ..base }).code, Invalid);
    assert_eq!(run("add ram L at 50,50\nadd rom M at 90,50", Limits { memories: 1, ..base }).line, Some(2));
    assert_eq!(run("add led L at 50,50", Limits { time: Duration::ZERO, ..base }).code, ErrorCode::Timeout);
    assert_eq!(run("add led L at 50,50\nconnect L A.out", Limits { segments: 3, ..base }).code, ErrorCode::TooLarge);
    let many: Vec<Line> = (0..=MAX_OPS)
        .map(|i| Line { line: u32::try_from(i).unwrap(), op: Op::Move { target: "A".into(), to: [0, 0] } })
        .collect();
    assert_eq!(plan(&c, "", &many, &base, &[]).unwrap_err().code, ErrorCode::TooLarge);
    assert_eq!(plan(&c, "", &[], &base, &[]).unwrap_err().code, Invalid);
    assert_eq!(plan(&Circuit::new_body(), "", &many[..1], &base, &[]).unwrap_err().code, Unsupported);
}

#[test]
fn overlaps_are_remarked() {
    let p =
        batch(&Circuit::new(), "add and U1 at 0,0\nadd and U2 at 2,2\nadd and U3 at 4,20\nadd led L at 0,20").unwrap();
    assert_eq!(p.notes, ["U1 overlaps U2"]);
    let p = batch(&p.circuit, "move U2 to 1,18").unwrap();
    assert_eq!(p.notes.len(), 2, "{:?}", p.notes);
}

/// `show` prints lines that build the same circuit again.
#[test]
fn a_listing_is_a_batch() {
    for name in EXAMPLES {
        let mut c = example(name);
        let ids: Vec<_> = c.components().map(|k| k.id).collect();
        for id in ids {
            c.apply(&Edit::SetLabel(id, Some(format!("L{}", id.0).into()))).unwrap();
        }
        let listing = show(&c, &ShowArgs::default()).unwrap();
        assert_eq!(listing.data.next, None);
        // The macros of the example are in the library, too.
        let again = extend(&Circuit::new(), &listing.text);
        let names = Names::new(&c);
        let nets = |c: &Circuit| {
            let (names, nets) = (Names::new(c), c.nets());
            let net = |i| nets.net(i).iter().map(|&p| names.pin(p)).collect::<BTreeSet<_>>();
            (0..nets.len()).map(net).collect::<BTreeSet<_>>()
        };
        assert_eq!(nets(&c), nets(&again), "{name}");
        for k in c.components() {
            let other = again.component(again.find_label(&names.of(k.id)).unwrap()).unwrap();
            assert_eq!(
                (k.pos, k.rotation, k.color, k.kind.size()),
                (other.pos, other.rotation, other.color, other.kind.size())
            );
            if !matches!(k.kind, ComponentKind::Macro(_)) {
                assert_eq!(k.kind, other.kind);
            }
        }
    }
}

/// Random batches with mistakes: they apply completely or not at all
/// ([`batch`] compares and replays), and never panic.
#[test]
fn random_batches_are_all_or_nothing() {
    let mut r = Rng(1);
    let (mut worked, mut failed) = (0, 0);
    let mut c = Circuit::new();
    for round in 0..900 {
        let n = 1 + r.below(4);
        let text: Vec<String> = (0..n).map(|_| random_op(&mut r, &c, true)).collect();
        match batch(&c, &text.join("\n")) {
            Ok(p) => {
                worked += 1;
                c = p.circuit;
            }
            Err(e) => {
                failed += 1;
                let line = usize::try_from(e.line.unwrap()).unwrap();
                assert!(line >= 1 && line <= n && !e.message.is_empty());
            }
        }
        if round % 150 == 149 {
            c = Circuit::new();
        }
    }
    assert!(worked > 150 && failed > 150, "{worked} worked, {failed} failed");
}

/// Routed wires connect what was asked for and nothing else, however
/// crowded it is.
#[test]
fn the_router_never_joins_other_nets() {
    let mut r = Rng(7);
    for round in 0..30 {
        let size = if round % 2 == 0 { 25 } else { 70 };
        let mut text = String::new();
        for i in 0..14 {
            let kind = r.pick(&["and", "xor", "not", "dff", "tristate"]);
            let rot = r.pick(&[0, 90, 180, 270]);
            text += &format!("add {kind} U{i} at {},{} rot {rot}\n", r.between(0, size), r.between(0, size));
        }
        let mut c = build(&text);
        // What each pin should be connected to.
        let pins: Vec<PinRef> = c
            .components()
            .flat_map(|k| (0..k.kind.pin_count()).map(move |pin| PinRef { component: k.id, pin }))
            .collect();
        let mut net: BTreeMap<PinRef, usize> = pins.iter().enumerate().map(|(i, &p)| (p, i)).collect();
        for _ in 0..40 {
            let (a, b) = (*r.pick(&pins), *r.pick(&pins));
            let (x, y) = {
                let n = Names::new(&c);
                (n.pin(a), n.pin(b))
            };
            if let Ok(p) = batch(&c, &format!("connect {x} {y}")) {
                c = p.circuit;
                let (from, to) = (net[&b], net[&a]);
                net.values_mut().filter(|n| **n == from).for_each(|n| *n = to);
            }
            for p in [a, b] {
                let expected: Vec<PinRef> = net.iter().filter(|(_, n)| **n == net[&p]).map(|(&p, _)| p).collect();
                assert_eq!(c.net_pins(p), expected);
            }
        }
        let nets = c.nets();
        for i in 0..nets.len() {
            let first = nets.net(i)[0];
            let mut here = nets.net(i).to_vec();
            here.sort_unstable();
            let expected: Vec<PinRef> = net.iter().filter(|(_, n)| **n == net[&first]).map(|(&p, _)| p).collect();
            assert_eq!(here, expected);
        }
    }
}

#[test]
fn random_circuits_stay_valid() {
    for seed in 0..10 {
        random_circuit(&mut Rng(seed), 150).check().unwrap();
    }
}

/// Any operation the protocol can carry gives a result or an error, also at
/// the ends of the number range.
#[test]
fn hostile_input_never_panics() {
    const TEXT: [&str; 22] = [
        "",
        ".",
        "#",
        "#4294967295",
        "#99999999999",
        "U0",
        "U1.in0",
        "U2.out",
        "U1.",
        "in255",
        "U1.in256",
        "macro:",
        "macro#0",
        "macro#-1",
        "nand",
        "led",
        "\u{7}",
        "\u{301}x",
        "default",
        "half-adder",
        "ram",
        "U3.DO0",
    ];
    const NUMBERS: [i32; 9] = [0, 1, -1, 4, 1_000_000, -1_000_000, 1_000_001, i32::MAX, i32::MIN];
    let mut r = Rng(99);
    let mut c =
        build("add and U0 at 0,0\nadd dff U1 at 1000000,1000000\nadd tristate U2 at -1000000,5\nadd ram U3 at 9,9");
    for _ in 0..4000 {
        let text = |r: &mut Rng| (*r.pick(&TEXT)).to_owned();
        let at = |r: &mut Rng| [*r.pick(&NUMBERS), *r.pick(&NUMBERS)];
        let params = |r: &mut Rng| vec![bw_proto::Param { key: text(r), value: text(r) }];
        let rot = *r.pick(&[0, 90, 270, 1, u16::MAX]);
        let op = match r.below(11) {
            0 => Op::Add { kind: text(&mut r), label: format!("L{}", r.below(9)), at: at(&mut r), rot, params: vec![] },
            1 => Op::Connect { from: text(&mut r), to: text(&mut r), via: vec![] },
            2 => Op::Connect { from: text(&mut r), to: text(&mut r), via: vec![at(&mut r), at(&mut r)] },
            3 => Op::Disconnect { pin: text(&mut r) },
            4 => Op::Delete { targets: vec![format!("L{}", r.below(9)), text(&mut r)] },
            5 => Op::Move { target: text(&mut r), to: at(&mut r) },
            6 => Op::Rotate { target: text(&mut r), rot },
            7 => Op::Set { target: text(&mut r), params: params(&mut r) },
            8 => Op::Label { target: text(&mut r), label: text(&mut r) },
            9 => Op::Note { label: text(&mut r), text: text(&mut r), at: at(&mut r) },
            _ => Op::Mem { target: text(&mut r), addr: u32::try_from(r.below(1 << 32)).unwrap(), words: vec![1; 20] },
        };
        if let Ok(p) = plan(&c, "\u{0}t", &[Line { line: 1, op }], &Limits::default(), &library()) {
            common::verify(&c, &p);
            c = p.circuit;
        }
    }
    // A file may hold positions a batch would not accept.
    let mut far = Circuit::new();
    for (x, y) in [(i32::MAX, i32::MAX), (i32::MIN, i32::MIN), (i32::MAX - 9, 0), (0, i32::MIN + 2)] {
        far.add_component(ComponentKind::flip_flop(bw_core::FlipFlopType::D), GridPos::new(x, y), Rotation::R90)
            .unwrap();
    }
    let far = extend(&far, "connect #0.Q #1.D\nconnect #1.Q #2.D\nconnect #2.Q #3.C\nconnect #0.Q #3.D");
    assert_eq!(far.nets().len(), 3);
    assert!(!bw_control::check(&far).text.is_empty() && !bw_control::status(&far).text.is_empty());
    show(&far, &ShowArgs { area: Some([i32::MAX, 0, i32::MAX, 5]), near: Some("#0".into()), ..ShowArgs::default() })
        .unwrap();
    let d = bw_control::diff(&Circuit::new(), &far);
    assert_eq!(d.counts.connected, 4);
    assert_eq!(bw_control::inverse_for(&Circuit::new(), &far, &far).unwrap().circuit.component_count(), 0);
}
