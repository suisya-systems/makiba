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
//! The command is read as `deny-dangerous-git` reads it (see `shell`), so quoted text counts too:
//! a commit whose message holds the flag's letters is refused, naming the remedy `-F <file>`.
//!
//! `makiba hook deny-no-verify-code-run` (Issue 300) is the worker's: on Linux it leaves out the
//! two checks of `git commit`'s flag, which git's own `prepare-commit-msg` holds in a code run
//! from git's argv (`git_hook::skipping_flag`), so a message holding the letters commits.
//! Elsewhere it is this hook.

use super::Refusal;
use super::deny_dangerous_git::has_git_subcmd;
use super::re::Re;
use super::shell;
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

/// The worker's hook: git's `prepare-commit-msg` holds `git commit`'s flag (Linux only).
pub fn check_code_run(payload: &Value) -> Result<(), Refusal> {
    check_with(payload, !cfg!(target_os = "linux"))
}

/// The hook; `commit_flag` false leaves `git commit`'s flag to git's own hook.
fn check_with(payload: &Value, commit_flag: bool) -> Result<(), Refusal> {
    let command = super::command(payload);
    if command.is_empty() {
        return Ok(());
    }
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
            // The worker's commit flag is git's prepare-commit-msg's on Linux.
            let commit = format!("git commit {f} -m x");
            assert_eq!(
                check_code_run(&bash(&commit)).is_ok(),
                cfg!(target_os = "linux"),
                "{commit}"
            );
        }
        for c in [
            "git commit --no-verbose -m x",
            "git merge --no-verify-signatures x",
            "git commit -m x",
        ] {
            assert!(check(&bash(c)).is_ok(), "{c}");
        }
    }
}
