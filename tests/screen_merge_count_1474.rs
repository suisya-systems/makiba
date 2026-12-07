//! Issue 1474: the merges that wait for the person are in the screen model's "needs your answer"
//! number (`top.needs_you`, its words, its tile and `top.needs_you_in`), in both languages: those
//! to approve (an open entry of kind `merge`) and those to merge by hand (Issue 1447). A pull
//! request is counted once, and no more once it lands or its entry is refused or withdrawn.
//!
//! A merge to approve is written into a fresh `state.db` in the shape the door writes it; every
//! other step is the door's own verb in this process, and a landing is the PR watch's own pass
//! over a stand-in for `gh`. No `makibad` runs.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// 2030-01-01T00:00:00Z in milliseconds: after every time of a case.
const NOW_MS: i64 = 1_893_456_000_000;
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// (language, the words of the top number), the Japanese as escapes: tools/check_language.py
/// allows no Japanese under tests/.
const LANGS: [(&str, &str); 2] = [
    ("en", "Needs you {n}"),
    ("ja", "\u{5224}\u{65ad}\u{5f85}\u{3061} {n}"),
];

/// The stand-in for the GitHub CLI: `pr view <n> --repo ...o/<name>` prints `<name>/view.<n>`.
const STAND_IN: &str = r#"#!/bin/sh
name=""; prev=""
for a in "$@"; do
  if [ "$prev" = "--repo" ]; then name=${a##*/}; fi
  prev="$a"
done
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then cat "$FAKE_GH_DIR/$name/view.$3"; exit 0; fi
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<TempDir> = OnceLock::new();

/// The stand-in's folder; the environment is set once.
fn home() -> PathBuf {
    HOME.get_or_init(|| {
        let home = tempfile::tempdir().unwrap();
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "50");
        }
        home
    })
    .path()
    .to_path_buf()
}

/// Two projects, `<name>` of o/<name> with task t1 on its pull request 7, and `<name>-b` of
/// o/<name>-b with task t2 on its pull request 8.
struct Case {
    _tmp: TempDir,
    gh: PathBuf,
    name: String,
    db: PathBuf,
    door: Door,
    secretary: String,
    person: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let gh = home();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        for (slug, task, pr) in [(name.to_string(), "t1", 7), (format!("{name}-b"), "t2", 8)] {
            w.ensure_project(&slug, None, Some(&format!("https://github.com/o/{slug}")))
                .unwrap();
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: &slug,
                title: Some("T"),
                status: Some("review"),
                ..Default::default()
            })
            .unwrap();
            prwatch::register(&w, "pr_opened", task, &format!("o/{slug}"), pr, HEAD).unwrap();
            std::fs::create_dir_all(gh.join(&slug)).unwrap();
        }
        let c = Case {
            _tmp: tmp,
            gh,
            name: name.into(),
            db,
            door: Door::new(w, Arc::new(Stub::new()), "claude_code".into()),
            secretary,
            person,
        };
        c.view(7, "OPEN");
        c.view(8, "OPEN");
        c
    }

    /// The project of pull request `pr`.
    fn slug(&self, pr: i64) -> String {
        if pr == 7 {
            self.name.clone()
        } else {
            format!("{}-b", self.name)
        }
    }

    /// What GitHub answers for pull request `pr`, in `state`.
    fn view(&self, pr: i64, state: &str) {
        let merged = state == "MERGED";
        let or_null = |v: Value| if merged { v } else { Value::Null };
        let view = json!({
            "number": pr, "url": format!("https://github.com/o/{}/pull/{pr}", self.slug(pr)),
            "baseRefName": "main", "headRefOid": HEAD, "headRefName": format!("makiba/t{}", pr - 6),
            "state": state, "title": "Add a thing",
            "mergedAt": or_null(json!("2026-11-05T01:00:00Z")),
            "mergedBy": or_null(json!({"login": "owner"})),
            "mergeCommit": or_null(json!({"oid": HEAD})),
        });
        let dir = self.gh.join(self.slug(pr));
        let tmp = dir.join(format!("view.{pr}.tmp"));
        std::fs::write(&tmp, view.to_string()).unwrap();
        std::fs::rename(&tmp, dir.join(format!("view.{pr}"))).unwrap();
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        self.door
            .handle(Some(key), verb, args, None, false)
            .unwrap_or_else(|e| panic!("{verb}: {e:?}"))
    }

    /// A merge of pull request `pr` the person is asked to approve; `repo` as the request wrote it.
    fn to_approve(&self, pr: i64, repo: &str) -> i64 {
        self.to_approve_of(&format!("t{}", pr - 6), pr, repo)
    }

    fn to_approve_of(&self, task: &str, pr: i64, repo: &str) -> i64 {
        let context = json!({
            "repo": repo, "pr": pr, "head": HEAD, "method": "squash", "mode": "human",
            "gate_event": null, "reason": "passed", "warnings": [],
            "requested_by": "secretary", "text_sum": "0".repeat(64), "text": "Merge?\n",
        });
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO pending (run_id, kind, question, context_json)
                 VALUES ((SELECT id FROM runs WHERE task_id = ?1), 'merge', 'Merge?', ?2)",
                rusqlite::params![task, context.to_string()],
            )
            .unwrap();
        w.conn().last_insert_rowid()
    }

    fn approve_7(&self) -> i64 {
        self.to_approve(7, &format!("o/{}", self.name))
    }

    /// The secretary asks the person to merge pull request `pr` by hand.
    fn by_hand(&self, pr: i64) -> i64 {
        let repo = format!("o/{}", self.slug(pr));
        let args = json!({"action": "hand", "repo": repo, "pr": pr, "reason": "It says so."});
        self.call(&self.secretary, "merge", args)["pending_id"]
            .as_i64()
            .unwrap()
    }

    /// A question of task t1, left with the secretary.
    fn question(&self) -> Value {
        self.call(
            &self.secretary,
            "pending",
            json!({"action": "add", "task": "t1", "question": "Which one?", "background": "b",
                   "if_yes": "y", "if_no": "n", "recommend": "Yes.", "why": "w"}),
        )["id"]
            .clone()
    }

    /// Pull request `pr` lands, read by the PR watch (a time cap only as a hang watchdog).
    fn lands(&self, pr: i64) {
        self.view(pr, "MERGED");
        let w = StateWriter::open(&self.db).unwrap();
        let mut watch = PrWatch::from_env();
        let until = Instant::now() + Duration::from_secs(60);
        let merged = || -> bool {
            w.conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'pr_merged'
                       AND json_extract(payload_json, '$.pr') = ?1)",
                    [pr],
                    |r| r.get(0),
                )
                .unwrap()
        };
        while !merged() {
            assert!(Instant::now() < until, "no landing of {pr} was recorded");
            watch.pass(&w).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The top number, in both languages: `count`, in the projects of the pull requests `prs`.
    fn top(&self, count: usize, prs: &[i64]) {
        let status = makiba::status_local::read(&self.db).unwrap();
        let places: Vec<String> = prs.iter().map(|pr| self.slug(*pr)).collect();
        for (lang, words) in LANGS {
            let w = Words::new(lang);
            let top = screen::model(&status, NOW_MS, &w)["top"].clone();
            assert_eq!(top["needs_you"], json!(count), "{lang}: {top}");
            assert_eq!(top["needs_you_in"], json!(places), "{lang}: {top}");
            assert_eq!(
                top["words"]["needs_you"],
                json!(words.replace("{n}", &count.to_string())),
                "{lang}: {top}"
            );
            let t = &top["tiles"][0];
            assert_eq!(
                json!([t["key"], t["count"], t["words"]]),
                json!(["needs_you", count, w.get("answer.title")]),
                "{lang}: {top}"
            );
        }
    }
}

