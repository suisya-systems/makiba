//! `makiba hook <name>`: the Claude Code hooks a role's settings name (spec section 14). Each reads
//! the hook payload on standard input; exit 0 lets the tool call run, exit 2 refuses it with the
//! reason on standard error. A `PreToolUse` hook that cannot start, crashes or times out refuses it
//! too, by `"onFailure": "block"` in the role settings (Issue 2585).
//!
//! Every hook reads its payload with `read_payload`, which fails closed as claude-org-ja's
//! `.hooks/lib` does (inventory HK-1): input that cannot be read, is empty or blank, is not one
//! JSON object, or carries a `tool_input` that is neither absent, null nor an object, is refused.
//!
//! Every refusal names the hook, the line it holds (its id and statement in `crate::lines`) and
//! the part of the input that matched (Issues 306, 1128), so that the agent need not guess which
//! rule stopped it, nor open a file to read it:
//!
//! ```text
//! makiba: refused by hook <name> (line <id>: <statement>): <reason>. Matched: "<text>"
//! ```
//!
//! A refusal of a Bash call before it runs has a second line, the agent's next step
//! (`next_step`, Issue 2877).
//!
//! For a hook whose refusals show no known private string (merge-gate), the refusals the frame
//! makes itself under line L-K11 are redacted the same way, within a bound, and a panic prints no
//! text of its own (Issue 2088).

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub mod apply_patch;
pub mod auto_refused;
pub mod ci_watch;
pub mod conversation_language;
pub mod deny_base;
pub mod deny_dangerous_git;
pub mod deny_foreground_subagent;
pub mod deny_no_verify;
pub mod deny_push;
pub mod deny_rm_expansion;
pub mod deny_workers_delete;
pub mod full_suite;
pub mod gh_body;
pub mod git_hook;
pub mod merge_gate;
pub mod premise_check;
pub mod private_repos;
pub mod private_strings;
pub mod private_writes;
pub mod re;
pub mod refusal_record;
pub mod secretary_boundary;
pub mod secretary_reads;
pub mod shell;
pub mod test_commit;
pub mod tracked_files;
pub mod tracked_write;
pub mod words;
pub mod worker_boundary;

/// The folders the `$TMPDIR` of a Bash command may be (`command_tmp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandTmp {
    /// `<own>/claude-<uid>`, then `<own>`: both lie in the launch's own temporary folder.
    pub own: Vec<PathBuf>,
    /// `/tmp/claude-<uid>`, which every launch of the user shares.
    pub shared: PathBuf,
}

/// The folders the `$TMPDIR` of a Bash command may be, where the hook that judges it sees `own`
/// as its `TMPDIR` (Issue 2672). A hook sees the folder the launch names; Claude Code gives a
/// sandboxed command another. Measured 2026-12-22 with settings makibad wrote: `<own>/claude-<uid>`
/// on Linux (x86_64, claude 2.1.355) and on one Intel Mac (macOS 26.7.5, claude 2.1.354); on that
/// Mac the shared `/tmp/claude-<uid>` where `<own>` was over 33 characters. Not measured on Apple
/// silicon.
pub fn command_tmp(own: &Path) -> CommandTmp {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    CommandTmp {
        own: vec![own.join(format!("claude-{uid}")), own.to_path_buf()],
        shared: PathBuf::from(format!("{}-{uid}", crate::agents::CLAUDE_SHARED_TMP[0])),
    }
}

/// Why a hook refuses: the line of `crate::lines` it holds, the part of the input that
/// matched, and the reason with what to do instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub line: crate::lines::Id,
    pub matched: String,
    pub reason: String,
    /// The words inside `matched` that the hook refused on, kept in view when `matched` is cut.
    pub key: Option<String>,
}

impl Refusal {
    pub fn new(
        line: crate::lines::Id,
        matched: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Refusal {
            line,
            matched: matched.into(),
            reason: reason.into(),
            key: None,
        }
    }

