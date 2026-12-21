//! Codex, as the program makibad runs as a review round's other reader (Issue 2481): only the
//! reader of what `codex exec --json` prints about its model calls. makibad launches no Codex
//! session; the review module runs the program and hands its output here.

use super::UsageCall;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// The most of a session file that is read (a round's own file is far smaller).
const SESSION_CAP: u64 = 64 * 1024 * 1024;

/// `exec_usage`, with the model each call was answered by (Issue 2521). The stream names none;
/// the session file the run leaves at `<codex_home>/sessions/YYYY/MM/DD/rollout-<time>-<thread
/// id>.jsonl` has one `token_usage_record` per model call (measured on codex-cli 0.178.0): its
/// `payload.response_id`, `payload.model`, `payload.usage` (the same four counts as the stream's
/// line, per call) and the line's `timestamp`. The stream's `thread.started` names the thread,
/// which picks the file.
///
/// A stream turn is replaced by the calls of the file's turn of the same order (records grouped by
/// `payload.turn_id`, in the order they first appear) only when those calls add up to every count
/// the stream's `turn.completed` gives: a turn's usage is the sum of its calls, so no call is
/// counted twice, and the result never shows fewer tokens than the stream. A turn whose records do
/// not add up (a partial file) keeps the stream's call, with the model `unknown`. Turns of the
/// file after the stream's last completed turn (a run cut short) are added as they are. A record
/// seen twice counts once, and a call whose record names no model keeps `unknown`. The model is
/// never taken from anywhere else. With no thread id, no regular file for it, or no record, the
/// result is the stream's calls as `exec_usage` gives them.
///
/// Only a regular file is opened: the reader's home is written by the reader program, so a link
/// or a pipe in it is never followed or opened.
pub fn exec_usage_in(out: &str, codex_home: &Path) -> Vec<UsageCall> {
    let stream = exec_usage(out);
    let thread = out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["type"] == "thread.started")
        .and_then(|v| v["thread_id"].as_str().map(str::to_string))
        .filter(|t| !t.is_empty() && !t.contains(['/', '\\']));
    let Some(thread) = thread else {
        return stream;
    };
    let Some(text) = session_text(&codex_home.join("sessions"), &thread) else {
        return stream;
    };
    let turns = session_turns(&text);
    let mut calls = Vec::new();
    for (i, call) in stream.iter().enumerate() {
        match turns.get(i) {
            Some(t) if adds_up(t, call) => calls.extend(t.iter().cloned()),
            _ => calls.push(call.clone()),
        }
    }
    for t in turns.iter().skip(stream.len()) {
        calls.extend(t.iter().cloned());
    }
    calls
}

/// Whether the calls of a turn add up to each count the stream's call for it gives.
fn adds_up(turn: &[UsageCall], stream: &UsageCall) -> bool {
    let sum = |f: fn(&UsageCall) -> Option<i64>| -> Option<i64> {
        turn.iter().map(f).sum::<Option<i64>>()
    };
    let same = |want: Option<i64>, got: Option<i64>| want.is_none() || want == got;
    same(stream.input, sum(|c| c.input))
        && same(stream.output, sum(|c| c.output))
        && same(stream.cache_write, sum(|c| c.cache_write))
        && same(stream.cache_read, sum(|c| c.cache_read))
}

/// The text of the one regular file `rollout-*-<thread>.jsonl` under `dir` (three levels of
/// folders), or none. Links are not followed.
fn session_text(dir: &Path, thread: &str) -> Option<String> {
    // The reader wrote its home: `.codex` and `sessions` themselves must not be links either.
    let real_dir = |d: &Path| std::fs::symlink_metadata(d).is_ok_and(|m| m.is_dir());
    if !real_dir(dir) || !dir.parent().is_some_and(real_dir) {
        return None;
    }
    let suffix = format!("-{thread}.jsonl");
    let subdirs = |d: &Path| -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        v.sort();
        v
    };
    let days: Vec<_> = subdirs(dir)
        .iter()
        .flat_map(|y| subdirs(y))
        .flat_map(|m| subdirs(&m))
        .collect();
    for day in days {
        for e in std::fs::read_dir(&day).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with("rollout-") || !name.ends_with(&suffix) {
                continue;
            }
            if !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let mut text = String::new();
            // No link followed and no wait on a pipe swapped in after the check; the opened
            // file is checked to be a regular one.
            let read = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(e.path())
                .and_then(|f| {
                    if f.metadata()?.is_file() {
                        f.take(SESSION_CAP).read_to_string(&mut text).map(|_| ())
                    } else {
                        Err(std::io::ErrorKind::InvalidInput.into())
                    }
                });
            if read.is_ok() {
                return Some(text);
            }
        }
    }
    None
}

/// The calls of the `token_usage_record` lines of a session file, grouped by `payload.turn_id` in
/// the order each turn first appears, each response once. No other line is read.
fn session_turns(text: &str) -> Vec<Vec<UsageCall>> {
    let mut keys: Vec<String> = Vec::new();
    let mut turns: Vec<Vec<UsageCall>> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for v in text
        .lines()
        .filter(|l| l.contains("token_usage_record"))
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "token_usage_record")
    {
        let p = &v["payload"];
        let id = match p["response_id"].as_str().filter(|s| !s.is_empty()) {
            Some(id) => id.to_string(),
            None => format!("record-{}", v["ordinal"]),
        };
        if seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());
        let key = p["turn_id"].as_str().unwrap_or_default().to_string();
        let at = match keys.iter().position(|k| *k == key) {
            Some(at) => at,
            None => {
                keys.push(key);
                turns.push(Vec::new());
                turns.len() - 1
            }
        };
        let u = &p["usage"];
        let n = |k: &str| u[k].as_i64();
        let cached = n("cached_input_tokens");
        turns[at].push(UsageCall {
            id,
            model: p["model"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or("unknown")
                .to_string(),
            input: n("input_tokens")
                .zip(cached)
                .map(|(input, cached)| (input - cached).max(0)),
            output: n("output_tokens"),
            cache_write: n("cache_write_input_tokens"),
            cache_read: cached,
            at: v["timestamp"].as_str().unwrap_or_default().to_string(),
        });
    }
    turns
}

