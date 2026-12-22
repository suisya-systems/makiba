use super::*;

// ---- the test-only wrappers of the production code (Issue 1934) ------------------------------

/// `poll_into` without the entries.
fn poll(
    gh: &str,
    repo: &str,
    head: &str,
    interval: Duration,
    budget: Duration,
    cancel: &AtomicBool,
) -> Option<Outcome> {
    poll_into(gh, repo, head, interval, budget, cancel, &mut Vec::new())
}

/// `apply_with` with no merge sentence.
fn apply(w: &StateWriter, d: &Done) -> Result<()> {
    apply_with(w, d, None, None)
}

/// `record_result` of a head that is not a test commit alone.
fn apply_with(
    w: &StateWriter,
    d: &Done,
    merge: Option<&str>,
    run_attempts: Option<&Value>,
) -> Result<()> {
    record_result(w, d, merge, run_attempts, false, false, false, 0)
}

/// `apply_queue_with` of a stay queued outside makibad not asked for (`hand` false).
fn apply_queue(
    w: &StateWriter,
    r: &MergeRead,
    notes: &HashMap<i64, (String, i64, Instant)>,
    interval: Duration,
) -> Result<QueueStep> {
    apply_queue_with(w, r, notes, interval, false)
}

/// `apply_waits_seen` with no earlier reads.
fn apply_waits(w: &StateWriter, read: &MemberRead) -> Result<()> {
    apply_waits_seen(w, read, &mut HashMap::new())
}

/// As `decide_for`, with no peers read and the merge queue not known.
fn decide(w: &StateWriter, repos: &Path, key: &ReadKey, class: &str, d: &Decision) -> Result<bool> {
    decide_with(w, repos, key, None, class, d)
}

/// As `decide_for`, with the merge queue not known.
fn decide_with(
    w: &StateWriter,
    repos: &Path,
    key: &ReadKey,
    read: Option<&[super::super::ready::Peer]>,
    class: &str,
    d: &Decision,
) -> Result<bool> {
    decide_for(w, repos, key, read, false, class, d)
}

impl PrWatch {
    /// One reading, decided, its reader's peers not known: as `ready_done_against`.
    fn ready_done(&mut self, w: &StateWriter, d: &ReadDone) -> Result<()> {
        self.ready_done_against(w, d, None)
    }
}

// ---- the failed step's log (Issue 327) ----------------------------------------------------

#[test]
fn a_time_is_read_with_its_fraction_and_its_offset() {
    let z = parse_time("2026-11-23T10:00:30Z").unwrap();
    assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_time("2000-03-01T00:00:00Z"), Some(951_868_800_000));
    assert_eq!(parse_time("2026-11-23T19:00:30+09:00"), Some(z));
    assert_eq!(parse_time("2026-11-23T05:00:30.000-05:00"), Some(z));
    assert_eq!(parse_time("2026-11-23T10:00:30.1234567Z"), Some(z + 123));
    assert_eq!(parse_time("2026-11-23T10:00:30.5Z"), Some(z + 500));
    for bad in [
        "",
        "2026-11-23",
        "2026-11-23T10:00:30",
        "2026-11-23T10:00:30.Z",
        "2026-13-23T10:00:30Z",
        "2026-11-23T10:00:30+0900",
        "x026-11-23T10:00:30Z",
        "##[group]Run",
        // Not ASCII where the zone's colon would be: refused, never a panic.
        "2026-11-23T10:00:00+\u{3042}xx",
        "2026-11-23T10:00:00\u{3042}",
        "2026-11-23T10:00:00.5\u{3042}:00",
        "2026\u{3042}11-23T10:00:00Z",
    ] {
        assert_eq!(parse_time(bad), None, "{bad}");
    }
}

/// Long names and links are cut, so a job's part keeps its budget and its diagnostics, and
/// the parts stay within the notice's.
#[test]
fn long_names_do_not_crowd_out_the_log() {
    let long = "n".repeat(3000);
    let (dir, gh) = stand_in(&format!(
        r#"case "$2" in
  */logs) printf '%s\n' '2026-11-23T10:00:30.0000000Z ##[group]Run tests' \
     "2026-11-23T10:00:31.0000000Z thread 't' panicked at a.rs:1:1:" \
     '2026-11-23T10:00:32.0000000Z ##[error]Process completed with exit code 101.' ;;
  *) echo '{{"steps":[{{"name":"{long}","conclusion":"failure","started_at":"2026-11-23T10:00:30Z","completed_at":"2026-11-23T10:00:40Z"}}]}}' ;;
esac"#
    ));
    let _keep = dir;
    let job = |id: i64| {
        json!({"id": id, "name": long, "status": "completed", "conclusion": "failure",
                   "app": "github-actions", "url": format!("https://example.com/{long}")})
    };
    let other = json!({"name": long, "status": "completed", "conclusion": "failure"});
    let entries = [job(1), job(2), job(3), other.clone(), other];
    let out = failure_excerpt(&gh, "o/r", &entries, &AtomicBool::new(false)).unwrap();
    assert!(
        out.chars().count() <= EXCERPT_CHARS,
        "{}",
        out.chars().count()
    );
    let parts: Vec<&str> = out.split("\n\n").filter(|p| !p.is_empty()).collect();
    assert!(parts.len() >= 5, "{out}");
    for part in &parts[..2] {
        assert!(part.starts_with("Failed job `"), "{part}");
        assert!(
            part.chars().count() + 2 <= JOB_CHARS,
            "{}",
            part.chars().count()
        );
        assert!(part.contains("panicked at a.rs:1:1:"), "{part}");
        assert!(part.contains("exit code 101."), "{part}");
    }
    assert!(parts[2].starts_with("Failed check `"), "{}", parts[2]);
    assert!(out.contains("1 more failed jobs not read: `"), "{out}");
}

/// Issue 2373: a failed acceptance step's excerpt holds the checker's own lines, not the
/// checkout's post-run cleanup that follows the error.
#[test]
fn an_acceptance_excerpt_holds_the_checkers_lines_before_the_cleanup() {
    let (dir, gh) = stand_in(
        r#"case "$2" in
  */logs) printf '%s\n' '2026-11-23T10:00:30.0000000Z ##[group]Run scripts/acceptance-check.sh' \
     '2026-11-23T10:00:31.0000000Z acceptance-check: test commit abc declares: tests/a.rs' \
     '2026-11-23T10:00:31.0000000Z acceptance-check: approvable changed tests/b.rs' \
     '2026-11-23T10:00:31.0000000Z acceptance-check: not approvable' \
     '2026-11-23T10:00:31.0000000Z ACCEPTANCE: fail' \
     '2026-11-23T10:00:32.0000000Z ##[error]Process completed with exit code 1.'
     i=0; while [ $i -lt 60 ]; do
       echo "2026-11-23T10:00:33.0000000Z [command]/usr/bin/git config --local --unset-all cleanup$i"; i=$((i+1)); done ;;
  *) echo '{"steps":[]}' ;;
esac"#,
    );
    let _keep = dir;
    let entries = [json!({"id": 1, "name": "acceptance", "status": "completed",
        "conclusion": "failure", "app": "github-actions"})];
    let out = failure_excerpt(&gh, "o/r", &entries, &AtomicBool::new(false)).unwrap();
    assert!(
        out.contains("acceptance-check: approvable changed tests/b.rs"),
        "{out}"
    );
    assert!(out.contains("acceptance-check: not approvable"), "{out}");
    assert!(out.contains("ACCEPTANCE: fail"), "{out}");
    assert!(out.contains("exit code 1."), "{out}");
}

#[test]
fn a_log_line_loses_its_stamp_colour_and_controls_and_is_cut() {
    let long = "y".repeat(300);
    let text = format!(
        "\u{feff}2026-11-23T10:00:30.0000000Z ##[group]Run cargo test\n\
             2026-11-23T10:00:31.0000000Z \u{1b}[31mred\u{1b}[0m\tand\u{7} bell\r\n\
             no stamp here\n\
             2026-11-23T10:00:32.0000000Z {long}\n"
    );
    let lines = log_lines(&text, false);
    let t = |s: u32| parse_time(&format!("2026-11-23T10:00:{s:02}Z"));
    assert_eq!(lines[0], (t(30), "Run cargo test".to_string()));
    assert_eq!(lines[1], (t(31), "red\tand bell".to_string()));
    assert_eq!(lines[2], (t(31), "no stamp here".to_string()));
    assert_eq!(lines[3].1.chars().count(), LINE_CHARS);
    // A log whose start was cut loses its partial first line.
    assert_eq!(log_lines(&text, true).len(), 3);
}

#[test]
fn the_window_is_the_failed_steps_time_or_else_the_whole_log() {
    let at = |s: u32, text: &str| {
        (
            parse_time(&format!("2026-11-23T10:00:{s:02}Z")),
            text.to_string(),
        )
    };
    let lines = vec![
        at(10, "allowed FAILED"),
        at(30, "Run tests"),
        at(35, "panicked"),
        at(40, "##[error]exit 101"),
        at(41, "post"),
    ];
    let step = |name: &str, c: &str, from: u32, to: u32| {
        json!({"name": name, "conclusion": c,
                   "started_at": format!("2026-11-23T10:00:{from:02}Z"),
                   "completed_at": format!("2026-11-23T10:00:{to:02}Z")})
    };
    let steps = [
        step("Lint", "success", 10, 11),
        step("Run tests", "failure", 30, 40),
    ];
    let (what, idx) = failed_window(&steps, &lines);
    assert_eq!(what, ", step `Run tests`: its log");
    assert_eq!(idx, vec![1, 2, 3]);
    let (what, idx) = failed_window(&steps[..1], &lines);
    assert_eq!(what, ": GitHub names no failed step; the end of the log");
    assert_eq!(idx, vec![0, 1, 2, 3, 4]);
    let gone = [step("Run tests", "failure", 50, 55)];
    let (what, idx) = failed_window(&gone, &lines);
    assert!(what.contains("not in the log read"), "{what}");
    assert_eq!(idx.len(), 5);
    let untimed = [json!({"name": "Run tests", "conclusion": "failure"})];
    assert!(failed_window(&untimed, &lines).0.contains("no failed step"));
}

#[test]
fn the_selection_keeps_its_priorities_within_the_budget() {
    let mut text: Vec<String> = vec!["Run tests".into()];
    text.extend((0..100).map(|i| format!("filler {i}")));
    text.push("thread 't' panicked at a.rs:1:1:".into());
    text.extend(["msg 1", "msg 2", "msg 3"].map(String::from));
    text.extend((0..100).map(|i| format!("after {i}")));
    text.push("##[error]Process completed with exit code 101.".into());
    let text: Vec<&str> = text.iter().map(String::as_str).collect();
    let idx: Vec<usize> = (0..text.len()).collect();
    let shown = select(&text, &idx, 400, 40);
    assert!(shown.chars().count() <= 400, "{shown}");
    let rows: Vec<&str> = shown.lines().collect();
    assert_eq!(rows[0], "    Run tests");
    assert_eq!(rows[1], "    ...");
    assert!(
        shown.contains("    thread 't' panicked at a.rs:1:1:\n    msg 1\n    msg 2\n    msg 3")
    );
    assert!(rows.last().unwrap().ends_with("exit code 101."), "{shown}");
    assert!(shown.contains("after 99"), "{shown}");
    assert!(!shown.contains("filler 50"), "{shown}");
    // The row bound holds as the character bound does.
    let shown = select(&text, &idx, 100_000, 10);
    assert!(shown.lines().count() <= 10, "{shown}");
    assert!(shown.contains("panicked"), "{shown}");
    // Too small for anything: nothing, never more than the budget.
    assert_eq!(select(&text, &idx, 3, 40), "");
}

fn b(v: Value) -> &'static str {
    bucket(&v)
}

#[test]
fn a_check_run_and_a_commit_status_map_to_the_same_buckets() {
    assert_eq!(
        b(json!({"status": "completed", "conclusion": "success"})),
        "pass"
    );
    assert_eq!(
        b(json!({"status": "completed", "conclusion": "neutral"})),
        "skipping"
    );
    assert_eq!(
        b(json!({"status": "completed", "conclusion": "skipped"})),
        "skipping"
    );
    for c in [
        "failure",
        "cancelled",
        "timed_out",
        "action_required",
        "startup_failure",
        "stale",
    ] {
        assert_eq!(
            b(json!({"status": "completed", "conclusion": c})),
            "fail",
            "{c}"
        );
    }
    for s in ["queued", "in_progress", "waiting", "requested", "pending"] {
        assert_eq!(
            b(json!({"status": s, "conclusion": null})),
            "pending",
            "{s}"
        );
    }
    assert_eq!(
        b(json!({"status": "completed", "conclusion": null})),
        "pending"
    );
    assert_eq!(b(json!({"state": "success"})), "pass");
    assert_eq!(b(json!({"state": "failure"})), "fail");
    assert_eq!(b(json!({"state": "error"})), "fail");
    assert_eq!(b(json!({"state": "pending"})), "pending");
    assert_eq!(b(json!({})), "pending");
}

#[test]
fn the_summary_counts_and_names_the_verdict() {
    let pass = json!({"status": "completed", "conclusion": "success"});
    let skip = json!({"status": "completed", "conclusion": "skipped"});
    let fail = json!({"status": "completed", "conclusion": "failure"});
    let run = json!({"status": "in_progress"});
    let s = |v: &[&Value]| summarize(&v.iter().map(|x| (*x).clone()).collect::<Vec<_>>());
    assert_eq!(s(&[&pass, &skip]).status, "passed");
    assert_eq!(s(&[&pass, &fail]).status, "failed");
    assert_eq!(s(&[&pass, &run]).status, "incomplete");
    assert_eq!(summarize(&[]).status, "incomplete");
    let mixed = s(&[&fail, &run, &pass]);
    assert_eq!(
        (
            mixed.status,
            mixed.fail_count,
            mixed.pending_count,
            mixed.total
        ),
        ("failed", 1, 1, 3)
    );
    assert_eq!(
        s(&[&json!({"status": "completed", "conclusion": "weird"})]).status,
        "incomplete"
    );
}

