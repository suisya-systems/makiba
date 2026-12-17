//! Issue 2321: a guard that reads a shell command string is an allowlist of exact known forms, or
//! is enforced below the shell. The path rule `.claude/rules/shell-command-guards.md` says so, asks
//! the design question of every new or changed hook, and lists every module under `src/hooks/` in
//! one of four sections, the deny-list parsers first, ordered by their recorded refusals.
//!
//! This check holds the listing, not the reading: every `.rs` file under `src/hooks/` is listed
//! exactly once, each list line has the one accepted form, the refusal counts of the first section
//! do not rise down the list, a module listed as reading no command holds none of the markers of a
//! command read, and each module of the first two sections holds one. Whether a module listed as
//! an allowlist really is one is held by the rule's question at design time.
//!
//! source-scan: yes

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The rule's path, relative to the repository's top.
const RULE: &str = ".claude/rules/shell-command-guards.md";

/// The hooks' folder, relative to the repository's top.
const HOOKS: &str = "src/hooks";

/// The sections of the rule, in order; they are its only `## ` headings.
const DENY: &str = "## Deny-list parsers to convert";
const ALLOW: &str = "## Allowlists or enforced below the shell";
const READS: &str = "## Read a command, refuse nothing by parsing it";
const NONE: &str = "## Read no command string";
const HEADINGS: [&str; 4] = [DENY, ALLOW, READS, NONE];

/// The design question, as the rule must hold it.
const QUESTION: &str = "Is this guard an allowlist of exact known forms, where anything else is refused or asks, or is it enforced below the shell? If neither, which section of this rule lists it?";

/// The words of the rule itself, as the rule must hold them.
const WORDS: [&str; 3] = [
    "allowlist of exact known forms",
    "enforced below the shell",
    "A newly designed or widened deny-list reading is a Major.",
];

/// The rule's `paths` line that makes Claude Code and the review readers give it for the hooks.
const PATHS_LINE: &str = "  - \"src/hooks/**\"";

/// Literal substrings that show a module reads the Bash command of a hook payload, or the shared
/// readers of it.
const MARKERS: [&str; 6] = [
    "tool_input/command",
    "[\"command\"]",
    "get(\"command\")",
    "::command(",
    "words::",
    "shell::",
];

fn top() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file under `dir`, as a path relative to `top` with `/`, and its text.
fn rust_files(top: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(top, &path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            let rel = path
                .strip_prefix(top)
                .expect("under top")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            out.push((rel, text));
        }
    }
}

/// The refusal count of a deny-list line: the digits between `, ` and ` refusals`.
fn refusals(line: &str) -> Option<u64> {
    let found: Vec<u64> = line
        .match_indices(" refusals")
        .filter_map(|(at, _)| {
            let before = &line[..at];
            let digits_from = before
                .rfind(|c: char| !c.is_ascii_digit())
                .map_or(0, |i| i + 1);
            let digits = &before[digits_from..];
            (!digits.is_empty() && before[..digits_from].ends_with(", "))
                .then(|| digits.parse().ok())
                .flatten()
        })
        .collect();
    match found.as_slice() {
        [n] => Some(*n),
        _ => None,
    }
}

