//! Truth tables, benches and behaviour comparisons.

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

use std::time::Duration;

use bw_control::{ErrorInfo, Names, TestLimits, behaviour_diff, bench, table};
use bw_core::{Circuit, ComponentKind, GateOp};
use bw_proto::{BenchStep, ErrorCode};
use common::{EXAMPLES, HALF_ADDER, build, example, extend, library, strings};

const LIMITS: TestLimits =
    TestLimits { rows: 4096, time: Duration::from_mins(1), outputs: 64, ticks: 1_000_000, steps: 10_000 };

/// The columns of a truth table as strings.
fn columns(c: &Circuit, inputs: &str, outputs: &str) -> Vec<String> {
    let t = table(c, &strings(inputs), &strings(outputs), None, &LIMITS).unwrap_or_else(|e| panic!("{e}"));
    t.data.outputs.into_iter().map(|c| c.values).collect()
}

fn refused(c: &Circuit, inputs: &str, outputs: &str) -> ErrorInfo {
    table(c, &strings(inputs), &strings(outputs), None, &LIMITS).unwrap_err()
}

fn steps(text: &str) -> Vec<BenchStep> {
    bw_proto::lines::parse_bench(text).unwrap()
}

/// A part with a labelled switch on every input and an LED on every output.
fn on_the_bench(part: &str) -> (Circuit, Vec<String>, Vec<String>) {
    let c = build(&format!("add {part} U at 40,0"));
    let names = Names::new(&c);
    let kind = c.component(c.find_label("U").unwrap()).unwrap().kind;
    let pins = names.pin_names(&kind);
    let (ins, outs) = pins.split_at(usize::from(kind.input_count()));
    let mut text = String::new();
    for (i, p) in ins.iter().enumerate() {
        text += &format!("add switch i_{p} at 0,{}\nconnect i_{p} U.{p}\n", 4 * i);
    }
    for (i, p) in outs.iter().enumerate() {
        text += &format!("add led o_{p} at 80,{}\nconnect U.{p} o_{p}\n", 4 * i);
    }
    let named = |v: &[String], prefix: &str| v.iter().map(|p| format!("{prefix}_{p}")).collect();
    (extend(&c, &text), named(ins, "i"), named(outs, "o"))
}

#[test]
fn half_adder_and_expectations() {
    let c = build(HALF_ADDER);
    assert_eq!(columns(&c, "A B", "S C X1.out U1.in0 A"), ["0110", "0001", "0110", "0011", "0011"]);
    assert_eq!(columns(&c, "B.out", "S"), ["01"], "A keeps its level");
    let run = |expect: &str| table(&c, &strings("A B"), &strings("S C"), Some(&strings(expect)), &LIMITS);
    let t = run("0110 0001").unwrap();
    assert_eq!(t.data.passed, Some(true));
    assert_eq!(t.text, "Passed: all 4 rows as expected.\n");
    assert_eq!(run("01-0 ---1").unwrap().data.passed, Some(true));
    let t = run("0110 0111").unwrap();
    assert_eq!((t.data.passed, t.data.wrong_count), (Some(false), 2));
    assert!(t.text.contains("A B=01: C is 0, expected 1"), "{}", t.text);
    assert!(run("011 0001").unwrap_err().message.contains("3 values expected for S, but the table has 4 rows"));
    assert!(run("0110").is_err() && run("0120 0001").is_err());
}

/// The same table computed from the gates directly.
#[test]
fn every_gate() {
    for (word, op) in ["and", "or", "nand", "nor", "xor", "xnor"].into_iter().zip(GateOp::ALL) {
        for (width, word) in [(2, word.to_owned()), (4, word.to_owned())] {
            let (c, ins, outs) = on_the_bench(&word);
            let c = if width == 2 {
                c
            } else {
                extend(
                    &c,
                    "set U inputs=4\nadd switch i_in2 at 0,30\nadd switch i_in3 at 0,40\nconnect i_in2 U.in2\nconnect i_in3 U.in3",
                )
            };
            let mut ins = ins;
            ins.extend((2..width).map(|i| format!("i_in{i}")));
            let t = table(&c, &ins, &outs, None, &LIMITS).unwrap().data;
            let expected: String = (0..1u32 << width)
                .map(|row| if op.eval((0..width).map(|b| row >> b & 1 == 1)) { '1' } else { '0' })
                .collect();
            assert_eq!(t.outputs[0].values, expected, "{word} {width}");
        }
    }
}

