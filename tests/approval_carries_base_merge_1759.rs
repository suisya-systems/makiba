//! Issue 1759: the person's approval of a landing carries to a head that only took the base in.
//!
//! Under `merge_approval_mode` `human` the person approved the landing of PR 7 at head H0 with
//! their key; GitHub refused that merge, the base moved and the branch merged it in, so the pull
//! request's head is now H1. When the branch's own change to the base is the same patch at H1 as
//! at H0 (the base moved another file, and a line of `calc.py` far from the branch's change, so
//! only git's blob ids differ), the approval carries to H1: the request at H1 makes no new merge
//! entry, and its attempt is recorded as carried, naming H0 and the entry. When the base changed a
//! line of the approved diff (here a context line of the change to `calc.py`), the request at H1
//! is asked of the person again, as before, also when the clone's git is set to show no context.
//!
//! The fixture is that of `tests/merge_approve.rs`: a local origin publishing
//! `refs/pull/<n>/head`, the project's clone, and a stand-in `gh` answering from the case's folder.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::merge::Merge;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const T1: &str = "2026-11-05T01:00:00Z";
const ACTIONS: i64 = 15368;

/// calc.py on the base: the branch changes line 3; lines 7 and 8 lie outside that hunk's context.
const BUGGY: &str = "# calc\ndef add(a, b):\n    return a - b\n\n\n# one\n# two\n# end\n";
const FIXED: &str = "# calc\ndef add(a, b):\n    return a + b\n\n\n# one\n# two\n# end\n";
const TEST: &str = "from calc import add\n\n\ndef test_add():\n    assert add(2, 2) == 4\n";
const TRAILER: &str = "\n\nAcceptance-Test: tests/test_calc.py";