/// What is wrong with `rule` as the listing of the hook modules `files` (path, text).
fn problems(rule: &str, files: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    // The frontmatter, with the hooks' paths.
    match rule
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
    {
        Some((front, _)) if front.lines().any(|l| l == PATHS_LINE) => {}
        Some(_) => out.push(format!("the frontmatter has no line {PATHS_LINE:?}")),
        None => out.push("the rule has no frontmatter".into()),
    }
    let flat = rule.split_whitespace().collect::<Vec<_>>().join(" ");
    for words in [QUESTION].iter().chain(WORDS.iter()) {
        if !flat.contains(words) {
            out.push(format!("the rule does not say {words:?}"));
        }
    }
    // The sections, in order, and their lines.
    let headings: Vec<&str> = rule.lines().filter(|l| l.starts_with("## ")).collect();
    if headings != HEADINGS {
        out.push(format!(
            "the rule's sections are {headings:?}, not {HEADINGS:?}"
        ));
    }
    let mut section: Option<&str> = None;
    let mut listed: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut counts: Vec<(String, u64)> = Vec::new();
    for line in rule.lines() {
        if line.starts_with("## ") {
            section = HEADINGS.iter().copied().find(|h| *h == line);
            continue;
        }
        let Some(sec) = section else { continue };
        if !(line.starts_with('-') || line.starts_with('*') || line.starts_with('+')) {
            continue;
        }
        let path = line
            .strip_prefix("- `")
            .and_then(|rest| rest.split_once('`'))
            .map(|(p, _)| p)
            .filter(|p| p.starts_with("src/hooks/") && p.ends_with(".rs"));
        let Some(path) = path else {
            out.push(format!(
                "under {sec:?}, the line {line:?} does not start \"- `src/hooks/<file>.rs`\""
            ));
            continue;
        };
        listed.entry(path.to_string()).or_default().push(sec);
        if sec == DENY {
            match refusals(line) {
                Some(n) => counts.push((path.to_string(), n)),
                None => out.push(format!(
                    "the deny-list line of {path} does not carry one \", <n> refusals\""
                )),
            }
        }
    }
    for pair in counts.windows(2) {
        if pair[1].1 > pair[0].1 {
            out.push(format!(
                "{} ({} refusals) is listed after {} ({} refusals): the deny-list is ordered highest first",
                pair[1].0, pair[1].1, pair[0].0, pair[0].1
            ));
        }
    }
    let texts: BTreeMap<&str, &str> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    for (path, secs) in &listed {
        if secs.len() > 1 {
            out.push(format!("{path} is listed {} times", secs.len()));
        }
        if !texts.contains_key(path.as_str()) {
            out.push(format!("{path} is listed and is not a file under {HOOKS}/"));
        }
    }
    for (path, text) in &texts {
        let marked: Vec<&str> = MARKERS
            .iter()
            .copied()
            .filter(|m| text.contains(m))
            .collect();
        match listed.get(*path).and_then(|s| s.first()).copied() {
            None => out.push(format!(
                "{path} is not listed in {RULE}: answer the rule's question for it and give it a line in one section"
            )),
            Some(NONE) if !marked.is_empty() => out.push(format!(
                "{path} is listed as reading no command string, and holds {marked:?}: list it as a deny-list parser or an allowlist"
            )),
            Some(DENY | ALLOW) if marked.is_empty() => out.push(format!(
                "{path} is listed as reading a command, and holds none of {MARKERS:?}"
            )),
            _ => {}
        }
    }
    out
}

#[test]
fn every_hook_module_is_listed_by_the_rule() {
    let top = top();
    let rule = std::fs::read_to_string(top.join(RULE))
        .unwrap_or_else(|e| panic!("{RULE} must say how a guard reads a command: {e}"));
    let mut files = Vec::new();
    rust_files(&top, &top.join(HOOKS), &mut files);
    assert!(files.len() > 10, "the hooks were not found: {files:?}");
    let found = problems(&rule, &files);
    assert!(found.is_empty(), "{RULE}:\n{}", found.join("\n"));
}

/// A rule that lists the sample modules below as it should.
fn sample_rule(deny: &str, none: &str) -> String {
    format!(
        "---\npaths:\n{PATHS_LINE}\n---\n\n# shell-command-guards\n\nA guard is an allowlist of exact known forms, or is enforced below the shell.\n\n> {QUESTION}\n\nA newly designed or widened deny-list reading is a Major.\n\n{DENY}\n\n{deny}\n{ALLOW}\n\n- `src/hooks/b.rs` — an allowlist.\n\n{READS}\n\n- `src/hooks/words.rs` — the reader.\n\n{NONE}\n\n{none}"
    )
}

