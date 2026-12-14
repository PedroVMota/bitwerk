//! Status, listings, descriptions, types and checks.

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

use bw_control::check::FindingKind;
use bw_control::look::Description;
use bw_control::{check, describe, kinds, names::Names, read, show, status};
use bw_core::{Circuit, ComponentKind, Edit, GridPos, PinRef, Rotation};
use bw_proto::{ErrorCode, MAX_REPLY_TEXT, ShowArgs};
use bw_sim::{Netlist, SimState};
use common::{EXAMPLES, HALF_ADDER, build, example, extend, library, strings};

fn listing(c: &Circuit, args: ShowArgs) -> String {
    show(c, &args).unwrap().text
}

#[test]
fn status_counts() {
    let s = status(&build(HALF_ADDER));
    assert_eq!((s.data.components, s.data.nets, s.data.labelled, s.data.clocked), (6, 4, 6, 0));
    assert_eq!(s.data.bounds, Some([0, 0, 26, 12]));
    assert_eq!(s.data.types["switch"], 2);
    assert_eq!(status(&Circuit::new()).text, "The circuit is empty.\n");
    let s = status(&example("macros-demo"));
    assert!(s.data.macros.contains(&("decade-counter".to_owned(), 1)), "{:?}", s.data.macros);
    assert!(s.json()["components"].is_u64());
}

#[test]
fn show_filters() {
    let c = extend(&build(HALF_ADDER), "add led FAR at 500,500 rot 90\nnote N \"two words\" at 0,-5\ncolor FAR blue");
    let all = listing(&c, ShowArgs::default());
    for line in
        ["add led FAR at 500,500 rot 90", "note N \"two words\" at 0,-5", "color FAR blue", "connect X1.out S.in0"]
    {
        assert!(all.contains(line), "{all}");
    }
    let part = listing(&c, ShowArgs { area: Some([23, 0, 5, 5]), ..ShowArgs::default() });
    assert!(part.contains("add led S") && part.contains("connect X1.out S.in0") && !part.contains("add xor"), "{part}");
    let near = listing(&c, ShowArgs { near: Some("FAR".into()), ..ShowArgs::default() });
    assert!(near.contains("# 1 component, 0 nets of 8 components in all"), "{near}");
    let e = show(&c, &ShowArgs { near: Some("FARR".into()), ..ShowArgs::default() }).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(show(&c, &ShowArgs { area: Some([0, 0, 0, 5]), ..ShowArgs::default() }).is_err());
    let nothing = listing(&c, ShowArgs { from: 99, ..ShowArgs::default() });
    assert!(nothing.contains("There are only"), "{nothing}");
}

#[test]
fn pages_fit_together() {
    let c = bw_core::stress::generate(3000).unwrap();
    let mut from = 0;
    let (mut components, mut connections, mut pages) = (0, 0, 0);
    loop {
        let page = show(&c, &ShowArgs { from, ..ShowArgs::default() }).unwrap();
        assert!(page.text.len() <= MAX_REPLY_TEXT);
        components += page.data.components.len();
        connections += page.data.connections.len();
        pages += 1;
        match page.data.next {
            Some(next) => {
                assert!(next > from && page.text.contains(&format!("--from {next}")));
                from = next;
            }
            None => break,
        }
    }
    assert!(pages > 5);
    assert_eq!(components, c.component_count());
    let nets = c.nets();
    assert_eq!(connections, (0..nets.len()).map(|i| nets.net(i).len() - 1).sum::<usize>());
}

#[test]
fn inside_a_macro() {
    let c = example("macros-demo");
    let args = ShowArgs { in_macro: Some("decade-counter".into()), ..ShowArgs::default() };
    let text = listing(&c, args);
    assert!(
        text.contains("Inside the macro Decade counter") && text.contains("add in-tag") && text.contains("add jkff")
    );
    let e = show(&c, &ShowArgs { in_macro: Some("nope".into()), ..ShowArgs::default() }).unwrap_err();
    assert!(e.hint.unwrap().contains("decade-counter"));
}

