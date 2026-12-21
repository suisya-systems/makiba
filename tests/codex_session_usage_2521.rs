//! Issue 2521: a review round's Codex calls carry the model that answered them. The stream of
//! `codex exec --json` names none; the session file the run leaves under `<home>/.codex/sessions`
//! has one `token_usage_record` per model call, with the model. Shapes as measured on codex-cli
//! 0.178.0; every id here is made up.

use makiba::agents::codex::exec_usage_in as exec_usage_in_codex_home;
use std::path::Path;

/// The reader's CODEX_HOME inside a round's home.
fn exec_usage_in(out: &str, home: &Path) -> Vec<makiba::agents::UsageCall> {
    exec_usage_in_codex_home(out, &home.join(".codex"))
}

const STREAM: &str = concat!(
    r#"{"type":"thread.started","thread_id":"THREAD-1"}"#,
    "\n",
    r#"{"type":"turn.completed","usage":{"input_tokens":23497,"cached_input_tokens":21177,"cache_write_input_tokens":0,"output_tokens":53,"reasoning_output_tokens":0}}"#,
    "\n"
);

fn record(
    ordinal: u32,
    thread: &str,
    response: &str,
    model: Option<&str>,
    i: i64,
    c: i64,
    o: i64,
) -> String {
    let model = model
        .map(|m| format!(r#""model":"{m}","#))
        .unwrap_or_default();
    format!(
        r#"{{"timestamp":"2026-12-20T23:33:52.443Z","ordinal":{ordinal},"type":"token_usage_record","payload":{{"thread_id":"{thread}","response_id":"{response}",{model}"usage":{{"input_tokens":{i},"cached_input_tokens":{c},"cache_write_input_tokens":0,"output_tokens":{o},"reasoning_output_tokens":0,"total_tokens":{t}}}}}}}"#,
        t = i + o
    )
}

fn put(home: &Path, thread: &str, lines: &[String]) {
    let dir = home.join(".codex/sessions/2026/12/21");
    std::fs::create_dir_all(&dir).unwrap();
    let mut body = vec![r#"{"type":"session_meta","payload":{}}"#.to_string()];
    body.extend(lines.iter().cloned());
    std::fs::write(
        dir.join(format!("rollout-2026-12-21T08-33-47-{thread}.jsonl")),
        body.join("\n"),
    )
    .unwrap();
}

#[test]
fn each_call_of_the_session_file_carries_its_model_and_none_is_counted_twice() {
    let home = tempfile::tempdir().unwrap();
    let r1 = record(17, "THREAD-1", "resp_1", Some("gpt-x"), 11708, 9472, 48);
    put(
        home.path(),
        "THREAD-1",
        &[
            r1.clone(),
            r1,
            record(23, "THREAD-1", "resp_2", Some("gpt-x"), 11789, 11705, 5),
        ],
    );
    let calls = exec_usage_in(STREAM, home.path());
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].id, "resp_1");
    assert_eq!(calls[0].model, "gpt-x");
    assert_eq!(
        (
            calls[0].input,
            calls[0].cache_read,
            calls[0].output,
            calls[0].cache_write
        ),
        (Some(2236), Some(9472), Some(48), Some(0))
    );
    assert_eq!(calls[0].at, "2026-12-20T23:33:52.443Z");
    assert_eq!((calls[1].id.as_str(), calls[1].input), ("resp_2", Some(84)));
}

#[test]
fn a_call_the_file_does_not_name_a_model_for_stays_unknown() {
    let home = tempfile::tempdir().unwrap();
    put(
        home.path(),
        "THREAD-1",
        &[
            record(1, "THREAD-1", "resp_1", None, 11708, 9472, 48),
            record(2, "THREAD-1", "resp_2", Some(""), 11789, 11705, 5),
        ],
    );
    let calls = exec_usage_in(STREAM, home.path());
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|c| c.model == "unknown"), "{calls:?}");
}

#[test]
fn without_a_readable_session_file_the_streams_calls_stay_with_model_unknown() {
    let home = tempfile::tempdir().unwrap();
    // no folder at all
    let calls = exec_usage_in(STREAM, home.path());
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (calls[0].id.as_str(), calls[0].model.as_str()),
        ("turn-1", "unknown")
    );
    assert_eq!(calls[0].input, Some(2320));
    // a file of another thread is not this run's
    put(
        home.path(),
        "THREAD-2",
        &[record(1, "THREAD-2", "resp_9", Some("gpt-x"), 1, 0, 1)],
    );
    let calls = exec_usage_in(STREAM, home.path());
    assert_eq!((calls.len(), calls[0].model.as_str()), (1, "unknown"));
}

#[test]
fn a_turn_whose_records_do_not_add_up_to_the_stream_keeps_the_streams_call() {
    let home = tempfile::tempdir().unwrap();
    // only the first of the turn's two calls is in the file: it would show fewer tokens
    put(
        home.path(),
        "THREAD-1",
        &[record(
            17,
            "THREAD-1",
            "resp_1",
            Some("gpt-x"),
            11708,
            9472,
            48,
        )],
    );
    let calls = exec_usage_in(STREAM, home.path());
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        (
            calls[0].id.as_str(),
            calls[0].model.as_str(),
            calls[0].input,
            calls[0].output
        ),
        ("turn-1", "unknown", Some(2320), Some(53))
    );
}

#[test]
fn calls_of_a_run_cut_before_its_turn_completed_are_kept_from_the_file() {
    let home = tempfile::tempdir().unwrap();
    put(
        home.path(),
        "THREAD-1",
        &[record(
            17,
            "THREAD-1",
            "resp_1",
            Some("gpt-x"),
            11708,
            9472,
            48,
        )],
    );
    let cut = r#"{"type":"thread.started","thread_id":"THREAD-1"}"#;
    let calls = exec_usage_in(cut, home.path());
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(
        (calls[0].id.as_str(), calls[0].model.as_str()),
        ("resp_1", "gpt-x")
    );
}

#[test]
fn a_link_in_the_round_home_is_never_followed() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let real = outside.path().join("real.jsonl");
    std::fs::write(
        &real,
        record(1, "THREAD-1", "resp_1", Some("gpt-x"), 10, 0, 1),
    )
    .unwrap();
    let dir = home.path().join(".codex/sessions/2026/12/21");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(
        &real,
        dir.join("rollout-2026-12-21T08-33-47-THREAD-1.jsonl"),
    )
    .unwrap();
    let calls = exec_usage_in(STREAM, home.path());
    assert_eq!((calls.len(), calls[0].model.as_str()), (1, "unknown"));
}