#[test]
fn library_parts() {
    let check = |part: &str, f: &dyn Fn(u32, usize) -> u32, outputs: usize| {
        let (c, ins, outs) = on_the_bench(part);
        // Lowest pin = lowest bit.
        let ins: Vec<String> = ins.into_iter().rev().collect();
        let t = table(&c, &ins, &outs, None, &LIMITS).unwrap_or_else(|e| panic!("{part}: {e}")).data;
        for row in 0..1u32 << ins.len() {
            let got =
                t.outputs.iter().enumerate().fold(0, |v, (k, o)| {
                    v | u32::from(o.values.as_bytes()[usize::try_from(row).unwrap()] == b'1') << k
                });
            assert_eq!(got, f(row, outputs), "{part} row {row:b}");
        }
    };
    check("half-adder", &|v, _| (v & 1) + (v >> 1 & 1), 2);
    check("full-adder", &|v, _| (v & 1) + (v >> 1 & 1) + (v >> 2 & 1), 2);
    check("adder-4", &|v, _| (v & 15) + (v >> 4 & 15) + (v >> 8 & 1), 5);
    check("decoder-3to8", &|v, _| if v & 8 == 0 { 0 } else { 1 << (v & 7) }, 8);
    check("and-6", &|v, _| u32::from(v == 63), 1);
    check("hex-inverter", &|v, _| !v & 63, 6);
}

/// One inverter of a package feeding another one is not a feedback loop.
#[test]
fn a_package_may_feed_itself() {
    let c = build(
        "add hex-inverter U at 20,0\nadd switch A at 0,0\nadd led Y at 40,0\nconnect A U.1A\nconnect U.1Y U.2A\nconnect U.2Y Y",
    );
    assert_eq!(columns(&c, "A", "Y"), ["01"]);
}

#[test]
fn displays() {
    let c = build(
        "add switch A at 0,0\nadd switch B at 0,4\nadd numeric N at 20,0 bits=2 format=dec\nadd sevenseg D at 40,0\n\
         connect A N.D1\nconnect B N.D0\nadd vcc V at 0,20\nadd not I at 10,20\nconnect A I.in0\n\
         connect V D.a\nconnect V D.b\nconnect V D.c\nconnect I.out D.d\nconnect I.out D.e\nconnect I.out D.f\nadd gnd G at 0,30\nconnect G D.g",
    );
    // A = 0: 0 (a to f); A = 1: 7 (a, b, c).
    assert_eq!(columns(&c, "A B", "N D N.D1"), ["0,1,2,3", "0,0,7,7", "0011"]);
    let run = |e: &str| table(&c, &strings("A B"), &strings("N"), Some(&[e.to_owned()]), &LIMITS);
    assert_eq!(run("0,1,2,3").unwrap().data.passed, Some(true));
    assert_eq!(run("0 0x1 0b10 4").unwrap().data.wrong_count, 1);
}

#[test]
fn unconnected_and_bus_values() {
    let c = build(
        "add switch E at 0,0\nadd vcc V at 0,5\nadd tristate T at 10,0\nconnect V T.IN\nconnect E T.EN\nadd led L at 20,0\nadd and G at 20,9\nconnect E G.in0",
    );
    assert_eq!(columns(&c, "E", "T.OUT L G.out G.in1"), ["Z1", "ZZ", "0X", "ZZ"]);
}

