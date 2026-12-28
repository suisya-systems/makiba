//! Issue 2138: every pending entry `makibad` writes for the person has plain words in the
//! conversation language.
//!
//! - The read-path question, of a task with and without a range, and the stop of the check after a
//!   worker's calls are written by their real writers, and `makiba status` and the screen's model
//!   show them in the person's language.
//! - The check: every place in `src/` that writes a pending entry is listed here, with the cases
//!   of the words its entries take. A new place, or a new line of a stop, fails until it is listed
//!   with a sample of what it stores; a listed case fails when its words are taken out.

// source-scan: yes

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::tracked_files::TrackedFiles;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::pending::{PLAIN_PARTS, PendingContext};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

/// 2026-12-14T00:00:00Z in milliseconds.
const NOW_MS: i64 = 1_797_206_400_000;

/// The places that write a row of `pending` outside test modules, and how many each file has.
/// `src/daemon/door.rs` has three whose words are an agent's (`pending add` and a merge hold, which
/// refuse to escalate without them, and `pending add` about a request for new work, Issue 2882,
/// which refuses to be made without them), two of `makibad`'s own (`makiba up`, a merge), and the
/// step for the person's own shell (Issue 2176), whose words are built from its parts.
const INSERTS: [(&str, usize); 9] = [
    ("daemon/admit.rs", 1),
    ("daemon/auto_refused.rs", 1),
    ("daemon/belt.rs", 2),
    ("daemon/deps_fetch.rs", 1),
    ("daemon/door.rs", 6),
    ("daemon/prompts.rs", 1),
    ("daemon/request_start.rs", 1),
    ("daemon/tracked_files.rs", 1),
    ("daemon/triage.rs", 1),
];

/// The lines of the stops (`belt::Stop`) each file writes, as its source names them.
const STOP_LINES: [(&str, &str); 13] = [
    ("daemon/admit.rs", "LINE"),
    ("daemon/ahead.rs", "\"decision\""),
    ("daemon/auto_refused.rs", "LINE"),
    ("daemon/belt.rs", "\"budget\""),
    ("daemon/belt.rs", "\"ended\""),
    ("daemon/belt.rs", "\"gate\""),
    ("daemon/belt.rs", "\"idle\""),
    ("daemon/belt.rs", "\"pause\""),
    ("daemon/belt.rs", "\"tests\""),
    ("daemon/push_gate.rs", "LINE"),
    ("daemon/push_gate.rs", "PROOF"),
    ("daemon/read_extend.rs", "LINE"),
    ("daemon/transfer.rs", "LINE"),
];

/// The subjects `makiba up` writes an entry for.
const UP_SUBJECTS: [&str; 2] = ["approval_key", "up"];