#[test]
fn pin_names() {
    let c = build(
        "add dff F at 0,0\nadd ram M at 20,0 addr=4 data=2\nadd rom R at 40,0 addr=4 data=2\nadd sevenseg D at 60,0\nadd t-flip-flop T at 80,0",
    );
    let names = Names::new(&c);
    let list = |n: &str| names.pin_list(&c.component(names.component(n).unwrap()).unwrap().kind);
    assert_eq!(list("F"), "D, C, PRE, CLR, Q, nQ");
    assert_eq!(list("M"), "A0..A3, DI0, DI1, RW, nCS, DO0, DO1");
    assert_eq!(list("R"), "A0..A3, nCS, DO0, DO1");
    assert_eq!(list("T"), "T, C, CLR, Q, QN");
    for (text, pin) in [
        ("F.nQ", 5),
        ("F.nq", 5),
        ("F.out1", 5),
        ("F.in1", 1),
        ("F.clk", 1),
        ("M.nCS", 7),
        ("M.cs", 7),
        ("M.RW", 6),
        ("M.in7", 7),
        ("R.D1", 6),
        ("D.g", 6),
        ("D.in6", 6),
        ("T.out0", 3),
        ("T.qn", 4),
    ] {
        assert_eq!(names.resolve_pin(text).map(|p| p.pin), Ok(pin), "{text}");
    }
    for text in ["F.in4", "F.in01", "F.in+1", "M.D0", "F.", ".D", "F.D.D", "", "#", "#-1", "F.in99999"] {
        assert!(names.resolve_pin(text).is_err(), "{text}");
    }
    // Every pin answers to its name and its position, for every kind.
    for name in EXAMPLES {
        let c = example(name);
        let names = Names::new(&c);
        for k in c.components() {
            for pin in 0..k.kind.pin_count() {
                let p = PinRef { component: k.id, pin };
                let text = names.pin(p);
                assert!(text.is_ascii(), "{text}");
                assert_eq!(names.resolve_pin(&text), Ok(p), "{text}");
            }
        }
    }
}

#[test]
fn describes_components_nets_and_macros() {
    let c = extend(&build(HALF_ADDER), "add rom R at 50,0 addr=4\nmem R 0x09 AB");
    let mut sim = SimState::new(Netlist::compile(&c).unwrap(), &c);
    sim.reset().unwrap();
    let live = |id, k| sim.output(id, k);
    let d = describe(&c, "U1", Some(&live)).unwrap();
    assert!(d.text.contains("in0 (input, at 12,9) = 0: with A.out, X1.in0"), "{}", d.text);
    let Description::Component { pins, .. } = d.data else { panic!("not a component") };
    assert_eq!((pins.len(), pins[2].connected.clone()), (3, strings("C.in0")));
    let d = describe(&c, "R", None).unwrap();
    assert!(d.text.contains("1 of 16 words") && d.text.contains("0x08: 00 AB"), "{}", d.text);
    let d = describe(&c, "U1.in0", Some(&live)).unwrap();
    assert_eq!(d.text, "A.out drives X1.in0 and U1.in0; its value is 0.\n");
    assert!(describe(&c, "R.nCS", None).unwrap().text.contains("not connected"));
    let m = example("macros-demo");
    let d = describe(&m, "decade-counter", None).unwrap();
    assert!(matches!(d.data, Description::Macro { instances: 1, .. }) && d.text.contains("Datasheet"));
    let r = read(&c, &strings("S U1.out R.DO0"), &live).unwrap();
    assert_eq!(r.text, "S=0\nU1.out=0\nR.DO0=X\n");
}

#[test]
fn kinds_list_everything_that_can_be_added() {
    let parts = library();
    let all = kinds(&example("macros-demo"), &parts, &[]).unwrap();
    assert!(all.text.len() < MAX_REPLY_TEXT && all.text.contains("decade-counter"));
    let mut c = Circuit::new();
    for (i, k) in kinds(&c, &parts, &[]).unwrap().data.iter().enumerate() {
        let next = extend(&c, &format!("add {} K{i} at {},0", k.word, 20 * i));
        let placed = next.component(next.find_label(&format!("K{i}")).unwrap()).unwrap();
        assert_eq!(k.size, [placed.kind.size().0, placed.kind.size().1]);
        for (p, pin) in k.pins.iter().zip(0u8..) {
            let at = placed.pin_pos(pin).unwrap();
            assert_eq!([at.x - placed.pos.x, at.y - placed.pos.y], p.at, "{} {}", k.word, p.name);
        }
        c = next;
    }
    let found = bw_control::parts(&parts, Some("adder")).data;
    assert_eq!(found.len(), 3);
    assert!(bw_control::parts(&parts, Some("zzz")).data.is_empty());
    assert_eq!(kinds(&c, &parts, &strings("nand note dff")).unwrap().data.len(), 2);
    assert!(kinds(&c, &parts, &strings("nand2")).unwrap_err().hint.unwrap().contains("nand"));
}

