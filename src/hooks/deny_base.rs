//! `makiba hook deny-base` (M4-1): a `PreToolUse` hook on Bash that refuses a command running one
//! of the base's commands (`base::worker_denies().commands`). It is the second layer: the role
//! settings deny the command by permission rule first, and the sandbox refuses the Unix socket the
//! command would need.
//!
//! The payload is read by `hooks::read_payload`, which fails closed; a payload with no string
//! `tool_input.command` is refused too.
//!
//! The hook reads only the command's own words (Issue 1095, line L-N2,
//! docs/design/text-hook-refusals.md section 5.1): each simple command as the shared reader
//! `words::simple_commands` cuts it (its quotes removed, its redirections left out, the commands
//! of a substitution the shell runs included, also in an unquoted heredoc's body). A command is
//! refused when its program word, after leading assignments, names the base's command, bare or by
//! a path ending in it. After a wrapper (`WRAPPERS`) or find's `-exec`, every later word counts,
//! whatever the wrapper's options, so no option needs to be known. Right after a shell or `eval`
//! (`READERS`), a word written with quotes that holds a blank or an operator is a command text
//! (the argument of `bash -c`, `sh -c` or a quoted `eval`) and is not read; after any other
//! wrapper a quoted word counts like any other. Not read either: a heredoc's body and the arguments of any
//! other program (a grep pattern, a commit message). A command the reader cannot cut into words is
//! refused as such; its text is not read.
//!
//! Known limits: a command inside a quoted `bash -c`, `sh -c`, `eval` or `env -S` argument, a
//! script file, `source`, an alias, and a name built by expansion are not seen; there the
//! sandbox's refusal of the base's socket and folders holds the line. An argument of a wrapper's
//! option that names the base's command (`sudo -u hc ls`) is refused.

use super::words::{self, Word};
use serde_json::Value;

/// Words after which every later word of the same command may be the command that runs.
const WRAPPERS: &[&str] = &[
    "env", "sudo", "doas", "exec", "command", "builtin", "nohup", "nice", "ionice", "time",
    "timeout", "stdbuf", "setsid", "xargs", "eval", "bash", "sh", "zsh", "dash", "ksh", "fish",
    "!",
];

/// What the refusal names when the command cannot be cut into words.
const LOST: &str = "a command that cannot be cut into words";

/// `Ok` when the payload's command runs none of the base's commands; else the reason.
pub fn check(payload: &Value) -> Result<(), super::Refusal> {
    let command = payload
        .pointer("/tool_input/command")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            super::Refusal::new(
                super::FAIL_CLOSED,
                "the hook payload",
                "the hook payload has no string tool_input.command",
            )
        })?;
    match named(command, &crate::base::worker_denies().commands) {
        Ok(Some(name)) => Err(super::Refusal::new(
            "L-N2",
            format!("the command word {name}"),
            format!(
                "`{name}` is the base's command; no agent role may run it (spec section 1). Ask through the door's tools instead"
            ),
        )),
        Ok(None) => Ok(()),
        Err(words::Lost) => Err(super::Refusal::new(
            "L-N2",
            LOST,
            "the command cannot be cut into words, so whether it runs the base's command cannot be read; close its quotes, substitutions and heredocs, or put it in a script file",
        )),
    }
}

/// The first of `denied` that `command` runs, as far as its own words tell; `Lost` when the
/// command cannot be cut into words.
pub fn named<'a>(command: &str, denied: &'a [String]) -> Result<Option<&'a str>, words::Lost> {
    let commands = words::simple_commands(command)?;
    Ok(commands.iter().find_map(|c| first_run(c, denied)))
}

/// The wrappers that read a quoted argument again as a command text: the shells and `eval`.
const READERS: &[&str] = &["eval", "bash", "sh", "zsh", "dash", "ksh", "fish"];

/// The first of `denied` that the simple command of `words` runs.
fn first_run<'a>(words: &[Word], denied: &'a [String]) -> Option<&'a str> {
    let mut wrapped = false;
    // The last wrapper seen is a shell or eval.
    let mut reader = false;
    let mut past_command = false;
    for w in words {
        let v = w.value.as_str();
        if past_command {
            // An argument, unless find's -exec family starts a command here.
            wrapped = v.starts_with("-exec") || v.starts_with("-ok");
            reader = false;
            past_command = !wrapped;
            continue;
        }
        if !wrapped && (words::is_assignment(w) || descriptor_name(w)) {
            continue;
        }
        if reader && text(w) {
            continue;
        }
        if let Some(d) = denied.iter().find(|d| words::names(v, d)) {
            return Some(d);
        }
        let base = words::base(v);
        if WRAPPERS.contains(&base.as_str()) {
            wrapped = true;
            reader = READERS.contains(&base.as_str());
        } else if !wrapped {
            past_command = true;
        }
    }
    None
}

