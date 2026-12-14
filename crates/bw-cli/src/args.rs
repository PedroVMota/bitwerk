//! The command line: words and options to one [`Command`].

use std::collections::VecDeque;
use std::ffi::OsString;
use std::hash::{BuildHasher as _, Hasher as _, RandomState};

use bw_proto::{Command, FileAction, Line, MAX_CHAT_TEXT, Op, ShowArgs, SimAction, lines};

use crate::{Failure, help, input};

/// Longest `events --wait`, so that bitwerk answers within its own limit.
const MAX_WAIT: u32 = 590;

pub enum Action {
    Print(String),
    Send(Command),
}

/// What to do, and the options that every command takes. These are known even
/// when the rest is wrong, so errors are reported in the right form.
pub struct Parsed {
    pub json: bool,
    pub if_rev: Option<u64>,
    pub workspace: Option<String>,
    pub action: Result<Action, Failure>,
}

type Stdin<'a> = &'a mut dyn FnMut() -> Result<String, Failure>;

fn usage<T>(message: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Usage(message.into()))
}

pub fn parse(args: Vec<OsString>, stdin: Stdin<'_>) -> Parsed {
    let mut parsed = Parsed { json: false, if_rev: None, workspace: None, action: usage("") };
    parsed.action = parse_action(args, &mut parsed, stdin);
    parsed
}

fn parse_action(args: Vec<OsString>, parsed: &mut Parsed, stdin: Stdin<'_>) -> Result<Action, Failure> {
    let mut words = VecDeque::new();
    for arg in args {
        match arg.into_string() {
            Ok(word) => words.push_back(word),
            Err(word) => return usage(format!("`{}` is not UTF-8 text", word.display())),
        }
    }
    let mut args = Args::split(words)?;
    parsed.json = args.flag("--json");
    parsed.workspace = args.one("--workspace")?;
    if let Some(rev) = args.one("--if-rev")? {
        parsed.if_rev = Some(number(&rev, "a revision number after --if-rev")?);
    }
    if args.flag("--version") {
        return Ok(Action::Print(format!("bwerk {}", env!("CARGO_PKG_VERSION"))));
    }
    let asks_help = args.flag("--help");
    match args.words.pop_front() {
        None => Ok(Action::Print(help::overview())),
        Some(verb) if asks_help => explain(&verb),
        Some(verb) if verb == "help" => {
            args.words.pop_front().map_or_else(|| Ok(Action::Print(help::overview())), |topic| explain(&topic))
        }
        Some(verb) => {
            let command = command(&verb, &mut args, stdin)?;
            args.finish(&verb)?;
            Ok(Action::Send(command))
        }
    }
}

fn explain(topic: &str) -> Result<Action, Failure> {
    match help::of(topic) {
        Some(text) => Ok(Action::Print(text)),
        None => unknown(topic),
    }
}

fn unknown<T>(verb: &str) -> Result<T, Failure> {
    match verb {
        "screenshot" | "tidy" => usage(format!("`{verb}` is not available in this version")),
        _ => usage(format!("unknown command `{verb}`; run `bwerk help` for the list")),
    }
}

fn number<T: std::str::FromStr>(text: &str, expected: &str) -> Result<T, Failure> {
    text.parse().or_else(|_| usage(format!("expected {expected}, found `{text}`")))
}

/// Options with a value. `--via` is not one: it is the word `via`.
const WITH_VALUE: &[&str] = &[
    "--workspace",
    "--if-rev",
    "--area",
    "--near",
    "--in",
    "--from",
    "--since",
    "--wait",
    "--show",
    "--options",
    "--label",
    "--at",
    "--rot",
    "--to",
    "--out",
    "--expect",
];
const FLAGS: &[&str] = &["--json", "--help", "--version", "--dry-run"];

/// The arguments, split into plain words and options.
struct Args {
    words: VecDeque<String>,
    options: Vec<(String, String)>,
    flags: Vec<String>,
}