/// The cases whose words are fixed by what the writer stores: the case, the entry's kind, its
/// question and its context.
fn samples() -> Vec<(&'static str, &'static str, &'static str, Value)> {
    let stop = |line: &str, key: &str, more: Value| {
        let mut c = json!({"by": "makibad", "stop_line": line, "range_id": 1, "key": key});
        for (k, v) in more.as_object().unwrap() {
            c[k] = v.clone();
        }
        c
    };
    let q = "asked";
    let up = |subject: &str| json!({"by": "makiba up", "subject": subject});
    let auto = |subject: &str, again: bool| json!({"by": "makibad", "stop_line": "auto_mode", "subject": subject, "again": again});
    let hand = |cause: &str| json!({"hand": true, "repo": "o/p", "pr": 7, "cause": cause, "reason": "a reason"});
    let mut all = vec![
        ("up", "question", q, up("up")),
        ("up_key", "question", q, up("approval_key")),
        ("ended", "question", q, stop("ended", "ended:1", json!({}))),
        (
            "spent_tasks",
            "question",
            q,
            stop("budget", "budget_tasks:1", json!({})),
        ),
        (
            "spent_hours",
            "question",
            q,
            stop("budget", "budget_hours:1", json!({})),
        ),
        (
            "fixes",
            "question",
            q,
            stop("budget", "fixes:t:3", json!({"pr": "o/p#7"})),
        ),
        // Issue 2496: an Issue a spent budget keeps out, which a task of the range waits for.
        (
            "spent_waits",
            "question",
            q,
            stop(
                "budget",
                "budget_waits:1:9",
                json!({"waits_task": "r1-3", "waits_issue": 9}),
            ),
        ),
        (
            "pause_gate",
            "question",
            "paused: the merge gate refused two pull requests of the range in a row",
            stop("pause", "pause:1:9", json!({})),
        ),
        (
            "pause_launch",
            "question",
            "paused: two launches of the range failed in a row",
            stop("pause", "pause:1:10", json!({})),
        ),
        (
            "gate_read",
            "question",
            q,
            stop(
                "gate",
                "gate-read:x",
                json!({"pr": "o/p#7", "unavailable": true}),
            ),
        ),
        (
            "gate",
            "question",
            q,
            stop("gate", "gate:x", json!({"pr": "o/p#7"})),
        ),
        // Issue 2906: a refusal made before the gate read the pull request, which takes no pass.
        (
            "gate_unread",
            "question",
            "refused: the gate stopped before it checked what the pull request changes.",
            stop("gate", "gate:x", json!({"pr": "o/p#7"})),
        ),
        (
            "gate_pass",
            "question",
            q,
            stop(
                "gate",
                "gate:x#1",
                json!({"pr": "o/p#7", "pass": {"case_sum": "1"}}),
            ),
        ),
        // Issue 2865: a refusal whose pass the person's approval of the merge follows.
        (
            "gate_pass_asks",
            "question",
            q,
            stop(
                "gate",
                "gate:x#2",
                json!({"pr": "o/p#7", "pass": {"case_sum": "2"}, "approval_follows": true}),
            ),
        ),
        (
            "language",
            "question",
            q,
            stop("gate", "language:x", json!({"pr": "o/p#7"})),
        ),
        (
            "tests",
            "question",
            q,
            stop(
                "tests",
                "tests:x",
                json!({"pr": "o/p#7", "tests": ["tests/a.rs"]}),
            ),
        ),
        (
            "test_files",
            "question",
            q,
            stop(
                "tests",
                "tests:x#1",
                json!({"pr": "o/p#7", "helpers": ["a helper"]}),
            ),
        ),
        (
            "ahead",
            "question",
            q,
            stop("decision", "ahead-x", json!({"ahead_issue": 4})),
        ),
        // Issue 2933: a range that stands still, with the reasons in the reader's words.
        (
            "idle",
            "question",
            q,
            stop(
                "idle",
                "idle:1:9",
                json!({"project": "p",
                       "idle": {"since": "2026-12-27 00:58 UTC",
                                "reasons": [{"class": "later", "issues": "#1, #2"}]}}),
            ),
        ),
        ("auto", "question", q, auto("", false)),
        ("auto_again", "question", q, auto("", true)),
        ("auto_secretary", "question", q, auto("secretary", false)),
        (
            "auto_secretary_again",
            "question",
            q,
            auto("secretary", true),
        ),
        (
            "read_path",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "read_path", "read_path": "/opt/x",
                   "project": "p"}),
        ),
        (
            "tracked_write",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "tracked_write", "why": "a call changed it"}),
        ),
        // Issue 2399: a project with nothing to start and no run open.
        (
            "starved",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "starved_project", "project": "p",
                   "counts": "3 open Issues in o/p: backlog 3, blocked 0, test-only 0, no clause 0"}),
        ),
        // Issue 2424: a failed dependency fetch, and a landing not scanned yet.
        (
            "deps_fetch",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "deps_fetch", "project": "p",
                   "reason": "failed", "command": "cargo fetch --locked",
                   "output": "error: failed to download crate x v1.0.0"}),
        ),
        (
            "deps_unscanned",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "deps_fetch", "project": "p",
                   "reason": "unscanned", "key": "unscanned:0123456"}),
        ),
        // Issue 2908: a direct start of work that came from a request, and one of work that
        // follows from work makibad could not read.
        (
            "request_start",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "request_start", "project": "p",
                   "request_start": {"repo": "o/p", "issue": 7, "title": "T",
                                     "requests": [{"request": 1, "source": "sample-dm"}],
                                     "unread": [], "found": []}}),
        ),
        (
            "request_start_unknown",
            "question",
            q,
            json!({"by": "makibad", "stop_line": "request_start", "project": "p",
                   "request_start": {"repo": "o/p", "issue": 7, "title": "T", "requests": [],
                                     "unread": ["o/p#5"], "found": []}}),
        ),
        (
            "transfer",
            "question",
            q,
            stop(
                "transfer",
                "transfer:t:1",
                json!({"transfer": {"task": "t", "name": "a.json", "size": 3}}),
            ),
        ),
        // Issue 2185: files the push refused, which the secretary asks to let through.
        (
            "admit",
            "question",
            q,
            stop(
                "admit",
                "admit:t:1",
                json!({"admit": {"task": "t", "refusal": 1, "head": "h", "reason": "a reason",
                                 "files": [{"path": "out/a.stl", "blob": "b", "size": 3,
                                            "commit": "c"}]}}),
            ),
        ),
        // Issue 2402: under repository_mode limits, a head that waits for the person's yes.
        (
            "push_gate",
            "question",
            q,
            stop(
                "push_gate",
                "push_gate:t:1",
                json!({"push_gate": {"task": "t", "branch": "makiba/t", "head": "h",
                                     "base": "b", "repo": "o/p", "verb": "push",
                                     "commits": ["A change"],
                                     "evidence": {"kind": "no_check"}}}),
            ),
        ),
        // Issue 2479: under repository_mode limits, a test commit the local check could not
        // prove, which waits for the person's yes to go on without the test-first proof.
        (
            "local_proof",
            "question",
            q,
            stop(
                "local_proof",
                "local_proof:t:m",
                json!({"local_proof": {"task": "t", "branch": "makiba/t", "test_commit": "m",
                                       "base": "b", "evidence": {"kind": "no_check"}}}),
            ),
        ),
        (
            "merge",
            "merge",
            q,
            json!({"repo": "o/p", "pr": 7, "text": "the text"}),
        ),
        (
            "merge_sign",
            "merge",
            q,
            json!({"repo": "o/p", "pr": 7, "text": "the text", "approval": "the approval text"}),
        ),
        (
            "merge_sign_limits",
            "merge",
            q,
            json!({"repo": "o/p", "pr": 7, "text": "the text", "approval": "the approval text", "limits": true}),
        ),
        // Issue 2491: a question that accepts a known limit for one head, which makibad words.
        (
            "landed_limit",
            "question",
            q,
            json!({"accepts_limit": {"task": "t", "finding": "a finding",
                                     "head": "0123456789abcdef0123456789abcdef01234567"}}),
        ),
        // Issue 1835: one that accepts every finding a review of that head left open.
        (
            "landed_limit_findings",
            "question",
            q,
            json!({"accepts_limit": {"task": "t", "finding": "a finding",
                                     "head": "0123456789abcdef0123456789abcdef01234567",
                                     "findings": ["[Blocker] a.rs:1 - broken - fix it"],
                                     "review": 1}}),
        ),
        // Issue 2176: a step for the person's own shell, written by `pending shell_step`.
        (
            "shell_step",
            "question",
            q,
            json!({"by": "shell_step", "why": "the worker needs it",
                   "shell": {"step": "setting", "key": "network_hosts", "project": "p",
                             "value": "a.example", "how": null, "after": null, "task": null,
                             "command": "makiba config set network_hosts a.example --project p"}}),
        ),
    ];
    for cause in [
        "no_test",
        "tests_edited",
        "protected_path",
        "approved_changed",
        "told",
    ] {
        all.push(("hand", "merge", q, hand(cause)));
    }
    // Issue 2865: one the person may pass instead, whose pass their approval follows.
    for cause in ["no_test", "protected_path", "approved_changed"] {
        let mut context = hand(cause);
        context["pass"] = json!({"case_sum": "2"});
        context["approval_follows"] = json!(true);
        all.push(("hand_pass_asks", "merge", q, context));
    }
    all
}

