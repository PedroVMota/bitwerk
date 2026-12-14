//! The instructions every AI gets. Details of the commands are in
//! `bwerk help`, so they cannot become outdated here.

const SHARED: &str = include_str!("../prompts/shared.md");
const CLAUDE: &str = include_str!("../prompts/claude.md");

/// Longest user instructions that are passed on, in characters.
const MAX_INSTRUCTIONS: usize = 20_000;

pub fn claude(instructions: &str) -> String {
    build(&[SHARED, CLAUDE], instructions)
}

/// For tools that bitwerk knows nothing about.
pub fn general(instructions: &str) -> String {
    build(&[SHARED], instructions)
}

fn build(parts: &[&str], instructions: &str) -> String {
    let mut prompt = parts.join("\n");
    let instructions = instructions.trim();
    if !instructions.is_empty() {
        prompt.push_str("\nInstructions of the user, for every request\n");
        prompt.extend(instructions.chars().take(MAX_INSTRUCTIONS));
        prompt.push('\n');
    }
    prompt
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// The words after `bwerk` in some text.
    fn commands(text: &str) -> BTreeSet<&str> {
        text.split("bwerk ")
            .skip(1)
            .filter_map(|rest| rest.split(|c: char| !c.is_ascii_lowercase()).next())
            .filter(|word| !word.is_empty())
            .collect()
    }

    /// The commands of the plan: section 5 lists them in tables. Short rows
    /// give the first one in full and then only names: `bwerk move`, `rotate`.
    fn planned() -> BTreeSet<&'static str> {
        let plan = include_str!("../../../docs/AI-CHAT-PLAN.md");
        let section = plan.split("\n## 5. ").nth(1).unwrap().split("\n## 6. ").next().unwrap();
        let mut known = BTreeSet::from(["help"]);
        for row in section.lines().filter(|l| l.starts_with("| `bwerk ")) {
            let cell = row.split(" | ").next().unwrap();
            known.extend(commands(cell));
            known.extend(cell.split('`').filter(|w| w.bytes().all(|b| b.is_ascii_lowercase())));
        }
        known
    }

    #[test]
    fn every_command_in_the_prompt_exists() {
        let planned = planned();
        assert!(planned.contains("apply") && planned.contains("rotate"), "{planned:?}");
        let prompt = claude("");
        let used: BTreeSet<_> =
            // Ordinary sentences about "the `bwerk` command".
            commands(&prompt).into_iter().filter(|w| *w != "commands").collect();
        assert!(used.len() > 10, "{used:?}");
        let unknown: Vec<_> = used.difference(&planned).collect();
        assert!(unknown.is_empty(), "not in the plan: {unknown:?}");
    }

    #[test]
    fn mentions_the_line_before_messages() {
        assert!(SHARED.contains(crate::claude::FIRST_LINE));
    }

    #[test]
    fn user_instructions_come_last() {
        let prompt = claude("  Answer in Portuguese.\n");
        assert!(prompt.ends_with("for every request\nAnswer in Portuguese.\n"));
        assert!(!claude(" ").contains("Instructions of the user"));
        assert!(!general("").contains("Claude"));
    }
}
