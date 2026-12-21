//! `makiba hook deny-no-verify` (M4-3): a `PreToolUse` hook on Bash that refuses a git command
//! that skips the repository's hooks (inventory HK-2, lines L-K3 and L-K12). Ported from
//! claude-org-ja's `.hooks/block-no-verify.sh`:
//!
//! - `--no-verify`, or an abbreviation of it from `--no-ver`, on `commit`, `push`, `merge`,
//!   `pull` or `am`;
//! - `-n` on `commit`, alone or inside a bundle of short options;
//! - `HUSKY=`, `SKIP_SECRET_SCAN=` or `NO_VERIFY=` beside one of those commands;
//! - `git -c core.hooksPath=...` or `git -c hook.*` beside one of them.
//!
//! The hook reads only the command's own words (Issue 1094, docs/design/text-hook-refusals.md
//! section 5.1, `words`): a heredoc's body, the inside of a quoted word and the argument of
//! `bash -c` or a quoted `eval` are not read, and a word is not searched for other words, so
//! `git commit -m "fix -n"` passes. A substitution the shell runs, the words of an unquoted `eval`
//! and the command behind a wrapper are read. Each command is read twice, with the known
//! variables expanded and as written, and refused when either reading shows the act, so an
//! expanded value never clears a command. A command that cannot be cut into words is read as
//! before (`check_text`), where quoted text counts too.
//!
//! `makiba hook deny-no-verify-code-run` (Issue 300) is the worker's: on Linux and macOS (Issue
//! 2541) it leaves out the two checks of `git commit`'s flag, which git's own
//! `prepare-commit-msg` holds in a code run from git's argv (`git_hook::skipping_flag`), so a
//! message holding the letters commits. Elsewhere it is this hook. Both decide by
//! `process::SHOWS_ARGV`.

use super::Refusal;
use super::deny_dangerous_git::has_git_subcmd;
use super::re::Re;
use super::shell;
use super::words::{self, Command};
use crate::base::process;
use serde_json::Value;

/// The line this hook holds.
const LINE: crate::lines::Id = crate::lines::L_K3;

/// What a commit whose message holds the flag's letters does instead.
const REMEDY: &str =
    "; if the letters are part of the message, put the message in a file and pass -F <file>";

fn refuse(matched: impl Into<String>, reason: impl Into<String>) -> Result<(), Refusal> {
    Err(Refusal::new(LINE, matched, reason))
}

fn has(text: &str, pattern: &str) -> bool {
    Re::new(pattern).any_line(text)
}

fn icase(text: &str, pattern: &str) -> bool {
    Re::icase(pattern).any_line(text)
}

pub fn check(payload: &Value) -> Result<(), Refusal> {
    check_with(payload, true)
}

/// The worker's hook: git's `prepare-commit-msg` holds `git commit`'s flag where the system shows
/// it git's argv, and this hook holds it elsewhere.
pub fn check_code_run(payload: &Value) -> Result<(), Refusal> {
    check_with(payload, !process::SHOWS_ARGV)
}

/// git's subcommands whose hooks the flag and the switches skip.
const SUBS: [&str; 5] = ["commit", "push", "merge", "pull", "am"];

/// The environment names that switch the repository's hooks off.
const SWITCHES: [&str; 3] = ["HUSKY", "SKIP_SECRET_SCAN", "NO_VERIFY"];

/// The hook; `commit_flag` false leaves `git commit`'s flag to git's own hook.
fn check_with(payload: &Value, commit_flag: bool) -> Result<(), Refusal> {
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
    let (Ok(simple), Ok(before)) = (
        words::simple_commands(&command),
        words::commands_as_before(&command),
    ) else {
        return check_text(&command, commit_flag);
    };
    if let Some((matched, why)) = shell::unreadable_at(&command) {
        return refuse(matched, why);
    }
    // Both expansions, each read on its own (Issue 1126): the reader's expansion before Issue
    // 1126 first, then the shell's; a command either refuses is refused.
    check_commands(before, &simple, commit_flag, words::commands_as_before)?;
    if let Ok(expanded) = words::commands(&command) {
        check_commands(expanded, &simple, commit_flag, words::commands)?;
    }
    Ok(())
}