impl Args {
    fn split(mut args: VecDeque<String>) -> Result<Self, Failure> {
        let mut split = Self { words: VecDeque::new(), options: Vec::new(), flags: Vec::new() };
        while let Some(arg) = args.pop_front() {
            if arg == "--" {
                split.words.append(&mut args);
            } else if arg == "-h" {
                split.flags.push("--help".into());
            } else if arg == "--via" {
                split.words.push_back("via".into());
            } else if !is_option(&arg) {
                split.words.push_back(arg);
            } else if FLAGS.contains(&arg.as_str()) {
                split.flags.push(arg);
            } else {
                let (name, value) = match arg.split_once('=') {
                    Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                    None => (arg, None),
                };
                if !WITH_VALUE.contains(&name.as_str()) {
                    return usage(format!("unknown option `{name}`"));
                }
                let Some(mut value) = value.or_else(|| args.pop_front()) else {
                    return usage(format!("expected a value after {name}"));
                };
                // `--at 12, 3` is meant as one value.
                while value.ends_with(',') && args.front().is_some_and(|next| !is_option(next)) {
                    value.push_str(&args.pop_front().unwrap_or_default());
                }
                split.options.push((name, value));
            }
        }
        Ok(split)
    }

    fn flag(&mut self, name: &str) -> bool {
        let before = self.flags.len();
        self.flags.retain(|f| f != name);
        self.flags.len() != before
    }

    /// All values of an option, in order.
    fn all(&mut self, name: &str) -> Vec<String> {
        self.options.extract_if(.., |(n, _)| n == name).map(|(_, value)| value).collect()
    }

    fn one(&mut self, name: &str) -> Result<Option<String>, Failure> {
        let mut values = self.all(name);
        if values.len() > 1 { usage(format!("{name} is given more than once")) } else { Ok(values.pop()) }
    }

    /// Values separated by commas: `--in A,B`, also when repeated.
    fn list(&mut self, name: &str) -> Vec<String> {
        let values = self.all(name);
        let parts = values.iter().flat_map(|v| v.split(',')).map(str::trim).filter(|v| !v.is_empty());
        parts.map(str::to_owned).collect()
    }

    fn rest(&mut self) -> Vec<String> {
        std::mem::take(&mut self.words).into()
    }

    /// All remaining words as one text.
    fn text(&mut self) -> Option<String> {
        if self.words.is_empty() { None } else { Some(self.rest().join(" ")) }
    }

    fn word(&mut self, verb: &str, expected: &str) -> Result<String, Failure> {
        match self.words.pop_front() {
            Some(word) if !word.is_empty() => Ok(word),
            _ => usage(format!("expected {expected}; see `bwerk help {verb}`")),
        }
    }

    /// Every word and option must have been used.
    fn finish(&self, verb: &str) -> Result<(), Failure> {
        let options = self.options.iter().map(|(name, _)| name);
        match options.chain(&self.flags).chain(&self.words).next() {
            Some(extra) => usage(format!("`{extra}` does not belong to `{verb}`; see `bwerk help {verb}`")),
            None => Ok(()),
        }
    }
}

/// `--name` or `--name=value`. Texts may start with dashes, and `-4,3` is a
/// position.
fn is_option(arg: &str) -> bool {
    let name = arg.split('=').next().unwrap_or_default();
    name.strip_prefix("--").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
        || arg == "-h"
}