    /// The refusal with `key`, the words inside the matched text that were refused on.
    pub fn at(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// The line a refusal by hook `name` prints.
    pub fn message(&self, name: &str) -> String {
        format!(
            "makiba: refused by hook {name} (line {}: {}): {}. Matched: \"{}\"",
            self.line,
            crate::lines::statement(self.line),
            self.reason.trim_end_matches('.'),
            shown(&self.matched, self.key.as_deref())
        )
    }
}

/// The longest matched text a refusal shows, in characters.
const SHOWN: usize = 200;

/// `text` on one line (a newline shown as `\n`). Text longer than `SHOWN` characters is cut in
/// the middle, so that its start and its end are shown; when `key` is inside the cut part, the
/// part around `key` is shown in place of the end.
fn shown(text: &str, key: Option<&str>) -> String {
    let one = text.trim().replace('\n', "\\n");
    let chars: Vec<char> = one.chars().collect();
    if chars.len() <= SHOWN {
        return one;
    }
    let take = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let half = SHOWN / 2;
    let key_at = key
        .map(|k| k.trim().replace('\n', "\\n"))
        .filter(|k| !k.is_empty())
        .and_then(|k| {
            one.find(&k)
                .map(|byte| (one[..byte].chars().count(), k.chars().count()))
        });
    match key_at {
        // The key ends after the head and starts before the tail: show the part around it.
        Some((at, len)) if at + len > half && at < chars.len() - half => {
            let head = half.min(at);
            let around = half.max(len);
            let from = at.saturating_sub((around - len) / 2).max(head);
            let to = (from + around).min(chars.len());
            let gap = if from > head { "..." } else { "" };
            let tail = if to < chars.len() { "..." } else { "" };
            format!("{}{gap}{}{tail}", take(0, head), take(from, to))
        }
        _ => format!(
            "{}...{}",
            take(0, half),
            take(chars.len() - half, chars.len())
        ),
    }
}

/// The line a hook that cannot read its input holds.
const FAIL_CLOSED: crate::lines::Id = crate::lines::L_K11;

/// A hook: the payload in, `Err` to refuse.
type Hook = fn(&Value) -> Result<(), Refusal>;

/// What a hook whose refusals show no known private string does to a refusal the frame makes
/// itself (Issue 2088): the same redaction as its own refusals.
type Redact = fn(Refusal) -> Refusal;

/// Each hook with the lines its refusals name, [`FAIL_CLOSED`] aside, which each may name, and
/// the redaction of the frame's own refusals, for a hook whose refusals are redacted.
const HOOKS: &[(&str, Hook, &[crate::lines::Id], Option<Redact>)] = &[
    ("deny-base", deny_base::check, &[crate::lines::L_N2], None),
    ("deny-push", deny_push::check, &[crate::lines::L_K2], None),
    (
        "deny-dangerous-git",
        deny_dangerous_git::check,
        &[crate::lines::L_K3],
        None,
    ),
    (
        "deny-no-verify",
        deny_no_verify::check,
        &[crate::lines::L_K3],
        None,
    ),
    (
        "deny-no-verify-code-run",
        deny_no_verify::check_code_run,
        &[crate::lines::L_K3],
        None,
    ),
    (
        "deny-workers-delete",
        deny_workers_delete::check,
        &[crate::lines::L_K6],
        None,
    ),
    (
        "deny-rm-expansion",
        deny_rm_expansion::check,
        &[crate::lines::S_21],
        None,
    ),
    (
        "full-suite",
        full_suite::check,
        &[crate::lines::S_1, crate::lines::S_2],
        None,
    ),
    (
        "worker-boundary",
        worker_boundary::check,
        &[
            crate::lines::L_K4,
            crate::lines::L_K5,
            crate::lines::L_K15,
            crate::lines::S_27,
        ],
        None,
    ),
    // Issue 2006, layer 2: the check after each worker call of what it did to tracked files.
    (
        "tracked-files",
        tracked_files::check,
        &[crate::lines::S_27, crate::lines::S_9],
        None,
    ),
    (
        "secretary-boundary",
        secretary_boundary::check,
        &[crate::lines::L_K5, crate::lines::S_24],
        None,
    ),
    (
        "deny-foreground-subagent",
        deny_foreground_subagent::check,
        &[crate::lines::L_K8],
        None,
    ),
    (
        "merge-gate",
        merge_gate::check,
        &[
            crate::lines::L_K9,
            crate::lines::S_25,
            crate::lines::S_13,
            crate::lines::S_26,
            crate::lines::S_28,
        ],
        Some(merge_gate::redacted),
    ),
];

/// The lines the recorded refusals can name (Issue 274): those of the hook `name`, or, with
/// none given, of every hook. Empty for a hook whose refusals are not recorded.
pub fn lines_named(name: Option<&str>) -> Vec<crate::lines::Id> {
    let of_hooks = HOOKS
        .iter()
        .filter(|(n, ..)| name.is_none_or(|name| *n == name))
        .flat_map(|(_, _, lines, _)| lines.iter().copied());
    match name {
        Some(_) => of_hooks.collect(),
        None => of_hooks.chain([FAIL_CLOSED]).collect(),
    }
}

/// A Bash command longer than this (in bytes) is refused unchecked: the command checks recurse
/// per character, and a crash would exit with a code other than 2, which refuses the call only by
/// `onFailure` in the role settings (Issue 2585) and says nothing of why. Only the command counts,
/// so a large file written by the file tools is not refused.
pub const COMMAND_LIMIT: usize = 64 * 1024;

/// The stack of the thread that checks: room for a command at `COMMAND_LIMIT`. It is reserved,
/// not used, until a deep check needs it.
const CHECK_STACK: usize = 512 * 1024 * 1024;

/// A check that takes longer is refused here, with its reason: Claude Code would wait for its own
/// timeout (600 s by default, by its documentation) and then refuse only by `onFailure` in the
/// role settings (Issue 2585). The matcher is not linear on some long commands.
const CHECK_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// What every refusal of a Bash call before it runs says (Issue 2877).
const NOTHING_RAN: &str = "Nothing in this call ran, what is chained in it included.";

/// What a worker is told besides, where the hook found what it guards in the command's text.
const ONLY_NAMED: &str = "When the refused text only names what the hook guards (a commit message, a search pattern), write it to a file inside your worktree with the Write tool and pass the file (`git commit -F <file>`): that is not a way around the hook.";

/// The hooks of a worker's settings that find what they guard in the text of a Bash command.
/// `tracked-files` is not one: it judges git steps and what earlier calls wrote.
const TEXT_HOOKS: [&str; 8] = [
    "deny-base",
    "deny-push",
    "deny-dangerous-git",
    "deny-no-verify-code-run",
    "deny-workers-delete",
    "deny-rm-expansion",
    "full-suite",
    "worker-boundary",
];

/// The line under a refusal by hook `name` of the call `payload` describes: a Bash call before it
/// runs has one, any other call none. It is chosen by the event, the tool, the hook and the
/// launch, never by the command.
fn next_step(name: &str, payload: &Value) -> Option<String> {
    if field(payload, "/hook_event_name") != "PreToolUse" || field(payload, "/tool_name") != "Bash"
    {
        return None;
    }
    // makibad sets one of the two for a worker's launch, and for no other role's.
    let worker = std::env::var_os("MAKIBA_TRACKED_DIR").is_some()
        || std::env::var("MAKIBA_TRACKED").is_ok_and(|v| v == "off");
    Some(if worker && TEXT_HOOKS.contains(&name) {
        format!("{NOTHING_RAN} {ONLY_NAMED}")
    } else {
        NOTHING_RAN.to_string()
    })
}

pub fn main(args: &[String]) -> ExitCode {
    let name = args.first().map(String::as_str);
    // The git hooks of the secret scanner (Issue 136) are run by git and read no payload.
    if let Some(git) = git_hook::NAMES.iter().find(|n| Some(**n) == name) {
        return git_hook::main(git, &args[1..]);
    }
    // The git hook that holds git's flag that skips the hooks (Issue 300) reads no payload either.
    if name == Some(git_hook::FLAG_HOOK) {
        return git_hook::flag_main(&args[1..]);
    }
    // The premise reminder (Issue 269) only prints a line and never refuses.
    if name == Some("premise-check") {
        return premise_check::main();
    }
    // The conversation-language line (Issue 1018) only prints a line and never refuses.
    if name == Some("conversation-language") {
        return conversation_language::main();
    }
    // The record of a step auto mode refused (Issue 1473) prints nothing and never refuses.
    if name == Some("auto-refused") {
        return auto_refused::main(args.get(1).map(String::as_str));
    }
    // The end of a turn, at which the tracked-files check looks for the end of the background
    // commands: it never refuses, and may ask the agent to go on.
    if name == Some("tracked-files") && args.get(1).is_some_and(|a| a == "turn-end") {
        return tracked_files::turn_end();
    }
    let Some(&(_, hook, _, redact)) = HOOKS.iter().find(|(n, ..)| Some(*n) == name) else {
        let names: Vec<&str> = HOOKS
            .iter()
            .map(|(n, ..)| *n)
            .chain(git_hook::NAMES)
            .chain([git_hook::FLAG_HOOK])
            .chain(["premise-check", "conversation-language", "auto-refused"])
            .collect();
        eprintln!("usage: makiba hook <{}>", names.join("|"));
        return ExitCode::from(2);
    };
    let fault = Fault::read();
    // Every hook, the merge gate too (Issue 433: it asks no door), answers within the same budget.
    let budget = fault.budget(CHECK_BUDGET);
    // A panic's own text may quote the input (a string cut off a char boundary prints it): a hook
    // whose refusals are redacted prints none (Issue 2088); its refusal line still says it.
    if redact.is_some() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let mut raw = Vec::new();
    let mut refused_before: Option<Value> = None;
    let mut next = None;
    let verdict = match std::io::stdin().read_to_end(&mut raw) {
        Err(e) => Err(Stop::Frame(payload_refused(format!(
            "cannot read the hook payload: {e}"
        )))),
        Ok(_) => {
            // What the check reads, for a refusal of the frame: the command, or the payload.
            let seen = read_payload(&raw)
                .map(|p| command(&p))
                .ok()
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| "the hook payload".into());
            // Issue 2200: a call refused before it runs, whose record the tracked-files check
            // then takes for one that never ran.
            refused_before = read_payload(&raw)
                .ok()
                .filter(|p| field(p, "/hook_event_name") == "PreToolUse");
            next = read_payload(&raw)
                .ok()
                .and_then(|p| next_step(name.unwrap_or_default(), &p));
            let (tx, rx) = std::sync::mpsc::channel();
            let started = std::thread::Builder::new()
                .stack_size(CHECK_STACK)
                .spawn(move || {
                    let checked = read_payload(&raw)
                        .map_err(|e| Stop::Frame(payload_refused(e)))
                        .and_then(|p| {
                            let command = command(&p);
                            let len = command.len();
                            if len > COMMAND_LIMIT {
                                return Err(Stop::Frame(Refusal::new(
                                    FAIL_CLOSED,
                                    format!("the command, {len} bytes"),
                                    format!(
                                        "the command is longer than {COMMAND_LIMIT} bytes; split it, or write long text with the file tools"
                                    ),
                                )));
                            }
                            fault.before_check(&command);
                            hook(&p).map_err(Stop::Hook)
                        });
                    let _ = tx.send(checked);
                });
            match started {
                Err(e) => Err(Stop::Frame(Refusal::new(
                    FAIL_CLOSED,
                    seen,
                    format!("cannot start the check: {e}"),
                ))),
                // A panic drops the sender; a check that runs past the budget is not waited for.
                Ok(_) => rx.recv_timeout(budget).unwrap_or_else(|e| {
                    let reason = match e {
                        std::sync::mpsc::RecvTimeoutError::Timeout => format!(
                            "the check took longer than {} s; split the command",
                            budget.as_secs()
                        ),
                        _ => "the check failed".into(),
                    };
                    Err(Stop::Frame(Refusal::new(FAIL_CLOSED, seen, reason)))
                }),
            }
        }
    };
    let verdict = match verdict {
        Ok(()) => Ok(()),
        // The hook's own refusals are as the hook wrote them, redacted by it where it redacts.
        Err(Stop::Hook(r)) => Err(r),
        Err(Stop::Frame(r)) => Err(match redact {
            Some(redact) => bounded(redact, r),
            None => r,
        }),
    };
    let name = name.unwrap_or_default();
    let refused = verdict.clone().err();
    let exit = verdict_exit(name, verdict);
    // After the refusal is said (Issue 274): the record changes nothing of it.
    if let Some(refusal) = refused {
        if let Some(next) = next {
            eprintln!("{next}");
        }
        refusal_record::keep(name, &refusal);
        match &refused_before {
            Some(payload) if name == "tracked-files" => tracked_files::mark_own_refusal(payload),
            Some(payload) => tracked_files::mark_refused(payload),
            None => {}
        }
    }
    exit
}