#[test]
fn what_a_table_refuses() {
    let c = build(HALF_ADDER);
    assert!(refused(&c, "A A", "S").message.contains("twice"));
    let e = refused(&c, "U1", "S");
    assert!(e.message.contains("must be a switch") && e.hint.unwrap().contains("A and B"));
    assert_eq!(refused(&c, "A Z", "S").code, ErrorCode::NotFound);
    assert_eq!(refused(&c, "", "S").code, ErrorCode::Invalid);
    let many: String = (0..13).map(|i| format!("add switch S{i} at 0,{}\n", 4 * i)).collect();
    let e = refused(&extend(&Circuit::new(), &many), &(0..13).map(|i| format!("S{i} ")).collect::<String>(), "S0");
    assert!(e.code == ErrorCode::TooLarge && e.hint.unwrap().contains("12 inputs"));
    // What remembers.
    let c = build(
        "add switch D at 0,0\nadd dff F at 10,0\nadd led Q at 30,0\nconnect D F.D\nconnect F.Q Q\nadd not N at 10,20\nadd led M at 20,20\nconnect D N.in0\nconnect N.out M",
    );
    let e = refused(&c, "D", "Q");
    assert!(
        e.code == ErrorCode::Unsupported && e.message.contains("a flip-flop (F)") && e.hint.unwrap().contains("bench")
    );
    assert_eq!(columns(&c, "D", "M"), ["10"], "the flip-flop does not matter for M");
    let (counter, ins, outs) = on_the_bench("counter-4");
    let e = table(&counter, &ins, &outs, None, &LIMITS).unwrap_err();
    assert!(e.message.contains("inside U"), "{e}");
    let latch = build(
        "add switch S at 0,0\nadd switch R at 0,10\nadd nor P at 10,0\nadd nor Q at 10,10\nconnect R P.in0\nconnect S Q.in1\nconnect P.out Q.in0\nconnect Q.out P.in1",
    );
    let e = refused(&latch, "S R", "P");
    assert!(e.message.contains("feedback loop through") && e.message.contains('P') && e.message.contains('Q'), "{e}");
}

#[test]
fn faults_are_named_and_others_do_not_matter() {
    let c = example("bus-contention");
    let e = table(&c, &strings("#0 #1 #2"), &strings("#5"), None, &LIMITS).unwrap_err();
    assert!(e.message.starts_with("with #0=0 #1=0 #2=1: bus conflict: #3 and #4"), "{e}");
    // A ring oscillator beside the circuit under test, joined to it by a
    // wire through one of its pins.
    let c = build(HALF_ADDER);
    let c = extend(
        &c,
        "add nand R at 0,40\nconnect R.out R.in0\nconnect A.out R.in1\nadd vcc V at -9,40\nadd nand K at 20,40\nconnect K.out K.in0\nconnect V K.in1",
    );
    assert_eq!(columns(&c, "A B", "S C"), ["0110", "0001"]);
}

/// Both outputs on a bus count, whichever has the lower number.
#[test]
fn a_bus_depends_on_all_its_drivers() {
    let c = build(
        "add switch E at 0,0\nadd switch A at 0,5\nadd not N at 4,20\nadd tristate T at 10,0\nadd tristate V at 10,10\n\
         add dff F at 0,30\nadd led L at 20,0\nconnect A T.IN\nconnect E T.EN\nconnect E N.in0\nconnect N.out V.EN\n\
         connect F.Q V.IN\nconnect T.OUT V.OUT\nconnect T.OUT L",
    );
    assert!(refused(&c, "E A", "L").message.contains("a flip-flop (F)"));
    let c = extend(&c, "delete F\nadd vcc K at 0,30\nconnect K V.IN");
    assert_eq!(columns(&c, "E A", "L"), ["1101"]);
}

#[test]
fn examples_do_not_panic() {
    for name in EXAMPLES {
        let c = example(name);
        let of = |f: &dyn Fn(&ComponentKind) -> bool| {
            c.components().filter(|k| f(&k.kind)).map(|k| format!("#{}", k.id.0)).take(6).collect::<Vec<_>>()
        };
        let ins = of(&|k| matches!(k, ComponentKind::Switch { .. }));
        let outs = of(&|k| matches!(k, ComponentKind::Led | ComponentKind::Numeric { .. }));
        let _ = table(&c, &ins, &outs, None, &LIMITS);
        let mut all = steps("tick 40");
        all.extend(
            outs.iter()
                .map(|o| BenchStep::Expect { values: vec![bw_proto::Param { key: o.clone(), value: "-".into() }] }),
        );
        let _ = bench(&c, &all, &LIMITS);
    }
}

