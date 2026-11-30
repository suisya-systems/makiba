//! `makiba hook deny-base` (M4-1): a `PreToolUse` hook on Bash that refuses a command running one
//! of the base's commands (`base::worker_denies().commands`). It is the second layer: the role
//! settings deny the command by permission rule first, and the sandbox refuses the Unix socket the
//! command would need.
//!
//! The payload is read by `hooks::read_payload`, which fails closed; a payload with no string
//! `tool_input.command` is refused too.
//!
//! The hook reads only the command's own words (Issue 1095, line L-N2,
//! docs/design/text-hook-refusals.md section 5.1), as the shared reader `words` cuts them. A
//! command is refused when a command's program word names the base's command: bare, by a path
//! ending in it, behind a wrapper the reader resolves (`env`, `sudo`, `xargs`, an unquoted `eval`,
//! find's `-exec`, ...), or in a substitution the shell runs (also in an unquoted heredoc's body).
//! After a wrapper the reader does not resolve (`UNRESOLVED`), any later word written without
//! quotes that names it counts too. Not read: a heredoc's body, the inside of a quoted word (a grep
//! pattern, a commit message), and so the quoted argument of `bash -c`, `sh -c` or `eval`. A
//! command the reader cannot cut into words is refused as such; its text is not read.
//!
//! Known limits: a command inside a quoted `bash -c`, `sh -c` or `eval` argument, a script file,
//! `source`, an alias, and a name built by expansion of a variable the reader does not know are
//! not seen; there the sandbox's refusal of the base's socket and folders holds the line.

use super::words;
use serde_json::Value;

/// Wrappers the shared reader does not resolve, after which every later unquoted word may be the
/// command that runs.
const UNRESOLVED: &[&str] = &[
    "doas", "ionice", "stdbuf", "setsid", "bash", "sh", "zsh", "dash", "ksh", "fish",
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
    let commands = words::commands(command)?;
    Ok(commands.iter().find_map(|c| {
        let program = c.program();
        let unresolved = UNRESOLVED.contains(&words::base(program).as_str());
        denied.iter().map(String::as_str).find(|d| {
            words::names(program, d)
                || (unresolved
                    && c.words[1..]
                        .iter()
                        .any(|w| !w.quoted() && words::names(&w.value, d)))
        })
    }))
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
