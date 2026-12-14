use super::*;

fn one(text: &str) -> Op {
    let mut ops = parse(text).unwrap();
    assert_eq!(ops.len(), 1, "{text}");
    ops.remove(0).op
}

fn error(text: &str) -> String {
    parse(text).unwrap_err().to_string()
}

/// Small deterministic generator (xorshift), so failures can be repeated.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }

    fn int(&mut self) -> i32 {
        match self.below(4) {
            0 => i32::MIN,
            1 => i32::MAX,
            _ => i32::try_from(self.below(200)).unwrap() - 100,
        }
    }

    fn point(&mut self) -> [i32; 2] {
        [self.int(), self.int()]
    }

    fn text(&mut self) -> String {
        const CHARS: &[char] =
            &['a', 'Z', '0', ' ', '\t', '\n', '\r', '"', '\'', '\\', '#', '=', ',', '-', 'é', '漢', '\u{2028}', '\0'];
        (0..self.below(8)).map(|_| CHARS[self.below(CHARS.len())]).collect()
    }

    fn name(&mut self) -> String {
        self.pick(&["U1", "A.out", "#42", "at", "to", "via", "rot", "write", "#", "two words", "'q", "x\"y"]).into()
    }

    /// A label is never the word `at`, which marks a forgotten one.
    fn label(&mut self) -> String {
        self.pick(&["U1", "_x9", "#", "to", "rot", "spaced label"]).into()
    }

    fn params(&mut self, min: usize) -> Vec<Param> {
        (0..min + self.below(3))
            .map(|_| Param { key: self.pick(&["inputs", "at", "a b"]).into(), value: self.text() })
            .collect()
    }

    fn op(&mut self) -> Op {
        let rot = [0, 90, 180, 270][self.below(4)];
        match self.below(11) {
            0 => Op::Add { kind: self.name(), label: self.label(), at: self.point(), rot, params: self.params(0) },
            1 => {
                let via = (0..self.below(4)).map(|_| self.point()).collect();
                Op::Connect { from: self.name(), to: self.name(), via }
            }
            2 => Op::Disconnect { pin: self.name() },
            3 => Op::Delete { targets: (0..=self.below(4)).map(|_| self.name()).collect() },
            4 => Op::Move { target: self.name(), to: self.point() },
            5 => Op::Rotate { target: self.name(), rot },
            6 => Op::Set { target: self.name(), params: self.params(1) },
            7 => Op::Label { target: self.name(), label: self.label() },
            8 => Op::Color { target: self.name(), color: self.name() },
            9 => Op::Note { label: self.label(), text: self.text(), at: self.point() },
            _ => {
                let words = (0..=self.below(5)).map(|_| (self.next() & 0xFFFF) as u16).collect();
                Op::Mem { target: self.name(), addr: (self.next() & 0xFFFF_FFFF) as u32, words }
            }
        }
    }
}

#[test]
fn any_operation_survives_the_round_trip() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..20_000 {
        let op = rng.op();
        let text = op.to_string();
        assert!(!text.contains('\n'), "{text:?}");
        assert_eq!(parse(&text), Ok(vec![Line { line: 1, op }]), "{text:?}");
    }
}

#[test]
fn any_input_is_read_without_a_panic() {
    const PIECES: &[&str] = &[
        "add",
        "connect",
        "disconnect",
        "delete",
        "move",
        "rotate",
        "set",
        "label",
        "color",
        "note",
        "mem",
        "write",
        "tick",
        "expect",
        "at",
        "to",
        "via",
        "rot",
        "U1",
        "#42",
        "#",
        "-4,3",
        "4,",
        ",",
        ",,",
        "0x",
        "0x00",
        "FFFFF",
        "99999999999",
        "=",
        "a=b",
        "\"",
        "\\",
        "'",
        " ",
        " ",
        " ",
        " ",
        "\t",
        "\n",
        "\r\n",
        "\0",
        "é",
        "\u{feff}",
        "\u{2028}",
        "on",
        "90",
        "+1",
        "0x+1",
    ];
    let mut rng = Rng(42);
    for _ in 0..50_000 {
        let text: String = (0..rng.below(14)).map(|_| rng.pick(PIECES)).collect();
        // What is accepted must mean the same when written again.
        if let Ok(ops) = parse(&text) {
            let again = parse(&format(&ops)).unwrap();
            assert!(ops.iter().map(|l| &l.op).eq(again.iter().map(|l| &l.op)), "{text:?}");
        }
        if let Ok(steps) = parse_bench(&text) {
            let written: Vec<String> = steps.iter().map(ToString::to_string).collect();
            assert_eq!(parse_bench(&written.join("\n")), Ok(steps), "{text:?}");
        }
    }
}

