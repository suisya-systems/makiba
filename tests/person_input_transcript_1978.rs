//! Issue 1978: the person's last typed prompt, read from the secretary's Claude Code transcript
//! (`Agent::person_input`). A typed prompt is a `user` line of the main chain that carries no
//! tool result and is not wrapped by makiba; the newest one in FILE order decides, whatever the
//! timestamps of the lines after it, and however much output follows it.
//!
//! The transcript is read from the folder `CLAUDE_CONFIG_DIR` names, which is the process's: one
//! test at a time holds it.

use makiba::agents::PersonInput;
use makiba::agents::claude_code::transcript_path;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static ENV: Mutex<()> = Mutex::new(());
const SESSION: &str = "session-1978";

struct Setup {
    folder: PathBuf,
    _tmp: tempfile::TempDir,
    _env: std::sync::MutexGuard<'static, ()>,
}

fn setup() -> Setup {
    let env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    // SAFETY: the lock above is held for the whole test.
    unsafe { std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude")) };
    let folder = root.join("secretary");
    std::fs::create_dir_all(&folder).unwrap();
    Setup {
        folder,
        _tmp: tmp,
        _env: env,
    }
}

fn write(folder: &Path, lines: &[Value]) {
    let path = transcript_path(folder, SESSION).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(path, text).unwrap();
}

fn user(at: &str, text: &str) -> Value {
    json!({"type": "user", "timestamp": at, "message": {"role": "user", "content": text}})
}

fn tool_result(at: &str) -> Value {
    json!({"type": "user", "timestamp": at, "message": {"role": "user",
        "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}})
}

fn assistant(at: &str, text: &str) -> Value {
    json!({"type": "assistant", "timestamp": at, "message": {"role": "assistant",
        "content": [{"type": "text", "text": text}]}})
}

fn read(folder: &Path) -> PersonInput {
    makiba::agents::by_name("claude_code")
        .unwrap()
        .person_input(folder, SESSION)
}

const T1: &str = "2026-12-12T10:00:00.000Z";
const T2: &str = "2026-12-12T10:01:00.000Z";
const T3: &str = "2026-12-12T10:02:00.000Z";
const OLD: &str = "2026-12-12T08:00:00.000Z";

/// The newest typed prompt, whether its content is a string or blocks of text; a tool result and
/// the secretary's own words after it do not count.
#[test]
fn the_newest_typed_prompt_is_the_persons_last_input() {
    let s = setup();
    write(
        &s.folder,
        &[
            user(T1, "first"),
            json!({"type": "user", "timestamp": T2, "message": {"role": "user",
                "content": [{"type": "text", "text": "second, in blocks"}]}}),
            tool_result(T3),
            assistant(T3, "an answer"),
        ],
    );
    assert_eq!(read(&s.folder), PersonInput::Typed(T2.into()));
}

/// A message makiba wrapped, a side chain and a meta line are not the person's words.
#[test]
fn wrapped_side_chain_and_meta_lines_are_not_typed() {
    let s = setup();
    let mut side = user(T3, "typed in a side chain");
    side["isSidechain"] = json!(true);
    let mut meta = user(T3, "a meta line");
    meta["isMeta"] = json!(true);
    write(
        &s.folder,
        &[
            user(T1, "typed"),
            user(
                T2,
                "<makiba from=\"makibad\" kind=\"notice\" id=\"1\">a notice</makiba>",
            ),
            user(T2, "<channel source=\"makiba-channel\">a message</channel>"),
            user(T2, "<task-notification>done</task-notification>"),
            side,
            meta,
        ],
    );
    assert_eq!(read(&s.folder), PersonInput::Typed(T1.into()));
}

/// File order decides: a later line with an older timestamp does not hide a newer typed prompt.
#[test]
fn an_older_timestamp_after_a_newer_prompt_does_not_hide_it() {
    let s = setup();
    write(
        &s.folder,
        &[
            user(T3, "typed just now"),
            assistant(OLD, "a line with an old timestamp"),
            tool_result(OLD),
        ],
    );
    assert_eq!(read(&s.folder), PersonInput::Typed(T3.into()));
}

/// More than the 256 KiB the other readers look at follows the prompt; it is still found.
#[test]
fn a_prompt_before_a_lot_of_output_is_still_found() {
    let s = setup();
    let mut lines = vec![user(T1, "typed before the output")];
    let big = "x".repeat(1000);
    for _ in 0..600 {
        lines.push(assistant(T2, &big));
        lines.push(tool_result(T2));
    }
    write(&s.folder, &lines);
    let size = std::fs::metadata(transcript_path(&s.folder, SESSION).unwrap())
        .unwrap()
        .len();
    assert!(size > 512 * 1024, "the output is too small: {size}");
    assert_eq!(read(&s.folder), PersonInput::Typed(T1.into()));
}

/// No typed prompt in the whole file is quiet; no file at all is unreadable.
#[test]
fn no_typed_prompt_is_quiet_and_no_file_is_unreadable() {
    let s = setup();
    assert_eq!(read(&s.folder), PersonInput::Unreadable);
    write(&s.folder, &[tool_result(T1), assistant(T2, "words")]);
    assert_eq!(read(&s.folder), PersonInput::Quiet);
}

/// A transcript larger than the reader's bound that holds no prompt in its read part is not
/// shown to be quiet: the person may have typed before it.
#[test]
fn a_bound_reached_without_a_prompt_is_unknown() {
    let s = setup();
    let mut lines = vec![user(T1, "typed long ago, far before the end")];
    let big = "y".repeat(100_000);
    for _ in 0..200 {
        lines.push(assistant(T2, &big));
    }
    write(&s.folder, &lines);
    let size = std::fs::metadata(transcript_path(&s.folder, SESSION).unwrap())
        .unwrap()
        .len();
    assert!(
        size > 16 * 1024 * 1024,
        "the transcript is too small: {size}"
    );
    assert_eq!(read(&s.folder), PersonInput::Unknown);
}