/// The stand-in for `gh`, as in `tests/merge_approve.rs` (less its hold switch).
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a#*/}; fi
  case "$a" in
    repos/*) r=${a#repos/}; r=${r#*/}; name=${r%%/*} ;;
    name=*) name=${a#name=} ;;
    id=PR_*) name=${a#id=PR_} ;;
  esac
  prev="$a"
done
dir="$FAKE_GH_DIR/$name"
echo "$*" >> "$dir/calls"
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$dir/view.$3"; exit 0; fi
case "$*" in
  *check-runs*) oid=${3#*/commits/}; oid=${oid%%/*}
    if [ -e "$dir/$oid.check-runs" ]; then cat "$dir/$oid.check-runs"; fi; exit 0 ;;
  *actions/runs*) oid=${3#*head_sha=}; oid=${oid%%&*}
    if [ -e "$dir/$oid.runs" ]; then cat "$dir/$oid.runs"; fi; exit 0 ;;
  *"-X PUT"*) cat "$dir/put.out"; exit "$(cat "$dir/put.exit")" ;;
  *graphql*) cat "$dir/read.json"; exit 0 ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Case {
    _tmp: tempfile::TempDir,
    name: String,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
    base: String,
    head: String,
}

impl Case {
    /// PR 7 of task `t1` at head H0: the test commit failed CI, H0 passed it and the worker's last
    /// diff review passed at H0. This binary runs under `human`, so the person decides.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let mut c = Case {
            _tmp: tmp,
            name: name.into(),
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
            person,
            base: String::new(),
            head: String::new(),
        };
        c.base = c.commit(
            "base",
            &[
                ("calc.py", Some(BUGGY)),
                ("notes.txt", Some("one\n")),
                ("pyproject.toml", Some("[project]\nname = 'x'\n")),
                (".github/workflows/ci.yml", Some("on: push\n")),
            ],
        );
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c.commit(
            &format!("test: failing test{TRAILER}"),
            &[("tests/test_calc.py", Some(TEST))],
        );
        c.commit("fix", &[("calc.py", Some(FIXED))]);
        let head = c.git(&["rev-parse", "HEAD"]);
        let range = format!("{}..{head}", c.base);
        for sha in c.git(&["rev-list", "--reverse", &range]).lines() {
            c.ci_at(sha, sha == head);
        }
        c.head = head;
        c.reviewed(7, &c.head);
        c.publish(&c.head);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        for (path, content) in files {
            let dest = self.origin.join(path);
            match content {
                None => std::fs::remove_file(&dest).unwrap(),
                Some(text) => {
                    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                    std::fs::write(&dest, text).unwrap();
                }
            }
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// `head` is PR 7's head: `gh pr view` and the GraphQL read name it, open.
    fn publish(&self, head: &str) {
        self.git(&["update-ref", "refs/pull/7/head", head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head, "headRefName": "makiba/t1"});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        let read = json!({"data": {"repository": {"pullRequest": {
            "id": format!("PR_{}", self.name), "state": "OPEN", "headRefOid": head,
            "isMergeQueueEnabled": false, "isInMergeQueue": false, "mergeQueueEntry": null,
            "mergeCommit": null, "mergedAt": null,
        }}}});
        std::fs::write(self.gh.join("read.json"), read.to_string()).unwrap();
    }

    fn answer(&self, sha: &str, kind: &str, lines: &[Value]) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(self.gh.join(format!("{sha}.{kind}")), text).unwrap();
    }

    /// CI of `sha` on PR 7: the job `test` passed (`ok`) or failed, with its `ci_completed` row.
    fn ci_at(&self, sha: &str, ok: bool) {
        let conclusion = if ok { "success" } else { "failure" };
        self.answer(
            sha,
            "check-runs",
            &[
                json!({"app": ACTIONS, "name": "test", "conclusion": conclusion, "completed_at": T1, "suite": 1}),
            ],
        );
        self.answer(
            sha,
            "runs",
            &[json!({"wf": 1, "suite": 1, "created": T1, "bases": [C]})],
        );
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind: "ci_completed",
            actor: Some("makibad"),
            payload: Some(&json!({"repo": self.repo, "pr": 7, "head_oid": sha,
                                  "status": if ok { "passed" } else { "failed" },
                                  "fail_count": 0, "pending_count": 0, "total_checks": 1,
                                  "probe_attempts": 1})),
            ..Default::default()
        })
        .unwrap();
    }

    /// The code task `t1` has a passed diff review of `head`, and a watch ties it to PR `pr`.
    fn reviewed(&self, pr: i64, head: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = 't1'", [], |r| r.get(0))
            .unwrap();
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": 0, "major": 0, "minor": 0}});
        let t = |sql: &str, p: &[&dyn rusqlite::ToSql]| w.conn().execute(sql, p).unwrap();
        t(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
            &[&run],
        );
        t(
            "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES (?1, ?2, ?3, ?4)",
            &[&self.repo, &pr, &head, &run],
        );
        t(
            "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
            &[
                &makiba::spec::worker_agent_id("t1"),
                &json!({"result": answer}).to_string(),
            ],
        );
    }

    /// The secretary's `merge` request for PR 7 at `head`.
    fn request(&self, head: &str) -> Result<Value, DoorError> {
        self.secretary(json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}))
    }

    /// The secretary's `merge` with `args`; a request's head is told ready first (Issue 2021: the
    /// PR watch's `queue_readiness` `ready`, which a merge request at that head needs).
    fn secretary(&self, args: Value) -> Result<Value, DoorError> {
        if args["action"] == json!("request") {
            let w = StateWriter::open(&self.db).unwrap();
            w.append_event(&NewEvent {
                kind: "queue_readiness",
                actor: Some("makibad"),
                payload: Some(&json!({"repo": self.repo, "pr": args["pr"],
                                      "head_oid": args["head"], "verdict": "ready"})),
                ..Default::default()
            })
            .unwrap();
        }
        self.door
            .handle(Some(&self.secretary), "merge", args, None, true)
    }

    /// The person's `merge` with `args`.
    fn person(&self, args: Value) -> Result<Value, DoorError> {
        self.door
            .handle(Some(&self.person), "merge", args, None, false)
    }

    /// A newer diff review of `head` by t1's worker, passed with one blocker.
    fn review_with_blocker(&self, head: &str) {
        self.review_at(head, 1);
    }

    /// A newer diff review of `head` by t1's worker, passed with `blockers` blockers.
    fn review_at(&self, head: &str, blockers: i64) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 2,
                            "allowed": 3, "head": head,
                            "findings": {"blocker": blockers, "major": 0, "minor": 0}});
        self.conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json) VALUES (?1, 'review', 'done', ?2)",
                rusqlite::params![
                    makiba::spec::worker_agent_id("t1"),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// The request at `head` asks the person: a new open merge entry, and no attempt more than
    /// the `attempts` before it.
    fn asked(&self, r: Result<Value, DoorError>, attempts: usize) -> i64 {
        let v = r.unwrap_or_else(|e| panic!("merge: {e:?}"));
        assert_eq!(v["status"], json!("pending"), "{v}");
        let all = self.events("merge_attempted");
        assert_eq!(all.len(), attempts, "{all:?}");
        v["pending_id"].as_i64().unwrap()
    }

    /// The person's approval of entry `id`, with the sum of what `makiba merge approve` prints.
    fn approve(&self, id: i64) -> Result<Value, DoorError> {
        let printed = makiba::status_local::merge_entry_text(&self.db, id)
            .unwrap_or_else(|e| panic!("entry {id}: {e}"));
        self.door.handle(
            Some(&self.person),
            "merge",
            json!({"action": "approve", "id": id, "shown": sha256_hex(&printed)}),
            None,
            false,
        )
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.gh.join("calls")).unwrap_or_default()
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn events(&self, kind: &str) -> Vec<(i64, Value)> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        st.query_map([kind], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .unwrap()
        .map(|r| {
            let (id, t) = r.unwrap();
            (id, serde_json::from_str(&t).unwrap())
        })
        .collect()
    }

    /// The number of merge entries, all statuses.
    fn merge_entries(&self) -> i64 {
        self.conn()
            .query_row(
                "SELECT count(*) FROM pending WHERE kind = 'merge'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// makibad's merge pass, until every attempt has its outcome (at most 30 s).
    fn settle(&self) {
        let w = StateWriter::open(&self.db).unwrap();
        let mut m = Merge::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            m.pass(&w).unwrap();
            let done: Vec<i64> = ["merge_done", "merge_failed", "merge_unknown"]
                .iter()
                .flat_map(|k| self.events(k))
                .filter_map(|(_, v)| v["attempt"].as_i64())
                .collect();
            if self
                .events("merge_attempted")
                .iter()
                .all(|(id, _)| done.contains(id))
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no outcome within 30 s; calls:\n{}",
                self.calls()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The person approves the landing at H0, and GitHub refuses that merge.
    fn approved_and_refused(&self) -> i64 {
        std::fs::write(
            self.gh.join("put.out"),
            "HTTP/2.0 405 Method Not Allowed\nContent-Type: application/json\n\n{\"message\":\"Head branch was modified. Review and try the merge again.\"}\n",
        )
        .unwrap();
        std::fs::write(self.gh.join("put.exit"), "1").unwrap();
        let v = self
            .request(&self.head)
            .unwrap_or_else(|e| panic!("merge: {e:?}"));
        assert_eq!(v["status"], json!("pending"), "{v}");
        let entry = v["pending_id"].as_i64().unwrap();
        let v = self
            .approve(entry)
            .unwrap_or_else(|e| panic!("approve: {e:?}"));
        assert_eq!(v["status"], json!("accepted"), "{v}");
        self.settle();
        assert_eq!(self.events("merge_failed").len(), 1, "{}", self.calls());
        entry
    }

    /// The base moves by `files`, the branch merges it in, and the merge is PR 7's head H1, whose
    /// CI passed. H1.
    fn base_merged(&self, files: &[(&str, Option<&str>)]) -> String {
        self.git(&["checkout", "-q", "main"]);
        self.commit("the base moves", files);
        self.git(&["checkout", "-q", "feature"]);
        self.git(&["merge", "-q", "--no-edit", "main"]);
        let h1 = self.git(&["rev-parse", "HEAD"]);
        self.ci_at(&h1, true);
        self.publish(&h1);
        h1
    }
}

#[test]
fn a_merge_of_a_base_that_moved_only_other_files_carries_the_persons_approval() {
    let c = Case::new("carried");
    let h0 = c.head.clone();
    let entry = c.approved_and_refused();
    // The base moves another file, and the last line of calc.py, outside the approved hunk.
    let h1 = c.base_merged(&[
        ("notes.txt", Some("one\ntwo\n")),
        ("calc.py", Some(&BUGGY.replace("# end", "# end of calc"))),
    ]);
    let merged = std::fs::read_to_string(c.origin.join("calc.py")).unwrap();
    assert_eq!(merged, FIXED.replace("# end", "# end of calc"));

    let v = c.request(&h1).unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(v["status"], json!("accepted"), "{v}");
    assert_eq!(v["head"], json!(h1), "{v}");
    assert_eq!(c.merge_entries(), 1, "no new question for the person: {v}");
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    let a = &attempts[1].1;
    assert_eq!(a["head"], json!(h1), "{a}");
    assert_eq!(a["approved_by"], json!("person"), "{a}");
    assert_eq!(a["pending_id"], json!(entry), "{a}");
    assert_eq!(a["approval_carried"]["head"], json!(h0), "{a}");
    assert_eq!(a["approval_carried"]["pending_id"], json!(entry), "{a}");
    assert_eq!(
        a["approval_carried"]["attempt"],
        json!(attempts[0].0),
        "{a}"
    );

    // GitHub refuses that merge too. The carry is spent like an approval: a new request at H1
    // asks the person.
    c.settle();
    let open = c.asked(c.request(&h1), 2);
    assert_ne!(open, entry);
    // The base moves again: the approval carries on from H1, the newest approved head, and the
    // entry left open at H1 is withdrawn.
    let h2 = c.base_merged(&[("notes.txt", Some("one\ntwo\nthree\n"))]);
    let v = c.request(&h2).unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(v["status"], json!("accepted"), "{v}");
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 3, "{attempts:?}");
    let a = &attempts[2].1;
    assert_eq!(a["head"], json!(h2), "{a}");
    assert_eq!(a["pending_id"], json!(entry), "{a}");
    assert_eq!(a["approval_carried"]["head"], json!(h1), "{a}");
    assert_eq!(a["approval_carried"]["attempt"], json!(attempts[1].0));
    let status: String = c
        .conn()
        .query_row("SELECT status FROM pending WHERE id = ?1", [open], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "withdrawn");
}

#[test]
fn another_method_a_new_warning_or_a_hold_for_the_person_is_asked_again() {
    // Another method than the approved one.
    let c = Case::new("other-method");
    c.approved_and_refused();
    let h1 = c.base_merged(&[("notes.txt", Some("one\ntwo\n"))]);
    c.asked(
        c.secretary(
            json!({"action": "request", "repo": c.repo, "pr": 7, "head": h1,
                           "method": "merge"}),
        ),
        1,
    );

    // A warning the person was not shown: a diff review of H1 with a blocker.
    let c = Case::new("new-warning");
    c.approved_and_refused();
    let h1 = c.base_merged(&[("notes.txt", Some("one\ntwo\n"))]);
    c.review_with_blocker(&h1);
    c.asked(c.request(&h1), 1);

    // A hold for the person's answer stands on the task.
    let c = Case::new("person-hold");
    c.approved_and_refused();
    let h1 = c.base_merged(&[("notes.txt", Some("one\ntwo\n"))]);
    c.secretary(json!({"action": "hold", "task": "t1", "for_person": true,
                       "reason": "Land it after the release?",
                       "background": "A release is due.", "if_yes": "It lands.",
                       "if_no": "It stays held.", "recommend": "Yes.", "why": "It is ready."}))
        .unwrap_or_else(|e| panic!("hold: {e:?}"));
    // Issue 1976: a hold refuses every merge request; the approval does not carry past it.
    let e = c
        .request(&h1)
        .expect_err("a request under a hold for the person is refused");
    assert!(e.message.contains("is held (hold"), "{e:?}");
    assert_eq!(c.events("merge_attempted").len(), 1);
}

#[test]
fn a_refusal_after_the_approval_ends_its_carry() {
    let c = Case::new("refused-later");
    c.approved_and_refused();
    // At a head that only took the base in, a request by another method is asked, and the person
    // refuses it.
    let h1 = c.base_merged(&[("notes.txt", Some("one\ntwo\n"))]);
    let e2 = c.asked(
        c.secretary(
            json!({"action": "request", "repo": c.repo, "pr": 7, "head": h1,
                           "method": "merge"}),
        ),
        1,
    );
    c.person(json!({"action": "refuse", "id": e2}))
        .unwrap_or_else(|e| panic!("refuse: {e:?}"));
    // The base moves only another file again: the earlier approval, by the method asked now,
    // does not carry over the person's later no.
    let h2 = c.base_merged(&[("notes.txt", Some("one\ntwo\nthree\n"))]);
    c.asked(c.request(&h2), 1);
}

#[test]
fn a_merge_of_a_base_that_changed_the_approved_diff_is_asked_again() {
    let c = Case::new("asked-again");
    let entry = c.approved_and_refused();
    // The base changes the first line of calc.py, a line of the approved diff's context.
    let first = "# calc: the sum of two numbers";
    let h1 = c.base_merged(&[("calc.py", Some(&BUGGY.replace("# calc", first)))]);
    let merged = std::fs::read_to_string(c.origin.join("calc.py")).unwrap();
    assert_eq!(merged, FIXED.replace("# calc", first));
    // A git set to show no context would show the two patches alike: the gate names its own.
    git_in(
        &init().join("repos").join(&c.name),
        &["config", "diff.context", "0"],
    );

    let v = c.request(&h1).unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(v["status"], json!("pending"), "{v}");
    let again = v["pending_id"].as_i64().unwrap();
    assert_ne!(again, entry, "{v}");
    assert_eq!(c.merge_entries(), 2, "{v}");
    let attempts = c.events("merge_attempted");
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert!(
        attempts[0].1.get("approval_carried").is_none(),
        "{attempts:?}"
    );
}

#[test]
fn the_same_patch_reached_otherwise_than_by_merges_of_the_base_is_asked_again() {
    // A rebase onto the moved base: the same patch, but H0 is not an ancestor of the new head.
    let c = Case::new("rebased");
    c.approved_and_refused();
    c.git(&["checkout", "-q", "main"]);
    c.commit("the base moves", &[("notes.txt", Some("one\ntwo\n"))]);
    c.git(&["checkout", "-q", "feature"]);
    c.git(&["rebase", "-q", "main"]);
    let h1 = c.git(&["rev-parse", "HEAD"]);
    // CI failed at the rebased test commit and passed at the rebased head.
    for sha in c.git(&["rev-list", "--reverse", "main..HEAD"]).lines() {
        c.ci_at(sha, sha == h1);
    }
    c.publish(&h1);
    c.review_at(&h1, 0);
    c.asked(c.request(&h1), 1);

    // Commits of the branch's own after H0 that cancel out: the same patch, not a merge of the
    // base.
    let c = Case::new("cancelled");
    c.approved_and_refused();
    c.commit(
        "an edit",
        &[("calc.py", Some(&FIXED.replace("# two", "# 2")))],
    );
    let h1 = c.commit("its revert", &[("calc.py", Some(FIXED))]);
    c.ci_at(&h1, true);
    c.publish(&h1);
    c.review_at(&h1, 0);
    c.asked(c.request(&h1), 1);
}