/// The hook over the commands `expanded` (one reading of the command), with the simple commands
/// `simple` as written; `read` cuts again the command an `env` runs, as `expanded` was read.
fn check_commands(
    expanded: Vec<Command>,
    simple: &[Vec<words::Word>],
    commit_flag: bool,
    read: fn(&str) -> Result<Vec<Command>, words::Lost>,
) -> Result<(), Refusal> {
    // The commands as written: no variable expanded, so a value the reader gets wrong cannot
    // clear a command (Issue 1126).
    let written: Vec<Command> = simple
        .iter()
        .map(|w| {
            let k = w.iter().take_while(|w| words::is_assignment(w)).count();
            Command {
                assigns: w[..k].to_vec(),
                words: w[k..].to_vec(),
            }
        })
        .collect();
    let mut all: Vec<Command> = expanded.into_iter().chain(written).collect();
    // The command an `env` runs, cut again from its words after env's options and `NAME=value`
    // words: the reader takes a quoted assignment after env for the program
    // (`env "HUSKY=0" nice "git" push`), so what follows it is read as a command of its own,
    // wrappers and all. Bounded, as the reader's own nesting is.
    let mut k = 0;
    while k < all.len() && k < 256 {
        if let Some((_, q)) = env_run(&all[k])
            && q < all[k].words.len()
        {
            let rest: Vec<&str> = all[k].words[q..].iter().map(|w| w.raw.as_str()).collect();
            if let Ok(cmds) = read(&rest.join(" ")) {
                all.extend(cmds);
            }
        }
        k += 1;
    }
    let mut gits = Vec::new();
    // The words that set the environment git runs in, by their value with quotes removed: the
    // leading assignments of each command (also those `env` passes), the arguments of export and
    // its kin (in both readings, so `export "$E"` is read as its value), the `NAME=value` words
    // an `env` passes, and the words before git in its own command (a wrapper that passes
    // `NAME=value` on). An option's value or a pathspec after git is not one.
    let mut env: Vec<&str> = Vec::new();
    for c in &all {
        env.extend(c.assigns.iter().map(|w| w.value.as_str()));
        let f: Vec<&str> = c.words.iter().map(|w| w.value.as_str()).collect();
        if matches!(
            c.program(),
            "export" | "declare" | "typeset" | "local" | "readonly"
        ) {
            env.extend(&f[1..]);
        }
        if let Some((p, q)) = env_run(c) {
            env.extend(&f[p + 1..q]);
        }
        // A git word after git is one of git's arguments (a pathspec, a message), not a call.
        for i in c.calls("git").into_iter().take(1) {
            let git = &f[i..];
            let (options, sub) = git_subcommand(git);
            let Some(sub) = sub.filter(|s| SUBS.contains(&git[*s])) else {
                continue;
            };
            gits.push(c);
            env.extend(&f[..i]);
            if let Some(o) = options.iter().find(|o| hooks_config(o).is_some()) {
                let (key, why) = hooks_config(o).unwrap_or_default();
                return Err(Refusal::new(LINE, c.shown(), why).at(key));
            }
            let (longs, n) = options_of(git[sub], &git[sub + 1..]);
            let flag = git[sub] != "commit" || commit_flag;
            if flag && let Some(w) = longs.iter().find(|w| long_flag(w)) {
                return Err(Refusal::new(
                    LINE,
                    c.shown(),
                    format!(
                        "git {} --no-verify skips the repository's hooks (the secret scanner among them); run it without the flag{}",
                        git[sub],
                        if git[sub] == "commit" { REMEDY } else { "" }
                    ),
                )
                .at(*w));
            }
            if git[sub] == "commit"
                && commit_flag
                && let Some(w) = n
            {
                return Err(Refusal::new(
                    LINE,
                    c.shown(),
                    format!(
                        "git commit -n is --no-verify; it skips the repository's hooks. Run it without the flag{REMEDY}"
                    ),
                )
                .at(w));
            }
        }
    }
    if gits.is_empty() {
        return Ok(());
    }
    for value in env {
        let name = value.split_once(['=', '[', '+']).map(|(n, _)| n);
        if let Some(var) = SWITCHES.iter().find(|v| Some(**v) == name) {
            let c = gits[0];
            return Err(Refusal::new(
                LINE,
                c.shown(),
                format!(
                    "{var}=... switches the repository's hooks off; run the command without it"
                ),
            )
            .at(format!("{var}=")));
        }
    }
    Ok(())
}

