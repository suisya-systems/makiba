//! `makiba hook deny-workers-delete` (M4-3): a `PreToolUse` hook on Bash that refuses a recursive
//! `rm` naming the folder of worktrees or of document folders (spec section 2), which hold other
//! tasks' work (inventory HK-4, line L-K6). Ported from claude-org-ja's
//! `.hooks/block-workers-delete.sh` with the cases of its test.
//!
//! The folders are `$MAKIBA_WORKERS_DIR` (default `~/makiba-workers`) and `$MAKIBA_DOCS_DIR`
//! (default `~/makiba-docs`). The hook reads only the command's own words (Issue 1096, option D of
//! Issue 697, docs/design/text-hook-refusals.md section 5.1): an `rm` (the program word, or a later
//! unquoted word `rm` behind a wrapper the reader does not know, unless the program is `echo` or
//! `printf`) with a recursive option (`-r`, `-R`, in a bundle, or `--recursive`, before any `--`)
//! is refused when one of its operands names either folder: resolved, as written in the variable,
//! with `~/` or `$HOME/`, or with backslashes. The folder named elsewhere (a `cd`, a heredoc body,
//! a quoted string, the argument of `bash -c`) is not read. A path built by a variable the reader
//! cannot expand, or reached by a relative path after a `cd`, is not seen. A command the reader
//! cannot cut into words is refused unread when its text holds a recursive `rm`.

use super::re::Re;
use super::words;
use super::worker_boundary::resolve;
use serde_json::Value;
use std::path::{Path, PathBuf};

const LINE: crate::lines::Id = crate::lines::L_K6;

fn folder(var: &str, default: &str) -> (String, PathBuf) {
    let home = std::env::var("HOME").unwrap_or_default();
    let raw = std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("~/{default}"));
    let expanded = match raw.strip_prefix("~/") {
        Some(rest) => Path::new(&home).join(rest),
        None => PathBuf::from(&raw),
    };
    (raw, resolve(&expanded))
}

/// The spellings of the workers' and documents' folders, each with the folder it resolves to.
fn forms() -> Vec<(String, String)> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut out = Vec::new();
    for (raw, real) in [
        folder("MAKIBA_WORKERS_DIR", "makiba-workers"),
        folder("MAKIBA_DOCS_DIR", "makiba-docs"),
    ] {
        let real = real.display().to_string();
        let mut forms = vec![real.clone(), raw, real.replace('/', "\\")];
        if !home.is_empty()
            && let Some(rest) = real.strip_prefix(&format!("{home}/"))
        {
            forms.push(format!("~/{rest}"));
            forms.push(format!("$HOME/{rest}"));
            forms.push(format!("${{HOME}}/{rest}"));
        }
        out.extend(
            forms
                .into_iter()
                .filter(|f| !f.is_empty())
                .map(|f| (f, real.clone())),
        );
    }
    out
}

fn refusal(form: &str, real: &str) -> super::Refusal {
    super::Refusal::new(
        LINE,
        format!("rm recursive, naming {form}"),
        format!(
            "a recursive rm naming {real} could delete other tasks' work; a person deletes there by hand if it must go"
        ),
    )
}

/// The text holds a recursive `rm`, as the hook read it before Issue 1096.
fn recursive_text(command: &str) -> bool {
    let recursive = Re::new(
        r"(^|[|&;()`$[:space:]])rm[[:space:]]+-[a-zA-Z]*[rR]|(^|[|&;()`$[:space:]])rm[[:space:]].*[[:space:]]-[a-zA-Z]*[rR]|(^|[|&;()`$[:space:]])rm[[:space:]].*--recursive",
    );
    // makiba's addition: `/bin/rm` is `rm` too.
    recursive.any_line(&super::shell::plain(command, "rm"))
}

pub fn check(payload: &Value) -> Result<(), super::Refusal> {
    if super::field(payload, "/tool_name") != "Bash" {
        return Ok(());
    }
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    // Read with the reader's expansions of known variables (the shell's and the one before Issue
    // 1126), and as written. An expansion is a guess (a name set in a substitution's subshell or
    // by `unset`; before Issue 1126 also a name assigned twice, a `$X` in single quotes), so a
    // `--` or a path it makes must not hide a recursive rm that another reading shows.
    let (Ok(expanded), Ok(written)) = (
        words::commands_both_ways(&command),
        words::commands_as_written(&command),
    ) else {
        // The folder is not searched for in a command that cannot be cut into words: its
        // heredoc bodies and quoted text would be read with it.
        if recursive_text(&command) {
            return Err(super::Refusal::new(
                LINE,
                command.clone(),
                "a recursive rm in a command that cannot be cut into words (an unclosed quote, substitution or heredoc) cannot be checked; write the command so that it closes",
            ));
        }
        return Ok(());
    };
    refused_rm(expanded.iter().chain(&written), &forms())
}

