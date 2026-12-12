//! The secretary's Bash calls that wait on CI or loop on sleep (Issue 2020), checked first by
//! `makiba hook merge-gate`, the secretary's own `PreToolUse` hook on Bash. While a shell call
//! runs the secretary takes no input; makibad watches CI and sends its notice
//! (skills/pull-request/SKILL.md).
//!
//! A call whose `tool_input.run_in_background` is JSON `true` is not checked. Otherwise the
//! command is read with the shared word reader (`words::commands_as_written`: wrappers resolved,
//! no variable expanded), and it refuses, in strict accepted forms rather than a parse of every
//! spelling:
//!
//! - `gh run watch`, and `gh pr checks` with `--watch` (or `--watch=<v>`, v not `false`) or with
//!   a later word it cannot read; a gh group, or the subcommand of `gh run` and `gh pr`, it
//!   cannot read;
//! - `sleep` other than one plain number of at most five seconds (`2`, `0.5`, `5s`);
//! - any `sleep` on a line that holds `while` or `until` as a word: the word reader drops shell
//!   keywords, so which commands sit inside a loop is not known, and this text rule stands in;
//! - a shell reading its commands from standard input (a heredoc, a pipe: no `-c` and no script
//!   operand, or `-s`), or `source` of standard input, on a line that names sleep or watch;
//! - a line the word reader cannot read (an unclosed quote) that names sleep or watch.
//!
//! The bodies it reads again, each as text of its own, to three levels, a loop around them
//! counting for them: a program word holding a blank or an operator (how the reader leaves a
//! quoted `eval` argument), the words after an `eval`, and the body of a shell's `-c`. Under a
//! program that may run its arguments and that the reader does not unwrap (`stdbuf`, `setsid`,
//! `ssh`: anything but merge-gate's text programs), the command starts at the first later word,
//! written without quotes, that names gh, sleep or a shell. A mention (`echo "gh run watch"`, a
//! commit message, a heredoc fed to `cat`) passes.
//!
//! Out of reach: `for` and `select` loops with short sleeps, a wait written in another language
//! (`python3 -c`, `perl -e`, `node -e`), a script on disk, `read -t`, `tail -f`, `watch` without
//! gh (merge-gate refuses it with gh), and a loop with no sleep. It may refuse `until` or `eval`
//! written as text beside a sleep command.

use super::Refusal;
use super::words::{self, Word};
use serde_json::Value;

/// The step this check holds.
const LINE: crate::lines::Id = crate::lines::S_25;

/// How deep bodies inside bodies are read.
const DEPTH: usize = 3;

/// The longest sleep that passes, in seconds.
const LONGEST_SLEEP: f64 = 5.0;

/// What every refusal ends with.
const TAIL: &str = "while a shell call runs the secretary takes no input; makibad watches CI and sends its notice; a wait that must run goes with run_in_background";

/// The options of GNU parallel that take the next word as their value.
const PARALLEL_VALUED: &[&str] = &[
    "-j",
    "-P",
    "-n",
    "-N",
    "-S",
    "-L",
    "-l",
    "-a",
    "-d",
    "-I",
    "-E",
    "--jobs",
    "--max-args",
    "--sshlogin",
    "--arg-file",
    "--delimiter",
    "--timeout",
];

/// The shells whose `-c` body and standard input are read.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];

pub fn check(payload: &Value) -> Result<(), Refusal> {
    if super::field(payload, "/tool_name") != "Bash" {
        return Ok(());
    }
    if payload.pointer("/tool_input/run_in_background") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    let command = super::command(payload);
    match refused(&command, 0, false) {
        Some((matched, why)) => {
            Err(Refusal::new(LINE, command.trim(), format!("{why}; {TAIL}")).at(matched))
        }
        None => Ok(()),
    }
}