/// When command `c` runs `env` (as its program word, or an unquoted word after a wrapper the
/// reader does not know): where env stands, and where the command it runs begins, after env's
/// options (with the values of `-u` and `-C`) and the `NAME=value` words, read by their value.
fn env_run(c: &Command) -> Option<(usize, usize)> {
    let p = c
        .words
        .iter()
        .enumerate()
        .position(|(i, w)| (i == 0 || !w.quoted()) && words::names(&w.value, "env"))?;
    let mut q = p + 1;
    while q < c.words.len() {
        let v = c.words[q].value.as_str();
        if matches!(v, "-u" | "--unset" | "-C" | "--chdir") {
            q += 2;
        } else if v.starts_with('-') || assignment_value(v) {
            q += 1;
        } else {
            break;
        }
    }
    Some((p, q.min(c.words.len())))
}

/// True when `value` reads as `NAME=...`.
fn assignment_value(value: &str) -> bool {
    value.split_once('=').is_some_and(|(n, _)| {
        n.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// git's options before the subcommand (each with its value) and where the subcommand stands,
/// for the git command of words `git`.
fn git_subcommand(git: &[&str]) -> (Vec<String>, Option<usize>) {
    let mut options = Vec::new();
    let mut j = 1;
    while j < git.len() && git[j].starts_with('-') {
        if shell::git_takes_value(git[j]) {
            options.push(git[j..(j + 2).min(git.len())].join(" "));
            j += 2;
        } else {
            options.push(git[j].to_string());
            j += 1;
        }
    }
    (options, (j < git.len()).then_some(j))
}

/// The key and the reason when git option `o` (with its value) sets the hooks' configuration:
/// `-c core.hooksPath=...` or `-c hook.*`, spaced or joined.
fn hooks_config(o: &str) -> Option<(&'static str, &'static str)> {
    let value = o.strip_prefix("-c")?.trim_start().to_ascii_lowercase();
    if value.starts_with("core.hookspath=") {
        return Some((
            "-c core.hooksPath=",
            "git -c core.hooksPath=... switches the repository's hooks off",
        ));
    }
    if value.starts_with("hook.") {
        return Some(("-c hook.", "git -c hook.* overrides the repository's hooks"));
    }
    None
}

/// What git's option parser for `sub` reads as options in `args`, the words after the
/// subcommand: the long options as written, and the first short bundle in which `n` is an option
/// letter. The value of an option that takes one is skipped, attached (`-mn`, `--message=-n`) or
/// as the next word (`-m -n`, `--message -n`), and `--` ends the options, so a message or a
/// pathspec is never read as a flag. A long option written as an abbreviation of one that takes a
/// value takes it too.
fn options_of<'a>(sub: &str, args: &[&'a str]) -> (Vec<&'a str>, Option<&'a str>) {
    // Per subcommand: short letters whose value is the rest of the word or the next word, short
    // letters whose optional value can only be attached, and long options that take a value.
    let (valued, attached, long): (&str, &str, &[&str]) = match sub {
        "commit" => (
            "mFCct",
            "Su",
            &[
                "message",
                "file",
                "reuse-message",
                "reedit-message",
                "template",
                "author",
                "date",
                "cleanup",
                "trailer",
                "fixup",
                "squash",
                "pathspec-from-file",
            ],
        ),
        "push" => ("o", "", &["push-option", "repo", "receive-pack", "exec"]),
        "merge" => (
            "mFsX",
            "S",
            &[
                "message",
                "file",
                "strategy",
                "strategy-option",
                "cleanup",
                "into-name",
            ],
        ),
        "pull" => (
            "sXo",
            "S",
            &[
                "strategy",
                "strategy-option",
                "server-option",
                "upload-pack",
                "depth",
                "shallow-since",
                "shallow-exclude",
                "deepen",
                "negotiation-tip",
            ],
        ),
        _ => (
            "",
            "CpS",
            &[
                "directory",
                "exclude",
                "include",
                "patch-format",
                "resolvemsg",
            ],
        ),
    };
    let (mut longs, mut n) = (Vec::new(), None);
    let mut k = 0;
    while k < args.len() {
        let w = args[k];
        k += 1;
        if w == "--" {
            break;
        }
        if let Some(name) = w.strip_prefix("--") {
            longs.push(w);
            // git takes an abbreviation for the option it names (`--mes` is `--message`); one
            // that would be ambiguous makes git stop before it runs anything.
            if !name.is_empty() && !name.contains('=') && long.iter().any(|l| l.starts_with(name)) {
                k += 1;
            }
            continue;
        }
        let Some(letters) = w.strip_prefix('-') else {
            continue;
        };
        for (p, ch) in letters.char_indices() {
            if valued.contains(ch) {
                if p + ch.len_utf8() == letters.len() {
                    k += 1;
                }
                break;
            }
            if attached.contains(ch) {
                break;
            }
            if ch == 'n' && n.is_none() {
                n = Some(w);
            }
        }
    }
    (longs, n)
}

/// `--no-verify`, or an abbreviation of it git accepts (from `--no-ver`), with or without a value.
fn long_flag(w: &str) -> bool {
    let name = w.split('=').next().unwrap_or(w);
    name.len() >= "--no-ver".len() && "--no-verify".starts_with(name)
}

/// The hook as it read the command before Issue 1094, for a command that cannot be cut into
/// words.
fn check_text(command: &str, commit_flag: bool) -> Result<(), Refusal> {
    let command = command.to_string();
    if let Some((matched, why)) = shell::unreadable_at(&command) {
        return refuse(matched, why);
    }
    let (segments, assigns) = shell::segments_and_assignments(&command);
    for segment in segments.iter().filter(|s| !s.is_empty()) {
        let flat = shell::flat_segment(segment, &assigns);
        let mut subs = ["commit", "push", "merge", "pull", "am"].map(|s| has_git_subcmd(&flat, s));
        if !commit_flag {
            subs[0] = false;
        }
        if !subs.iter().any(|&s| s) {
            continue;
        }
        // The long flag and each abbreviation git accepts (from `--no-ver`), with or without a
        // value: the deny rules on git commit text that also held the abbreviations are gone
        // (Issue 300).
        if has(
            &flat,
            r"(^|[[:space:]])--no-ver(i|if|ify)?(=[^[:space:]]*)?([[:space:]]|$)",
        ) {
            let which = ["commit", "push", "merge", "pull", "am"]
                .iter()
                .zip(subs)
                .find(|(_, s)| *s)
                .map(|(n, _)| *n)
                .unwrap_or("am");
            return Err(Refusal::new(
                LINE,
                flat.trim(),
                format!(
                    "git {which} --no-verify skips the repository's hooks (the secret scanner among them); run it without the flag{}",
                    if which == "commit" { REMEDY } else { "" }
                ),
            )
            .at(" --no-ver"));
        }
        if subs[0]
            && (has(&flat, r"(^|[[:space:]])-n([[:space:]]|$)")
                || has(&flat, r"(^|[[:space:]])-[a-zA-Z]*n[a-zA-Z]+([[:space:]]|$)")
                || has(&flat, r"(^|[[:space:]])-[a-zA-Z]+n([[:space:]]|$)"))
        {
            // The short option that holds the n, kept in view when the segment is cut.
            let bundle = flat
                .split_whitespace()
                .find(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('n'))
                .map(|w| format!(" {w}"))
                .unwrap_or_default();
            return Err(Refusal::new(
                LINE,
                flat.trim(),
                format!(
                    "git commit -n is --no-verify; it skips the repository's hooks. Run it without the flag{REMEDY}"
                ),
            )
            .at(bundle));
        }
    }
    let mut whole = shell::plain_git(&shell::flatten_text(&command));
    if !assigns.is_empty() {
        whole = shell::expand(&whole, &assigns);
    }
    let any_sub = r"(commit|push|merge|pull|am)";
    if has(
        &whole,
        &format!(r"(^|[[:space:]])git[[:space:]]+{any_sub}([[:space:]]|$)"),
    ) || has(
        &whole,
        &format!(r"(^|[[:space:]])git[[:space:]].*[[:space:]]{any_sub}([[:space:]]|$)"),
    ) {
        for var in ["HUSKY", "SKIP_SECRET_SCAN", "NO_VERIFY"] {
            if has(&whole, &format!(r"(^|[[:space:]]){var}=")) {
                return refuse(
                    format!("{var}="),
                    format!(
                        "{var}=... switches the repository's hooks off; run the command without it"
                    ),
                );
            }
        }
    }
    if (has(&whole, r"(^|[[:space:]])git[[:space:]]+-c")
        || has(&whole, r"(^|[[:space:]])git[[:space:]].*[[:space:]]-c"))
        && has(&whole, &format!(r"(^|[[:space:]]){any_sub}([[:space:]]|$)"))
    {
        if icase(&whole, r"(^|[[:space:]])-c[[:space:]]*core\.hookspath=") {
            return refuse(
                "-c core.hooksPath=",
                "git -c core.hooksPath=... switches the repository's hooks off",
            );
        }
        if icase(&whole, r"(^|[[:space:]])-c[[:space:]]*hook\.") {
            return refuse("-c hook.", "git -c hook.* overrides the repository's hooks");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(command: &str) -> Value {
        json!({"tool_name": "Bash", "tool_input": {"command": command}})
    }

    #[test]
    fn an_abbreviation_of_the_long_flag_is_refused_where_the_text_is_read() {
        let flag = [
            "--no-ver",
            "--no-veri",
            "--no-verif",
            "--no-verify",
            "--no-verify=1",
        ];
        for f in flag {
            for sub in ["commit", "push origin x"] {
                let c = format!("git {sub} {f} -m x");
                assert!(check(&bash(&c)).is_err(), "{c}");
            }
            let push = format!("git push {f} origin x");
            assert!(check_code_run(&bash(&push)).is_err(), "{push}");
            // The worker's commit flag is git's prepare-commit-msg's, on Linux and on macOS.
            let commit = format!("git commit {f} -m x");
            assert_eq!(
                check_code_run(&bash(&commit)).is_ok(),
                cfg!(any(target_os = "linux", target_os = "macos")),
                "{commit}"
            );
        }
        for c in [
            "git commit --mes '-n'",
            "git commit --mes -n",
            "git commit --mess --no-verify",
            "git commit --no-verbose -m x",
            "git merge --no-verify-signatures x",
            "git commit -m x",
        ] {
            assert!(check(&bash(c)).is_ok(), "{c}");
        }
    }

    #[test]
    fn a_switch_is_read_where_it_sets_gits_environment_by_its_unquoted_value() {
        for c in [
            "env \"HUSKY=0\" git commit -m x",
            "env 'SKIP_SECRET_SCAN=1' git push origin x",
            "export 'HUSKY=0'; git commit -m x",
            "declare -x \"NO_VERIFY=1\"; git push origin x",
            "HUSKY=0 git commit -m x",
            "stdbuf -o0 env HUSKY=0 git commit -m x",
            "E=HUSKY=0; export \"$E\"; git commit -m x",
            "env \"HUSKY=0\" \"git\" commit -m x",
            "env \"X=1\" \"git\" push --no-verify",
            "env \"HUSKY=0\" nice \"git\" commit -m x",
            "env \"X=1\" nice -n 5 \"git\" push --no-verify",
            "env -u X \"HUSKY=0\" git commit -m x",
        ] {
            assert!(check(&bash(c)).is_err(), "{c}");
            assert!(check_code_run(&bash(c)).is_err(), "{c}");
        }
        for c in [
            "git commit -m HUSKY=0",
            "git commit -m 'HUSKY=0 is refused'",
            "git commit -m x -- HUSKY=0",
            "git push origin HUSKY=0",
            "echo HUSKY=0; git commit -m x",
            "echo \"git\" push --no-verify",
            "git pull -o --no-verify origin",
            "git pull --server-option --no-verify origin",
            "git commit -m x -- git push --no-verify",
            "git commit -m x -- git commit -n",
        ] {
            assert!(check(&bash(c)).is_ok(), "{c}");
            assert!(check_code_run(&bash(c)).is_ok(), "{c}");
        }
    }
}
