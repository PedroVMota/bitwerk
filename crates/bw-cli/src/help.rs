//! `bwerk help`, written for an AI: short, with examples that can be copied.

use std::fmt::Write as _;

struct Topic {
    name: &'static str,
    /// Heading in the overview.
    group: &'static str,
    usage: &'static str,
    short: &'static str,
    more: &'static str,
}

const TALK: &str = "Talk to the user";
const LOOK: &str = "Look";
const EDIT: &str = "Edit";
const TEST: &str = "Simulate and test";
const FILES: &str = "Files (the user must approve each one in bitwerk)";

const TOPICS: &[Topic] = &[
    Topic {
        name: "say",
        group: TALK,
        usage: "say \"text\" [--show U1,U2]",
        short: "send a chat message; --show highlights components",
        more: "Without a text it reads standard input. Use that for long texts and for text
with quotes, $ or backticks. Write component labels in square brackets: [U1].

  bwerk say \"I'll add the carry output.\"
  bwerk say --show U4 <<'EOF'
  The carry is at [U4].
  EOF",
    },
    Topic {
        name: "progress",
        group: TALK,
        usage: "progress \"text\"",
        short: "replace the text beside the working animation",
        more: "  bwerk progress \"Testing the counter\"",
    },
    Topic {
        name: "ask",
        group: TALK,
        usage: "ask \"question\" [--options \"a,b\"]",
        short: "ask the user; the answer is their next message",
        more: "Returns at once. End your turn after it. Options become buttons, separated by
commas; the user can also write another answer. Without a text it reads standard
input.

  bwerk ask \"Stop at 9 or at 15?\" --options \"9,15\"",
    },
    Topic {
        name: "done",
        group: TALK,
        usage: "done \"text\"",
        short: "finish the request with a last message",
        more: "Say what you built and what you tested. Use it once, at the end. Without a text
it reads standard input.

  bwerk done \"Added a 4-bit counter at [U1]. All 16 steps passed.\"",
    },
    Topic {
        name: "status",
        group: LOOK,
        usage: "status",
        short: "project, revision, size, simulation state, access level",
        more: "  bwerk status",
    },
    Topic {
        name: "show",
        group: LOOK,
        usage: "show [--near U1] [--area x,y,w,h] [--in macro:NAME] [--from LINE]",
        short: "components with positions, and connections",
        more: "Long output is cut; continue with --from and the line number it gives.

  bwerk show
  bwerk show --near U1
  bwerk show --area 0,0,40,20
  bwerk show --in macro:ADDER",
    },
    Topic {
        name: "describe",
        group: LOOK,
        usage: "describe U1",
        short: "settings, pins, connections and live values of one component",
        more: "  bwerk describe U1
  bwerk describe '#42'      (a component without a label; quote the #)",
    },
    Topic {
        name: "kinds",
        group: LOOK,
        usage: "kinds [type ...]",
        short: "component types: size, settings and pin names",
        more: "Look here before you use a type for the first time. Without types it lists all.

  bwerk kinds
  bwerk kinds switch led nand",
    },
    Topic {
        name: "parts",
        group: LOOK,
        usage: "parts [search]",
        short: "parts library",
        more: "  bwerk parts counter",
    },
    Topic {
        name: "selection",
        group: LOOK,
        usage: "selection",
        short: "what the user has selected (\"this\", \"these\")",
        more: "  bwerk selection",
    },
    Topic {
        name: "check",
        group: LOOK,
        usage: "check",
        short: "unconnected inputs, overlaps, conflicts",
        more: "Run it after changes.

  bwerk check",
    },
    Topic {
        name: "events",
        group: LOOK,
        usage: "events [--since N] [--wait SECONDS]",
        short: "what changed since event N",
        more: "With --wait it waits for the next change, up to that many seconds.

  bwerk events --since 12
  bwerk events --since 12 --wait 30",
    },
    Topic {
        name: "workspaces",
        group: LOOK,
        usage: "workspaces",
        short: "open projects (not inside an AI session)",
        more: "Choose one with --workspace NAME before or after any command.

  bwerk workspaces
  bwerk --workspace counter status",
    },
    Topic {
        name: "apply",
        group: EDIT,
        usage: "apply \"title\" [--dry-run]",
        short: "make several changes at once, one per line (preferred)",
        more: "Reads lines from standard input. All of them succeed, or nothing changes; then it
is one undo step. --dry-run only checks. Empty lines and # comments are ignored.

  bwerk apply \"NAND of A and B\" <<'EOF'
  add switch A at 0,0
  add switch B at 0,6
  add nand U1 at 12,3
  add led Y at 24,3
  connect A.out U1.in0
  connect B.out U1.in1
  connect U1.out Y.in0
  EOF

Lines:
  add TYPE LABEL at X,Y [rot 90] [key=value ...]
  connect PIN PIN [via X,Y X,Y ...]
  disconnect PIN
  delete U1 U2
  move U1 to X,Y
  rotate U1 90                  (absolute: 0, 90, 180 or 270)
  set U1 key=value ...
  label #42 U7
  color Y green                 (default removes the color)
  note N1 \"text\" at X,Y
  mem RAM1 0x00 1F 2A           (address, then hexadecimal words)

A component is a label (U1) or a number (#42). A pin is U1.in0. Positions are grid
units and may be negative. `bwerk kinds TYPE` gives sizes, pins and settings.
Standard input may also be a JSON array of operations:
  [{\"op\":\"move\",\"target\":\"U1\",\"to\":[20,3]}]",
    },
    Topic {
        name: "propose",
        group: EDIT,
        usage: "propose \"title\"",
        short: "like apply, but the user accepts or rejects it",
        more: "For large changes, and before deleting or rebuilding existing parts. End your turn
after it. Same lines as `bwerk help apply`.

  bwerk propose \"Replace the adder\" <<'EOF'
  delete U1 U2
  add xor U3 at 12,0
  EOF",
    },
    Topic {
        name: "draft",
        group: EDIT,
        usage: "draft discard",
        short: "withdraw your open proposal",
        more: "  bwerk draft discard",
    },
    Topic {
        name: "undo",
        group: EDIT,
        usage: "undo",
        short: "undo the last change, only if you made it",
        more: "  bwerk undo",
    },
    Topic {
        name: "add",
        group: EDIT,
        usage: "add TYPE --label U1 --at X,Y [--rot 90] [key=value ...]",
        short: "add one component",
        more: "  bwerk add nand --label U1 --at 10,5
  bwerk add and --label U2 --at 10,12 inputs=3",
    },
    Topic {
        name: "connect",
        group: EDIT,
        usage: "connect PIN PIN [--via X,Y X,Y]",
        short: "connect two pins",
        more: "  bwerk connect A.out U1.in0
  bwerk connect A.out U1.in0 --via 4,0 4,3",
    },
    Topic {
        name: "disconnect",
        group: EDIT,
        usage: "disconnect PIN",
        short: "remove the wire at a pin",
        more: "  bwerk disconnect U1.in0",
    },
    Topic {
        name: "delete",
        group: EDIT,
        usage: "delete U1 U2",
        short: "delete components",
        more: "  bwerk delete U1 U2",
    },
    Topic {
        name: "move",
        group: EDIT,
        usage: "move U1 --to X,Y",
        short: "move one component",
        more: "  bwerk move U1 --to 20,3",
    },
    Topic {
        name: "rotate",
        group: EDIT,
        usage: "rotate U1 90",
        short: "turn to 0, 90, 180 or 270 degrees",
        more: "The angle is absolute, not added to the current one.

  bwerk rotate U1 90",
    },
    Topic {
        name: "set",
        group: EDIT,
        usage: "set U1 key=value ...",
        short: "change settings",
        more: "`bwerk kinds TYPE` lists the settings of a type.

  bwerk set U1 inputs=3",
    },
    Topic {
        name: "label",
        group: EDIT,
        usage: "label U1 U7",
        short: "rename a component",
        more: "Labels have letters, digits and _, at most 32 characters.

  bwerk label '#42' U7",
    },
    Topic {
        name: "color",
        group: EDIT,
        usage: "color U1 green",
        short: "color a component; default removes it",
        more: "  bwerk color Y green
  bwerk color Y default",
    },
    Topic {
        name: "note",
        group: EDIT,
        usage: "note \"text\" --at X,Y [--label N1]",
        short: "add a text note",
        more: "Without --label it gets a made-up one.

  bwerk note \"Carry chain\" --at 0,-4 --label N1",
    },
    Topic {
        name: "mem",
        group: EDIT,
        usage: "mem write RAM1 0x00 1F 2A",
        short: "write memory words (hexadecimal)",
        more: "The address starts with 0x. The words follow each other from there.

  bwerk mem write RAM1 0x00 1F 2A",
    },
    Topic {
        name: "table",
        group: TEST,
        usage: "table --in A,B --out Y [--expect 1110]",
        short: "truth table on a private copy",
        more: "For circuits without a clock. --expect has one digit per row, counting up with the
first input as the highest bit. With several outputs, give one group per output.

  bwerk table --in A,B --out Y --expect 1110
  bwerk table --in A,B --out S,C --expect 0110,0001",
    },
    Topic {
        name: "bench",
        group: TEST,
        usage: "bench",
        short: "clocked test on a private copy",
        more: "Reads steps from standard input, one per line, or takes one step per argument.
Values are 0, 1, Z or X.

  bwerk bench <<'EOF'
  set EN on
  tick 3
  expect Q0=1 Q1=1
  EOF",
    },
    Topic {
        name: "sim",
        group: TEST,
        usage: "sim run|pause|stop|step [N]|speed HZ",
        short: "control the simulation that the user sees",
        more: "  bwerk sim run
  bwerk sim step 5
  bwerk sim speed 10",
    },
    Topic {
        name: "switch",
        group: TEST,
        usage: "switch A on|off",
        short: "set a switch in the visible circuit",
        more: "  bwerk switch A on",
    },
    Topic {
        name: "read",
        group: TEST,
        usage: "read Y U1.out",
        short: "live values: 0, 1, Z or X",
        more: "  bwerk read Y U1.out",
    },
    Topic { name: "save", group: FILES, usage: "save [FILE]", short: "save the project", more: "  bwerk save" },
    Topic {
        name: "open",
        group: FILES,
        usage: "open FILE",
        short: "open another project",
        more: "  bwerk open adder.bitwerk",
    },
    Topic { name: "new", group: FILES, usage: "new", short: "start an empty project", more: "  bwerk new" },
    Topic {
        name: "import",
        group: FILES,
        usage: "import FILE",
        short: "import a Digital Works file",
        more: "  bwerk import old.dwm",
    },
    Topic {
        name: "export",
        group: FILES,
        usage: "export [FILE]",
        short: "export for Digital Works",
        more: "  bwerk export adder.dwm",
    },
];

const GENERAL: &str = "Options for every command:
  --if-rev N        refuse (exit code 5) if the circuit is no longer at revision N
  --json            print the full reply as JSON
  --workspace NAME  choose a project (not inside an AI session)
  --help            explain the command

Exit codes: 0 success, 1 refused, 2 wrong usage, 3 cannot reach bitwerk,
4 no answer in time, 5 the circuit changed (--if-rev)";

#[cfg(test)]
pub fn commands() -> impl Iterator<Item = &'static str> {
    TOPICS.iter().map(|topic| topic.name)
}

/// The list of all commands.
pub fn overview() -> String {
    let mut text = String::from("bwerk controls the circuit open in bitwerk. `bwerk help COMMAND` shows examples.\n");
    let mut group = "";
    for topic in TOPICS {
        if topic.group != group {
            group = topic.group;
            let _ = write!(text, "\n{group}:\n");
        }
        let _ = writeln!(text, "  {:<11} {}", topic.name, topic.short);
    }
    let _ = write!(text, "\n{GENERAL}");
    text
}

/// Help for one command.
pub fn of(name: &str) -> Option<String> {
    let topic = TOPICS.iter().find(|topic| topic.name == name)?;
    Some(format!("bwerk {}\n{}\n\n{}", topic.usage, topic.short, topic.more))
}