/// True when `text` holds `word` as a whole word.
fn holds(text: &str, word: &str) -> bool {
    let b = text.as_bytes();
    let part = |i: usize| {
        b.get(i)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
    };
    let before = |i: usize| i > 0 && part(i - 1);
    text.match_indices(word)
        .any(|(i, _)| !before(i) && !part(i + word.len()))
}

/// True when `text` names sleep or watch as a word.
fn names_a_wait(text: &str) -> bool {
    holds(text, "sleep") || holds(text, "watch")
}

/// True when the word's value holds what the reader could not know (a parameter, a substitution).
fn unknown(w: &Word) -> bool {
    w.value.contains(['$', '`'])
}

/// The matched text and the reason, for a refused `text`; `None` when it passes. `in_loop`: an
/// enclosing text, of which `text` is a body, holds while or until.
fn refused(text: &str, depth: usize, in_loop: bool) -> Option<(String, String)> {
    if depth > DEPTH {
        return names_a_wait(text).then(|| {
            (
                text.to_string(),
                format!("a body nested deeper than {DEPTH} levels names sleep or watch"),
            )
        });
    }
    let Ok(commands) = words::commands_as_written(text) else {
        return names_a_wait(text).then(|| {
            (
                text.to_string(),
                "the command cannot be read as the shell runs it, and names sleep or watch"
                    .to_string(),
            )
        });
    };
    let looping = in_loop || holds(text, "while") || holds(text, "until");
    // The words after an `eval`, which the reader resolves away as a wrapper; and a sleep that
    // `xargs` or `parallel` runs, whose operands come from their input, not from the line.
    if let Ok(simple) = words::simple_commands(text) {
        for ws in &simple {
            if let Some(shown) = fed_sleep(ws) {
                return Some((
                    shown,
                    "a sleep run by xargs or parallel takes its operands from their input".into(),
                ));
            }
            for (i, w) in ws.iter().enumerate() {
                if w.value == "eval" {
                    let body = values(&ws[i + 1..]).join(" ");
                    if let Some(r) = refused(&body, depth + 1, looping) {
                        return Some(r);
                    }
                }
            }
        }
    }
    commands
        .iter()
        .find_map(|c| refused_command(c, text, looping, depth))
}

/// The simple command `ws` as written, when it runs sleep through `xargs` or `parallel`: the
/// reader resolves it through an unquoted xargs to the program sleep (so `xargs echo sleep` and
/// `echo xargs sleep` are not), or its program word is parallel and its first word that is not
/// an option or an option's value names sleep.
fn fed_sleep(ws: &[Word]) -> Option<String> {
    let raw: Vec<&str> = ws.iter().map(|w| w.raw.as_str()).collect();
    let text = raw.join(" ");
    let by_xargs = ws
        .iter()
        .position(|w| !w.quoted() && words::names(&w.value, "xargs"))
        .is_some_and(|x| {
            let sleep_at = ws.iter().position(|w| words::names(&w.value, "sleep"));
            sleep_at.is_some_and(|s| s > x)
                && words::commands_as_written(&text)
                    .is_ok_and(|cs| cs.iter().any(|c| words::names(c.program(), "sleep")))
        });
    let by_parallel = || {
        let p = ws.iter().position(|w| !words::is_assignment(w))?;
        if !words::names(&ws[p].value, "parallel") {
            return None;
        }
        let mut i = p + 1;
        while let Some(w) = ws.get(i) {
            if !w.value.starts_with('-') {
                return Some(words::names(&w.value, "sleep"));
            }
            i += if PARALLEL_VALUED.contains(&w.value.as_str()) {
                2
            } else {
                1
            };
        }
        None
    };
    (by_xargs || by_parallel() == Some(true)).then_some(text)
}

fn values(ws: &[Word]) -> Vec<&str> {
    ws.iter().map(|w| w.value.as_str()).collect()
}