/// A refusal of a payload that cannot be read (line L-K11).
fn payload_refused(reason: String) -> Refusal {
    Refusal::new(FAIL_CLOSED, "the hook payload", reason)
}

/// Who refused: the frame (line L-K11), or the hook's check.
enum Stop {
    Frame(Refusal),
    Hook(Refusal),
}

/// The longest wait for the redaction of a refusal of the frame: the list it reads may stall
/// (a FIFO no one writes), and the frame is already past the check's budget after a timeout.
const REDACT_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// `r` passed through `redact` on a thread of its own, within [`REDACT_BUDGET`]. A redaction that
/// does not end in time, cannot start or panics withholds every word of the command, as a list
/// that cannot be read does (Issue 2088); the refusal stands under its line in every case.
fn bounded(redact: Redact, r: Refusal) -> Refusal {
    let line = r.line;
    let (tx, rx) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new().spawn(move || {
        let _ = tx.send(redact(r));
    });
    let why = match started {
        Err(_) => "its read could not be started".to_string(),
        Ok(_) => match rx.recv_timeout(REDACT_BUDGET) {
            Ok(shown) => return shown,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                format!("it was not read within {} s", REDACT_BUDGET.as_secs())
            }
            Err(_) => "its read failed".to_string(),
        },
    };
    merge_gate::withheld(line, &why)
}