#[test]
fn only_a_run_that_will_still_produce_checks_is_unfinished() {
    for s in [
        "queued",
        "in_progress",
        "waiting",
        "requested",
        "pending",
        " queued ",
    ] {
        assert!(run_unfinished(s), "{s}");
    }
    for s in ["completed", "action_required", ""] {
        assert!(!run_unfinished(s), "{s}");
    }
}

/// A `gh` stand-in in a folder of its own: `body` is its shell script.
fn stand_in(body: &str) -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gh");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let program = path.display().to_string();
    (dir, program)
}

/// A workflow that starts and fails while the run list is read is in the checks read after
/// it: the verdict is not the green snapshot taken before.
#[test]
fn the_checks_are_read_again_once_no_workflow_run_is_going() {
    let (dir, gh) = stand_in(
        r#"d=$(dirname "$0")
case "$3" in
  *check-runs*) if [ -e "$d/late" ]; then echo '{"name":"late","status":"completed","conclusion":"failure"}'; fi
                echo '{"name":"early","status":"completed","conclusion":"success"}' ;;
  *actions/runs*) touch "$d/late"; echo completed ;;
esac"#,
    );
    let _keep = dir;
    let cancel = AtomicBool::new(false);
    let out = poll(
        &gh,
        "o/n",
        "abc",
        Duration::from_millis(10),
        Duration::from_secs(5),
        &cancel,
    );
    match out {
        Some(Outcome::Concluded(s, _)) => {
            assert_eq!((s.status, s.fail_count, s.total), ("failed", 1, 2));
        }
        other => panic!("{other:?}"),
    }
}

/// A descendant that keeps the pipe open after `gh` exited does not hold a stop.
#[test]
fn a_stop_is_not_held_by_a_descendant_that_keeps_the_output_open() {
    let (dir, gh) = stand_in(r#"sleep 30 & echo $! > "$(dirname "$0")/pid"; exit 0"#);
    let cancel = Arc::new(AtomicBool::new(false));
    let stopper = {
        let cancel = Arc::clone(&cancel);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
        })
    };
    let started = Instant::now();
    let r = run_gh(&gh, &["api", "--hostname", "github.com"], &cancel);
    assert!(matches!(r, Err(GhError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(10));
    stopper.join().unwrap();
    // The descendant went with it: no process is left behind.
    let pid: i32 = std::fs::read_to_string(dir.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    // SAFETY: signal 0 only asks whether the process exists.
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_ne!(
        unsafe { libc::kill(pid, 0) },
        0,
        "the descendant is still there"
    );
}

/// A failed CI of a parked run's pull request wakes it with the reason `ci_failed` and leaves
/// its worker a notice with the result; a watch that ended without a result wakes nothing
/// (Issue 283).
#[test]
fn a_failed_ci_wakes_a_parked_run_and_tells_its_worker() {
    for (outcome, woken) in [
        (
            Outcome::Concluded(
                Summary {
                    status: "failed",
                    fail_count: 1,
                    pending_count: 0,
                    total: 2,
                },
                1,
            ),
            true,
        ),
        (Outcome::Failed("gone".into()), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
                .execute_batch(
                    "UPDATE runs SET status = 'parked';
                     INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
                     VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
                     INSERT INTO pending (run_id, kind, question, status) VALUES (1, 'question', 'q', 'escalated');
                     INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES ('o/r', 5, 'abc', 1);",
                )
                .unwrap();
        let stamp: String = w
            .conn()
            .query_row("SELECT started_at FROM pr_watches", [], |r| r.get(0))
            .unwrap();
        apply(
            &w,
            &Done {
                id: 1,
                stamp,
                repo: "o/r".into(),
                pr: 5,
                head: "abc".into(),
                outcome,
                excerpt: None,
            },
        )
        .unwrap();
        let n = |sql: &str| -> i64 { w.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
        let status: String = w
            .conn()
            .query_row("SELECT status FROM runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(status, if woken { "suspended" } else { "parked" });
        assert_eq!(
            n("SELECT count(*) FROM events WHERE kind = 'run_unparked'
                   AND json_extract(payload_json, '$.reason') = 'ci_failed'"),
            woken as i64
        );
        assert_eq!(
            n("SELECT count(*) FROM messages WHERE recipient = 'w-t' AND body LIKE 'CI failed%'"),
            woken as i64
        );
    }
}

/// A rerun takes up the newest watch row of the head recorded last, whatever the case it is
/// asked in: a state written before `register` kept one row of a head whatever the case
/// (Issue 584) may hold an older row of the same head under another case, which is left as
/// it is (Issue 375).
#[test]
fn a_rerun_takes_up_the_row_of_the_spelling_recorded_last() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let end = |id: i64| {
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'failed' WHERE id = ?1",
                [id],
            )
            .unwrap();
    };
    let old = register(&w, "pr_opened", "t", "O/r", 5, "abc").unwrap();
    end(old.watch_id);
    w.append_event(&NewEvent {
        kind: "fix_pushed",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 5, "head_oid": "abc"})),
        run_task_id: Some("t"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES ('o/r', 5, 'abc', (SELECT id FROM runs WHERE task_id = 't'))",
            [],
        )
        .unwrap();
    let new = Registered {
        watch_id: w.conn().last_insert_rowid(),
        status: "watching".to_string(),
    };
    assert_ne!(old.watch_id, new.watch_id);
    end(new.watch_id);
    for asked in ["o/r", "O/R"] {
        w.conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed' WHERE id = ?1",
                [new.watch_id],
            )
            .unwrap();
        let r = rerun(&w, "t", asked, 5, "abc").unwrap().unwrap();
        assert_eq!(r.watch_id, new.watch_id);
        assert_eq!(r.status, "watching");
        let status = |id: i64| -> String {
            w.conn()
                .query_row("SELECT status FROM pr_watches WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        assert_eq!(status(old.watch_id), "completed");
        assert_eq!(status(new.watch_id), "watching");
    }
}

// ---- the pull request's state (Issue 388; moved from the belt's landing check) ------------

use super::super::belt::ahead_of;
use super::super::belt::tests::{active_range, landing, org, run_of, waited_for, watch};

fn event(w: &StateWriter, kind: &str, actor: &str, task: Option<&str>, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some(actor),
        payload: Some(&payload),
        run_task_id: task,
        ..Default::default()
    })
    .unwrap();
}

fn count(w: &StateWriter, sql: &str, p: impl rusqlite::Params) -> Result<i64> {
    Ok(w.conn().query_row(sql, p, |r| r.get(0))?)
}

/// The followed pull requests as (task, repo, pr).
fn candidates(w: &StateWriter) -> Vec<(String, String, i64)> {
    followed(w.conn(), None)
        .unwrap()
        .into_iter()
        .map(|f| (f.task, f.repo, f.pr))
        .collect()
}

/// `read` of `repo#pr` for `task`, read at the task's current generation, written as the loop
/// writes a state poller's result.
fn seen_read(w: &StateWriter, task: &str, repo: &str, pr: i64, read: Value) -> bool {
    let now = followed(w.conn(), Some(task)).unwrap().into_iter().next();
    let f = Followed {
        task: task.into(),
        repo: repo.into(),
        pr,
        gen_reg: now.as_ref().map_or(0, |f| f.gen_reg),
        gen_close: now.as_ref().map_or(0, |f| f.gen_close),
        closed: now.as_ref().is_some_and(|f| f.closed),
        act: false,
    };
    apply_state(
        w,
        &StateDone {
            f,
            read,
            started_ms: now_ms(),
        },
    )
    .unwrap()
}

fn merge_read(f: &Followed, head: &str, status: &str) -> MergeRead {
    MergeRead {
        f: f.clone(),
        head: head.into(),
        status: status.into(),
        draft: false,
        title: None,
        started: Instant::now(),
        started_ms: now_ms(),
        queued: None,
        timeline: None,
        removal_reason: None,
        entry: None,
    }
}

/// Issue 475: a readiness reading that comes back once the head reads as a draft, or its
/// merge state is not computed, or there is no read of that head, decides nothing.
#[test]
fn a_reading_decides_nothing_on_a_draft_or_an_unknown_merge_state() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let f = Followed {
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        gen_reg: 1,
        gen_close: 0,
        closed: false,
        act: false,
    };
    let head = "a".repeat(40);
    let reading = || ReadDone {
        key: ReadKey {
            f: f.clone(),
            head: head.clone(),
            base: "main".into(),
            branch: "makiba/t".into(),
            watch: false,
        },
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        head: head.clone(),
        watch: false,
        result: Ok(super::super::ready::Reading::Read {
            base_tip: "b".repeat(40),
            ci_base: "c".repeat(40),
            own_checks: Vec::new(),
            landings: Vec::new(),
        }),
    };
    let mut p = PrWatch::from_env();
    let mut draft = merge_read(&f, &head, "CLEAN");
    draft.draft = true;
    for read in [Some(draft), Some(merge_read(&f, &head, "UNKNOWN")), None] {
        match read {
            Some(r) => p.merges.insert("t".into(), r),
            None => p.merges.remove("t"),
        };
        p.ready_done(&w, &reading()).unwrap();
        let written: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'queue_readiness'",
                [],
                |q| q.get(0),
            )
            .unwrap();
        assert_eq!(written, 0);
    }
}

/// Issue 475: a conflict is an update whatever the reading gave, a failure for good included.
#[test]
fn a_conflict_overrides_every_decision() {
    let t = "t".repeat(40);
    for d in [
        Decision::Ready {
            base_tip: t.clone(),
            ci_base: t.clone(),
            own_checks: Vec::new(),
        },
        Decision::Unknown {
            reason: "fetch failed".into(),
        },
        Decision::Update {
            reason: "checks_changed",
            base_tip: None,
            ci_base: None,
            own_checks: Vec::new(),
            landings: Vec::new(),
        },
    ] {
        assert!(matches!(
            on_merge_state(d, "conflict", Some(t.clone())),
            Decision::Update {
                reason: "conflict",
                ..
            }
        ));
    }
    assert!(matches!(
        on_merge_state(Decision::Unknown { reason: "x".into() }, "ready", None),
        Decision::Unknown { .. }
    ));
}

/// Issue 475: a decision is written only for the context its reading was for: the same head
/// read for another base (or pull request, generation or branch) writes nothing.
#[test]
fn a_reading_of_another_context_decides_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let repos = dir.path().join("repos");
    std::fs::create_dir_all(repos.join("p/.git")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "a".repeat(40);
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    w.append_event(&NewEvent {
        kind: "ci_completed",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 5, "head_oid": head, "status": "passed"})),
        run_task_id: Some("t"),
        ..Default::default()
    })
    .unwrap();
    let key = ready_candidates(w.conn(), &repos, Some("t")).unwrap()[0].key();
    let ready = Decision::Ready {
        base_tip: "b".repeat(40),
        ci_base: "c".repeat(40),
        own_checks: Vec::new(),
    };
    let mut other = key.clone();
    other.base = "release".into();
    assert!(!decide(&w, &repos, &other, "ready", &ready).unwrap());
    let mut moved = key.clone();
    moved.f.gen_reg += 1;
    assert!(!decide(&w, &repos, &moved, "ready", &ready).unwrap());
    let written = |w: &StateWriter| -> i64 {
        w.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'queue_readiness'",
                [],
                |q| q.get(0),
            )
            .unwrap()
    };
    assert_eq!(written(&w), 0);
    assert!(decide(&w, &repos, &key, "ready", &ready).unwrap());
    assert_eq!(written(&w), 1);
}

/// Issue 631: the head of `t` (pull request 5, CI passed) with one peer, `u` (pull request 4,
/// told ready, CI passed). The state, the repositories folder, the head and the candidate.
fn with_a_peer(dir: &Path) -> (StateWriter, PathBuf, String, ReadyCand) {
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    let repos = dir.join("repos");
    std::fs::create_dir_all(repos.join("p/.git")).unwrap();
    let (head, peer) = ("a".repeat(40), "c".repeat(40));
    for (task, pr, at) in [("u", 4, &peer), ("t", 5, &head)] {
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        register(&w, "pr_opened", task, "o/r", pr, at).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": "o/r", "pr": pr, "head_oid": at,
                                      "status": "passed"})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }
    w.append_event(&NewEvent {
        kind: "queue_readiness",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 4, "head_oid": peer, "verdict": "ready"})),
        run_task_id: Some("u"),
        ..Default::default()
    })
    .unwrap();
    let c = ready_candidates(w.conn(), &repos, Some("t"))
        .unwrap()
        .remove(0);
    assert_eq!(c.peers.len(), 1, "{c:?}");
    (w, repos, head, c)
}

/// The verdicts of the `queue_readiness` events of pull request 5, oldest first.
fn verdicts_of_5(w: &StateWriter) -> Vec<String> {
    let mut q = w
        .conn()
        .prepare(
            "SELECT json_extract(payload_json, '$.verdict') FROM events
                 WHERE kind = 'queue_readiness' AND json_extract(payload_json, '$.pr') = 5
                 ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|v| v.unwrap())
        .collect()
}

/// A hand-merge request for pull request 5 of `with_a_peer`, at `head`.
fn hand_for_5(w: &StateWriter, head: &str) {
    let h = super::super::belt::HandMerge {
        task: "t",
        repo: "o/r",
        pr: 5,
        head,
        cause: "told",
        reason: "the person merges it",
        gate_event: None,
        after_prs: &[],
        detail: None,
    };
    super::super::belt::hand_merge(w, &h, json!({})).unwrap();
}

fn record_of_5(w: &StateWriter, head: &str, payload: Value) -> i64 {
    let mut p = json!({"repo": "o/r", "pr": 5, "head_oid": head});
    for (k, v) in payload.as_object().unwrap() {
        p[k.as_str()] = v.clone();
    }
    w.append_event(&NewEvent {
        kind: "queue_readiness",
        actor: Some("makibad"),
        payload: Some(&p),
        run_task_id: Some("t"),
        ..Default::default()
    })
    .unwrap()
}