/// One command of `text`: why it is refused, if it is.
fn refused_command(
    c: &words::Command,
    text: &str,
    looping: bool,
    depth: usize,
) -> Option<(String, String)> {
    let first = c.words.first()?;
    let vals = values(&c.words);
    let shown = c.shown();
    // A quoted `eval` argument, left as one program word.
    if first
        .value
        .contains([' ', '\t', '\n', ';', '&', '|', '<', '>', '(', ')'])
    {
        return refused(&vals.join(" "), depth + 1, looping);
    }
    let program = first.value.as_str();
    if words::names(program, "gh") {
        return refused_gh(&c.words[1..]).map(|why| (shown, why));
    }
    if words::names(program, "sleep") {
        if looping {
            return Some((
                shown,
                "a sleep on a line with a while or until loop polls in the foreground".into(),
            ));
        }
        return (!short_sleep(&vals[1..])).then(|| {
            (
                shown.clone(),
                format!(
                    "{shown} is not one plain number of at most {LONGEST_SLEEP} seconds (such as sleep 2)"
                ),
            )
        });
    }
    let from_stdin = || {
        names_a_wait(text).then(|| {
            (
                shown.clone(),
                "a shell reading its commands from standard input, on a line that names sleep or watch, cannot be read".to_string(),
            )
        })
    };
    if SHELLS.iter().any(|s| words::names(program, s)) {
        // Both readings of an option cluster holding `o` or `O`: refused if either finds a wait.
        return [false, true].into_iter().find_map(|attached| {
            match shell_mode(&vals[1..], attached) {
                Shell::Body(body) => refused(body, depth + 1, looping),
                Shell::Stdin => from_stdin(),
                Shell::Script => None,
            }
        });
    }
    if matches!(program, "source" | ".") && matches!(vals.get(1), Some(&"/dev/stdin" | &"-")) {
        return from_stdin();
    }
    // A program that may run its arguments (a wrapper the reader does not know, such as
    // `stdbuf`, `setsid` or `ssh`): the command from the first later word, written without
    // quotes, that names gh, sleep or a shell. A text program's words are mentions.
    if super::merge_gate::TEXT.contains(&words::base(program).as_str()) {
        return None;
    }
    let at = ["gh", "sleep"]
        .iter()
        .chain(SHELLS)
        .flat_map(|name| c.calls(name))
        .filter(|&i| i > 0)
        .min()?;
    let inner = words::Command {
        assigns: Vec::new(),
        words: c.words[at..].to_vec(),
    };
    refused_command(&inner, text, looping, depth)
}

/// `sleep`'s arguments are one plain number of at most `LONGEST_SLEEP` seconds, or none (sleep
/// with no operand fails at once; `command -v sleep` reaches here as a bare `sleep` too).
fn short_sleep(args: &[&str]) -> bool {
    let arg = match args {
        [] => return true,
        [arg] => arg,
        _ => return false,
    };
    let number = arg.strip_suffix('s').unwrap_or(arg);
    let plain = !number.is_empty()
        && !number.starts_with('.')
        && !number.ends_with('.')
        && number.chars().all(|c| c.is_ascii_digit() || c == '.')
        && number.matches('.').count() <= 1;
    plain && number.parse::<f64>().is_ok_and(|n| n <= LONGEST_SLEEP)
}

/// How a shell reads its commands.
enum Shell<'a> {
    /// `-c`: the body given.
    Body(&'a str),
    /// From standard input: `-s`, or no operand.
    Stdin,
    /// A script on disk.
    Script,
}