/// The case seen: one merge waits for approval and nothing else waits.
#[test]
fn a_merge_to_approve_is_counted_until_it_is_refused() {
    let c = Case::new("count-refused");
    c.top(0, &[]);
    let id = c.approve_7();
    c.top(1, &[7]);
    c.call(&c.person, "merge", json!({"action": "refuse", "id": id}));
    c.top(0, &[]);
}

#[test]
fn a_merge_to_approve_is_counted_until_it_is_withdrawn() {
    let c = Case::new("count-withdrawn");
    let id = c.approve_7();
    c.top(1, &[7]);
    c.call(
        &c.secretary,
        "merge",
        json!({"action": "withdraw", "id": id}),
    );
    c.top(0, &[]);
}

#[test]
fn a_merge_to_approve_is_counted_until_it_lands() {
    let c = Case::new("count-landed");
    c.approve_7();
    c.top(1, &[7]);
    c.lands(7);
    c.top(0, &[]);
}

#[test]
fn a_merge_by_hand_is_counted_until_it_lands_or_is_withdrawn() {
    let c = Case::new("count-hand");
    c.by_hand(7);
    let id = c.by_hand(8);
    c.top(2, &[7, 8]);
    c.lands(7);
    c.top(1, &[8]);
    c.call(
        &c.secretary,
        "merge",
        json!({"action": "withdraw", "id": id}),
    );
    c.top(0, &[]);
}

/// A pull request the person is asked to approve and then to merge by hand waits for one merge,
/// whatever the case of its repository's name in each entry.
#[test]
fn a_pull_request_asked_for_both_ways_is_counted_once() {
    let c = Case::new("count-both");
    c.to_approve(7, "O/COUNT-BOTH");
    let hand = c.by_hand(7);
    c.top(1, &[7]);
    c.to_approve(8, "o/count-both-b");
    c.top(2, &[7, 8]);
    // Either of the two entries alone still counts.
    c.call(
        &c.secretary,
        "merge",
        json!({"action": "withdraw", "id": hand}),
    );
    c.top(2, &[7, 8]);
    c.lands(7);
    c.top(1, &[8]);
}

/// Two tasks of different projects can follow one pull request: it is counted once, in both.
#[test]
fn a_pull_request_of_two_projects_is_counted_once_in_both() {
    let c = Case::new("count-two");
    c.by_hand(7);
    c.to_approve_of("t2", 7, "o/count-two");
    c.top(1, &[7, 8]);
}

/// Merges count beside the questions put to the person, not those left with the secretary.
#[test]
fn merges_count_beside_the_escalated_questions() {
    let c = Case::new("count-beside");
    c.to_approve(8, "o/count-beside-b");
    let id = c.question();
    c.top(1, &[8]);
    c.call(
        &c.secretary,
        "pending",
        json!({"action": "escalate", "id": id}),
    );
    c.top(2, &[7, 8]);
}