/// Issue 1589: a decision that arrives after the head got a hand-merge request is not written
/// (the queue not known), and is where the base is known to have no merge queue.
#[test]
fn a_decision_arriving_after_a_hand_merge_request_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (w, repos, head, c) = with_a_peer(dir.path());
    let unknown = Decision::Unknown { reason: "x".into() };
    hand_for_5(&w, &head);
    let key = c.key();
    assert!(!decide_with(&w, &repos, &key, Some(&c.peers), "clean", &unknown).unwrap());
    assert_eq!(verdicts_of_5(&w), Vec::<String>::new());
    assert!(decide_for(&w, &repos, &key, Some(&c.peers), true, "clean", &unknown).unwrap());
    assert_eq!(verdicts_of_5(&w), vec!["unknown".to_string()]);
}

/// Issue 1589: the landing of a pull request a hold names updates no head kept for the
/// person; without a merge queue it does.
#[test]
fn a_lifted_hold_does_not_update_a_head_with_a_hand_merge_request() {
    let dir = tempfile::tempdir().unwrap();
    let (w, repos, head, _) = with_a_peer(dir.path());
    record_of_5(
        &w,
        &head,
        json!({"verdict": "hold", "holds": [{"pr": 4, "head": "c".repeat(40), "files": []}]}),
    );
    w.append_event(&NewEvent {
        kind: "pr_merged",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 4, "head_oid": "c".repeat(40)})),
        run_task_id: Some("u"),
        ..Default::default()
    })
    .unwrap();
    hand_for_5(&w, &head);
    let mut p = PrWatch::from_env();
    p.repos = repos;
    p.readiness(&w).unwrap();
    assert_eq!(verdicts_of_5(&w), vec!["hold".to_string()]);
    p.queue_enabled.insert(("o/r".into(), 5), false);
    p.readiness(&w).unwrap();
    assert_eq!(
        verdicts_of_5(&w),
        vec!["hold".to_string(), "update".to_string()]
    );
}

/// Issue 1589: a queued watched reading of a head kept for the person covers no tip and
/// counts no `ready` record.
#[test]
fn a_queued_reading_of_a_head_with_a_hand_merge_request_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (w, repos, head, _) = with_a_peer(dir.path());
    let ready = record_of_5(&w, &head, json!({"verdict": "ready"}));
    let key = ready_candidates(w.conn(), &repos, Some("t")).unwrap()[0].key();
    hand_for_5(&w, &head);
    let mut p = PrWatch::from_env();
    p.repos = repos;
    let reading = |result| ReadDone {
        key: key.clone(),
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        head: head.clone(),
        watch: true,
        result: Ok(result),
    };
    let nothing = || super::super::ready::Reading::Read {
        base_tip: "b".repeat(40),
        ci_base: "c".repeat(40),
        own_checks: Vec::new(),
        landings: Vec::new(),
    };
    p.ready_done(&w, &reading(nothing())).unwrap();
    p.ready_done(&w, &reading(super::super::ready::Reading::Unchanged))
        .unwrap();
    assert!(p.covered.is_empty());
    assert!(!p.counted.holds(ready));
    p.queue_enabled.insert(("o/r".into(), 5), false);
    p.ready_done(&w, &reading(nothing())).unwrap();
    assert!(!p.covered.is_empty());
    assert!(p.counted.holds(ready));
}

/// Issue 631: a failure read against peers that are no longer the head's is dropped before
/// it counts against the budget; one read against the head's peers makes it `unknown`, naming
/// them, and the head is a candidate again once its peers change.
#[test]
fn a_failure_against_stale_peers_is_dropped_and_an_unknown_is_judged_again() {
    let dir = tempfile::tempdir().unwrap();
    let (w, repos, head, c) = with_a_peer(dir.path());
    let mut p = PrWatch::from_env();
    p.repos = repos.clone();
    p.budget = Duration::from_secs(3600);
    p.merges
        .insert("t".into(), merge_read(&c.f, &head, "CLEAN"));
    let failed = ReadDone {
        key: c.key(),
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        head: head.clone(),
        watch: false,
        result: Err("fetch failed".into()),
    };
    p.ready_done_against(&w, &failed, Some(&[])).unwrap();
    assert!(verdicts_of_5(&w).is_empty(), "{:?}", verdicts_of_5(&w));
    assert!(p.read_failing.is_empty());

    // A failure against the head's peers starts the budget; a late one of an earlier reader,
    // against other peers, leaves it as it was.
    p.ready_done_against(&w, &failed, Some(&c.peers)).unwrap();
    let started = p.read_failing.values().next().cloned().unwrap();
    assert_eq!(started.1.as_deref(), Some(c.peers.as_slice()));
    p.ready_done_against(&w, &failed, Some(&[])).unwrap();
    assert_eq!(p.read_failing.values().next(), Some(&started));
    assert!(verdicts_of_5(&w).is_empty(), "{:?}", verdicts_of_5(&w));

    p.budget = Duration::ZERO;
    p.ready_done_against(&w, &failed, Some(&c.peers)).unwrap();
    assert_eq!(verdicts_of_5(&w), vec!["unknown".to_string()]);
    let named: String = w
        .conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.peers') FROM events
                 WHERE kind = 'queue_readiness' AND json_extract(payload_json, '$.pr') = 5",
            [],
            |q| q.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&named).unwrap(),
        json!([{"pr": 4, "head": "c".repeat(40)}])
    );
    assert!(
        ready_candidates(w.conn(), &repos, Some("t"))
            .unwrap()
            .is_empty()
    );

    // The peer is judged `update`: it is nobody's peer, and the head is judged again.
    w.append_event(&NewEvent {
        kind: "queue_readiness",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 4, "head_oid": "c".repeat(40),
                                  "verdict": "update"})),
        run_task_id: Some("u"),
        ..Default::default()
    })
    .unwrap();
    let again = ready_candidates(w.conn(), &repos, Some("t")).unwrap();
    assert_eq!(again.len(), 1);
    assert!(again[0].peers.is_empty() && again[0].held.is_none() && again[0].ready.is_none());
}

/// Issue 631: inside its transaction, `decide_with` writes an `unknown` only while the
/// candidate's peers are those the failure was read against.
#[test]
fn an_unknown_read_against_stale_peers_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let (w, repos, _, c) = with_a_peer(dir.path());
    let unknown = Decision::Unknown {
        reason: "fetch failed".into(),
    };
    assert!(!decide_with(&w, &repos, &c.key(), Some(&[]), "clean", &unknown).unwrap());
    assert!(!decide_with(&w, &repos, &c.key(), None, "clean", &unknown).unwrap());
    assert!(verdicts_of_5(&w).is_empty());
    assert!(decide_with(&w, &repos, &c.key(), Some(&c.peers), "clean", &unknown).unwrap());
    assert_eq!(verdicts_of_5(&w), vec!["unknown".to_string()]);
}

/// Issue 1064 (of Issue 631): a failure read against the head's peers after they changed
/// starts the reading budget again, with the new peers; a further failure against those same
/// peers leaves it as it was.
#[test]
fn the_reading_budget_starts_again_when_the_peers_change() {
    let dir = tempfile::tempdir().unwrap();
    let (w, repos, head, c) = with_a_peer(dir.path());
    let mut p = PrWatch::from_env();
    p.repos = repos.clone();
    p.budget = Duration::from_secs(3600);
    p.merges
        .insert("t".into(), merge_read(&c.f, &head, "CLEAN"));
    let failed = ReadDone {
        key: c.key(),
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        head: head.clone(),
        watch: false,
        result: Err("fetch failed".into()),
    };
    p.ready_done_against(&w, &failed, Some(&c.peers)).unwrap();
    let started = p.read_failing.values().next().cloned().unwrap();
    assert_eq!(started.1.as_deref(), Some(c.peers.as_slice()));

    // A second peer, `v` (pull request 6), is told ready: the head's peers change.
    let other = "d".repeat(40);
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "v",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "v", "o/r", 6, &other).unwrap();
    for (kind, payload) in [
        (
            "ci_completed",
            json!({"repo": "o/r", "pr": 6, "head_oid": other, "status": "passed"}),
        ),
        (
            "queue_readiness",
            json!({"repo": "o/r", "pr": 6, "head_oid": other, "verdict": "ready"}),
        ),
    ] {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("v"),
            ..Default::default()
        })
        .unwrap();
    }
    let now = ready_candidates(w.conn(), &repos, Some("t"))
        .unwrap()
        .remove(0);
    assert_eq!(now.key(), c.key());
    assert_eq!(
        now.peers.iter().map(|q| q.pr).collect::<Vec<_>>(),
        vec![4, 6]
    );

    // The clock has moved past the first start, so a start again is told from a kept one.
    while Instant::now() <= started.0 {
        std::hint::spin_loop();
    }
    p.ready_done_against(&w, &failed, Some(&now.peers)).unwrap();
    assert_eq!(p.read_failing.len(), 1);
    let again = p.read_failing.values().next().cloned().unwrap();
    assert_eq!(again.1.as_deref(), Some(now.peers.as_slice()));
    assert!(again.0 > started.0, "{again:?} {started:?}");
    assert!(verdicts_of_5(&w).is_empty(), "{:?}", verdicts_of_5(&w));

    // Another failure against the same peers counts against the budget it started.
    p.ready_done_against(&w, &failed, Some(&now.peers)).unwrap();
    assert_eq!(p.read_failing.values().next(), Some(&again));
    assert!(verdicts_of_5(&w).is_empty(), "{:?}", verdicts_of_5(&w));
}

/// Issue 573: a held head is never made `unknown`, neither by a failing reading past the
/// budget nor by a decision written for it, and once a pull request it names has landed a
/// late reading tells it neither ready nor held again, so its update on that landing is never
/// lost.
#[test]
fn a_held_head_is_never_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let repos = dir.path().join("repos");
    std::fs::create_dir_all(repos.join("p/.git")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "a".repeat(40);
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    for (kind, payload) in [
        (
            "ci_completed",
            json!({"repo": "o/r", "pr": 5, "head_oid": head, "status": "passed"}),
        ),
        (
            "queue_readiness",
            json!({"repo": "o/r", "pr": 5, "head_oid": head, "verdict": "hold",
                       "reason": "overlap", "base_tip": "b".repeat(40),
                       "holds": [{"pr": 4, "task": "u", "head": "c".repeat(40), "queued": true,
                                  "files": ["x.md"]}]}),
        ),
    ] {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t"),
            ..Default::default()
        })
        .unwrap();
    }
    let c = ready_candidates(w.conn(), &repos, Some("t")).unwrap();
    assert_eq!(c.len(), 1);
    assert!(c[0].held.is_some(), "{:?}", c[0]);
    let key = c[0].key();
    let unknown = Decision::Unknown {
        reason: "fetch failed".into(),
    };
    assert!(!decide(&w, &repos, &key, "ready", &unknown).unwrap());
    let mut p = PrWatch::from_env();
    p.budget = Duration::ZERO;
    let failed = ReadDone {
        key: key.clone(),
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        head: head.clone(),
        watch: true,
        result: Err("fetch failed".into()),
    };
    p.merges
        .insert("t".into(), merge_read(&key.f, &head, "CLEAN"));
    for _ in 0..2 {
        p.ready_done(&w, &failed).unwrap();
    }
    let verdicts: Vec<String> = {
        let mut q = w
            .conn()
            .prepare(
                "SELECT json_extract(payload_json, '$.verdict') FROM events
                     WHERE kind = 'queue_readiness' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|v| v.unwrap())
            .collect()
    };
    assert_eq!(verdicts, vec!["hold".to_string()]);

    // A reading that comes back after the pull request the hold names landed writes nothing:
    // the head is updated by the pass instead.
    w.append_event(&NewEvent {
        kind: "pr_merged",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 4, "head_oid": "c".repeat(40)})),
        ..Default::default()
    })
    .unwrap();
    let ready = Decision::Ready {
        base_tip: "b".repeat(40),
        ci_base: "c".repeat(40),
        own_checks: Vec::new(),
    };
    assert!(!decide_with(&w, &repos, &key, Some(&[]), "ready", &ready).unwrap());
    let held = ready_candidates(w.conn(), &repos, Some("t")).unwrap()[0]
        .held
        .clone()
        .unwrap();
    assert_eq!(
        landed_peer(w.conn(), "o/r", &held).unwrap().map(|l| l.0),
        Some(4)
    );
}

/// Issue 573: a pull request told ready is a peer of a later one of the same repository until
/// an update of its task is started.
#[test]
fn a_ready_peer_being_updated_holds_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let repos = dir.path().join("repos");
    std::fs::create_dir_all(repos.join("p/.git")).unwrap();
    for (task, pr, head) in [("u", 4, "c".repeat(40)), ("t", 5, "a".repeat(40))] {
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        register(&w, "pr_opened", task, "o/r", pr, &head).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": "o/r", "pr": pr, "head_oid": head, "status": "passed"})),
            run_task_id: Some(task),
            ..Default::default()
        })
        .unwrap();
    }
    w.append_event(&NewEvent {
        kind: "queue_readiness",
        actor: Some("makibad"),
        payload: Some(&json!({"repo": "o/r", "pr": 4, "head_oid": "c".repeat(40),
                                  "verdict": "ready", "base_tip": "b".repeat(40)})),
        run_task_id: Some("u"),
        ..Default::default()
    })
    .unwrap();
    let peers = |w: &StateWriter| -> Vec<i64> {
        ready_candidates(w.conn(), &repos, Some("t")).unwrap()[0]
            .peers
            .iter()
            .map(|p| p.pr)
            .collect()
    };
    assert_eq!(peers(&w), vec![4]);
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json)
                 VALUES ('makibad', 'update', '{\"task\": \"u\"}')",
            [],
        )
        .unwrap();
    assert!(peers(&w).is_empty());
}