/// The model calls of what `codex exec --json` printed, `out` (Issue 2481): one call per
/// `turn.completed` event, from its `usage`.
///
/// Measured on codex-cli 0.178.0 (two runs of one prompt, the person's host): a turn reports
/// `input_tokens` 14040 with `cached_input_tokens` 10240, the cached part inside the input, as the
/// OpenAI usage form has it. So input is `input_tokens - cached_input_tokens` (not below 0), cache
/// read is `cached_input_tokens`, output is `output_tokens`, and cache write is
/// `cache_write_input_tokens` where the line gives it, else unknown. A count the line does not give
/// is unknown; input is unknown when either of its two parts is.
///
/// The model is a `model` string on an event of the stream when one is there (the newest), else
/// `unknown`: makibad names none to the program. A call's id is `turn-<n>`, the n-th
/// `turn.completed` of the output, from 1. The stream gives no time: `at` is empty. A run cut
/// before its turn completed gives no call.
pub fn exec_usage(out: &str) -> Vec<UsageCall> {
    let mut model: Option<String> = None;
    let mut calls = Vec::new();
    for v in out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    {
        if let Some(m) = v["model"].as_str().filter(|m| !m.is_empty()) {
            model = Some(m.to_string());
        }
        if v["type"] != "turn.completed" {
            continue;
        }
        let usage = &v["usage"];
        let n = |k: &str| usage[k].as_i64();
        let cached = n("cached_input_tokens");
        calls.push(UsageCall {
            id: format!("turn-{}", calls.len() + 1),
            model: String::new(),
            input: n("input_tokens")
                .zip(cached)
                .map(|(input, cached)| (input - cached).max(0)),
            output: n("output_tokens"),
            cache_write: n("cache_write_input_tokens"),
            cache_read: cached,
            at: String::new(),
        });
    }
    let model = model.unwrap_or_else(|| "unknown".into());
    for c in &mut calls {
        c.model = model.clone();
    }
    calls
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The measured line of codex-cli 0.178.0: the cached part is taken out of the input, and the
    /// cache write it gives is kept.
    #[test]
    fn a_completed_turn_is_one_call_with_the_cached_part_out_of_the_input() {
        let out = [
            r#"{"type":"thread.started","thread_id":"t"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"ok"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":14040,"cached_input_tokens":10240,"cache_write_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":0}}"#,
        ]
        .join("\n");
        assert_eq!(
            exec_usage(&out),
            vec![UsageCall {
                id: "turn-1".into(),
                model: "unknown".into(),
                input: Some(3800),
                output: Some(5),
                cache_write: Some(0),
                cache_read: Some(10240),
                at: String::new(),
            }]
        );
    }

    /// Issue 2521: a link in place of `.codex` or of `sessions` is not followed.
    #[test]
    fn a_link_for_the_codex_folder_or_its_sessions_folder_is_not_followed() {
        let stream = r#"{"type":"thread.started","thread_id":"T-1"}"#;
        let rec = r#"{"timestamp":"t","type":"token_usage_record","payload":{"response_id":"r1","model":"m","usage":{"input_tokens":5,"cached_input_tokens":0,"output_tokens":1}}}"#;
        let outside = tempfile::tempdir().unwrap();
        let day = outside.path().join("sessions/2026/12/21");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join("rollout-x-T-1.jsonl"), rec).unwrap();
        // control: the same tree as a real folder is read
        let calls = exec_usage_in(stream, outside.path());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].model, "m");
        // `.codex` a link
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), home.path().join(".codex")).unwrap();
        assert!(exec_usage_in(stream, &home.path().join(".codex")).is_empty());
        // `sessions` a link
        let home2 = tempfile::tempdir().unwrap();
        std::fs::create_dir(home2.path().join(".codex")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("sessions"),
            home2.path().join(".codex/sessions"),
        )
        .unwrap();
        assert!(exec_usage_in(stream, &home2.path().join(".codex")).is_empty());
    }

    /// A line with no cache write leaves it unknown; a model on the stream is the calls'; each
    /// turn is a call; a cut line and a run with no completed turn give none.
    #[test]
    fn what_a_line_does_not_give_is_unknown_and_a_cut_run_gives_none() {
        let out = [
            r#"{"type":"turn.started","model":"gpt-x"}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":2}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":3,"cached_input_tokens":9,"output_tokens":1}}"#,
            r#"{"type":"turn.completed","usage":{"output_tokens":1}}"#,
            r#"{"type":"turn.comp"#,
        ]
        .join("\n");
        let calls = exec_usage(&out);
        assert_eq!(calls.len(), 3);
        assert_eq!(
            (calls[0].id.as_str(), calls[0].model.as_str()),
            ("turn-1", "gpt-x")
        );
        assert_eq!(
            (calls[0].input, calls[0].cache_read, calls[0].cache_write),
            (Some(6), Some(4), None)
        );
        assert_eq!(calls[1].input, Some(0), "never below 0");
        assert_eq!((calls[2].input, calls[2].output), (None, Some(1)));
        assert!(exec_usage(r#"{"type":"turn.started"}"#).is_empty());
        assert!(exec_usage("").is_empty());
    }
}
