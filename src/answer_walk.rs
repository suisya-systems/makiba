//! `makiba answer` with no arguments (Issue 1764): the person's walk over what waits for them.
//!
//! It runs only as the person in their own shell: with the person key readable, and not as the
//! operator. It reads what waits through `status_local::read_here`, the read `makiba status`
//! makes, and numbers it: the open and escalated pending entries, then the proposed ranges. It
//! then goes through them in turn. Every act is an existing command run through `cli::main`:
//! `answer <id> yes|no [--note]`, `merge approve <id>` and `range approve <id>`, never with
//! `--yes`, so the approvals print their own preview and ask their own question first. A
//! hand-landing request shows its pull request's link. What it prints from the read is escaped.

use crate::cli::{Command, Makiba};
use crate::spec::{EXIT_OK, ErrorKind};
use crate::words::Words;
use clap::Parser;
use serde_json::Value;
use std::io::Write;
use std::process::ExitCode;

/// What one item waiting for the person is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A pending entry answered yes or no.
    Question,
    /// A pending merge entry the person approves with `merge approve`.
    Landing,
    /// A hand-merge request: the person merges it on GitHub; nothing is answered here.
    Hand,
    /// A proposed range the person approves with `range approve`.
    Range,
}

/// One item waiting for the person, with its number in the walk.
#[derive(Debug, Clone)]
pub struct Waiting {
    /// From 1, in the order of the walk.
    pub number: usize,
    pub kind: Kind,
    /// The pending entry's id, or the range's.
    pub id: i64,
    /// The item's one line in the list, unescaped.
    pub summary: String,
    /// The item's lines when it is shown, unescaped; for a pending entry those `makiba status`
    /// prints of it.
    pub lines: String,
}