/// Issue 573: two runs following one pull request make one peer, the run that registered it
/// last, so the reading never fetches two branches into one peer ref.
#[test]
fn a_pull_request_two_runs_follow_is_one_peer() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let repos = dir.path().join("repos");
    std::fs::create_dir_all(repos.join("p/.git")).unwrap();
    for (task, pr, head) in [
        ("u", 4, "c".repeat(40)),
        ("v", 4, "d".repeat(40)),
        ("t", 5, "a".repeat(40)),
    ] {
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
        register(&w, "pr_opened", task, "o/r", pr, &head).unwrap();
        for kind in ["ci_completed", "queue_readiness"] {
            if kind == "queue_readiness" && pr == 5 {
                continue;
            }
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&json!({"repo": "o/r", "pr": pr, "head_oid": head,
                                          "status": "passed", "verdict": "ready",
                                          "base_tip": "b".repeat(40)})),
                run_task_id: Some(task),
                ..Default::default()
            })
            .unwrap();
        }
    }
    let peers: Vec<(i64, String)> = ready_candidates(w.conn(), &repos, Some("t")).unwrap()[0]
        .peers
        .iter()
        .map(|p| (p.pr, p.task.clone()))
        .collect();
    assert_eq!(peers, vec![(4, "v".to_string())]);
}

/// Issue 475: a reading that succeeds after a failure starts the failure budget again, so two
/// failures far apart never make a healthy head `unknown`.
#[test]
fn a_reading_that_succeeds_clears_the_failure_budget() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let mut p = PrWatch::from_env();
    p.budget = Duration::from_secs(3600);
    let reading = |result| ReadDone {
        key: ReadKey {
            f: Followed {
                task: "t".into(),
                repo: "o/r".into(),
                pr: 5,
                gen_reg: 1,
                gen_close: 0,
                closed: false,
                act: false,
            },
            head: "a".repeat(40),
            base: "main".into(),
            branch: "makiba/t".into(),
            watch: true,
        },
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        head: "a".repeat(40),
        watch: true,
        result,
    };
    p.ready_done(&w, &reading(Err("fetch failed".into())))
        .unwrap();
    assert_eq!(p.read_failing.len(), 1);
    p.ready_done(&w, &reading(Ok(super::super::ready::Reading::Unchanged)))
        .unwrap();
    assert!(p.read_failing.is_empty());
}

/// A read that began before the head's passed CI result was received is not acted on; one
/// that began after it, or with no CI result received by this process, is.
#[test]
fn a_read_begun_before_the_ci_result_is_no_change() {
    let f = Followed {
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        gen_reg: 1,
        gen_close: 0,
        closed: false,
        act: false,
    };
    let early = merge_read(&f, "h", "CLEAN");
    std::thread::sleep(Duration::from_millis(5));
    let ci = Instant::now();
    std::thread::sleep(Duration::from_millis(5));
    let late = merge_read(&f, "h", "CLEAN");
    assert!(began_before_ci(&early, Some(&ci)));
    assert!(!began_before_ci(&late, Some(&ci)));
    assert!(!began_before_ci(&early, None));
}

/// The stored notice of another repository whose name differs only where this one has `_` is
/// not read back as this head's state.
#[test]
fn the_notice_read_back_is_of_this_repository_only() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "1".repeat(40);
    register(&w, "pr_opened", "t", "o/a_b", 5, &head).unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        Some("t"),
        json!({"repo": "o/a_b", "pr": 5, "head_oid": head, "status": "passed"}),
    );
    w.transaction(|w| {
        super::super::verify::notify_secretary(
            w,
            Some("t"),
            &format!(
                "CI passed for o/a_b#5 at 1111111: 0 of 1 checks failed.{}",
                merge_sentence(MergeSeen::Read("UNKNOWN", false), "o/a_b", 5)
            ),
        )?;
        super::super::verify::notify_secretary(
            w,
            None,
            &format!(
                "CI passed for o/axb#5 at 1111111: 0 of 1 checks failed.{}",
                merge_sentence(MergeSeen::Read("CLEAN", false), "o/axb", 5)
            ),
        )
    })
    .unwrap();
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    apply_merge(&w, &merge_read(&f, &head, "CLEAN"), None).unwrap();
    assert_eq!(
            count(
                &w,
                "SELECT count(*) FROM messages WHERE body LIKE 'The merge state of o/a_b#5 at 1111111,%(CLEAN)%'",
                [],
            )
            .unwrap(),
            1
        );
}

/// An open read and the merge read after it, queued for the same pass: the merge is written
/// and the open read is not told as a change of the merge state (Issue 387).
#[test]
fn an_open_read_queued_before_a_merge_is_not_told() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "1".repeat(40);
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    w.conn()
        .execute(
            "UPDATE pr_watches SET status = 'completed', conclusion = 'passed'",
            [],
        )
        .unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head_oid": head, "status": "passed"}),
    );
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    let mut watch = PrWatch::from_env();
    watch.gh = dir.path().join("no-gh").display().to_string();
    watch
        .told
        .insert(told_key("o/r", 5, &head), "unknown".to_string());
    watch.merge_tx.send(merge_read(&f, &head, "CLEAN")).unwrap();
    watch
        .state_tx
        .send(StateDone {
            f: f.clone(),
            read: json!({"state": "MERGED", "title": "T",
                             "mergedAt": "2026-11-23T00:00:00Z",
                             "mergedBy": {"login": "owner"}, "headRefOid": head,
                             "mergeCommit": {"oid": "m"}}),
            started_ms: now_ms(),
        })
        .unwrap();
    watch.pass(&w).unwrap();
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
            []
        )
        .unwrap(),
        1
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM messages WHERE body LIKE 'The merge state of %'",
            [],
        )
        .unwrap(),
        0
    );
}

/// Reads queued in one pass: only the newest of each task is acted on (Issue 387).
#[test]
fn only_the_newest_merge_read_of_a_task_is_acted_on() {
    let f = |task: &str| Followed {
        task: task.into(),
        repo: "o/r".into(),
        pr: 5,
        gen_reg: 1,
        gen_close: 0,
        closed: false,
        act: false,
    };
    let reads = vec![
        merge_read(&f("a"), "h", "CLEAN"),
        merge_read(&f("b"), "h", "DIRTY"),
        merge_read(&f("a"), "h", "BEHIND"),
    ];
    let kept: Vec<(String, String)> = newest_per_task(reads)
        .into_iter()
        .map(|r| (r.f.task, r.status))
        .collect();
    assert_eq!(
        kept,
        vec![("b".into(), "DIRTY".into()), ("a".into(), "BEHIND".into())]
    );
}

/// A pull request known by its watch alone (no registration event) still has its merge state
/// change told, after a "not known yet" notice of its green head (Issue 387).
#[test]
fn a_watch_without_a_registration_has_its_merge_state_change_told() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "1".repeat(40);
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id, status, conclusion)
                 VALUES ('o/r', 5, ?1, (SELECT id FROM runs WHERE task_id = 't'),
                         'completed', 'passed')",
            [&head],
        )
        .unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head_oid": head, "status": "passed"}),
    );
    w.transaction(|w| {
        super::super::verify::notify_secretary(
            w,
            Some("t"),
            &format!(
                "CI passed for o/r#5 at 1111111: 0 of 1 checks failed.{}",
                merge_sentence(MergeSeen::Read("UNKNOWN", false), "o/r", 5)
            ),
        )
    })
    .unwrap();
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    assert_eq!(f.gen_reg, 0, "no registration event");
    let told = apply_merge(&w, &merge_read(&f, &head, "CLEAN"), None).unwrap();
    assert_eq!(told.as_deref(), Some("ready"));
    assert_eq!(
            count(
                &w,
                "SELECT count(*) FROM messages WHERE body LIKE 'The merge state of o/r#5 at 1111111,%(CLEAN)%'",
                [],
            )
            .unwrap(),
            1
        );
}

/// A green head whose CI notice was written before Issue 387 (no merge state in it) has its
/// first computed merge state told after the upgrade, once.
#[test]
fn a_notice_from_before_the_merge_state_gets_the_first_computed_state_told() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "1".repeat(40);
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head_oid": head, "status": "passed"}),
    );
    w.transaction(|w| {
        super::super::verify::notify_secretary(
            w,
            Some("t"),
            "CI passed for o/r#5 at 1111111: 0 of 1 checks failed.",
        )
    })
    .unwrap();
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    let told = apply_merge(&w, &merge_read(&f, &head, "CLEAN"), None).unwrap();
    assert_eq!(told.as_deref(), Some("ready"));
    let told = told.unwrap();
    assert_eq!(
        apply_merge(&w, &merge_read(&f, &head, "CLEAN"), Some(&told)).unwrap(),
        Some(told)
    );
    assert_eq!(
            count(
                &w,
                "SELECT count(*) FROM messages WHERE body LIKE 'The merge state of o/r#5 at 1111111,%(CLEAN)%'",
                [],
            )
            .unwrap(),
            1
        );
}

/// A parked run outside every range is followed, and its pull request read merged writes
/// `pr_merged`, wakes it with the reason `landed` and tells its worker (Issue 283).
#[test]
fn a_landing_wakes_a_parked_run_and_tells_its_worker() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
            .execute_batch(
                "UPDATE runs SET status = 'parked';
                 INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
                 VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');
                 INSERT INTO pending (run_id, kind, question, status) VALUES (1, 'question', 'q', 'escalated');
                 INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES ('o/r', 5, 'abc', 1);",
            )
            .unwrap();
    assert_eq!(candidates(&w), [("t".to_string(), "o/r".to_string(), 5)]);
    seen_read(
        &w,
        "t",
        "o/r",
        5,
        json!({"state": "MERGED", "title": "T", "mergedAt": "2026-11-23T00:00:00Z"}),
    );
    let n = |sql: &str| -> i64 { w.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM events WHERE kind = 'pr_merged'"), 1);
    assert_eq!(n("SELECT count(*) FROM runs WHERE status = 'suspended'"), 1);
    assert_eq!(
        n("SELECT count(*) FROM events WHERE kind = 'run_unparked'
               AND json_extract(payload_json, '$.reason') = 'landed'"),
        1
    );
    assert_eq!(
        n("SELECT count(*) FROM messages WHERE recipient = 'w-t' AND body LIKE '%o/r#5 landed%'"),
        1
    );
    assert!(candidates(&w).is_empty());
}

/// The pull request of a task a design-only run waits for is read whatever its status (here
/// `failed`, which nothing else follows), so that one closed unmerged is seen; a closed one is
/// read on, and read open again it is reopened.
#[test]
fn the_pull_request_of_an_awaited_task_is_read_whatever_its_status_until_closed() {
    let (_dir, w) = org();
    let id = active_range(&w, None);
    run_of(&w, id, "r1-1");
    run_of(&w, id, "r1-2");
    event(
        &w,
        "belt_dispatched",
        "makibad",
        Some("r1-1"),
        json!({"range_id": id, "issue": 1, "task_id": "r1-1", "design_only": false}),
    );
    w.conn()
        .execute(
            "UPDATE runs SET status = 'failed' WHERE task_id = 'r1-1'",
            [],
        )
        .unwrap();
    watch(&w, "r1-1", 11, &"a".repeat(40));
    assert!(candidates(&w).is_empty(), "nothing waits for it");
    event(
        &w,
        "belt_dispatched",
        "makibad",
        Some("r1-2"),
        json!({"range_id": id, "issue": 2, "task_id": "r1-2", "design_only": true,
                   "waits_for": [1], "waits_tasks": ["r1-1"]}),
    );
    let read =
        |w: &StateWriter| -> Vec<i64> { candidates(w).into_iter().map(|(_, _, pr)| pr).collect() };
    assert_eq!(read(&w), [11]);
    let seen = |w: &StateWriter, state: &str| {
        seen_read(
            w,
            "r1-1",
            "o/p",
            11,
            json!({"state": state, "title": "T", "mergedAt": "2026-11-23T00:00:00Z",
                        "mergeCommit": {"oid": "m1"}}),
        );
    };
    let kinds = |w: &StateWriter, kind: &str| -> i64 {
        count(w, "SELECT count(*) FROM events WHERE kind = ?1", [kind]).unwrap()
    };
    seen(&w, "CLOSED");
    seen(&w, "CLOSED");
    assert_eq!(kinds(&w, "pr_closed"), 1, "closed once");
    assert!(ahead_of(w.conn(), id, 1).unwrap().is_none());
    assert_eq!(read(&w), [11], "awaited: read on while closed");
    // Back in review, so that `ahead_of` may take it once reopened.
    w.conn()
        .execute(
            "UPDATE runs SET status = 'review' WHERE task_id = 'r1-1'",
            [],
        )
        .unwrap();
    seen(&w, "OPEN");
    assert_eq!(kinds(&w, "pr_reopened"), 1);
    assert_eq!(ahead_of(w.conn(), id, 1).unwrap().as_deref(), Some("r1-1"));
    seen(&w, "MERGED");
    assert_eq!(
        kinds(&w, "pr_merged"),
        1,
        "the same pull request reopened, then merged"
    );
    assert_eq!(read(&w), Vec::<i64>::new(), "merged: not read again");
}

/// A parked run whose pull request was read closed is still read: reopened and merged on
/// GitHub with nothing recorded again, its landing is seen and wakes it.
#[test]
fn a_parked_runs_pull_request_closed_then_reopened_and_merged_is_seen() {
    let (_dir, w) = org();
    let id = active_range(&w, None);
    run_of(&w, id, "r1-1");
    watch(&w, "r1-1", 11, &"a".repeat(40));
    w.conn()
        .execute_batch(
            "UPDATE runs SET status = 'parked' WHERE task_id = 'r1-1';
                 INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage,
                                         conversation_id)
                 VALUES ((SELECT id FROM runs WHERE task_id = 'r1-1'), 's1', 'fake', 'b', '/w',
                         'verified', 'c1');",
        )
        .unwrap();
    let seen = |w: &StateWriter, state: &str| {
        seen_read(
            w,
            "r1-1",
            "o/p",
            11,
            json!({"state": state, "title": "T", "mergedAt": "2026-11-23T00:00:00Z",
                        "mergeCommit": {"oid": "m1"}}),
        );
    };
    seen(&w, "CLOSED");
    assert_eq!(
        candidates(&w).len(),
        1,
        "a parked run is read on while its pull request is closed"
    );
    seen(&w, "MERGED");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
            []
        )
        .unwrap(),
        1
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM runs WHERE task_id = 'r1-1' AND status = 'suspended'",
            []
        )
        .unwrap(),
        1,
        "woken by its landing"
    );
}