fn command(verb: &str, args: &mut Args, stdin: Stdin<'_>) -> Result<Command, Failure> {
    Ok(match verb {
        "workspaces" => Command::Workspaces,
        "status" => Command::Status,
        "show" => Command::Show(show(args)?),
        "describe" => Command::Describe { target: args.word(verb, "a component such as U1 or #42")? },
        "kinds" => Command::Kinds {
            names: args.rest().iter().flat_map(|w| w.split(',')).filter(|w| !w.is_empty()).map(str::to_owned).collect(),
        },
        "parts" => Command::Parts { search: args.text() },
        "selection" => Command::Selection,
        "check" => Command::Check,
        "events" => {
            let since = args.one("--since")?.map_or(Ok(0), |n| number(&n, "an event number after --since"))?;
            let wait = args.one("--wait")?.map_or(Ok(0), |n| number(&n, "seconds after --wait"))?;
            Command::Events { since, wait_secs: MAX_WAIT.min(wait) }
        }
        "add" | "connect" | "disconnect" | "delete" | "move" | "rotate" | "set" | "label" | "color" | "note"
        | "mem" => single_edit(verb, args)?,
        "apply" => {
            let dry_run = args.flag("--dry-run");
            Command::Apply { title: title(verb, args)?, ops: input::operations(&stdin()?)?, dry_run }
        }
        "propose" => Command::Propose { title: title(verb, args)?, ops: input::operations(&stdin()?)? },
        "draft" => match args.word(verb, "discard")?.as_str() {
            "discard" => Command::DraftDiscard,
            other => return usage(format!("expected discard, found `{other}`")),
        },
        "undo" => Command::Undo,
        "sim" => Command::Sim(simulation(args)?),
        "switch" => {
            let target = args.word(verb, "a switch such as A")?;
            let state = args.word(verb, "on or off")?;
            match lines::parse_on(&state) {
                Some(on) => Command::Switch { target, on },
                None => return usage(format!("expected on or off, found `{state}`")),
            }
        }
        "read" => match args.rest() {
            targets if targets.is_empty() => return usage("expected a component or pin such as Y or U1.out"),
            targets => Command::Read { targets },
        },
        "table" => {
            let (inputs, outputs, expect) = (args.list("--in"), args.list("--out"), args.list("--expect"));
            if inputs.is_empty() || outputs.is_empty() {
                return usage("expected --in and --out, such as `bwerk table --in A,B --out Y`");
            }
            Command::Table { inputs, outputs, expect: if expect.is_empty() { None } else { Some(expect) } }
        }
        "bench" => {
            let text = if args.words.is_empty() { stdin()? } else { args.rest().join("\n") };
            let steps = lines::parse_bench(&text).map_err(|e| Failure::Usage(e.to_string()))?;
            if steps.is_empty() {
                return usage("the bench is empty; write one step per line on standard input");
            }
            Command::Bench { steps }
        }
        "save" | "open" | "new" | "import" | "export" => file(verb, args)?,
        "say" => Command::Say { show: args.list("--show"), text: message(verb, args, stdin)? },
        "progress" => match args.text() {
            Some(text) => Command::Progress { text: checked_text(&text)? },
            None => return usage("expected a short text"),
        },
        "ask" => Command::Ask { options: args.list("--options"), text: message(verb, args, stdin)? },
        "done" => Command::Done { text: message(verb, args, stdin)? },
        _ => return unknown(verb),
    })
}

fn show(args: &mut Args) -> Result<ShowArgs, Failure> {
    let area = match args.one("--area")? {
        None => None,
        Some(text) => {
            let numbers: Vec<i32> = text.split(',').map_while(|n| n.trim().parse().ok()).collect();
            match <[i32; 4]>::try_from(numbers) {
                Ok(area) if text.split(',').count() == 4 => Some(area),
                _ => return usage(format!("expected --area x,y,width,height, found `{text}`")),
            }
        }
    };
    let in_macro = args.one("--in")?.map(|name| name.strip_prefix("macro:").map(str::to_owned).unwrap_or(name));
    let from = args.one("--from")?.map_or(Ok(0), |n| number(&n, "a line number after --from"))?;
    Ok(ShowArgs { area, near: args.one("--near")?, in_macro, from })
}