/// Where a command calls `rm`: its program word, and any later word naming `rm`, quoted or not
/// (`stdbuf -o0 'rm'`), which is the program of a wrapper this reader does not know or follows a
/// word the reader keeps but the shell does not run (`{fd}</dev/null rm`). A later word holding
/// a blank is text (`git commit -m "see /bin/rm"`), and a command that only prints its words
/// (`echo`, `printf`) calls no later `rm`.
fn rm_calls(c: &words::Command) -> Vec<usize> {
    let prints = ["echo", "printf"]
        .iter()
        .any(|p| words::names(c.program(), p));
    c.words
        .iter()
        .enumerate()
        .filter(|(i, w)| {
            words::names(&w.value, "rm")
                && (*i == 0 || (!prints && !w.value.contains(char::is_whitespace)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// The refusal for the first recursive `rm` among `commands` with an operand naming one of
/// `forms` (spelling, folder it resolves to).
fn refused_rm<'a>(
    commands: impl Iterator<Item = &'a words::Command>,
    forms: &[(String, String)],
) -> Result<(), super::Refusal> {
    for c in commands {
        for i in rm_calls(c) {
            rm_call(&c.words[i + 1..], forms)?;
        }
    }
    Ok(())
}

/// The refusal for one `rm` whose words after the program are `args`, when it is recursive and
/// one of them names one of `forms`.
fn rm_call(args: &[words::Word], forms: &[(String, String)]) -> Result<(), super::Refusal> {
    let mut recursive = false;
    let mut options = true;
    for w in args {
        let v = w.value.as_str();
        if options && v == "--" {
            options = false;
        } else if options && v.starts_with("--") {
            // GNU rm takes any unambiguous prefix of a long option; no other starts with `--r`.
            recursive |= v.len() >= 3 && "--recursive".starts_with(v);
        } else if options && v.starts_with('-') && v.len() > 1 {
            recursive |= v[1..].contains(['r', 'R']);
        }
    }
    if !recursive {
        return Ok(());
    }
    // Every word after rm is searched, options too, so that a word the reader takes for an
    // option cannot hide the folder.
    for w in args {
        if let Some((form, real)) = forms
            .iter()
            .find(|(f, _)| w.value.contains(f.as_str()) || w.raw.contains(f.as_str()))
        {
            return Err(refusal(form, real));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{refused_rm, words};

    /// Whether `command` is refused with the workers' and documents' folders at fixed places, read
    /// both ways as `check` reads it (no HOME or MAKIBA_*_DIR is read).
    fn refused(command: &str) -> bool {
        let forms: Vec<(String, String)> = [
            ("/h/makiba-workers", "/h/makiba-workers"),
            ("~/makiba-workers", "/h/makiba-workers"),
            ("/h/makiba-docs", "/h/makiba-docs"),
            ("~/makiba-docs", "/h/makiba-docs"),
        ]
        .iter()
        .map(|(f, r)| (f.to_string(), r.to_string()))
        .collect();
        let expanded = words::commands_both_ways(command).expect("cut into words");
        let written = words::commands_as_written(command).expect("cut into words");
        refused_rm(expanded.iter().chain(&written), &forms).is_err()
    }

    #[test]
    fn a_recursive_rm_behind_a_word_the_reader_does_not_run_is_refused() {
        // Diff review round 1 of the rebuild of Issue 1096: these passed while main refused them.
        for c in [
            "stdbuf -o0 rm -rf ~/makiba-workers",
            "stdbuf -o0 rm -rf ~/makiba-docs",
            "{fd}</dev/null rm -rf ~/makiba-workers",
            "{fd}</dev/null rm -rf /h/makiba-docs/x",
            "chrt -i 0 rm -r /h/makiba-workers/x",
            // Round 2: a quoted rm after a wrapper, and an abbreviated --recursive.
            "stdbuf -o0 'rm' -rf ~/makiba-workers",
            "stdbuf -o0 \"rm\" -rf /h/makiba-docs",
            "rm --rec ~/makiba-workers",
            "rm --r /h/makiba-docs/x",
        ] {
            assert!(refused(c), "{c:?} passed");
        }
    }

    #[test]
    fn rm_as_a_word_that_is_not_run_passes() {
        for c in [
            "echo rm -rf /h/makiba-workers",
            "printf '%s\\n' rm -rf ~/makiba-docs",
            "stdbuf -o0 rm -rf target",
            "{fd}</dev/null rm -rf target",
            "git commit -m \"rm -rf /h/makiba-workers\"",
            "git commit -m \"see /bin/rm\" -r /h/makiba-workers",
            "echo 'rm' -rf /h/makiba-workers",
            "rm --force /h/makiba-workers",
            "rm -f -- --recursive /h/makiba-workers",
        ] {
            assert!(!refused(c), "{c:?} refused");
        }
    }
}