/// A completed range task whose pull request was read closed is still read: reopened and
/// merged on GitHub with nothing recorded again, its landing is recorded (`landed`, not
/// `closed`), as before closed pull requests were recorded.
#[test]
fn a_completed_tasks_pull_request_closed_then_reopened_and_merged_is_seen() {
    let (_dir, w) = org();
    let id = active_range(&w, None);
    run_of(&w, id, "r1-1");
    watch(&w, "r1-1", 11, &"a".repeat(40));
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed' WHERE task_id = 'r1-1'",
            [],
        )
        .unwrap();
    let seen = |w: &StateWriter, state: &str| {
        seen_read(
            w,
            "r1-1",
            "o/p",
            11,
            json!({"state": state, "title": "T", "mergedAt": "2026-11-23T00:00:00Z",
                        "mergeCommit": {"oid": "m1"}}),
        );
    };
    seen(&w, "CLOSED");
    assert_eq!(
        candidates(&w).len(),
        1,
        "a completed task is read on while its pull request is closed"
    );
    seen(&w, "MERGED");
    let merged = |w: &StateWriter| {
        count(
            w,
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
            [],
        )
        .unwrap()
    };
    assert_eq!(merged(&w), 1);
    assert!(candidates(&w).is_empty(), "merged: read no more");
}

/// A state read on the thread for a pull request the task has replaced since is dropped: it
/// is no longer the task's own.
#[test]
fn a_landing_read_of_a_replaced_pull_request_is_dropped() {
    let (_dir, w) = org();
    let id = active_range(&w, None);
    run_of(&w, id, "r1-1");
    watch(&w, "r1-1", 11, &"a".repeat(40));
    watch(&w, "r1-1", 12, &"b".repeat(40));
    seen_read(
        &w,
        "r1-1",
        "o/p",
        11,
        json!({"state": "MERGED", "title": "T", "mergeCommit": {"oid": "m1"}}),
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
            []
        )
        .unwrap(),
        0
    );
}

/// A, then B, then A again (A's watch row is left older than B's): A is the current pull
/// request of the state read, of `ahead_of` and of the record of a landing, and a merge of B
/// is not the landing (Issue 345).
#[test]
fn a_pull_request_registered_again_is_current_for_every_reader() {
    let (_dir, w) = org();
    waited_for(&w);
    let reg = |kind: &str, pr: i64, head: &str| {
        register(&w, kind, "dep", "o/p", pr, head).unwrap();
    };
    let (h1, h2) = ("1".repeat(40), "2".repeat(40));
    reg("pr_opened", 11, &h1);
    reg("pr_opened", 12, &h2);
    reg("fix_pushed", 11, &h1);
    assert_eq!(candidates(&w), [("dep".into(), "o/p".into(), 11)]);
    let range: i64 = w
        .conn()
        .query_row("SELECT range_id FROM runs WHERE task_id = 'dep'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        ahead_of(w.conn(), range, 1).unwrap().as_deref(),
        Some("dep")
    );
    // A read of B merged, in flight while A was registered again: not recorded.
    let read = |w: &StateWriter, pr: i64, merge: &str| {
        seen_read(
            w,
            "dep",
            "o/p",
            pr,
            json!({"state": "MERGED", "title": "T", "mergedAt": "2026-11-23T00:00:00Z",
                        "mergeCommit": {"oid": merge}}),
        );
    };
    read(&w, 12, "m12");
    let merges = |w: &StateWriter| {
        count(
            w,
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
            [],
        )
        .unwrap()
    };
    assert_eq!(merges(&w), 0, "B is not current");
    // B's merge recorded before A came back is not A's landing either.
    landing(
        &w,
        "pr_merged",
        json!({"repo": "o/p", "pr": 12, "merge_commit": "m12", "task_id": "dep"}),
    );
    assert_eq!(candidates(&w), [("dep".into(), "o/p".into(), 11)]);
    read(&w, 11, "m11");
    assert_eq!(merges(&w), 2, "A's landing");
    assert!(candidates(&w).is_empty());
}

/// A state read whose generation is not the task's current one writes nothing: a merge read
/// before the task recorded a newer head of the same pull request is dropped, and the same
/// read at the current generation is written (Issue 388).
#[test]
fn a_state_read_of_a_stale_generation_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "t", "o/r", 5, &"1".repeat(40)).unwrap();
    let old = followed(w.conn(), Some("t")).unwrap().remove(0);
    register(&w, "fix_pushed", "t", "o/r", 5, &"2".repeat(40)).unwrap();
    let now = followed(w.conn(), Some("t")).unwrap().remove(0);
    assert!(now.gen_reg > old.gen_reg);
    let read = json!({"state": "MERGED", "title": "T", "mergedAt": "2026-11-23T00:00:00Z",
                          "mergedBy": {"login": "owner"}, "headRefOid": "2".repeat(40),
                          "mergeCommit": {"oid": "m"}});
    let merges = || -> i64 {
        count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
            [],
        )
        .unwrap()
    };
    let stale = StateDone {
        f: old,
        read: read.clone(),
        started_ms: now_ms(),
    };
    assert!(!apply_state(&w, &stale).unwrap(), "stale: nothing written");
    assert_eq!(merges(), 0);
    let mut closed_since = now.clone();
    closed_since.gen_close += 1;
    assert!(
        !apply_state(
            &w,
            &StateDone {
                f: closed_since,
                read: read.clone(),
                started_ms: now_ms(),
            }
        )
        .unwrap(),
        "another close generation: nothing written"
    );
    assert!(
        apply_state(
            &w,
            &StateDone {
                f: now,
                read,
                started_ms: now_ms(),
            }
        )
        .unwrap()
    );
    assert_eq!(merges(), 1);
    let ended: i64 = count(
        &w,
        "SELECT count(*) FROM pr_watches WHERE status = 'failed'",
        [],
    )
    .unwrap();
    assert_eq!(ended, 1, "the watching row of the current head ended");
}

/// Issue 432: a landing or a close read by the watch withdraws the pending merge of that pull
/// request in the same transaction, and tells the secretary; another pull request's is kept.
#[test]
fn a_landing_or_a_close_withdraws_the_pending_merge_of_its_pull_request() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let head = "2".repeat(40);
    for t in ["t", "u"] {
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: t,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    }
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    register(&w, "pr_opened", "u", "o/r", 6, &head).unwrap();
    let entry = |task: &str, pr: i64| -> i64 {
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                     VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', 'q', ?2)",
                params![
                    task,
                    json!({"repo": "o/r", "pr": pr, "head": head, "method": "squash"}).to_string()
                ],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    };
    let (landed, closed) = (entry("t", 5), entry("u", 6));
    let status = |id: i64| -> String {
        w.conn()
            .query_row("SELECT status FROM pending WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let read = |state: &str| {
        json!({"state": state, "title": "T", "mergedAt": "2026-11-23T00:00:00Z",
                   "mergedBy": {"login": "owner"}, "headRefOid": head,
                   "mergeCommit": {"oid": "m"}})
    };
    assert!(seen_read(&w, "t", "o/r", 5, read("MERGED")));
    assert_eq!(status(landed), "withdrawn");
    assert_eq!(status(closed), "open", "another pull request's entry stays");
    assert!(seen_read(&w, "u", "o/r", 6, read("CLOSED")));
    assert_eq!(status(closed), "withdrawn");
    let told = count(
        &w,
        "SELECT count(*) FROM messages WHERE recipient = 'secretary' AND kind = 'notice'
               AND body LIKE '%withdrew pending merge entry%'",
        [],
    )
    .unwrap();
    assert_eq!(told, 2);
}

/// The scout's candidate of a failed run is the one watch row of its head, which
/// `register` keeps whatever the case of the repository: `o/p`, then `O/P` recorded last
/// (Issue 584).
#[test]
fn a_head_registered_in_another_case_is_still_scouted() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("failed"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE task_id = 't'",
            [],
        )
        .unwrap();
    let first = register(&w, "pr_opened", "t", "o/p", 5, "abc").unwrap();
    let again = register(&w, "fix_pushed", "t", "O/P", 5, "abc").unwrap();
    assert_eq!(first.watch_id, again.watch_id);
    w.conn()
        .execute(
            "UPDATE pr_watches SET status = 'completed', conclusion = 'failed',
                   finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
            [first.watch_id],
        )
        .unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        Some("t"),
        json!({"repo": "O/P", "pr": 5, "head_oid": "abc", "status": "failed"}),
    );
    let ids: Vec<i64> = scout_candidates(w.conn())
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids, vec![first.watch_id]);

    // A state from before Issue 584 with a newer row of the head under the other case, still
    // watching: the older ended row is no candidate (diff review round 1).
    w.conn()
        .execute(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id)
                 VALUES ('O/P', 5, 'abc', (SELECT id FROM runs WHERE task_id = 't'))",
            [],
        )
        .unwrap();
    assert!(scout_candidates(w.conn()).unwrap().is_empty());
}

/// An attempt makibad took up is concluded on only by its own activation (Issue 427): a
/// take-up that ended unreadable, then a `pr pushed` of the same head whose plain watch
/// concluded failed with the older baseline, leaves the attempt newer.
#[test]
fn a_scouted_attempt_is_consumed_only_by_its_own_activation() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let at = json!({"repo": "o/r", "pr": 5, "head_oid": "abc"});
    let with = |extra: Value| {
        let mut v = at.clone();
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    let failed = |runs: Value| with(json!({"status": "failed", "run_attempts": runs}));
    let seen =
        |n: i64| with(json!({"watch_id": 1, "started_at": "s", "run_id": 11, "run_attempt": n}));
    let consumed = || consumed_attempts(w.conn(), "O/r", 5, "abc").unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        None,
        failed(json!({"11": 1})),
    );
    event(&w, "ci_rerun", "makibad", None, seen(2));
    event(&w, "ci_watch_started", "makibad", None, at.clone());
    event(
        &w,
        "ci_watch_failed",
        "makibad",
        None,
        with(json!({"reason": "gh_unreadable"})),
    );
    event(&w, "ci_watch_started", "makibad", None, at.clone());
    event(
        &w,
        "ci_completed",
        "makibad",
        None,
        failed(json!({"11": 1})),
    );
    assert_eq!(consumed().get(&11), Some(&1));
    assert!(newer(&consumed(), 11, 2));

    event(&w, "ci_rerun", "makibad", None, seen(2));
    event(&w, "ci_watch_started", "makibad", None, at.clone());
    event(
        &w,
        "ci_completed",
        "makibad",
        None,
        with(json!({"status": "failed"})),
    );
    assert_eq!(consumed().get(&11), Some(&2));
    assert!(!newer(&consumed(), 11, 2));
    assert!(newer(&consumed(), 11, 3));
}

/// Two runs completed two days ago follow one pull request only through makibad's act: the
/// landing one of them records does not end the act for the other, which is still followed
/// until it records its own (Issue 434).
#[test]
fn a_landing_of_one_run_keeps_the_act_for_another_run_of_the_pull_request() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let head = "1".repeat(40);
    for t in ["a", "b"] {
        w.upsert_run(&crate::db::writer::RunUpsert {
            task_id: t,
            project_slug: "p",
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
        register(&w, "pr_opened", t, "o/r", 5, &head).unwrap();
    }
    w.conn()
        .execute(
            "UPDATE runs SET completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 days')",
            [],
        )
        .unwrap();
    let tasks = |w: &StateWriter| -> Vec<(String, bool)> {
        followed(w.conn(), None)
            .unwrap()
            .into_iter()
            .map(|f| (f.task, f.act))
            .collect()
    };
    assert!(tasks(&w).is_empty(), "no act: not followed");
    event(
        &w,
        "merge_attempted",
        "makibad",
        Some("a"),
        json!({"repo": "o/r", "pr": 5, "head": head}),
    );
    let attempt: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    event(
        &w,
        "merge_done",
        "makibad",
        Some("a"),
        json!({"attempt": attempt}),
    );
    assert_eq!(
        tasks(&w),
        vec![("a".to_string(), true), ("b".to_string(), true)]
    );
    event(
        &w,
        "pr_merged",
        "makibad",
        Some("a"),
        json!({"repo": "o/r", "pr": 5, "head_oid": head, "merged_via": "gate"}),
    );
    assert_eq!(tasks(&w), vec![("b".to_string(), true)]);
    event(
        &w,
        "pr_merged",
        "makibad",
        Some("b"),
        json!({"repo": "o/r", "pr": 5, "head_oid": head, "merged_via": "gate"}),
    );
    assert!(tasks(&w).is_empty(), "both landed");
}

/// A removal from the queue followed by another addition is no evidence that the pull request
/// left it: two reads out of the queue then end nothing (it may be landing); a removal that is
/// the newest queue item does end the act (Issue 434).
#[test]
fn a_removal_followed_by_another_addition_does_not_end_a_queue_act() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let head = "1".repeat(40);
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    event(
        &w,
        "merge_attempted",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head": head}),
    );
    let attempt: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    event(
        &w,
        "merge_enqueued",
        "makibad",
        Some("t"),
        json!({"attempt": attempt}),
    );
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    let (interval, t0, at) = (Duration::from_millis(50), Instant::now(), now_ms());
    let read = |started: Instant, timeline: Vec<(bool, i64)>| MergeRead {
        started,
        started_ms: now_ms() + 1000,
        queued: Some(false),
        timeline: Some(timeline),
        removal_reason: None,
        entry: None,
        ..merge_read(&f, &head, "CLEAN")
    };
    let again = vec![(true, at), (false, at + 1000), (true, at + 2000)];
    let mut notes = HashMap::new();
    assert_eq!(
        apply_queue(&w, &read(t0, again.clone()), &notes, interval).unwrap(),
        QueueStep::Clear(attempt)
    );
    notes.insert(attempt, ("o/r".to_string(), 5, t0));
    assert_eq!(
        apply_queue(&w, &read(t0 + interval * 2, again), &notes, interval).unwrap(),
        QueueStep::Clear(attempt),
        "queued again after its removal: not evidence"
    );
    let dequeued = || {
        count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'merge_dequeued'",
            [],
        )
        .unwrap()
    };
    assert_eq!(dequeued(), 0);
    let removed = vec![(true, at), (false, at + 1000)];
    assert_eq!(
        apply_queue(&w, &read(t0 + interval * 3, removed), &notes, interval).unwrap(),
        QueueStep::Ended(attempt),
        "removed last: evidence"
    );
    assert_eq!(dequeued(), 1);
}