/// Every control character and every bidirectional or invisible format mark of `s` as `\u{..}`,
/// newlines kept: what is printed cannot hide or reorder what the person answers.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let format_mark = matches!(c as u32,
            0x061C | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF);
        if c != '\n' && (c.is_control() || format_mark) {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// What waits for the person in a read of `status_local::read`, numbered: the `pending` rows in
/// the read's order (open and escalated), then the ranges whose status is `proposed`, by id.
pub fn waiting(status: &Value) -> Vec<Waiting> {
    let lang = status["conversation_language"].as_str().unwrap_or("en");
    let words = Words::answer(lang);
    let list = |k: &str| status[k].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    for p in list("pending") {
        let Some(id) = p["id"].as_i64() else {
            continue;
        };
        let kind = if p["kind"] != "merge" {
            Kind::Question
        } else if p["merge"]["hand"] == true {
            Kind::Hand
        } else {
            Kind::Landing
        };
        let lines = crate::status_local::pending_entry_lines(&p);
        let summary = lines.lines().next().unwrap_or_default().trim().to_string();
        out.push(Waiting {
            number: 0,
            kind,
            id,
            summary,
            lines,
        });
    }
    let mut ranges: Vec<Value> = list("ranges")
        .into_iter()
        .filter(|r| r["status"] == "proposed")
        .collect();
    ranges.sort_by_key(|r| r["id"].as_i64());
    for r in ranges {
        let Some(id) = r["id"].as_i64() else {
            continue;
        };
        let issues: Vec<String> = r["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| format!("#{n}"))
            .collect();
        let line = words.fill(
            "range",
            &[
                ("id", id.to_string()),
                ("project", r["project"].as_str().unwrap_or("-").to_string()),
                ("issues", issues.join(", ")),
            ],
        );
        out.push(Waiting {
            number: 0,
            kind: Kind::Range,
            id,
            summary: line.clone(),
            lines: format!("  {line}\n"),
        });
    }
    for (i, w) in out.iter_mut().enumerate() {
        w.number = i + 1;
    }
    out
}

/// The link of the hand-merge request `id` in the read, when it names its pull request.
fn hand_link(status: &Value, id: i64) -> Option<String> {
    let p = status["pending"]
        .as_array()?
        .iter()
        .find(|p| p["id"].as_i64() == Some(id))?;
    let repo = p["merge"]["repo"].as_str()?;
    let pr = p["merge"]["pr"].as_i64()?;
    Some(format!("https://github.com/{repo}/pull/{pr}"))
}

/// The `explain` object (Issue 2174) of the pending entry `id` in the read, when the entry takes
/// the person's explain; null for an entry with the secretary and for what is not an entry.
fn explain_of(status: &Value, id: i64, kind: Kind) -> Option<&Value> {
    if kind == Kind::Range {
        return None;
    }
    status["pending"]
        .as_array()?
        .iter()
        .find(|p| p["id"].as_i64() == Some(id))
        .map(|p| &p["explain"])
        .filter(|e| e.is_object())
}

/// The Command clap parses from the person's own line `makiba <args>`.
fn parsed(args: &[&str]) -> Option<Command> {
    Makiba::try_parse_from(std::iter::once("makiba").chain(args.iter().copied()))
        .ok()
        .map(|m| m.verb)
}

/// Go through `items` in turn (from `waiting` over `status`), in the language `lang`. Each line
/// the person types comes from `read_line` (`None`: the input has ended, which ends the walk
/// quietly); each act goes to `act` as the Command of the existing line that does it.
pub fn walk(
    status: &Value,
    items: &[Waiting],
    read_line: &mut dyn FnMut() -> Option<String>,
    out: &mut dyn Write,
    act: &mut dyn FnMut(Command),
) {
    let lang = status["conversation_language"].as_str().unwrap_or("en");
    let own = Words::answer(lang);
    let screen = Words::new(lang);
    let say = |out: &mut dyn Write, text: String| {
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    };
    if items.is_empty() {
        say(out, format!("{}\n", own.get("none")));
        return;
    }
    let total = items.len();
    say(
        out,
        format!("{}\n", own.fill("heading", &[("n", total.to_string())])),
    );
    for w in items {
        say(out, format!("{}. {}\n", w.number, escape(&w.summary)));
    }
    let later = format!("[Enter] {}  [q] {}", own.get("later"), own.get("quit"));
    for w in items {
        say(out, format!("--- {}/{total} ---\n", w.number));
        let mut lines = w.lines.clone();
        match w.kind {
            Kind::Landing => lines.push_str(&format!("  {}\n", own.get("landing"))),
            Kind::Hand => lines.push_str(&format!(
                "  {}: {}\n",
                screen.get("hand.title"),
                hand_link(status, w.id).unwrap_or_else(|| "-".into())
            )),
            _ => {}
        }
        say(out, escape(&lines));
        // Issue 2179: what was explained and what is still awaited, before the keys.
        let explain = explain_of(status, w.id, w.kind);
        if let Some(e) = explain {
            if let Some(text) = e["explained"]["text"].as_str() {
                let at = e["explained"]["at"].as_str().unwrap_or("-");
                say(
                    out,
                    escape(&format!(
                        "  {}\n",
                        own.fill("explained", &[("at", at.into())])
                    )),
                );
                for l in text.lines() {
                    say(out, escape(&format!("    {l}\n")));
                }
            }
            if e["waiting"] == true {
                let at = e["asked"]["at"].as_str().unwrap_or("-");
                say(
                    out,
                    escape(&format!(
                        "  {}\n",
                        own.fill("explain_waiting", &[("at", at.into())])
                    )),
                );
            }
        }
        let more = if explain.is_some() {
            format!("[e] {}  ", screen.get("answer.explain.control"))
        } else {
            String::new()
        };
        let keys = match w.kind {
            Kind::Question => format!(
                "[y] {}  [n] {}  {more}{later}",
                screen.get("answer.yes"),
                screen.get("answer.no")
            ),
            Kind::Landing => format!("[y] {}  {more}{later}", screen.get("merge.approve")),
            Kind::Range => format!("[y] {}  {later}", screen.get("range.approve")),
            Kind::Hand => format!("{more}[Enter] {}  [q] {}", own.get("next"), own.get("quit")),
        };
        loop {
            say(out, format!("{keys}\n> "));
            let Some(line) = read_line() else {
                return;
            };
            let key = line.trim().to_ascii_lowercase();
            let id = w.id.to_string();
            match (key.as_str(), w.kind) {
                ("q", _) => {
                    say(out, format!("{}\n", own.get("end")));
                    return;
                }
                ("", _) => break,
                ("y" | "n", Kind::Question) => {
                    say(out, format!("{}: ", screen.get("answer.confirm.note")));
                    let Some(note) = read_line() else {
                        return;
                    };
                    let note = note.trim();
                    act(Command::Answer {
                        pending_id: Some(w.id),
                        answer: Some(if key == "y" { "yes" } else { "no" }.to_string()),
                        note: (!note.is_empty()).then(|| note.to_string()),
                        typed: false,
                        decided_by: None,
                        via: None,
                        control: None,
                        shown: None,
                    });
                    break;
                }
                ("e", Kind::Question | Kind::Landing | Kind::Hand) if explain.is_some() => {
                    say(out, format!("{}: ", screen.get("answer.confirm.note")));
                    let Some(note) = read_line() else {
                        return;
                    };
                    let note = note.trim();
                    act(Command::Answer {
                        pending_id: Some(w.id),
                        answer: Some("explain".to_string()),
                        note: (!note.is_empty()).then(|| note.to_string()),
                        typed: false,
                        decided_by: None,
                        via: None,
                        control: None,
                        shown: None,
                    });
                    break;
                }
                ("y", Kind::Landing) => {
                    if let Some(c) = parsed(&["merge", "approve", &id]) {
                        act(c);
                    }
                    break;
                }
                ("y", Kind::Range) => {
                    if let Some(c) = parsed(&["range", "approve", &id]) {
                        act(c);
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    say(out, format!("{}\n", own.get("end")));
}

/// The act `c` of the walk as it is sent (Issue 2398): an answer names the walk as its path and
/// the key pressed for it (`y`, `n` or `e`) as its control. Any other act is as it was.
pub fn traced(c: Command) -> Command {
    match c {
        Command::Answer {
            pending_id,
            answer,
            note,
            typed,
            decided_by,
            via: None,
            control: None,
            shown,
        } => {
            let key = match answer.as_deref() {
                Some("yes") => "y",
                Some("no") => "n",
                _ => "e",
            };
            Command::Answer {
                pending_id,
                answer,
                note,
                typed,
                decided_by,
                via: Some("walk".to_string()),
                control: Some(key.to_string()),
                shown,
            }
        }
        other => other,
    }
}

/// `makiba answer` with no arguments.
pub fn main() -> ExitCode {
    let refused = |kind: ErrorKind, e: String| {
        eprintln!("makiba: {}: {e}", kind.as_str());
        crate::cli::exit(kind.exit_code())
    };
    match crate::cli::acting_operator() {
        Ok(false) => {}
        Ok(true) => {
            return refused(ErrorKind::Denied, Words::answer("en").get("refused.person"));
        }
        Err(e) => return refused(ErrorKind::Usage, e),
    }
    if crate::cli::person_key().is_none() {
        return refused(ErrorKind::Denied, Words::answer("en").get("refused.person"));
    }
    let status = match crate::status_local::read_here() {
        Ok(s) => s,
        Err(e) => return refused(ErrorKind::Unavailable, e),
    };
    let items = waiting(&status);
    let mut read_line = || {
        let mut s = String::new();
        match std::io::stdin().read_line(&mut s) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(s),
        }
    };
    // Each act prints its own outcome; the walk exits with the code of the last act that did not
    // go through (refused, unavailable, or not confirmed), else 0.
    let mut last_failed = None;
    walk(
        &status,
        &items,
        &mut read_line,
        &mut std::io::stdout(),
        &mut |c| {
            let code = crate::cli::main(traced(c));
            if code != ExitCode::SUCCESS {
                last_failed = Some(code);
            }
        },
    );
    last_failed.unwrap_or_else(|| crate::cli::exit(EXIT_OK))
}