/// A test's fault in the check (Issue 2088), read from `MAKIBA_TEST_HOOK_FAULT` by a debug build
/// only: `panic` makes the check panic with the command in its text; `overrun` makes the budget
/// 1 s and the check sleep 30 s first. Either only turns a call into a refusal of the frame.
#[derive(Clone, Copy)]
#[cfg_attr(not(debug_assertions), allow(dead_code))]
enum Fault {
    None,
    Panic,
    Overrun,
}

impl Fault {
    fn read() -> Fault {
        #[cfg(debug_assertions)]
        match std::env::var("MAKIBA_TEST_HOOK_FAULT").as_deref() {
            Ok("panic") => return Fault::Panic,
            Ok("overrun") => return Fault::Overrun,
            _ => {}
        }
        Fault::None
    }

    /// The check's budget under this fault.
    fn budget(self, budget: std::time::Duration) -> std::time::Duration {
        match self {
            Fault::Overrun => std::time::Duration::from_secs(1),
            _ => budget,
        }
    }

    /// Run in the check's thread before the hook's check.
    fn before_check(self, command: &str) {
        match self {
            Fault::None => {}
            Fault::Panic => panic!("the test fault panics on {command:?}"),
            Fault::Overrun => std::thread::sleep(std::time::Duration::from_secs(30)),
        }
    }
}