/// An open read begun while makibad's attempt is open is used for nothing: no `pr_read`, no
/// merge-state notice; one begun after the outcome is recorded is (Issue 434).
#[test]
fn an_open_read_held_by_the_act_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let head = "1".repeat(40);
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    event(
        &w,
        "ci_completed",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head_oid": head, "status": "passed"}),
    );
    event(
        &w,
        "merge_attempted",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head": head}),
    );
    let attempt: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    let mut watch = PrWatch::from_env();
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    let reads = |w: &StateWriter| {
        count(w, "SELECT count(*) FROM events WHERE kind = 'pr_read'", []).unwrap()
    };
    let told = |w: &StateWriter| {
        count(
            w,
            "SELECT count(*) FROM messages WHERE body LIKE 'The merge state of o/r#5%'",
            [],
        )
        .unwrap()
    };
    let mut early = merge_read(&f, &head, "CLEAN");
    early.started_ms = 0;
    watch.merge_tx.send(early.clone()).unwrap();
    watch.pass(&w).unwrap();
    assert_eq!((reads(&w), told(&w)), (0, 0), "attempt open: held");
    event(
        &w,
        "merge_done",
        "makibad",
        Some("t"),
        json!({"attempt": attempt}),
    );
    watch.merge_tx.send(early).unwrap();
    watch.pass(&w).unwrap();
    assert_eq!((reads(&w), told(&w)), (0, 0), "begun before the outcome");
    let mut late = merge_read(&f, &head, "CLEAN");
    late.started_ms = now_ms() + 1000;
    watch.merge_tx.send(late).unwrap();
    watch.pass(&w).unwrap();
    assert_eq!(reads(&w), 1, "begun after the outcome: recorded");
    assert_eq!(told(&w), 1, "and its merge state told");
}

/// The note of a read out of the queue belongs to its attempt: after that queue act ended and
/// another attempt was enqueued, the old note does not let one read end the new act; that read
/// is noted for the new attempt, and a second one an interval later ends it (Issue 434).
#[test]
fn a_dequeue_note_of_an_earlier_attempt_does_not_count_for_a_later_one() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let head = "1".repeat(40);
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "t", "o/r", 5, &head).unwrap();
    let last_id = |w: &StateWriter| -> i64 {
        w.conn()
            .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
            .unwrap()
    };
    let enqueue = |w: &StateWriter| -> i64 {
        event(
            w,
            "merge_attempted",
            "makibad",
            Some("t"),
            json!({"repo": "o/r", "pr": 5, "head": head}),
        );
        let attempt = last_id(w);
        event(
            w,
            "merge_enqueued",
            "makibad",
            Some("t"),
            json!({"attempt": attempt}),
        );
        attempt
    };
    let old = enqueue(&w);
    event(
        &w,
        "merge_dequeued",
        "makibad",
        Some("t"),
        json!({"repo": "o/r", "pr": 5, "head": head, "attempt": old, "why": "left the queue"}),
    );
    let new = enqueue(&w);
    let f = followed(w.conn(), Some("t")).unwrap().remove(0);
    let interval = Duration::from_millis(50);
    let read = |started: Instant| MergeRead {
        started,
        started_ms: now_ms() + 1000,
        queued: Some(false),
        timeline: Some(vec![(true, now_ms()), (false, now_ms())]),
        removal_reason: None,
        entry: None,
        ..merge_read(&f, &head, "CLEAN")
    };
    let t0 = Instant::now();
    let mut notes = HashMap::new();
    notes.insert(old, ("o/r".to_string(), 5, t0));
    let later = t0 + interval * 2;
    assert_eq!(
        apply_queue(&w, &read(later), &notes, interval).unwrap(),
        QueueStep::Note(new)
    );
    let dequeued = || {
        count(
            &w,
            "SELECT count(*) FROM events WHERE kind = 'merge_dequeued'
                   AND json_extract(payload_json, '$.attempt') = ?1",
            [new],
        )
        .unwrap()
    };
    assert_eq!(dequeued(), 0, "one read ends nothing");
    notes.insert(new, ("o/r".to_string(), 5, later));
    assert_eq!(
        apply_queue(&w, &read(later + interval), &notes, interval).unwrap(),
        QueueStep::Ended(new)
    );
    assert_eq!(dequeued(), 1);
}

/// Both forms of the state read name github.com, so an inherited `GH_HOST` cannot send the
/// read of a pull request with an act awaiting its landing to another server (Issue 434).
#[test]
fn both_state_reads_name_github_com() {
    let mut f = Followed {
        task: "t".into(),
        repo: "o/r".into(),
        pr: 5,
        gen_reg: 1,
        gen_close: 0,
        closed: false,
        act: false,
    };
    let view = state_args(&f);
    assert_eq!(&view[..3], ["pr", "view", "5"]);
    assert!(view.windows(2).any(|w| w == ["--repo", "github.com/o/r"]));
    f.act = true;
    let graphql = state_args(&f);
    assert_eq!(&graphql[..2], ["api", "graphql"]);
    assert!(
        graphql
            .windows(2)
            .any(|w| w == ["--hostname", "github.com"]),
        "{graphql:?}"
    );
    for a in ["owner=o", "name=r", "number=5"] {
        assert!(graphql.iter().any(|g| g == a), "{a}: {graphql:?}");
    }
}

/// A state read is held while makibad's attempt is open, and dropped when it began at or
/// before the millisecond its outcome was recorded (the ledger keeps milliseconds only);
/// one begun a millisecond later is written (Issue 434).
#[test]
fn a_read_begun_at_the_outcomes_millisecond_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    let c = w.conn();
    assert!(!act_holds(c, "o/r", 5, 0).unwrap(), "no attempt: written");
    event(
        &w,
        "merge_attempted",
        "makibad",
        None,
        json!({"repo": "O/R", "pr": 5, "head": "h"}),
    );
    let attempt: i64 = c
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    assert!(act_holds(c, "o/r", 5, i64::MAX).unwrap(), "open: held");
    event(
        &w,
        "merge_enqueued",
        "makibad",
        None,
        json!({"attempt": attempt}),
    );
    c.execute(
        "UPDATE events SET occurred_at = '2026-11-25T01:02:03.456Z' WHERE kind = 'merge_enqueued'",
        [],
    )
    .unwrap();
    let at = parse_time("2026-11-25T01:02:03.456Z").unwrap();
    assert!(act_holds(c, "o/r", 5, at - 1).unwrap(), "before: dropped");
    assert!(
        act_holds(c, "o/r", 5, at).unwrap(),
        "same millisecond: dropped"
    );
    assert!(!act_holds(c, "o/r", 5, at + 1).unwrap(), "after: written");
    assert!(
        !act_holds(c, "o/r", 6, at - 1).unwrap(),
        "another pull request"
    );
}

/// A membership read is written only for the follow it was read for (Issue 476): one begun
/// before a new head of the pull request was recorded is stale and writes nothing; one of the
/// current follow writes one `merge_queue_entered`.
#[test]
fn a_membership_read_of_an_older_follow_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "t", "o/r", 5, &"1".repeat(40)).unwrap();
    let old = followed(w.conn(), Some("t")).unwrap().remove(0);
    let mark: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    let queued = |head: &str| {
        json!({"number": 5, "state": "OPEN", "headRefOid": head, "isInMergeQueue": true,
                   "mergeQueueEntry": {"id": "MQE_1", "state": "QUEUED", "position": 1}})
    };
    register(&w, "fix_pushed", "t", "o/r", 5, &"2".repeat(40)).unwrap();
    let entries = |w: &StateWriter| -> i64 {
        count(
            w,
            "SELECT count(*) FROM events WHERE kind = 'merge_queue_entered'",
            [],
        )
        .unwrap()
    };
    let stale = Membership {
        repo: "o/r".into(),
        mark,
        reads: vec![(old, queued(&"1".repeat(40)))],
    };
    apply_entered(&w, &stale).unwrap();
    assert_eq!(entries(&w), 0, "a read of the older follow");

    let now = followed(w.conn(), Some("t")).unwrap().remove(0);
    let mark: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    let fresh = Membership {
        repo: "o/r".into(),
        mark,
        reads: vec![(now, queued(&"2".repeat(40)))],
    };
    apply_entered(&w, &fresh).unwrap();
    assert_eq!(entries(&w), 1, "a read of the current follow");
}

// ---- an UNMERGEABLE entry (Issue 575) -------------------------------------------------------

/// A completed run closed more than a day ago whose queue act makibad took out of the queue as
/// UNMERGEABLE stays followed (its wait and its end are read from the follows) until its head is
/// told ready again.
#[test]
fn a_dequeued_act_of_an_old_completed_run_stays_followed_until_ready() {
    let (_dir, w) = org();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t1",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let head = "a".repeat(40);
    register(&w, "pr_opened", "t1", "o/p", 7, &head).unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed',
                   completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 days')
                 WHERE task_id = 't1'",
            [],
        )
        .unwrap();
    let follows = |w: &StateWriter| followed(w.conn(), None).unwrap().len();
    assert_eq!(follows(&w), 0, "an old completed run is not followed");
    let attempt = w
        .append_event(&NewEvent {
            kind: "merge_attempted",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": "o/p", "pr": 7, "head": head, "boot": "b"})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
    event(
        &w,
        "merge_enqueued",
        "makibad",
        Some("t1"),
        json!({"attempt": attempt}),
    );
    assert_eq!(follows(&w), 1, "followed while its queue act awaits");
    let dequeued = super::super::door::merge_dequeued_unmergeable(
        &w,
        "t1",
        "o/p",
        7,
        &head,
        Some(attempt),
        &[2],
        "main",
    )
    .unwrap();
    unmergeable_wait(&w, "t1", "o/p", 7, &head, dequeued, &[2], Some("main")).unwrap();
    assert_eq!(follows(&w), 1, "followed while it waits");
    assert_eq!(open_waits(w.conn(), None).unwrap().len(), 1);
    event(
        &w,
        "queue_readiness",
        "makibad",
        Some("t1"),
        json!({"repo": "o/p", "pr": 7, "head_oid": head, "verdict": "ready"}),
    );
    assert_eq!(
        follows(&w),
        1,
        "told ready: still followed, so that the merge it invites is accepted"
    );
    w.conn()
        .execute(
            "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 days')
                 WHERE kind = 'queue_readiness'",
            [],
        )
        .unwrap();
    assert_eq!(
        follows(&w),
        0,
        "a day after it was told ready: followed as before"
    );
}

/// A pull request retargeted while it waited: the base the membership read shows now, not the
/// one the dequeue read, is the base the notice and makibad's update name.
#[test]
fn a_pull_request_retargeted_while_it_waited_is_told_to_update_with_its_own_base() {
    let (_dir, w) = org();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t3",
        project_slug: "p",
        title: Some("T"),
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = 't3'), 's', 'code', 'fake', 'b',
                         '/nowhere', 'verified')",
            [],
        )
        .unwrap();
    let head = "c".repeat(40);
    register(&w, "pr_opened", "t3", "o/p", 9, &head).unwrap();
    unmergeable_wait(&w, "t3", "o/p", 9, &head, 0, &[2], Some("main")).unwrap();
    let mark: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    let read = MemberRead {
        m: Membership {
            repo: "o/p".into(),
            mark,
            reads: follows_now(&w),
        },
        seq: next_seq(),
        waited: vec![
            (
                2,
                json!({"number": 2, "state": "MERGED", "isInMergeQueue": false}),
            ),
            (
                9,
                json!({"number": 9, "state": "OPEN", "isInMergeQueue": false,
                           "baseRefName": "release"}),
            ),
        ],
    };
    apply_waits(&w, &read).unwrap();
    assert!(
        open_waits(w.conn(), None).unwrap().is_empty(),
        "the wait ended"
    );
    assert_eq!(last_readiness(&w)["pr_base"], "release");
    let told = last_notice(&w);
    assert!(
        told.contains("makibad is updating it with release"),
        "{told}"
    );
    let updates = update_commands(&w);
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0].3["base"], "release", "{updates:?}");
}

/// A stay queued outside makibad, taken out with the switch on, of a completed run more than a
/// day old, stays followed while it waits.
#[test]
fn a_dequeued_stay_of_an_old_completed_run_stays_followed() {
    let (_dir, w) = org();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t4",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let head = "d".repeat(40);
    register(&w, "pr_opened", "t4", "o/p", 10, &head).unwrap();
    event(
        &w,
        "merge_queue_entered",
        "makibad",
        Some("t4"),
        json!({"repo": "o/p", "pr": 10, "head": head, "attempt": null}),
    );
    let dequeued = super::super::door::merge_dequeued_unmergeable(
        &w,
        "t4",
        "o/p",
        10,
        &head,
        None,
        &[2],
        "main",
    )
    .unwrap();
    unmergeable_wait(&w, "t4", "o/p", 10, &head, dequeued, &[2], Some("main")).unwrap();
    w.conn()
        .execute(
            "UPDATE runs SET status = 'completed',
                   completed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 days')
                 WHERE task_id = 't4'",
            [],
        )
        .unwrap();
    assert_eq!(followed(w.conn(), None).unwrap().len(), 1);
    assert_eq!(open_waits(w.conn(), None).unwrap().len(), 1);
}

/// A run in review with a code worktree, whose pull request `pr` is recorded at `head`.
fn waiting_run(w: &StateWriter, task: &str, pr: i64, head: &str) {
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: task,
        project_slug: "p",
        title: Some("T"),
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 's', 'code', 'fake', 'b',
                         '/nowhere', 'verified')",
            [task],
        )
        .unwrap();
    register(w, "pr_opened", task, "o/p", pr, head).unwrap();
}