/// One change as a batch of one, through the same parser as batch lines.
fn single_edit(verb: &str, args: &mut Args) -> Result<Command, Failure> {
    let option = |word: &str, value: Option<String>| value.map_or_else(Vec::new, |v| vec![word.to_owned(), v]);
    let mut words = vec![verb.to_owned()];
    match verb {
        "add" => {
            words.extend(args.words.pop_front());
            words.extend(args.one("--label")?);
            // The position comes before settings such as inputs=3.
            let written = args.words.iter().position(|w| w.contains('=')).unwrap_or(args.words.len());
            let settings = args.words.split_off(written);
            words.extend(args.rest());
            words.extend(option("at", args.one("--at")?));
            words.extend(option("rot", args.one("--rot")?));
            words.extend(settings);
        }
        "note" => {
            let mut rest = args.rest();
            let texts = rest.iter().position(|w| w == "at").unwrap_or(rest.len());
            match args.one("--label")? {
                Some(label) => words.push(label),
                None if texts == 1 => words.push(new_label()),
                None => {}
            }
            words.append(&mut rest);
            words.extend(option("at", args.one("--at")?));
        }
        "move" => {
            words.extend(args.rest());
            words.extend(option("to", args.one("--to")?));
        }
        _ => words.extend(args.rest()),
    }
    let op: Op = lines::parse_words(&words).map_err(Failure::Usage)?;
    let title = shortened(&op.to_string());
    Ok(Command::Apply { title, ops: vec![Line { line: 1, op }], dry_run: args.flag("--dry-run") })
}

/// `bwerk note "text" --at 0,-4` needs no label, but every note has one.
fn new_label() -> String {
    format!("N{:06x}", RandomState::new().build_hasher().finish() & 0xFF_FFFF)
}

fn shortened(text: &str) -> String {
    match text.char_indices().nth(60) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_owned(),
    }
}

fn title(verb: &str, args: &mut Args) -> Result<String, Failure> {
    match args.text() {
        Some(title) if !title.trim().is_empty() => Ok(title),
        _ => usage(format!("expected a short title, such as `bwerk {verb} \"Add carry output\"`")),
    }
}

fn simulation(args: &mut Args) -> Result<SimAction, Failure> {
    const EXPECTED: &str = "run, pause, stop, step or speed";
    Ok(match args.word("sim", EXPECTED)?.as_str() {
        "run" => SimAction::Run,
        "pause" => SimAction::Pause,
        "stop" => SimAction::Stop,
        "step" => {
            let ticks = args.words.pop_front().map_or(Ok(1), |n| number(&n, "a number of steps"))?;
            SimAction::Step { ticks }
        }
        "speed" => SimAction::Speed { hz: number(&args.word("sim", "a speed in Hz")?, "a speed in Hz")? },
        other => return usage(format!("expected {EXPECTED}, found `{other}`")),
    })
}

fn file(verb: &str, args: &mut Args) -> Result<Command, Failure> {
    let action = match verb {
        "save" => FileAction::Save,
        "open" => FileAction::Open,
        "new" => FileAction::New,
        "import" => FileAction::Import,
        _ => FileAction::Export,
    };
    let path = match (action, args.words.is_empty()) {
        (FileAction::New, _) | (FileAction::Save | FileAction::Export, true) => None,
        _ => Some(args.word(verb, "a file")?),
    };
    // bitwerk runs in another directory.
    let absolute = |path: String| match std::path::absolute(&path).map(|p| p.into_os_string().into_string()) {
        Ok(Ok(absolute)) => Ok(absolute),
        _ => usage(format!("`{path}` is not a usable path")),
    };
    Ok(Command::File { action, path: path.map(absolute).transpose()? })
}

/// The text of a chat message: from the words, or else from standard input.
fn message(verb: &str, args: &mut Args, stdin: Stdin<'_>) -> Result<String, Failure> {
    let text = args.text().map_or_else(stdin, Ok)?;
    if text.trim().is_empty() {
        return usage(format!("expected a text; see `bwerk help {verb}`"));
    }
    checked_text(&text)
}