fn sample_files(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    [
        ("src/hooks/a.rs", "let c = super::command(payload);"),
        ("src/hooks/b.rs", "let w = words::simple_commands(&c);"),
        ("src/hooks/words.rs", "pub fn simple_commands() {}"),
        ("src/hooks/c.rs", "fn check() {}"),
    ]
    .iter()
    .chain(extra)
    .map(|(p, t)| (p.to_string(), t.to_string()))
    .collect()
}

const SAMPLE_DENY: &str = "- `src/hooks/a.rs` — hook `a`, 9 refusals: reads.\n";
const SAMPLE_NONE: &str = "- `src/hooks/c.rs`\n";

#[test]
fn the_sample_listing_passes() {
    let found = problems(&sample_rule(SAMPLE_DENY, SAMPLE_NONE), &sample_files(&[]));
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_new_unlisted_module_fails() {
    let found = problems(
        &sample_rule(SAMPLE_DENY, SAMPLE_NONE),
        &sample_files(&[("src/hooks/d/new.rs", "fn check() {}")]),
    );
    assert!(
        found
            .iter()
            .any(|p| p.starts_with("src/hooks/d/new.rs is not listed")),
        "{found:?}"
    );
}

#[test]
fn a_command_read_listed_as_reading_none_fails() {
    let found = problems(
        &sample_rule(SAMPLE_DENY, SAMPLE_NONE),
        &sample_files(&[])
            .into_iter()
            .map(|(p, t)| {
                let t = if p == "src/hooks/c.rs" {
                    "let c = payload[\"tool_input\"][\"command\"].as_str();".to_string()
                } else {
                    t
                };
                (p, t)
            })
            .collect::<Vec<_>>(),
    );
    assert!(
        found
            .iter()
            .any(|p| p.starts_with("src/hooks/c.rs is listed as reading no command string")),
        "{found:?}"
    );
}

#[test]
fn a_rising_count_fails() {
    let deny = "- `src/hooks/a.rs` — hook `a`, 9 refusals: reads.\n- `src/hooks/e.rs` — hook `e`, 10 refusals: reads.\n";
    let found = problems(
        &sample_rule(deny, SAMPLE_NONE),
        &sample_files(&[("src/hooks/e.rs", "let c = super::command(p);")]),
    );
    assert!(
        found.iter().any(|p| p.contains("ordered highest first")),
        "{found:?}"
    );
}

#[test]
fn a_deny_line_without_its_count_fails() {
    let found = problems(
        &sample_rule("- `src/hooks/a.rs` — hook `a`: reads.\n", SAMPLE_NONE),
        &sample_files(&[]),
    );
    assert!(
        found.iter().any(|p| p.contains("does not carry one")),
        "{found:?}"
    );
}

#[test]
fn a_line_out_of_form_a_twice_listed_and_a_missing_module_fail() {
    let none = "- `src/hooks/c.rs`\n- src/hooks/c.rs without backticks\n- `src/hooks/a.rs`\n- `src/hooks/gone.rs`\n";
    let found = problems(&sample_rule(SAMPLE_DENY, none), &sample_files(&[]));
    for want in [
        "does not start \"- `src/hooks/<file>.rs`\"",
        "src/hooks/a.rs is listed 2 times",
        "src/hooks/gone.rs is listed and is not a file",
    ] {
        assert!(found.iter().any(|p| p.contains(want)), "{want}: {found:?}");
    }
}

#[test]
fn a_rule_without_its_question_or_paths_fails() {
    let rule = sample_rule(SAMPLE_DENY, SAMPLE_NONE)
        .replace(QUESTION, "Is it fine?")
        .replace(PATHS_LINE, "  - \"src/**\"");
    let found = problems(&rule, &sample_files(&[]));
    assert!(
        found.iter().any(|p| p.contains("does not say")),
        "{found:?}"
    );
    assert!(
        found.iter().any(|p| p.contains("frontmatter has no line")),
        "{found:?}"
    );
}