fn found(c: &Circuit, kind: FindingKind) -> Vec<String> {
    check(c).data.findings.into_iter().filter(|f| f.kind == kind).map(|f| f.text).collect()
}

#[test]
fn check_finds_each_mistake() {
    use FindingKind::{Conflict, Overlap, Touching, Unconnected, Unlabelled, UselessWire, WireOverComponent};
    let c = build("add and U1 at 0,0\nadd led L at 20,0\nadd dff F at 0,20\nadd ram M at 40,0 addr=4 data=1");
    assert_eq!(
        found(&c, Unconnected),
        [
            "in0, in1 of U1 are not connected",
            "in0 of L is not connected",
            "D, C of F are not connected",
            "A0..A3 of M are not connected"
        ]
    );
    let c = build("add and U1 at 0,0\nadd and U2 at 2,2\nadd led L at 4,20\nadd not N at 0,20");
    assert_eq!(found(&c, Overlap), ["U1 overlaps U2"]);
    assert_eq!(found(&c, Touching), ["L.in0 and N.out touch, but are not connected"]);
    // Wires: without a driver, through a component, over a pin.
    let c = build("add and U1 at 0,0\nadd and U2 at 0,10\nconnect U1.in0 U2.in0");
    assert_eq!(found(&c, UselessWire), ["the wires at U1.in0 and U2.in0 have no output that drives them"]);
    let c = build("add switch A at 0,0\nadd and U1 at 10,-1\nadd led L at 30,0\nconnect A L via 2,1 30,1");
    assert_eq!(found(&c, WireOverComponent), ["the wire from A.out crosses U1"]);
    let c = build("add switch A at 0,0\nadd and U1 at 10,0\nadd led L at 30,0\nconnect A L via 10,1 10,-5 25,-5 25,1");
    assert_eq!(found(&c, Touching), ["the wire from A.out runs over U1.in0 without being connected to it"]);
    // Buses.
    let bus = "add switch A at 0,0\nadd tristate T at 10,0\nadd tristate V at 10,10\nconnect A T.IN\nconnect A V.IN\nconnect T.OUT V.OUT\n";
    let both = build(&format!("{bus}add switch E at 0,20\nconnect E T.EN\nconnect E V.EN"));
    assert_eq!(found(&both, Conflict), ["T and V drive the same net and are enabled by the same signal"]);
    let one = build(&format!(
        "{bus}add switch E at 0,20\nadd not N at 4,30\nconnect E T.EN\nconnect E N\u{2e}in0\nconnect N.out V.EN"
    ));
    assert!(found(&one, Conflict).is_empty());
    let on =
        build(&format!("{bus}add switch E at 0,20 on=1\nadd switch G at 0,30 on=1\nconnect E T.EN\nconnect G V.EN"));
    assert!(found(&on, Conflict)[0].contains("with the switches as they are"));
    let mut c = Circuit::new();
    c.add_component(ComponentKind::Led, GridPos::new(5, 6), Rotation::R0).unwrap();
    let f = check(&c);
    assert_eq!(found(&c, Unlabelled), ["1 component without a label: #0"]);
    assert_eq!(f.data.findings[0].area, [5, 6, 2, 2]);
    assert!(f.text.starts_with("1 problem, 1 remark."), "{}", f.text);
}

#[test]
fn check_stops_when_everything_is_on_one_spot() {
    let mut c = Circuit::new();
    for _ in 0..3000 {
        c.apply(&Edit::AddComponent { kind: ComponentKind::Not, pos: GridPos::new(0, 0), rotation: Rotation::R0 })
            .unwrap();
    }
    let f = check(&c);
    assert!(f.data.incomplete && f.text.len() < MAX_REPLY_TEXT);
}