/// The shell's options walked: `--` or `-` ends them; in a cluster `c` marks `-c`, `s` marks
/// `-s`; `--rcfile` and `--init-file` take the next word. An `o` or `O` takes the next word
/// (bash: `-oc errexit 'body'`); with `attached`, the rest of its cluster is its value when
/// there is a rest (zsh: `-oerrexit -c 'body'`).
fn shell_mode<'a>(args: &[&'a str], attached: bool) -> Shell<'a> {
    let (mut i, mut body, mut stdin) = (0, false, false);
    while let Some(&a) = args.get(i) {
        if a == "--" || a == "-" {
            i += 1;
            break;
        }
        if a.starts_with("--") {
            i += if a == "--rcfile" || a == "--init-file" {
                2
            } else {
                1
            };
            continue;
        }
        if a.len() > 1 && (a.starts_with('-') || a.starts_with('+')) {
            let mut takes = 0;
            let letters: Vec<char> = a[1..].chars().collect();
            for (k, ch) in letters.iter().enumerate() {
                match ch {
                    'c' => body = true,
                    's' => stdin = true,
                    'o' | 'O' if attached && k + 1 < letters.len() => break,
                    'o' | 'O' => takes += 1,
                    _ => {}
                }
            }
            i += 1 + takes;
            continue;
        }
        break;
    }
    match args.get(i) {
        Some(b) if body => Shell::Body(b),
        // `-c` with no body runs nothing.
        None if body => Shell::Script,
        _ if stdin => Shell::Stdin,
        None => Shell::Stdin,
        Some(_) => Shell::Script,
    }
}