#[test]
fn a_counter_on_the_bench() {
    let (c, _, _) = on_the_bench("counter-4");
    let mut text = String::from("set i_EN on\nset i_CLR on\nset i_CLR off\nexpect o_Q0=0 o_Q1=0 o_Q2=0 o_Q3=0\n");
    for n in 1..=16u32 {
        text += "set i_CLK on\nset i_CLK off\n";
        let bits: Vec<String> = (0..4).map(|b| format!("o_Q{b}={}", n >> b & 1)).collect();
        text += &format!("expect {}\n", bits.join(" "));
    }
    let r = bench(&c, &steps(&text), &LIMITS).unwrap();
    assert!(r.data.passed && r.data.checked == 68, "{}", r.text);
    // A wrong expectation in the middle: step and history.
    let r = bench(&c, &steps(&text.replacen("o_Q0=1 o_Q1=1", "o_Q0=1 o_Q1=0", 1)), &LIMITS).unwrap();
    let d = &r.data;
    assert_eq!((d.passed, d.failed_step), (false, Some(13)));
    assert_eq!((d.wrong.len(), d.wrong[0].signal.as_str(), d.wrong[0].got.as_str()), (1, "o_Q1", "1"));
    assert!(r.text.contains("Failed at step 13") && r.text.contains("12: set i_CLK off"), "{}", r.text);
}

#[test]
fn clocks_tick() {
    let c = build(
        "add clock K at 0,0 half_period=2\nadd dff F at 10,0\nconnect K F.C\nconnect F.nQ F.D\nadd led L at 30,0\nconnect F.Q L",
    );
    let r = bench(
        &c,
        &steps("expect F=0 K=0\ntick 2\nexpect F=1 L=1 K=1\ntick 4\nexpect F.Q=0 F.nQ=1\ntick\nexpect L=0"),
        &LIMITS,
    );
    let r = r.unwrap();
    assert!(r.data.passed && r.data.ticks == 7, "{}", r.text);
    let e = bench(&c, &steps("tick 1\nset K on"), &LIMITS).unwrap_err();
    assert!(e.message.starts_with("step 2: K is a clock") && e.hint.unwrap().contains("tick"));
    assert!(bench(&c, &steps("tick 1\nexpect F.x=1"), &LIMITS).unwrap_err().message.contains("step 2: F has no pin x"));
    assert_eq!(bench(&c, &[], &LIMITS).unwrap_err().code, ErrorCode::Invalid);
    let short = TestLimits { ticks: 10, ..LIMITS };
    assert_eq!(bench(&c, &steps("tick 6\ntick 5"), &short).unwrap_err().code, ErrorCode::TooLarge);
    let none = TestLimits { time: Duration::ZERO, ..LIMITS };
    assert_eq!(bench(&c, &steps("tick 6"), &none).unwrap_err().code, ErrorCode::Timeout);
    let r = bench(&c, &steps("tick 6"), &LIMITS).unwrap();
    assert!(r.text.contains("nothing was checked"));
}

#[test]
fn behaviour_shows_only_rows_that_differ() {
    let a = build(HALF_ADDER);
    let same = extend(&a, "move U1 to 12,30\nlabel S SUM");
    let d = behaviour_diff(&a, &same, &LIMITS).unwrap();
    assert!(d.data.changed.is_empty() && d.data.rows == 4, "{}", d.text);
    let or = extend(&a, "set X1 type=or");
    let d = behaviour_diff(&a, &or, &LIMITS).unwrap().data;
    assert_eq!((d.inputs, d.outputs), (strings("A B"), strings("S C")));
    assert_eq!(d.changed.len(), 1);
    assert_eq!(
        (d.changed[0].inputs.as_str(), &d.changed[0].before, &d.changed[0].after),
        ("11", &strings("0 1"), &strings("1 1"))
    );
    let more = extend(&a, "add switch D at 0,20\nset U1 inputs=3\nconnect D U1.in2");
    let e = behaviour_diff(&a, &more, &LIMITS).unwrap_err();
    assert!(e.message.contains("D is not a switch before the change"), "{e}");
    assert_eq!(behaviour_diff(&a, &Circuit::new(), &LIMITS).unwrap_err().code, ErrorCode::Unsupported);
}

#[test]
fn library_lookup_is_by_key_or_name() {
    let all = library();
    let find = |t: &str| bw_control::kinds(&Circuit::new(), &all, &[t.to_owned()]).map(|a| a.data[0].word.clone());
    assert_eq!(find("builtin/adder-4").unwrap(), "adder-4");
    assert_eq!(find("4-bit adder").unwrap(), "adder-4");
    assert!(find("adder-5").unwrap_err().hint.unwrap().contains("adder-4"));
}