fn checked_text(text: &str) -> Result<String, Failure> {
    let length = text.chars().count();
    if length > MAX_CHAT_TEXT {
        return usage(format!("the text has {length} characters, at most {MAX_CHAT_TEXT}; send it in parts"));
    }
    Ok(text.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(args: &[&str], input: &str) -> Parsed {
        parse(args.iter().map(OsString::from).collect(), &mut || Ok(input.into()))
    }

    fn sent(args: &[&str]) -> Command {
        match parse_with(args, "").action {
            Ok(Action::Send(command)) => command,
            Ok(Action::Print(text)) => panic!("{args:?} printed {text}"),
            Err(e) => panic!("{args:?}: {}", e.message()),
        }
    }

    fn refused(args: &[&str]) -> String {
        match parse_with(args, "").action {
            Err(e) => e.message(),
            Ok(_) => panic!("{args:?} was accepted"),
        }
    }

    fn line(args: &[&str]) -> String {
        match sent(args) {
            Command::Apply { ops, .. } => ops[0].op.to_string(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn single_edits_take_options_or_batch_words() {
        for (args, expected) in [
            (&["add", "nand", "--label", "U1", "--at", "10,-5"][..], "add nand U1 at 10,-5"),
            (
                &["add", "--at=10, -5", "nand", "inputs=3", "--rot", "90", "--label", "U1"],
                "add nand U1 at 10,-5 rot 90 inputs=3",
            ),
            (&["add", "nand", "U1", "at", "-4,3", "inputs=3"], "add nand U1 at -4,3 inputs=3"),
            (&["add", "nand", "U1", "--at", "12,", "3"], "add nand U1 at 12,3"),
            (&["connect", "A.out", "U1.in0", "--via", "4,0", "4,3"], "connect A.out U1.in0 via 4,0 4,3"),
            (&["move", "U1", "--to", "-1,2"], "move U1 to -1,2"),
            (&["move", "#42", "-1,2"], "move #42 to -1,2"),
            (&["note", "N1", "two words", "--at", "0,-4"], "note N1 \"two words\" at 0,-4"),
            (&["note", "two words", "--at", "0,-4", "--label", "N1"], "note N1 \"two words\" at 0,-4"),
            (&["mem", "write", "RAM1", "0x00", "1F", "2A"], "mem RAM1 0x00 1F 2A"),
            (&["delete", "U1", "U2"], "delete U1 U2"),
        ] {
            assert_eq!(line(args), expected, "{args:?}");
        }
        let note = line(&["note", "hello", "--at", "0,0"]);
        assert!(note.starts_with("note N") && note.ends_with(" \"hello\" at 0,0"), "{note}");
        assert!(refused(&["add", "nand", "--at", "1,2"]).contains("expected a label"));
        assert!(refused(&["rotate", "U1", "--at", "1,2"]).contains("expected a rotation"));
    }

    #[test]
    fn general_options_work_anywhere() {
        let parsed = parse_with(&["--if-rev", "41", "undo", "--json", "--workspace", "w"], "");
        assert!(parsed.json && parsed.if_rev == Some(41) && parsed.workspace.as_deref() == Some("w"));
        assert!(matches!(parsed.action, Ok(Action::Send(Command::Undo))));
        // Errors keep the output form.
        assert!(parse_with(&["explode", "--json"], "").json);
        assert!(refused(&["status", "--frob"]).contains("unknown option"));
        assert!(refused(&["status", "--at", "1,2"]).contains("does not belong to `status`"));
        assert!(refused(&["status", "now"]).contains("`now` does not belong"));
        assert!(refused(&["undo", "--if-rev"]).contains("a value after --if-rev"));
    }

    #[test]
    fn looking_and_testing() {
        assert_eq!(
            sent(&["kinds", "switch", "led,and"]),
            Command::Kinds { names: vec!["switch".into(), "led".into(), "and".into()] }
        );
        let area = ShowArgs { area: Some([-1, 2, 30, 4]), in_macro: Some("ADD".into()), from: 7, near: None };
        assert_eq!(sent(&["show", "--area", "-1,2,30,4", "--in", "macro:ADD", "--from", "7"]), Command::Show(area));
        assert!(refused(&["show", "--area", "1,2,3"]).contains("x,y,width,height"));
        assert_eq!(sent(&["events", "--since", "5", "--wait", "9999"]), Command::Events { since: 5, wait_secs: 590 });
        assert_eq!(sent(&["sim", "step"]), Command::Sim(SimAction::Step { ticks: 1 }));
        assert_eq!(
            sent(&["table", "--in", "A,B", "--out", "Y", "--expect", "1110"]),
            Command::Table {
                inputs: vec!["A".into(), "B".into()],
                outputs: vec!["Y".into()],
                expect: Some(vec!["1110".into()]),
            }
        );
        assert!(matches!(sent(&["bench", "set A on", "tick"]), Command::Bench { steps } if steps.len() == 2));
        let Command::File { path: Some(path), .. } = sent(&["open", "x.bitwerk"]) else { panic!() };
        assert!(std::path::Path::new(&path).is_absolute());
    }

    #[test]
    fn messages_come_from_the_words_or_standard_input() {
        let say = |text: &str| Command::Say { text: text.into(), show: Vec::new() };
        assert_eq!(sent(&["say", "hi", "there"]), say("hi there"));
        assert_eq!(sent(&["say", "-- a list\n- b"]), say("-- a list\n- b"));
        assert_eq!(sent(&["say", "--", "--json"]), say("--json"));
        let read = parse_with(&["say", "--show", "U1, U2"], "from `stdin`\n").action;
        let Ok(Action::Send(Command::Say { text, show })) = read else { panic!() };
        assert_eq!((text.as_str(), show), ("from `stdin`", vec!["U1".to_owned(), "U2".to_owned()]));
        assert!(refused(&["done"]).contains("expected a text"));
        assert!(refused(&["progress"]).contains("a short text"));
        assert!(refused(&["say", &"x".repeat(MAX_CHAT_TEXT + 1)]).contains("at most 8000"));
    }

    #[test]
    fn batches_are_lines_or_json() {
        let apply = |input: &str| match parse_with(&["apply", "t", "--dry-run"], input).action {
            Ok(Action::Send(Command::Apply { ops, dry_run: true, .. })) => Ok(ops),
            Err(e) => Err(e.message()),
            Ok(_) => panic!(),
        };
        let text = apply("# gate\nadd nand U1 at 1,2\ndelete U2").unwrap();
        assert_eq!(text[1].line, 3);
        let json = apply(
            r#" [{"op":"add","kind":"nand","label":"U1","at":[1,2]}, {"line":3,"op":"delete","targets":["U2"]}]"#,
        );
        let json = json.unwrap();
        assert_eq!((json[0].line, &json[0].op, &json[1]), (1, &text[0].op, &text[1]));
        assert!(apply("\n# nothing").unwrap_err().contains("empty"));
        assert!(apply("add nand U1").unwrap_err().starts_with("line 1: "));
        assert!(apply(r#"[{"op":"explode"}]"#).unwrap_err().starts_with("operation 1: "));
        assert!(apply("[").is_err());
    }

    #[test]
    fn every_command_has_help() {
        for verb in help::commands() {
            assert!(matches!(parse_with(&["help", verb], "").action, Ok(Action::Print(_))));
            assert!(matches!(parse_with(&[verb, "--help"], "").action, Ok(Action::Print(_))));
            // And every command in the help exists.
            assert!(!refused_or_empty(verb).contains("unknown command"), "{verb}");
        }
        let Ok(Action::Print(text)) = parse_with(&["help"], "").action else { panic!() };
        assert!(!text.contains("hook"));
    }

    fn refused_or_empty(verb: &str) -> String {
        parse_with(&[verb], "").action.err().map(|e| e.message()).unwrap_or_default()
    }
}