/// A `gh` call (its words after `gh`): why it is refused, if it is.
fn refused_gh(args: &[Word]) -> Option<String> {
    let unreadable = |w: &Word| {
        format!(
            "gh's word {:?} cannot be read here (it could ask to watch CI)",
            w.raw
        )
    };
    let mut i = 0;
    while i < args.len() && args[i].value.starts_with('-') {
        let takes = matches!(args[i].value.as_str(), "-R" | "--repo" | "--hostname");
        i += if takes { 2 } else { 1 };
    }
    let group = args.get(i)?;
    if unknown(group) {
        return Some(unreadable(group));
    }
    let g = group.value.to_lowercase();
    if g != "run" && g != "pr" {
        return None;
    }
    let rest = &args[i + 1..];
    let mut j = 0;
    while j < rest.len() && rest[j].value.starts_with('-') {
        j += if super::deny_push::takes_value(&rest[j].value) {
            2
        } else {
            1
        };
    }
    let sub = rest.get(j)?;
    if unknown(sub) {
        return Some(unreadable(sub));
    }
    match (g.as_str(), sub.value.to_lowercase().as_str()) {
        ("run", "watch") => Some("gh run watch waits on CI in the foreground".into()),
        ("pr", "checks") => rest[j + 1..].iter().find_map(|w| {
            if unknown(w) {
                return Some(unreadable(w));
            }
            let v = w.value.as_str();
            (v == "--watch" || (v.starts_with("--watch=") && v != "--watch=false"))
                .then(|| "gh pr checks --watch waits on CI in the foreground".into())
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Shell, refused, shell_mode, short_sleep};

    /// The diff review of Issue 2020, round 1: a loop around a body counts for the body, and a
    /// wrapper the word reader does not unwrap does not hide a wait.
    #[test]
    fn a_loop_around_a_body_and_an_unknown_wrapper_do_not_hide_a_wait() {
        for cmd in [
            "while true; do bash -c 'sleep 2'; done",
            "until x; do eval 'sleep 1'; done",
            "while :; do eval sleep 1; done",
            "stdbuf -oL gh run watch 123",
            "setsid sleep 60",
            "stdbuf -oL gh pr checks 7 --watch",
            "setsid bash -c 'sleep 60'",
        ] {
            assert!(refused(cmd, 0, false).is_some(), "not refused: {cmd:?}");
        }
        for cmd in [
            "echo gh run watch 1",
            "printf '%s' sleep 60",
            "git log --grep sleep",
            "stdbuf -oL sleep 2",
            "bash -c 'sleep 2'",
        ] {
            assert_eq!(refused(cmd, 0, false), None, "{cmd:?}");
        }
    }

    /// The diff review of Issue 2020, round 2: an option value attached to its letter (zsh)
    /// does not take the `-c` after it, and a name looked up is not a sleep.
    #[test]
    fn an_attached_option_value_does_not_hide_a_body_and_a_lookup_passes() {
        for cmd in [
            "zsh -oerrexit -c 'sleep 60'",
            "bash -Oextglob -c 'gh run watch 1'",
            "zsh -o errexit -c 'sleep 60'",
            "bash -oc errexit 'sleep 600'",
        ] {
            assert!(refused(cmd, 0, false).is_some(), "not refused: {cmd:?}");
        }
        for cmd in [
            "command -v sleep",
            "command -V sleep",
            "type sleep",
            "zsh -oerrexit -c 'sleep 2'",
        ] {
            assert_eq!(refused(cmd, 0, false), None, "{cmd:?}");
        }
    }

    /// The diff review of Issue 2020, round 4: a sleep fed its operands by xargs or parallel.
    #[test]
    fn a_sleep_fed_by_xargs_or_parallel_is_refused() {
        for cmd in [
            "echo 600 | xargs sleep",
            "echo 600 | xargs sleep 2",
            "echo 600 | xargs -n1 sleep",
            "echo 600 | parallel sleep",
            "echo 600 | /usr/bin/xargs /bin/sleep",
            "echo 600 | parallel -j 4 sleep",
            "echo 600 | env xargs sleep",
        ] {
            assert!(refused(cmd, 0, false).is_some(), "not refused: {cmd:?}");
        }
        // The diff review, round 5: a mention of xargs or sleep among a text program's words.
        for cmd in [
            "echo a b | xargs echo sleep-free",
            "printf 'xargs sleep'",
            "echo xargs sleep 60",
            "printf foo | xargs echo sleep",
            "echo 600 | parallel echo sleep",
            "echo 600 | parallel -j 4 echo sleep",
        ] {
            assert_eq!(refused(cmd, 0, false), None, "{cmd:?}");
        }
    }

    #[test]
    fn a_short_sleep_is_one_plain_number_of_at_most_five_seconds() {
        for ok in [&["2"][..], &["0.5"], &["5"], &["5s"], &["0"], &[]] {
            assert!(short_sleep(ok), "{ok:?}");
        }
        for no in [
            &["6"][..],
            &["5.1"],
            &["1m"],
            &["infinity"],
            &[".5"],
            &["1."],
            &["1.2.3"],
            &["$N"],
            &["2", "2"],
            &["-1"],
            &["1e9"],
        ] {
            assert!(!short_sleep(no), "{no:?}");
        }
    }

    #[test]
    fn a_shells_options_are_walked_to_its_body_or_its_input() {
        let bash = |args: &[&'static str]| shell_mode(args, false);
        assert!(matches!(bash(&["-c", "x"]), Shell::Body("x")));
        assert!(matches!(bash(&["-lc", "x"]), Shell::Body("x")));
        assert!(matches!(bash(&["-oc", "errexit", "x"]), Shell::Body("x")));
        assert!(matches!(bash(&["-co", "errexit", "x"]), Shell::Body("x")));
        assert!(matches!(bash(&[]), Shell::Stdin));
        assert!(matches!(bash(&["-e"]), Shell::Stdin));
        assert!(matches!(bash(&["-s", "--", "a"]), Shell::Stdin));
        assert!(matches!(bash(&["wait.sh"]), Shell::Script));
        assert!(matches!(bash(&["--", "wait.sh"]), Shell::Script));
        // The attached reading: the rest of the cluster after `o` is its value.
        let zsh = |args: &[&'static str]| shell_mode(args, true);
        assert!(matches!(zsh(&["-oerrexit", "-c", "x"]), Shell::Body("x")));
        assert!(matches!(
            zsh(&["-o", "errexit", "-c", "x"]),
            Shell::Body("x")
        ));
        assert!(matches!(zsh(&["-co", "errexit", "x"]), Shell::Body("x")));
    }
}
