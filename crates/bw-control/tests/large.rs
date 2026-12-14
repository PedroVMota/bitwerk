//! A large circuit: everything must stay quick. Prints the times; the limits
//! are generous, for a busy machine. An unoptimised build uses a smaller
//! circuit. For 100,000 components and real numbers:
//!
//! ```sh
//! cargo test --release -p bw-control --test large -- --nocapture
//! ```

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

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use bw_control::{Limits, TestLimits, bench, check, describe, diff, inverse_for, plan, show, status, table};
use bw_core::{Edit, stress};
use bw_proto::{BenchStep, Param, ShowArgs};
use common::{extend, strings, verify};

fn timed<T>(what: &str, max: u64, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = f();
    let took = start.elapsed();
    println!("{what}: {took:?}");
    assert!(took < Duration::from_secs(max), "{what} took {took:?}");
    result
}

#[test]
fn a_large_circuit_stays_quick() {
    let mut c = stress::generate(if cfg!(debug_assertions) { 10_000 } else { 100_000 }).unwrap();
    let ids: Vec<_> = c.components().map(|k| k.id).collect();
    for &id in ids.iter().step_by(2) {
        c.apply(&Edit::SetLabel(id, Some(format!("L{}", id.0).into()))).unwrap();
    }
    let all = ShowArgs::default();
    timed("clone", 10, || c.clone());
    timed("status", 10, || status(&c));
    let first = timed("show, first page", 10, || show(&c, &all).unwrap());
    let last = first.data.lines - 10;
    timed("show, last page", 10, || show(&c, &ShowArgs { from: last, ..all.clone() }).unwrap());
    timed("show, area", 10, || show(&c, &ShowArgs { area: Some([100, 100, 60, 40]), ..all.clone() }).unwrap());
    timed("show, near", 10, || show(&c, &ShowArgs { near: Some("L1000".into()), ..all.clone() }).unwrap());
    timed("describe", 10, || describe(&c, "L1000", None).unwrap());
    timed("unknown name", 10, || describe(&c, "L1000000", None).unwrap_err());
    timed("check", 60, || check(&c));

    let limits = Limits { time: Duration::from_mins(2), ..Limits::default() };
    let planned = |text: &str| plan(&c, "", &bw_proto::lines::parse(text).unwrap(), &limits, &[]).unwrap();
    let small = timed("plan, 2 operations", 20, || planned("add led Y at 5,-20\nconnect L0.out Y"));
    let mut text = String::new();
    for i in 0..160 {
        let x = 10 + 16 * i;
        let _ = writeln!(text, "add nand N{i} at {x},-{}", 10 + i % 7);
        let _ = writeln!(text, "connect L{}.out N{i}.in0", 2 * i);
        let _ = writeln!(text, "connect L{}.out N{i}.in1", 2 * i + 640);
    }
    let big = timed("plan, 480 operations", 120, || planned(&text));
    verify(&c, &big);
    let d = timed("diff, small change", 20, || diff(&c, &small.circuit));
    assert_eq!((d.counts.added, d.counts.connected), (1, 1));
    let d = timed("diff, large change", 20, || diff(&c, &big.circuit));
    assert_eq!((d.counts.added, d.counts.connected), (160, 320));
    assert!(timed("diff, same", 20, || diff(&c, &c)).is_empty());
    let empty = bw_core::Circuit::new();
    let d = timed("diff, everything", 60, || diff(&empty, &c));
    assert_eq!(d.counts.added, c.component_count());
    let now = extend(&big.circuit, "add led MINE at 0,-60");
    let u = timed("undo only the AI's", 60, || inverse_for(&c, &big.circuit, &now).unwrap());
    assert_eq!(u.circuit.component_count(), c.component_count() + 1);

    let tested =
        extend(&c, "add switch A at 0,-40\nadd not N at 10,-40\nadd led Q at 20,-40\nconnect A N.in0\nconnect N.out Q");
    let t = timed("table", 60, || table(&tested, &strings("A"), &strings("Q"), None, &TestLimits::default()).unwrap());
    assert_eq!(t.data.outputs[0].values, "10");
    let steps = [
        BenchStep::Tick { count: 20 },
        BenchStep::Expect { values: vec![Param { key: "Q".into(), value: "1".into() }] },
    ];
    let limits = TestLimits { time: Duration::from_mins(1), ..TestLimits::default() };
    assert!(timed("bench, 20 ticks", 60, || bench(&tested, &steps, &limits).unwrap()).data.passed);
}