/// `src` without its `#[cfg(test)]` modules.
fn outside_tests(src: &str) -> String {
    let mut out = String::new();
    let mut lines = src.lines();
    while let Some(line) = lines.next() {
        if line == "#[cfg(test)]" {
            let next = lines.next().unwrap_or_default();
            if next.starts_with("mod ") && next.ends_with('{') {
                for inside in lines.by_ref() {
                    if inside == "}" {
                        break;
                    }
                }
                continue;
            }
            out.push_str(next);
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Every Rust file under `dir` but the files that hold only tests, by its path under `src/`.
fn sources(root: &Path, dir: &Path, into: &mut BTreeMap<String, String>) {
    for f in std::fs::read_dir(dir).unwrap() {
        let path = f.unwrap().path();
        if path.is_dir() {
            sources(root, &path, into);
        } else if path.extension().is_some_and(|e| e == "rs")
            && path.file_name().is_some_and(|n| n != "tests.rs")
        {
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            into.insert(
                name,
                outside_tests(&std::fs::read_to_string(&path).unwrap()),
            );
        }
    }
}

#[test]
fn every_writer_of_a_pending_entry_is_listed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut all = BTreeMap::new();
    sources(&root, &root, &mut all);

    let mut inserts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut lines = BTreeSet::new();
    let mut subjects = BTreeSet::new();
    for (name, src) in &all {
        // A file of a module folder counts as its module root (Issue 2241).
        let name = as_root(name);
        let n = src.matches("INTO pending (").count() + src.matches("INTO pending\n").count();
        if n > 0 {
            *inserts.entry(name).or_default() += n;
        }
        // `OwnerAsk {` is how admit, transfer and read_extend name the line of their stop.
        if src.contains("Stop {") || src.contains("OwnerAsk {") {
            for l in src.lines() {
                if let Some(v) = l
                    .trim()
                    .strip_prefix("line: ")
                    .and_then(|v| v.strip_suffix(','))
                    && (v.starts_with('"') || v.chars().all(|c| c.is_ascii_uppercase()))
                {
                    lines.insert((name, v));
                }
            }
        }
        for call in ["up_needs_person(", "up_needs_person_pass("] {
            for after in src.split(call).skip(1) {
                let mut args = after.split(',').map(str::trim);
                args.next();
                if let Some(s) = args
                    .next()
                    .and_then(|a| a.strip_prefix('"'))
                    .and_then(|a| a.strip_suffix('"'))
                {
                    subjects.insert(s);
                }
            }
        }
    }
    assert_eq!(
        inserts,
        INSERTS.into_iter().collect(),
        "a place that writes a pending entry is new or gone: give its entries plain words \
         (pending::PendingContext::own and the own.<case> rows), add a sample and list it"
    );
    assert_eq!(
        lines,
        STOP_LINES.into_iter().collect(),
        "a stop of a new line: give it plain words, add a sample and list it"
    );
    assert_eq!(subjects, UP_SUBJECTS.into_iter().collect());
}

/// The module roots whose folders the splits of Issues 2227-2229 move parts into, by path under
/// `src/`.
const MODULE_ROOTS: [&str; 3] = ["daemon/belt.rs", "daemon/door.rs", "daemon/prwatch.rs"];

/// The name `name` (a path under `src/`) is counted as: the module root, for a `.rs` file at any
/// depth under the folder of one of [`MODULE_ROOTS`] not named `tests.rs`; else `name` itself
/// (Issue 2241).
fn as_root(name: &str) -> &str {
    let rust =
        name.ends_with(".rs") && Path::new(name).file_name().is_some_and(|n| n != "tests.rs");
    MODULE_ROOTS
        .into_iter()
        .find(|r| {
            rust && name
                .strip_prefix(r.strip_suffix(".rs").unwrap())
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .unwrap_or(name)
}

#[test]
fn a_file_of_a_module_folder_counts_as_its_root() {
    for (name, root) in [
        ("daemon/door/a.rs", "daemon/door.rs"),
        ("daemon/belt/x/y.rs", "daemon/belt.rs"),
        ("daemon/prwatch/a.rs", "daemon/prwatch.rs"),
        ("daemon/prwatch/tests.rs", "daemon/prwatch/tests.rs"),
        ("daemon/door/x/tests.rs", "daemon/door/x/tests.rs"),
        ("daemon/door/notes.md", "daemon/door/notes.md"),
        ("daemon/belt/a.sql", "daemon/belt/a.sql"),
        ("daemon/other/a.rs", "daemon/other/a.rs"),
        ("daemon/doors/a.rs", "daemon/doors/a.rs"),
        ("daemon/door.rs", "daemon/door.rs"),
    ] {
        assert_eq!(as_root(name), root, "{name}");
    }
}

#[test]
fn every_case_of_an_entry_of_makibads_own_has_words_in_japanese() {
    let (en, ja) = (Words::new("en"), Words::new("ja"));
    let mut missing = Vec::new();
    // An entry made from a worker's screen (`daemon/prompts.rs`) gets its case from `status`.
    let mut cases = vec!["permission", "permission_unknown"];
    for (case, kind, question, context) in samples() {
        let own = PendingContext::of(context.clone()).own(1, kind, question);
        if own.as_ref().is_none_or(|o| o["fixed"]["case"] != case) {
            missing.push(format!("{case}: its context gives {own:?}"));
        }
        cases.push(case);
    }
    for case in cases {
        for part in PLAIN_PARTS {
            // A merge has no recommendation.
            if matches!(
                case,
                "merge" | "merge_sign" | "merge_sign_limits" | "hand" | "hand_pass_asks"
            ) && matches!(part, "recommend" | "why")
            {
                continue;
            }
            let key = format!("own.{case}.{part}");
            let (e, j) = (en.get(&key), ja.get(&key));
            // Issue 2196: a shell step's reason is the secretary's text alone, so both
            // languages are exactly the value.
            if key == "own.shell_step.why" {
                if e != "{why}" || j != "{why}" {
                    missing.push(key);
                }
                continue;
            }
            if e == key || j == key || e == j {
                missing.push(key);
            }
        }
    }
    assert_eq!(missing, Vec::<String>::new());
}

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    state: PathBuf,
    w: StateWriter,
}

impl Org {
    /// A project `p` with no GitHub repository, the run `n-inventory` with no range, the run
    /// `r1-5` of the active range 1, and the conversation language `ja`.
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let state = root.join("state");
        std::fs::create_dir_all(state.join("settings")).unwrap();
        std::fs::create_dir_all(root.join("home/data/corpus")).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        let project = w.ensure_project("p", None, None).unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks,
                                     brief_head, proposed_by, status, approved_by, approved_at)
                 VALUES (1, ?1, '[5]', 1, 1, 'Brief head.', 'secretary', 'active', 'person',
                         '2026-12-07T00:00:00.000Z')",
                [project],
            )
            .unwrap();
        for task in ["n-inventory", "r1-5"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "p",
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
            std::fs::write(
                state.join("settings").join(format!("{task}.json")),
                json!({"sandbox": {"filesystem": {"denyRead": ["~/"], "allowRead": []}}})
                    .to_string(),
            )
            .unwrap();
        }
        w.conn()
            .execute("UPDATE runs SET range_id = 1 WHERE task_id = 'r1-5'", [])
            .unwrap();
        w.append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({"project": "", "key": "conversation_language", "value": "ja"})),
            ..Default::default()
        })
        .unwrap();
        Org {
            _tmp: tmp,
            root,
            state,
            w,
        }
    }

    /// The worker of `task` reports the read of `path` refused, through the door.
    fn refused_read(&self, task: &str, path: &str) {
        let run: i64 = self
            .w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        let worker =
            issue_key(&self.w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        let door = Door::new(
            StateWriter::open(&self.state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let args = json!({"state": "blocked", "task": task, "text": "A read was refused.",
                          "refused_read": path});
        door.handle(Some(&worker), "report", args, None, true)
            .unwrap_or_else(|e| panic!("{:?} {}", e.kind, e.message));
    }

    fn status(&self) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["status", "--json"])
            .env("MAKIBA_STATE_DIR", &self.state)
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn the_entries_of_the_real_writers_are_shown_in_japanese() {
    let org = Org::new();
    let home = org.root.join("home");
    // SAFETY: the only test of this file that reads or writes HOME; the other two read no
    // environment.
    unsafe { std::env::set_var("HOME", &home) };
    let path = home.join("data/corpus").to_string_lossy().into_owned();
    org.refused_read("n-inventory", &path);
    org.refused_read("r1-5", &path);
    let stops = org.state.join("git-hooks/tracked-files/n-inventory/stops");
    std::fs::create_dir_all(&stops).unwrap();
    std::fs::write(
        stops.join("s1.json"),
        json!({"cause": "a commit was made", "paths": ["src/a.rs"]}).to_string(),
    )
    .unwrap();
    TrackedFiles::new(&org.state).pass(&org.w).unwrap();

    let status = org.status();
    let entries = status["pending"].as_array().unwrap();
    let cases = ["read_path", "read_path", "tracked_write"];
    assert_eq!(entries.len(), cases.len(), "{status}");
    let ja = Words::new("ja");
    for (entry, case) in entries.iter().zip(cases) {
        let task = entry["task_id"].as_str().unwrap().to_string();
        let values = [
            ("path", path.clone()),
            ("project", "p".to_string()),
            ("task", task),
        ];
        let plain = &entry["plain"];
        for part in PLAIN_PARTS {
            let text = ja.fill(&format!("own.{case}.{part}"), &values);
            assert!(!text.starts_with("own.") && !text.contains('{'), "{text}");
            assert_eq!(plain[part], json!(text), "{case} {part}: {entry}");
        }
        let mut alone = status.clone();
        alone["pending"] = json!([entry]);
        let model = screen::model(&alone, NOW_MS, &ja);
        let shown = &model["answers"]["entries"][0];
        for part in PLAIN_PARTS {
            let text = plain[part].as_str().unwrap();
            let drawn = shown[part].as_str().unwrap_or_default();
            assert_eq!(
                drawn.split('\n').next(),
                Some(text),
                "{case} {part}: {shown}"
            );
        }
    }
    // What the yes to the stop is about stays in view.
    let why = entries[2]["context"]["why"].clone();
    assert_eq!(entries[2]["plain"]["shown"], json!([why]), "{status}");
}

/// Issue 2882: a question about a request for new work belongs to no task and its words are the
/// secretary's: the real writer keeps them, and `status` and the screen show the plain ones in the
/// person's language, under a heading of its own.
#[test]
fn a_question_about_a_request_is_shown_in_the_persons_language() {
    for (language, heading, plain) in [
        (
            "en",
            "Question about your request",
            json!({"question": "Is this for loom?", "if_yes": "It is filed for loom.",
                   "if_no": "Nothing is filed.", "recommend": "Yes.",
                   "why": "loom holds the page.", "language": "en"}),
        ),
        (
            "ja",
            "\u{4f9d}\u{983c}\u{306b}\u{3064}\u{3044}\u{3066}\u{306e}\u{78ba}\u{8a8d}",
            json!({"question": "\u{3053}\u{308c}\u{306f} loom \u{306e}\u{4f9d}\u{983c}\u{3067}\u{3059}\u{304b}\u{ff1f}",
                   "if_yes": "loom \u{306b}\u{767b}\u{9332}\u{3057}\u{307e}\u{3059}\u{3002}",
                   "if_no": "\u{4f55}\u{3082}\u{767b}\u{9332}\u{3057}\u{307e}\u{305b}\u{3093}\u{3002}",
                   "recommend": "\u{306f}\u{3044}\u{3002}",
                   "why": "loom \u{306b}\u{3042}\u{308a}\u{307e}\u{3059}\u{3002}", "language": "ja"}),
        ),
    ] {
        let org = Org::new();
        org.w
            .append_event(&NewEvent {
                kind: "config_set",
                actor: Some("person"),
                payload: Some(
                    &json!({"project": "", "key": "conversation_language", "value": language}),
                ),
                ..Default::default()
            })
            .unwrap();
        let person = issue_key(&org.w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&org.w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(
            StateWriter::open(&org.state.join("state.db")).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let call = |key: &str, verb: &str, args: Value, tool: bool| {
            door.handle(Some(key), verb, args, None, tool)
                .unwrap_or_else(|e| panic!("{verb}: {:?} {}", e.kind, e.message))
        };
        let request = json!({"key": "0123456789abcdef0123456789abcdef", "from": "sample-dm",
                             "words_by": "ai", "text": "Make the page faster."});
        call(&person, "request", request, false);
        let add = json!({"action": "add", "request": 1,
                         "question": "Which repository is request 1 for?",
                         "background": "It names none.",
                         "if_yes": "It is filed in example-org/loom.",
                         "if_no": "Nothing is filed.", "recommend": "yes",
                         "why": "loom holds the page it speaks of.", "plain": plain});
        let id = call(&secretary, "pending", add, true)["id"].clone();
        let escalate = json!({"action": "escalate", "id": id});
        call(&secretary, "pending", escalate, true);

        let status = org.status();
        let entry = &status["pending"][0];
        assert_eq!(entry["request"], json!(1), "{status}");
        let model = screen::model(&status, NOW_MS, &Words::new(language));
        let shown = &model["answers"]["entries"][0];
        assert_eq!(shown["heading"], json!(heading), "{shown}");
        for part in PLAIN_PARTS {
            assert_eq!(entry["plain"][part], plain[part], "{part}: {entry}");
            let drawn = shown[part].as_str().unwrap_or_default();
            assert_eq!(
                drawn.split('\n').next(),
                plain[part].as_str(),
                "{part}: {shown}"
            );
        }
    }
}

/// Issue 2401: a merge entry whose gate event names the build manifests its test commit declares
/// (`build_declared`, as the door records it) keeps them in view in the person's language, and
/// the screen's card says them in either language.
#[test]
fn a_merge_entry_shows_the_build_manifests_its_test_commit_declares() {
    let org = Org::new();
    let gate = org
        .w
        .append_event(&NewEvent {
            kind: "acceptance_gate",
            actor: Some("makibad"),
            payload: Some(&json!({
                "repo": "o/p", "pr": 7, "head": "h", "result": "passed", "reason": "a reason",
                "mode": "human", "allow": true, "verdict": "passed",
                "build_declared": ["Cargo.toml", "Cargo.lock"],
            })),
            ..Default::default()
        })
        .unwrap();
    let context = json!({"repo": "o/p", "pr": 7, "head": "h", "method": "squash",
                         "mode": "human", "gate_event": gate, "reason": "a reason",
                         "warnings": [], "requested_by": "secretary",
                         "text_sum": "0".repeat(64), "text": "the text"});
    org.w
        .conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = 'n-inventory'), 'merge', ?1, ?2,
                     'open')",
            rusqlite::params!["Merge o/p#7?", context.to_string()],
        )
        .unwrap();
    let status = org.status();
    let entry = &status["pending"][0];
    assert_eq!(
        entry["merge"]["build_declared"],
        json!(["Cargo.toml", "Cargo.lock"]),
        "{status}"
    );
    let files = ("files", "Cargo.toml, Cargo.lock".to_string());
    let (en, ja) = (Words::new("en"), Words::new("ja"));
    let (en_line, ja_line) = (
        en.fill("merge.build", std::slice::from_ref(&files)),
        ja.fill("merge.build", std::slice::from_ref(&files)),
    );
    assert_eq!(
        en_line,
        "the test commit changes build files: Cargo.toml, Cargo.lock"
    );
    assert!(
        ja_line != en_line
            && !ja_line.starts_with("merge.")
            && ja_line.ends_with(": Cargo.toml, Cargo.lock"),
        "{ja_line}"
    );
    let shown = entry["plain"]["shown"].as_array().unwrap();
    assert!(shown.contains(&json!(ja_line)), "{entry}");
    for (words, line) in [(&en, &en_line), (&ja, &ja_line)] {
        let model = screen::model(&status, NOW_MS, words).to_string();
        assert!(
            model.contains(line.as_str()),
            "{line} is not drawn: {model}"
        );
    }
}