/// True when the word is the `{name}` of a redirection that sets a descriptor variable
/// (`{fd}>/dev/null cmd`), which the reader keeps as a word: it is not the program word.
fn descriptor_name(w: &Word) -> bool {
    w.raw
        .strip_prefix('{')
        .and_then(|r| r.strip_suffix('}'))
        .is_some_and(|n| {
            n.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// True when the word, after a shell or eval, is written with quotes and holds a blank or an
/// operator: a command text the shell or eval reads again (`bash -c '...'`, `eval '...'`), which
/// is not read. After any other wrapper a quoted word is a word like any other
/// (`env '/opt/my tools/hc'`).
fn text(w: &Word) -> bool {
    w.quoted()
        && w.value
            .contains(|c: char| c.is_whitespace() || ";&|<>()`$".contains(c))
}

#[cfg(test)]
mod tests {
    use super::named;

    fn hit(command: &str) -> bool {
        named(command, &["tool".to_string()]).is_ok_and(|n| n.is_some())
    }

    fn lost(command: &str) -> bool {
        named(command, &["tool".to_string()]).is_err()
    }

    #[test]
    fn command_words_are_found_past_quotes_lists_and_substitutions() {
        for c in [
            "tool ls",
            "/opt/bin/tool ls",
            "'tool' ls",
            "tool>/dev/null",
            "/opt/bin/tool<in",
            "tool 2>&1",
            "2>&1 /opt/bin/tool ls",
            ">&2 tool",
            "&>log tool",
            "X='a b' /opt/bin/tool ls",
            "echo \"$(tool ls)\"",
            "/opt/bin/to\\\nol ls",
            "t\\ool ls",
            "X=1 tool",
            ">log tool",
            "2> log tool",
            "echo a; tool",
            "echo a && tool",
            "cat f | tool",
            "echo $(tool ls)",
            "echo `tool`",
            "(tool)",
            "env -u X tool",
            "sudo -u me tool",
            "find . -exec tool {} ;",
            "if true; then tool; fi",
            "stdbuf -o0 tool",
            "bash -c tool",
            "eval tool ls",
            "eval 'tool' ls",
            "cat <<EOF\n$(tool ls)\nEOF",
            "/usr/bin/time -f %E tool ls",
            "time --format=%E tool ls",
            "/usr/bin/time -o out tool ls",
            "time -p tool ls",
            "eval tool 'ls '",
            "/usr/bin/time -pf %E tool ls",
            "time -fo tool ls",
            "sudo -Eu me tool",
            "sudo -uroot tool",
            "env -iu X tool",
            "env -uSHELL tool ls",
            "xargs -eE tool ls",
            "xargs -iI tool ls",
            "doas -u me tool",
            "env '/opt/my tools/bin/tool' ls",
            "find . -exec './my dir/tool' {} ;",
            "sudo \"../a b/tool\"",
            "{fd}>/dev/null tool ls",
            "env 'my dir/tool' ls",
            "env '/opt/a;b/tool' ls",
            "find . -exec 'my dir/tool' {} ;",
            "env bash -c tool",
        ] {
            assert!(hit(c), "{c}");
        }
    }

    #[test]
    fn arguments_longer_names_and_quoted_text_pass() {
        for c in [
            "echo tool",
            "grep -rn tool docs",
            "tools ls",
            "/opt/tool/bin/other",
            "cat tool.md",
            "bash -c 'tool ls'",
            "bash -c 'tool>/dev/null'",
            "sh -c \"/opt/bin/tool<in\"",
            "eval 'tool ls'",
            "eval 'echo /usr/bin/tool'",
            "eval \"echo; /opt/bin/tool\"",
            "env bash -c 'echo x /opt/tool'",
            "sudo sh -c '/opt/x; /usr/bin/tool'",
            "xargs sh -c 'echo /usr/bin/tool'",
            "grep -n 'a; tool ls' f",
            "cat <<'EOF'\ntool ls\nEOF",
            "git commit -m \"x\n\ntool ls\"",
        ] {
            assert!(!hit(c), "{c}");
            assert!(!lost(c), "{c}");
        }
    }

    #[test]
    fn a_command_that_cannot_be_cut_is_lost() {
        for c in ["grep 'a; tool ls' f; echo \"", "echo $(tool", "tool )"] {
            assert!(lost(c), "{c}");
        }
    }
}
