//! Helpers shared by the tests.

#![allow(dead_code, clippy::missing_panics_doc, clippy::unwrap_used, clippy::panic_in_result_fn)]

use std::path::PathBuf;

use bw_control::{Limits, Names, Part, Plan, plan};
use bw_core::{Circuit, Component, PinRef};
use bw_proto::ErrorInfo;

/// The built-in parts, as the app passes them.
pub fn library() -> Vec<Part<'static>> {
    bw_io::library::builtin().iter().map(|e| Part { key: &e.key, table: &e.file.table, root: e.file.root }).collect()
}

/// Plans a batch written as text; also checks what must always hold.
pub fn batch(c: &Circuit, text: &str) -> Result<Plan, ErrorInfo> {
    let ops = bw_proto::lines::parse(text).unwrap_or_else(|e| panic!("{e}"));
    let before = c.clone();
    let result = plan(c, "", &ops, &Limits::default(), &library());
    assert!(c.content_eq(&before), "the circuit itself must not change");
    if let Ok(p) = &result {
        verify(c, p);
    }
    result
}

/// Replaying the edits gives exactly the planned circuit.
pub fn verify(c: &Circuit, p: &Plan) {
    let mut replay = c.clone();
    for e in &p.edits {
        replay.apply(e).unwrap();
    }
    assert!(replay.content_eq(&p.circuit) && replay.next_id() == p.circuit.next_id());
    p.circuit.check().unwrap();
}

/// A circuit from a batch that must work.
pub fn build(text: &str) -> Circuit {
    extend(&Circuit::new(), text)
}

pub fn extend(c: &Circuit, text: &str) -> Circuit {
    batch(c, text).unwrap_or_else(|e| panic!("line {:?}: {e} ({:?})", e.line, e.hint)).circuit
}

pub fn example(name: &str) -> Circuit {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples").join(format!("{name}.bitwerk"));
    bw_io::load_from_path(&path).unwrap().circuit
}

pub const EXAMPLES: [&str; 5] = ["all-components", "bus-contention", "flipflops-memory", "half-adder", "macros-demo"];

pub fn strings(list: &str) -> Vec<String> {
    list.split_whitespace().map(str::to_owned).collect()
}

pub const HALF_ADDER: &str = "
add switch A at 0,0
add switch B at 0,6
add xor X1 at 12,0
add and U1 at 12,8
add led S at 24,1
add led C at 24,9
connect A.out X1.in0
connect B.out X1.in1
connect A.out U1.in0
connect B.out U1.in1
connect X1.out S.in0
connect U1.out C.in0
";

/// A small random number generator (splitmix64): the same numbers on every
/// run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// 0 … n − 1.
    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n.max(1) as u64).unwrap()
    }

    pub fn pick<'a, T>(&mut self, all: &'a [T]) -> &'a T {
        &all[self.below(all.len())]
    }

    /// A coordinate from `lo` to `hi`.
    pub fn between(&mut self, lo: i32, hi: i32) -> i32 {
        lo + i32::try_from(self.below(usize::try_from(hi - lo + 1).unwrap())).unwrap()
    }
}

/// A random operation on `c`: mostly sensible, sometimes wrong.
pub fn random_op(r: &mut Rng, c: &Circuit, wrong: bool) -> String {
    const KINDS: [&str; 14] = [
        "and",
        "nand",
        "xor",
        "not",
        "switch",
        "clock",
        "led",
        "tristate",
        "dff",
        "rom",
        "numeric",
        "vcc",
        "half-adder",
        "ram",
    ];
    const WRONG: [&str; 5] = [
        "delete NOPE",
        "add foo Z1 at 0,0",
        "connect U1.in0 U1.in0",
        "move U1 to 9999999,0",
        "add and bad.label at 0,0",
    ];
    const SETTINGS: [&str; 9] = [
        "inputs=3",
        "inputs=2",
        "inputs=5",
        "type=nor",
        "on=1",
        "data=4",
        "bits=8",
        "preset_clear=0",
        "trigger=falling",
    ];
    if wrong && r.below(25) == 0 {
        return (*r.pick(&WRONG)).to_owned();
    }
    let names = Names::new(c);
    let all: Vec<&Component> = c.components().collect();
    let add = all.len() < 3 || r.below(if all.len() < 25 { 3 } else { 12 }) == 0;
    if add {
        let rot = r.pick(&[0, 90, 180, 270]);
        let (kind, x, y) = (r.pick(&KINDS), r.between(-30, 30), r.between(-30, 30));
        return format!("add {kind} U{} at {x},{y} rot {rot}", c.next_id().0);
    }
    let name = |r: &mut Rng| names.of(r.pick(&all).id);
    let pin = |r: &mut Rng| {
        let k = r.pick(&all);
        if k.kind.pin_count() == 0 {
            return names.of(k.id);
        }
        let pin = u8::try_from(r.below(usize::from(k.kind.pin_count()))).unwrap();
        names.pin(PinRef { component: k.id, pin })
    };
    let point = |r: &mut Rng| format!("{},{}", r.between(-30, 30), r.between(-30, 30));
    match r.below(16) {
        0..=6 => format!("connect {} {}", pin(r), pin(r)),
        7 => format!("connect {} {} via {} {}", pin(r), pin(r), point(r), point(r)),
        8 | 9 => format!("disconnect {}", pin(r)),
        10 | 11 => format!("move {} to {}", name(r), point(r)),
        12 => match r.below(4) {
            0 => format!("rotate {} {}", name(r), r.pick(&[0, 90, 180, 270])),
            1 => format!("color {} red", name(r)),
            2 => format!("label {} V{}", name(r), r.below(1000)),
            _ => format!("note T{} \"hi\" at {}", r.below(1000), point(r)),
        },
        13 | 14 => format!("set {} {}", name(r), r.pick(&SETTINGS)),
        _ => format!("delete {}", name(r)),
    }
}

/// A circuit grown by random operations; the ones that are refused are left
/// out. Every step is checked by [`batch`].
pub fn random_circuit(r: &mut Rng, steps: usize) -> Circuit {
    let mut c = Circuit::new();
    for _ in 0..steps {
        if let Ok(p) = batch(&c, &random_op(r, &c, false)) {
            c = p.circuit;
        }
    }
    c
}