/// A membership read of `o/p` started now, with `answers` by number.
fn read_now(w: &StateWriter, answers: Vec<(i64, Value)>) -> MemberRead {
    let mark: i64 = w
        .conn()
        .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
        .unwrap();
    MemberRead {
        m: Membership {
            repo: "o/p".into(),
            mark,
            reads: follows_now(w),
        },
        waited: answers,
        seq: next_seq(),
    }
}

/// A membership read's `seq`, as the watch gives them: one larger per read.
fn next_seq() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// The CI flake of the declared test (a read that shows a landing entry ahead out of the queue
/// before it shows it merged): one `OPEN` out-of-the-queue answer ends nothing; the next read
/// answering it `MERGED` ends the wait with "merged".
#[test]
fn a_torn_read_then_a_merged_read_ends_the_wait_as_merged() {
    let (_dir, w) = org();
    let head = "5".repeat(40);
    waiting_run(&w, "t12", 18, &head);
    unmergeable_wait(&w, "t12", "o/p", 18, &head, 0, &[2], Some("main")).unwrap();
    let own = (
        18,
        json!({"number": 18, "state": "OPEN", "isInMergeQueue": false, "baseRefName": "main"}),
    );
    let mut seen = HashMap::new();
    let torn = read_now(
        &w,
        vec![
            (
                2,
                json!({"number": 2, "state": "OPEN", "isInMergeQueue": false}),
            ),
            own.clone(),
        ],
    );
    apply_waits_seen(&w, &torn, &mut seen).unwrap();
    assert_eq!(
        open_waits(w.conn(), None).unwrap().len(),
        1,
        "one out-of-the-queue answer ends nothing"
    );
    let merged = read_now(
        &w,
        vec![
            (
                2,
                json!({"number": 2, "state": "MERGED", "isInMergeQueue": false}),
            ),
            own,
        ],
    );
    apply_waits_seen(&w, &merged, &mut seen).unwrap();
    assert!(open_waits(w.conn(), None).unwrap().is_empty(), "ended");
    assert_eq!(
        last_readiness(&w)["left"],
        json!([{"pr": 2, "how": "merged"}])
    );
}

/// An entry ahead that really left the queue without landing ends the wait only on a second
/// read that answers it gone; the same read applied again ends nothing.
#[test]
fn one_out_of_the_queue_read_alone_ends_no_wait() {
    let (_dir, w) = org();
    let head = "4".repeat(40);
    waiting_run(&w, "t13", 19, &head);
    unmergeable_wait(&w, "t13", "o/p", 19, &head, 0, &[2], Some("main")).unwrap();
    let answers = vec![
        (
            2,
            json!({"number": 2, "state": "OPEN", "isInMergeQueue": false}),
        ),
        (
            19,
            json!({"number": 19, "state": "OPEN", "isInMergeQueue": false,
                       "baseRefName": "main"}),
        ),
    ];
    let mut seen = HashMap::new();
    let first = read_now(&w, answers.clone());
    apply_waits_seen(&w, &first, &mut seen).unwrap();
    apply_waits_seen(&w, &first, &mut seen).unwrap();
    assert_eq!(
        open_waits(w.conn(), None).unwrap().len(),
        1,
        "one read, even applied twice, ends nothing"
    );
    apply_waits_seen(&w, &read_now(&w, answers), &mut seen).unwrap();
    assert!(
        open_waits(w.conn(), None).unwrap().is_empty(),
        "a second read ends it"
    );
    assert_eq!(
        last_readiness(&w)["left"],
        json!([{"pr": 2, "how": "left the queue"}])
    );
}

/// Every current follow, as a membership read begun now carries them.
fn follows_now(w: &StateWriter) -> Vec<(Followed, Value)> {
    followed(w.conn(), None)
        .unwrap()
        .into_iter()
        .map(|f| (f, Value::Null))
        .collect()
}

/// Diff review round 3: a membership read begun before the pull request was closed and
/// reopened (another follow generation) ends no wait; a read of the current follow does.
#[test]
fn a_read_of_an_older_follow_generation_ends_no_wait() {
    let (_dir, w) = org();
    let head = "6".repeat(40);
    waiting_run(&w, "t11", 17, &head);
    unmergeable_wait(&w, "t11", "o/p", 17, &head, 0, &[2], Some("main")).unwrap();
    let answers = vec![
        (
            2,
            json!({"number": 2, "state": "MERGED", "isInMergeQueue": false}),
        ),
        (
            17,
            json!({"number": 17, "state": "OPEN", "isInMergeQueue": false,
                       "baseRefName": "main"}),
        ),
    ];
    let old = read_now(&w, answers.clone());
    event(
        &w,
        "pr_closed",
        "makibad",
        Some("t11"),
        json!({"repo": "o/p", "pr": 17}),
    );
    event(
        &w,
        "pr_reopened",
        "makibad",
        Some("t11"),
        json!({"repo": "o/p", "pr": 17}),
    );
    apply_waits(&w, &old).unwrap();
    assert_eq!(
        open_waits(w.conn(), None).unwrap().len(),
        1,
        "a read of the follow before the close and reopen"
    );
    apply_waits(&w, &read_now(&w, answers)).unwrap();
    assert!(
        open_waits(w.conn(), None).unwrap().is_empty(),
        "a read of the current follow ends it"
    );
}

/// Round 4's blocker: a wait with no entry ahead ends only from a membership read of the pull
/// request itself with its base, never on the base the dequeue read (it may have been
/// retargeted, makibad restarted, since).
#[test]
fn a_wait_with_no_entry_ahead_ends_only_from_a_read_of_its_own_base() {
    let (_dir, w) = org();
    let head = "e".repeat(40);
    waiting_run(&w, "t5", 11, &head);
    unmergeable_wait(&w, "t5", "o/p", 11, &head, 0, &[], Some("main")).unwrap();
    apply_waits(&w, &read_now(&w, Vec::new())).unwrap();
    assert_eq!(
        open_waits(w.conn(), None).unwrap().len(),
        1,
        "no answer: open"
    );
    apply_waits(
        &w,
        &read_now(
            &w,
            vec![(
                11,
                json!({"number": 11, "state": "OPEN", "isInMergeQueue": false,
                           "baseRefName": "release"}),
            )],
        ),
    )
    .unwrap();
    assert!(
        open_waits(w.conn(), None).unwrap().is_empty(),
        "ended by the read of its own base"
    );
    assert_eq!(last_readiness(&w)["pr_base"], "release", "its own base");
}

/// Round 4's major: a pull request queued again while it waits (a stay, or the read shows it
/// in the queue) keeps its wait open.
#[test]
fn a_pull_request_queued_again_while_it_waits_keeps_waiting() {
    let (_dir, w) = org();
    let head = "f".repeat(40);
    waiting_run(&w, "t6", 12, &head);
    unmergeable_wait(&w, "t6", "o/p", 12, &head, 0, &[2], Some("main")).unwrap();
    let gone = json!({"number": 2, "state": "MERGED", "isInMergeQueue": false});
    // The read shows it queued again.
    apply_waits(
        &w,
        &read_now(
            &w,
            vec![
                (2, gone.clone()),
                (
                    12,
                    json!({"number": 12, "state": "OPEN", "isInMergeQueue": true,
                               "baseRefName": "main"}),
                ),
            ],
        ),
    )
    .unwrap();
    assert_eq!(open_waits(w.conn(), None).unwrap().len(), 1);
    // A stay recorded for it, though this read shows it out of the queue.
    event(
        &w,
        "merge_queue_entered",
        "makibad",
        Some("t6"),
        json!({"repo": "o/p", "pr": 12, "head": head, "attempt": null}),
    );
    apply_waits(
        &w,
        &read_now(
            &w,
            vec![
                (2, gone),
                (
                    12,
                    json!({"number": 12, "state": "OPEN", "isInMergeQueue": false,
                               "baseRefName": "main"}),
                ),
            ],
        ),
    )
    .unwrap();
    assert_eq!(open_waits(w.conn(), None).unwrap().len(), 1);
}

/// Round 5's major: a membership read that shows the waiting pull request closed or merged
/// (before the state poller recorded it) ends nothing: an ended pull request is not told to be
/// updated.
fn an_ended_pull_request_ends_no_wait(state: &str, task: &str, pr: i64) {
    let (_dir, w) = org();
    let head = "9".repeat(40);
    waiting_run(&w, task, pr, &head);
    unmergeable_wait(&w, task, "o/p", pr, &head, 0, &[2], Some("main")).unwrap();
    apply_waits(
        &w,
        &read_now(
            &w,
            vec![
                (
                    2,
                    json!({"number": 2, "state": "MERGED", "isInMergeQueue": false}),
                ),
                (
                    pr,
                    json!({"number": pr, "state": state, "isInMergeQueue": false,
                               "baseRefName": "main"}),
                ),
            ],
        ),
    )
    .unwrap();
    assert_eq!(
        open_waits(w.conn(), None).unwrap().len(),
        1,
        "{state}: still open"
    );
}

#[test]
fn a_waiting_pull_request_read_closed_ends_no_wait() {
    an_ended_pull_request_ends_no_wait("CLOSED", "t7", 13);
}

#[test]
fn a_waiting_pull_request_read_merged_ends_no_wait() {
    an_ended_pull_request_ends_no_wait("MERGED", "t8", 14);
}

/// The newest notice's body.
fn last_notice(w: &StateWriter) -> String {
    w.conn()
        .query_row(
            "SELECT body FROM messages WHERE kind = 'notice' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

/// The payload of the newest `queue_readiness`.
fn last_readiness(w: &StateWriter) -> Value {
    let p: String = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE kind = 'queue_readiness'
                 ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&p).unwrap()
}

/// The `update` commands, oldest first: (id, actor, status, args).
fn update_commands(w: &StateWriter) -> Vec<(i64, String, String, Value)> {
    let mut st = w
        .conn()
        .prepare(
            "SELECT id, actor, status, args_json FROM commands WHERE verb = 'update'
                 ORDER BY id",
        )
        .unwrap();
    st.query_map([], |r| {
        let args: String = r.get(3)?;
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            serde_json::from_str(&args).unwrap(),
        ))
    })
    .unwrap()
    .collect::<std::result::Result<_, _>>()
    .unwrap()
}

/// Issue 1807: the end of a wait of a run with a code worktree writes the closing record, one
/// `update` command of makibad's own with the pull request's own base, named by the record,
/// and one notice saying makibad is updating it; ended once, the wait writes no second one.
#[test]
fn a_wait_ends_with_makibads_own_update_named_by_its_record() {
    let (_dir, w) = org();
    let head = "b".repeat(40);
    waiting_run(&w, "t2", 8, &head);
    unmergeable_wait(&w, "t2", "o/p", 8, &head, 0, &[2], Some("main")).unwrap();
    let waits = open_waits(w.conn(), None).unwrap();
    assert_eq!(waits.len(), 1);
    assert!(end_wait(&w, &waits[0], &[(2, "merged")], "release").unwrap());
    assert!(
        open_waits(w.conn(), None).unwrap().is_empty(),
        "the wait ended"
    );
    let closing = last_readiness(&w);
    let record = newest_readiness(w.conn(), "o/p", 8, &head)
        .unwrap()
        .unwrap();
    assert_eq!(closing["waiting"], false, "{closing}");
    assert_eq!(closing["pr_base"], "release", "{closing}");
    assert_eq!(
        closing["left"],
        json!([{"pr": 2, "how": "merged"}]),
        "{closing}"
    );
    let updates = update_commands(&w);
    assert_eq!(updates.len(), 1, "one update: {updates:?}");
    let (id, actor, status, args) = &updates[0];
    assert_eq!(actor, "makibad", "{updates:?}");
    assert_eq!(status, "accepted", "{updates:?}");
    assert_eq!(
        *args,
        json!({"task": "t2", "base": "release", "repo": "o/p", "pr": 8, "head": head,
                   "readiness": record.id}),
        "{updates:?}"
    );
    assert_eq!(closing["command"], json!(id), "{closing}");
    let told = last_notice(&w);
    assert!(
        told.contains(&format!(
            "makibad is updating it with release (update command {id})"
        )),
        "{told}"
    );
    assert!(!told.contains("call update with"), "{told}");
    assert!(told.contains("#2 merged"), "{told}");
    // Not ended twice, and no second update.
    assert!(!end_wait(&w, &waits[0], &[(2, "merged")], "release").unwrap());
    assert_eq!(update_commands(&w).len(), 1);
}

/// Issue 1807: an update of the task already running keeps the wait open and writes no second
/// update; once it is done (merging nothing), the wait ends with exactly one update of its own.
#[test]
fn a_running_update_is_not_doubled_by_the_end_of_a_wait() {
    let (_dir, w) = org();
    let head = "c".repeat(40);
    waiting_run(&w, "t11", 17, &head);
    unmergeable_wait(&w, "t11", "o/p", 17, &head, 0, &[], Some("main")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO commands (actor, verb, args_json) VALUES ('secretary', 'update', ?1)",
            [json!({"task": "t11", "base": "main"}).to_string()],
        )
        .unwrap();
    let running = w.conn().last_insert_rowid();
    let waits = open_waits(w.conn(), None).unwrap();
    assert!(!end_wait(&w, &waits[0], &[], "main").unwrap());
    assert_eq!(update_commands(&w).len(), 1, "no second update");
    assert_eq!(open_waits(w.conn(), None).unwrap().len(), 1, "still open");
    w.conn()
        .execute(
            "UPDATE commands SET status = 'done' WHERE id = ?1",
            [running],
        )
        .unwrap();
    assert!(end_wait(&w, &waits[0], &[], "main").unwrap());
    let updates = update_commands(&w);
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[1].1, "makibad", "{updates:?}");
    assert_eq!(updates[1].2, "accepted", "{updates:?}");
}