#[test]
fn the_documented_batch_is_read() {
    let ops = parse(
        "# a gate\n\nadd switch A at 0,0\r\n  add nand U1 at 12, -3 rot 90 inputs=3  # trailing\n\
         connect A.out U1.in0 via 4,0 4, 3\ndelete #42, U2 U3\nmove U1 20,3\n",
    )
    .unwrap();
    let lines: Vec<u32> = ops.iter().map(|l| l.line).collect();
    assert_eq!(lines, [3, 4, 5, 6, 7]);
    let param = Param { key: "inputs".into(), value: "3".into() };
    let add = Op::Add { kind: "nand".into(), label: "U1".into(), at: [12, -3], rot: 90, params: vec![param] };
    assert_eq!(ops[1].op, add);
    assert_eq!(ops[2].op, Op::Connect { from: "A.out".into(), to: "U1.in0".into(), via: vec![[4, 0], [4, 3]] });
    assert_eq!(ops[3].op, Op::Delete { targets: vec!["#42".into(), "U2".into(), "U3".into()] });
    assert_eq!(ops[4].op, Op::Move { target: "U1".into(), to: [20, 3] });
}

#[test]
fn numbers_texts_and_memory_words() {
    assert_eq!(one("label #42 U7"), Op::Label { target: "#42".into(), label: "U7".into() });
    let note = Op::Note { label: "N1".into(), text: "say \"hi\" # C:\\x\n".into(), at: [0, -4] };
    assert_eq!(one(r#"note N1 "say \"hi\" # C:\x\n" at 0,-4"#), note);
    let mem = Op::Mem { target: "RAM1".into(), addr: 0, words: vec![0x1F, 0x2A] };
    assert_eq!(one("mem RAM1 0x00 1F 0x2a"), mem);
    assert_eq!(one("mem write RAM1 0x00 1F 2A"), mem);
    assert_eq!(one("mem write 0x00 1"), Op::Mem { target: "write".into(), addr: 0, words: vec![1] });
}

#[test]
fn errors_name_the_line_and_what_was_expected() {
    assert_eq!(
        error("add led Y at 0,0\n\nadd nand at 12,3"),
        "line 3: expected a label such as U1, found `at` (write: add nand U1 at 12,3 [rot 90] [inputs=3])"
    );
    for (text, expected) in [
        ("frobnicate U1", "expected add, connect"),
        ("add nand U1", "expected `at` and a position, found the end of the line"),
        ("add nand U1 at 1.5,2", "found `1.5,2`"),
        ("add nand U1 at 99999999999,2", "a position such as"),
        ("add nand U1 at 1,2 inputs 3", "a setting such as inputs=3, found `inputs`"),
        ("rotate U1 45", "0, 90, 180 or 270"),
        ("connect A.out", "a second pin"),
        ("connect A.out U1.in0 via", "a position"),
        ("note N1 hello world at 0,0", "in double quotes, found `world`"),
        ("note N1 \"hello at 0,0", "closing double quote"),
        ("note N1 'hello' at 0,0", "double quotes (\") around text, not single quotes"),
        ("mem RAM1 16 1F", "an address such as 0x1F, found `16`"),
        ("mem RAM1 0x00 12345", "from 0 to FFFF"),
        ("move U1 to 1,2 3", "the end of the line, found `3`"),
        ("delete ,", "a component such as"),
    ] {
        let message = error(text);
        assert!(message.contains(expected), "{text}: {message}");
        assert!(message.starts_with("line 1: "), "{message}");
    }
}

#[test]
fn a_batch_is_limited() {
    let text = "delete U1\n".repeat(MAX_OPS);
    assert_eq!(parse(&text).unwrap().len(), MAX_OPS);
    assert!(error(&(text + "delete U1")).starts_with("line 501: too many operations"));
}

#[test]
fn bench_steps() {
    let steps = parse_bench("set A on\n# clock\nset B 0\ntick\ntick 3\nexpect Q0=1 Q1=z\n").unwrap();
    let value = |key: &str, value: &str| Param { key: key.into(), value: value.into() };
    assert_eq!(
        steps,
        [
            BenchStep::Set { target: "A".into(), on: true },
            BenchStep::Set { target: "B".into(), on: false },
            BenchStep::Tick { count: 1 },
            BenchStep::Tick { count: 3 },
            BenchStep::Expect { values: vec![value("Q0", "1"), value("Q1", "Z")] },
        ]
    );
    for (text, expected) in [
        ("set A maybe", "on or off"),
        ("tick 0", "at least 1"),
        ("tick 3 4", "the end of the line"),
        ("expect", "a setting"),
        ("expect Q0=2", "0, 1, Z or X, found `Q0=2`"),
        ("wait 3", "set, tick or expect"),
    ] {
        let message = parse_bench(text).unwrap_err().to_string();
        assert!(message.contains(expected), "{text}: {message}");
    }
}