/// Exit 0 for `Ok`; else the refusal, naming hook `name`, on standard error and exit 2.
pub fn verdict_exit(name: &str, verdict: Result<(), Refusal>) -> ExitCode {
    match verdict {
        Ok(()) => ExitCode::SUCCESS,
        Err(refusal) => {
            eprintln!("{}", refusal.message(name));
            ExitCode::from(2)
        }
    }
}

/// The payload, if it is one JSON object whose `tool_input` is absent, null or an object.
pub fn read_payload(raw: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "the hook payload is not UTF-8".to_string())?;
    if text.trim().is_empty() {
        return Err("the hook payload is empty".into());
    }
    let payload: Value =
        serde_json::from_str(text).map_err(|e| format!("the hook payload is not JSON: {e}"))?;
    if !payload.is_object() {
        return Err("the hook payload is not a JSON object".into());
    }
    match payload.get("tool_input") {
        None | Some(Value::Null) | Some(Value::Object(_)) => Ok(payload),
        Some(_) => Err("the hook payload's tool_input is not a JSON object".into()),
    }
}

/// A field of the payload as `jq -r '<field> // empty'` prints it, with its trailing newlines
/// dropped as a shell's command substitution drops them.
pub fn field(payload: &Value, pointer: &str) -> String {
    let text = match payload.pointer(pointer) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    };
    text.trim_end_matches('\n').to_string()
}

/// The Bash command of the payload, or empty.
pub fn command(payload: &Value) -> String {
    field(payload, "/tool_input/command")
}

#[cfg(test)]
mod tests {
    use super::{SHOWN, shown};

    #[test]
    fn a_long_match_keeps_its_end_and_its_key_in_view() {
        let short = "git push origin main";
        assert_eq!(shown(short, None), short);
        let tail = format!("echo {}; git push", "x".repeat(250));
        assert!(shown(&tail, None).ends_with("; git push"));
        let middle = format!("{} --no-verify {}", "a".repeat(250), "b".repeat(250));
        let cut = shown(&middle, Some("--no-verify"));
        assert!(cut.contains("--no-verify"), "{cut}");
        assert!(cut.chars().count() <= SHOWN + 6, "{cut}");
        let no_key = shown(&middle, None);
        assert!(no_key.starts_with("aaa") && no_key.ends_with("bbb"));
        // A key that starts inside the head is shown whole, not split by the cut.
        let straddle = format!("{} --no-verify {}", "a".repeat(95), "b".repeat(300));
        assert!(shown(&straddle, Some("--no-verify")).contains("--no-verify"));
    }
}