/// Issue 1807: makibad's own update named by the closing record releases the wait when it
/// merged nothing, even when its `received_at` reads earlier than the record's `occurred_at`
/// (a wall clock stepped back); it has no `command_received`.
#[test]
fn makibads_own_update_releases_the_wait_across_a_clock_step() {
    let (_dir, w) = org();
    let head = "d".repeat(40);
    waiting_run(&w, "t12", 18, &head);
    unmergeable_wait(&w, "t12", "o/p", 18, &head, 0, &[], Some("main")).unwrap();
    let waits = open_waits(w.conn(), None).unwrap();
    assert!(end_wait(&w, &waits[0], &[], "main").unwrap());
    let record = newest_readiness(w.conn(), "o/p", 18, &head)
        .unwrap()
        .unwrap();
    w.conn()
        .execute(
            "UPDATE events SET occurred_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 hour')
                 WHERE id = ?1",
            [record.id],
        )
        .unwrap();
    let released = |w: &StateWriter| wait_released(w.conn(), "t12", record.id, &head).unwrap();
    assert!(!released(&w), "its update is not done yet");
    w.conn()
        .execute(
            "UPDATE commands SET status = 'done' WHERE verb = 'update' AND actor = 'makibad'",
            [],
        )
        .unwrap();
    assert!(released(&w), "its own update merged nothing");
}

/// Issue 1807: the notice of makibad's dequeue says makibad updates the branch itself when the
/// run has a code worktree, with entries ahead or none; a run with none is told as before.
#[test]
fn the_dequeue_notice_says_who_updates_the_branch() {
    let (_dir, w) = org();
    let head = "e".repeat(40);
    waiting_run(&w, "t13", 19, &head);
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t14",
        project_slug: "p",
        title: Some("T"),
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    register(&w, "pr_opened", "t14", "o/p", 20, &head).unwrap();
    let told = |task: &str, pr: i64, ahead: &[i64]| -> String {
        super::super::door::merge_dequeued_unmergeable(
            &w, task, "o/p", pr, &head, None, ahead, "main",
        )
        .unwrap();
        last_notice(&w)
    };
    let n = told("t13", 19, &[2]);
    assert!(
            n.contains("It waits for #2 to land or leave the queue, then makibad updates the branch with main itself."),
            "{n}"
        );
    assert!(
        n.contains("Do not queue it or call update meanwhile."),
        "{n}"
    );
    assert!(!n.contains("does not update it itself"), "{n}");
    let n = told("t13", 19, &[]);
    assert!(
        n.contains(
            "once GitHub shows it out of the queue, makibad updates the branch with main itself."
        ),
        "{n}"
    );
    assert!(!n.contains("does not update it itself"), "{n}");
    let n = told("t14", 20, &[2]);
    assert!(
            n.contains("It waits for #2 to land or leave the queue, then tells you to update the branch with main; makibad does not update it itself. Do not queue it meanwhile."),
            "{n}"
        );
    let n = told("t14", 20, &[]);
    assert!(
            n.contains("once GitHub shows it out of the queue, makibad tells you to update the branch with main; makibad does not update it itself. Do not queue it meanwhile."),
            "{n}"
        );
}

/// A run without a code worktree cannot run `update`: the notice says how to have the head
/// judged again instead.
#[test]
fn a_wait_of_a_run_without_a_code_worktree_ends_with_its_own_notice() {
    let (_dir, w) = org();
    w.upsert_run(&crate::db::writer::RunUpsert {
        task_id: "t9",
        project_slug: "p",
        title: Some("T"),
        status: Some("review"),
        ..Default::default()
    })
    .unwrap();
    let head = "7".repeat(40);
    register(&w, "pr_opened", "t9", "o/p", 15, &head).unwrap();
    unmergeable_wait(&w, "t9", "o/p", 15, &head, 0, &[], Some("main")).unwrap();
    let waits = open_waits(w.conn(), None).unwrap();
    assert!(end_wait(&w, &waits[0], &[], "main").unwrap());
    let told = last_notice(&w);
    assert!(told.contains("has no code worktree"), "{told}");
    assert!(
        told.contains("record 7777777777777777777777777777777777777777 again with pr pushed"),
        "{told}"
    );
    assert!(!told.contains("call update"), "{told}");
    assert!(
        update_commands(&w).is_empty(),
        "no update without a worktree"
    );
}

/// Rule 5's case (queue-ready.md): the closing record of a wait is judged again after the
/// secretary's update of the pull request's own base merged nothing, or after the same head is
/// recorded again; not before, not after an update of another base, not after one that merged.
#[test]
fn the_end_of_a_wait_is_judged_again_only_once_released() {
    let (_dir, w) = org();
    let head = "8".repeat(40);
    waiting_run(&w, "t10", 16, &head);
    unmergeable_wait(&w, "t10", "o/p", 16, &head, 0, &[], Some("main")).unwrap();
    let waits = open_waits(w.conn(), None).unwrap();
    assert!(end_wait(&w, &waits[0], &[], "main").unwrap());
    let record = newest_readiness(w.conn(), "o/p", 16, &head)
        .unwrap()
        .unwrap();
    assert!(!record.waiting);
    let released = |w: &StateWriter| wait_released(w.conn(), "t10", record.id, &head).unwrap();
    let update = |w: &StateWriter, base: &str, status: &str| {
        w.conn()
            .execute(
                "INSERT INTO commands (actor, verb, args_json, status)
                     VALUES ('secretary', 'update', ?1, ?2)",
                params![json!({"task": "t10", "base": base}).to_string(), status],
            )
            .unwrap();
    };
    assert!(!released(&w), "no update yet");
    update(&w, "main", "failed");
    assert!(!released(&w), "a failed update");
    update(&w, "release", "done");
    assert!(!released(&w), "an update of another base");
    update(&w, "main", "done");
    assert!(released(&w), "an update of its base that merged nothing");
    event(
        &w,
        "branch_updated",
        "makibad",
        Some("t10"),
        json!({"task_id": "t10", "base": "main", "old": head, "new": "9".repeat(40)}),
    );
    assert!(!released(&w), "an update that merged something");
    register(&w, "fix_pushed", "t10", "o/p", 16, &head).unwrap();
    assert!(released(&w), "the same head recorded again");
}

/// Issue 2689: the place of a pull request under a merge hold, read from the ledger alone. What
/// makibad then tells is in `tests/queue_merge_hold_2689.rs`.
mod merge_holds {
    use super::*;

    struct Scene {
        _dir: tempfile::TempDir,
        w: StateWriter,
        repos: PathBuf,
    }

    impl Scene {
        /// Pull requests 4 (task `u`) and 5 (task `t`), CI passed, neither judged yet.
        fn new() -> Scene {
            let dir = tempfile::tempdir().unwrap();
            let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
            let repos = dir.path().join("repos");
            std::fs::create_dir_all(repos.join("p/.git")).unwrap();
            let s = Scene {
                _dir: dir,
                w,
                repos,
            };
            for (task, pr) in [("u", 4), ("t", 5)] {
                s.w.upsert_run(&crate::db::writer::RunUpsert {
                    task_id: task,
                    project_slug: "p",
                    status: Some("review"),
                    ..Default::default()
                })
                .unwrap();
                register(&s.w, "pr_opened", task, "o/r", pr, &head(pr)).unwrap();
                s.event(task, "ci_completed", json!({"status": "passed"}));
            }
            s
        }

        fn event(&self, task: &str, kind: &str, mut payload: Value) -> i64 {
            let pr = if task == "u" { 4 } else { 5 };
            payload["repo"] = json!("o/r");
            payload["pr"] = json!(pr);
            payload["head_oid"] = json!(head(pr));
            write_event(&self.w, kind, "makibad", Some(task), &payload).unwrap()
        }

        fn ready(&self, task: &str) -> i64 {
            self.event(task, "queue_readiness", json!({"verdict": "ready"}))
        }

        fn hold(&self, task: &str) {
            self.event(task, "merge_held", json!({"keep": true, "reason": "wait"}));
        }

        fn lift(&self, task: &str) {
            self.event(task, "merge_hold_lifted", json!({}));
        }

        /// A merge request of the pull request goes on: it is taken as in the merge queue.
        fn queue(&self, task: &str) {
            let at = head(if task == "u" { 4 } else { 5 });
            self.event(task, "merge_attempted", json!({"head": at}));
        }

        fn candidate(&self, task: &str) -> ReadyCand {
            ready_candidates(self.w.conn(), &self.repos, Some(task))
                .unwrap()
                .remove(0)
        }

        fn peers(&self, task: &str) -> Vec<i64> {
            self.candidate(task).peers.iter().map(|p| p.pr).collect()
        }

        /// Whether pull request 4 still counts as told ready: for its reader, and for makibad's
        /// own merge request.
        fn counts(&self) -> (bool, bool) {
            let asks = crate::daemon::auto_merge::waiting(self.w.conn(), "o/r", 4, &head(4), None);
            (self.candidate("u").ready.is_some(), asks.unwrap().is_some())
        }
    }

    fn head(pr: i64) -> String {
        pr.to_string().repeat(40)
    }

    #[test]
    fn the_order_follows_the_merge_holds() {
        let s = Scene::new();
        s.ready("u");
        s.ready("t");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![], vec![4]), "no hold");
        s.hold("u");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![5], vec![]), "4 held");
        s.hold("t");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![], vec![]), "both held");
        s.lift("u");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![], vec![4]), "5 held");
        s.lift("t");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![], vec![4]), "both over");
    }

    /// A hold recorded before Issue 1556 (no `keep`) ends with the next head recorded, with no
    /// lift event; the same head recorded again keeps its `ready` record, but not its place.
    #[test]
    fn the_end_of_an_old_hold_with_no_lift_is_its_end_too() {
        let s = Scene::new();
        s.ready("u");
        let old = json!({"head": head(4), "reason": "wait"});
        s.event("u", "merge_held", old);
        s.ready("t");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![5], vec![]), "4 held");
        register(&s.w, "fix_pushed", "u", "o/r", 4, &head(4)).unwrap();
        assert_eq!((s.peers("u"), s.peers("t")), (vec![5], vec![]), "over");
    }

    /// Only the first head recorded after an old hold ends it: the same head recorded once more
    /// is no end of a hold, and moves nothing.
    #[test]
    fn a_head_recorded_after_an_old_hold_ended_moves_nothing() {
        let old = || json!({"head": head(4), "reason": "wait"});
        let again = |s: &Scene| register(&s.w, "fix_pushed", "u", "o/r", 4, &head(4)).unwrap();
        let first = |s: &Scene, case: &str| {
            s.ready("u");
            s.ready("t");
            again(s);
            assert_eq!((s.peers("u"), s.peers("t")), (vec![], vec![4]), "{case}");
            assert!(s.candidate("u").ready.is_some(), "{case}");
        };

        let s = Scene::new();
        s.event("u", "merge_held", old());
        again(&s);
        first(&s, "ended by a head");

        let s = Scene::new();
        s.event("u", "merge_held", old());
        s.lift("u");
        first(&s, "ended by a lift");

        let s = Scene::new();
        s.event("u", "merge_held", old());
        s.hold("u");
        s.lift("u");
        first(&s, "replaced by a kept hold, then lifted");
    }

    /// A pull request the person is asked to merge by hand can land, so its hold (`merge hand`)
    /// keeps its place.
    #[test]
    fn a_hold_with_a_hand_merge_request_keeps_its_place() {
        let s = Scene::new();
        s.ready("u");
        s.ready("t");
        s.hold("u");
        let at = head(4);
        let h = crate::daemon::belt::HandMerge {
            task: "u",
            repo: "o/r",
            pr: 4,
            head: &at,
            cause: "told",
            reason: "the person merges it",
            gate_event: None,
            after_prs: &[],
            detail: None,
        };
        crate::daemon::belt::hand_merge(&s.w, &h, json!({})).unwrap();
        assert_eq!((s.peers("u"), s.peers("t")), (vec![], vec![4]));
    }

    /// A head told ready and held while another was told ready is judged again as a first
    /// judgement; its new record counts, also while it is still held, so it is judged once.
    #[test]
    fn a_ready_record_from_before_another_ones_counts_no_more() {
        let s = Scene::new();
        s.ready("u");
        s.hold("u");
        assert_eq!(s.counts(), (true, false), "held, nothing told since");
        s.ready("t");
        assert_eq!(s.counts(), (false, false), "held, another told since");
        s.lift("u");
        assert_eq!(s.counts(), (false, false), "lifted, not judged again yet");
        s.ready("u");
        assert_eq!(s.counts(), (true, true), "judged again");

        s.hold("u");
        assert_eq!(s.counts(), (true, false), "held again, judged since");
        s.lift("u");
        assert_eq!(s.counts(), (true, true), "nothing told during that hold");
    }

    /// One told ready during the hold overtakes the held one's record in the queue too, and one
    /// told ready with no hold does not.
    #[test]
    fn a_queued_one_told_ready_during_the_hold_overtakes_too() {
        let s = Scene::new();
        s.ready("u");
        s.hold("u");
        s.ready("t");
        s.queue("t");
        assert_eq!(s.peers("u"), [5]);
        assert_eq!(s.counts(), (false, false), "held");
        s.lift("u");
        assert_eq!(s.counts(), (false, false), "lifted, not judged again yet");
        s.ready("u");
        assert_eq!(s.counts(), (true, true), "judged again");

        let s = Scene::new();
        s.ready("u");
        s.ready("t");
        s.queue("t");
        assert_eq!(s.peers("u"), [5]);
        assert_eq!(s.counts(), (true, true), "no hold: 5 was read against 4");
        s.hold("t");
        assert_eq!(s.counts(), (true, true), "a hold of the queued one");
    }

    /// Two that were both held go in the order their holds ended, and the later one is judged
    /// again even when it was told ready last.
    #[test]
    fn the_later_end_of_two_holds_is_judged_again() {
        let s = Scene::new();
        s.ready("t");
        s.ready("u");
        s.hold("t");
        s.hold("u");
        s.lift("t");
        s.lift("u");
        assert_eq!((s.peers("u"), s.peers("t")), (vec![5], vec![]));
        assert_eq!(s.counts(), (false, false));
    }
}
