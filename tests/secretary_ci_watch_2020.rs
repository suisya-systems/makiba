//! Issue 2020: the secretary's Bash calls that wait on CI or loop on sleep are refused by its
//! merge-gate hook, under a step of src/lines.rs whose holders name this file: `gh run watch`,
//! `gh pr checks --watch`, a sleep beyond five seconds, a sleep on a line with a while or until
//! loop, and such calls inside `bash -c`, `eval` or a shell fed on standard input. A call run with
//! `run_in_background` passes this check; a landing stays refused.

use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

/// This file, as the step's holders name it.
const FILE: &str = "tests/secretary_ci_watch_2020.rs";

/// The word, kept out of this file's own command lines.
const M: &str = "mer\x67e";

/// Runs `makiba hook merge-gate` on `payload`: exit code and standard error.
fn hook(payload: &Value) -> (i32, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["hook", "merge-gate"])
        .env_remove("MAKIBA_REFUSAL_RECORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makiba");
    // The hook may refuse before it has read everything.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    let out = child.wait_with_output().expect("wait for makiba");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn bash(command: &str) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": command}})
}

fn background(command: &str, value: Value) -> Value {
    json!({"tool_name": "Bash", "tool_input": {"command": command, "run_in_background": value}})
}

/// The id after `(line ` in a refusal, or `None`.
fn named_line(err: &str) -> Option<&str> {
    let at = err.find("(line ")? + "(line ".len();
    let rest = &err[at..];
    Some(&rest[..rest.find(':')?])
}

/// What is wrong with the hook's answer to `payload`, for a call the step refuses.
fn not_refused_by_the_step(what: &str, payload: &Value) -> Option<String> {
    let (code, err) = hook(payload);
    if code != 2 {
        return Some(format!("{what:?}: exit {code}, not refused: {err}"));
    }
    if !err.contains("makiba: refused by hook merge-gate ") {
        return Some(format!("{what:?}: not a refusal of merge-gate: {err}"));
    }
    let Some(id) = named_line(&err) else {
        return Some(format!("{what:?}: names no line: {err}"));
    };
    let Some(entry) = makiba::lines::ENTRIES.iter().find(|e| e.id == id) else {
        return Some(format!(
            "{what:?}: {id} is not an entry of src/lines.rs: {err}"
        ));
    };
    if !err.contains(&format!("(line {id}: {})", entry.statement)) {
        return Some(format!("{what:?}: {id}'s statement is not named: {err}"));
    }
    let held_here = entry
        .holders
        .iter()
        .any(|h| matches!(h, makiba::lines::Holder::Test { file, .. } if *file == FILE));
    if !held_here {
        return Some(format!(
            "{what:?}: refused under {id}, a line this file does not hold: {err}"
        ));
    }
    None
}

fn all_refused(cases: &[Value]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|p| {
            let what = p["tool_input"]["command"].as_str().unwrap_or_default();
            not_refused_by_the_step(what, p)
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn all_pass(cases: &[Value]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|p| {
            let (code, err) = hook(p);
            (code != 0).then(|| format!("{p}: exit {code}: {err}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn ci_watches_and_long_sleeps_are_refused_naming_the_step() {
    let mut cases: Vec<Value> = [
        "gh run watch 123",
        "gh run watch 123 --repo o/r --exit-status",
        "cd x && timeout 900 gh run watch 1",
        // Attribution: merge-gate refuses gh fed by xargs already, under its landing line.
        "echo 1 | xargs gh run watch",
        "gh pr checks 7 --watch",
        "gh pr checks --watch=true 7 --repo o/r",
        "gh pr checks 7 $W",
        "sleep 30",
        "sleep 6",
        "sleep 1m",
        "sleep infinity",
        "sleep $N",
        "sleep 2 2 2",
        "bash -c 'sleep 60'",
        "bash -lc 'gh run watch 1'",
        "bash -oc errexit 'sleep 600'",
        "bash -co errexit 'sleep 600'",
        "eval \"sleep 60\"",
        "\"eval\" \"sleep 60\"",
        "eval 'sleep 1; gh run watch 1'",
        "eval echo 'ok; sleep 600'",
        "bash <<'EOF'\nsleep 600\nEOF",
        "echo 'sleep 600' | sh",
        "printf 'sleep 600\\n' | bash -s -- dummy",
        // The word reader loses this parse: an unclosed quote.
        "sleep 60 \"",
    ]
    .iter()
    .map(|c| bash(c))
    .collect();
    cases.push(background("sleep 60", json!(false)));
    cases.push(background("gh run watch 1", json!("true")));
    all_refused(&cases);
}

#[test]
fn sleep_loops_are_refused() {
    let cases: Vec<Value> = [
        "while true; do gh pr checks 7; sleep 5; done",
        "until gh pr checks 7 --required; do sleep 2; done",
        "while :; do sleep 1; done",
    ]
    .iter()
    .map(|c| bash(c))
    .collect();
    all_refused(&cases);
}

#[test]
fn short_sleeps_reads_and_mentions_pass() {
    let cases: Vec<Value> = [
        "gh pr checks 7",
        "timeout 30 gh pr checks 7 --repo o/r",
        "gh pr checks 7 --watch=false",
        "gh run view 123 --log-failed",
        "gh run list --workflow watch.yml",
        "sleep 2",
        "sleep 0.5",
        "sleep 5",
        "echo \"gh run watch 1\"",
        "echo \"bash -c 'sleep 60'\"",
        "grep -rn 'sleep 600' src",
        "git commit -m \"sleep 60 and gh pr checks --watch\"",
        "cat > note.md <<'EOF'\nsleep 600\nEOF",
        "while read l; do echo \"$l\"; done < f.txt",
        "bash wait.sh",
        "echo \"unclosed",
    ]
    .iter()
    .map(|c| bash(c))
    .collect();
    all_pass(&cases);
}

#[test]
fn a_call_run_in_background_passes() {
    let cases: Vec<Value> = [
        "gh run watch 1",
        "gh pr checks 7 --watch",
        "sleep 600",
        "while true; do gh pr checks 7; sleep 5; done",
    ]
    .iter()
    .map(|c| background(c, json!(true)))
    .collect();
    all_pass(&cases);
    // A landing is still refused, under the landing line.
    let landing = format!("gh pr {M} 7 --squash");
    let (code, err) = hook(&background(&landing, json!(true)));
    assert_eq!(code, 2, "{landing}: {err}");
    assert!(err.contains("by hook merge-gate (line L-K9: "), "{err}");
}
