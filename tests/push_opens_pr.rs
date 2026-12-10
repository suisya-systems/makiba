//! Issue 1575: after the first push of a run's branch, makibad opens the pull request in a fixed
//! form and records it.
//!
//! - One POST, from the project's default branch. The title is the first commit's subject; the
//!   body says `Closes #N` for the run's Issue, or `Part of #N` when a commit says so on a line of
//!   its own and none says `Closes #N` (Issue 1857), the review at the opening and the commit
//!   messages, in the project's artifact language.
//! - Copied text holds no mention and no Issue reference.
//! - A pull request of the branch that is there already is not opened again.
//! - The POST is sent once: a failed or unknown outcome is read back, never sent again, and an
//!   attempt left open by a restart is only read.
//!
//! The pull request's world is that of tests/push_records_pr.rs: the project's clone has an origin
//! URL naming the repository, mapped to a local bare origin, and `gh` is a stand-in
//! (`MAKIBA_GH`). It answers the list read from the file `list` and `pr view` from `view`; at a
//! POST it keeps the fields, runs `on-post` (which writes the pull ref the check before CI
//! fetches) and answers with `post-answer`, or fails without one. `makibad` runs in this process;
//! a case waits on a record. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{Role, worker_agent_id};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

const JA: &str = include_str!("fixtures/i18n/push_opens_pr_ja.txt");

const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  d="$FAKE_GH_DIR/${5#*/}"
  if [ -e "$d/view" ]; then cat "$d/view"; exit 0; fi
fi
if [ "$1" = "api" ]; then
  post=
  path=
  for a in "$@"; do
    case "$a" in
      POST) post=1 ;;
      repos/*) path=${a#repos/o/} ;;
    esac
  done
  d="$FAKE_GH_DIR/${path%%/*}"
  if [ -n "$post" ]; then
    echo post >> "$d/posts"
    for a in "$@"; do
      case "$a" in
        title=*|head=*|base=*|body=*) printf '%s' "${a#*=}" > "$d/post.${a%%=*}" ;;
      esac
    done
    if [ -e "$d/on-post" ]; then sh "$d/on-post" >/dev/null 2>&1; fi
    if [ -e "$d/post-answer" ]; then cat "$d/post-answer"; exit 0; fi
    echo "the answer was lost" >&2; exit 1
  fi
  if [ -e "$d/on-list" ]; then sh "$d/on-list" >/dev/null 2>&1; fi
  if [ -e "$d/list" ]; then cat "$d/list"; exit 0; fi
fi
echo "unexpected call: $*" >&2; exit 1
"#;

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "answers"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
        root
    })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn commit_in(dir: &Path, msg: &str, file: &str, text: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A code run `<name>` of the project `<name>` (`https://github.com/o/<name>`) for Issue 7, its
/// worktree on `makiba/<name>`.
struct Org {
    name: String,
    repo: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    answers: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
    commits: u32,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    let url = format!("https://github.com/o/{name}");
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(&clone, "first", "file.txt", "first\n");
    git(&clone, &["remote", "add", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{name}");
    let worktree = root.join("workers").join(name);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), name),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let issue = format!("{name}#7");
    let run = w
        .upsert_run(&RunUpsert {
            task_id: name,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            issue_refs: Some(&[issue.as_str()]),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
            [name, &url],
        )
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{name}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let answers = root.join("answers").join(name);
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("list"), "[]").unwrap();
    Org {
        name: name.into(),
        repo: format!("o/{name}"),
        branch,
        origin,
        state,
        worktree,
        answers,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        daemon: None,
        commits: 0,
    }
}

impl Org {
    fn commit(&mut self, msg: &str) -> String {
        self.commits += 1;
        let file = format!("file{}.txt", self.commits);
        commit_in(&self.worktree, msg, &file, msg)
    }

    /// An entry of the list read: pull request `number` of this branch, from `repo`.
    fn entry(&self, number: u32, state: &str, repo: &str) -> Value {
        json!({"number": number, "state": state, "merged_at": null,
               "html_url": format!("https://github.com/{}/pull/{number}", self.repo),
               "head": {"ref": self.branch, "repo": {"full_name": repo}}})
    }

    fn listed(&self, entries: Vec<Value>) -> String {
        Value::Array(entries).to_string()
    }

    /// What the POST makes at the stand-in: pull request 1 at `head`, its pull ref at origin;
    /// then `more`.
    fn on_post_opens(&self, head: &str, more: &str) {
        let view = json!({"number": 1, "url": format!("https://github.com/{}/pull/1", self.repo),
                          "baseRefName": "main", "headRefOid": head, "headRefName": self.branch});
        std::fs::write(self.answers.join("view"), view.to_string()).unwrap();
        std::fs::write(
            self.answers.join("on-post"),
            format!(
                "git --git-dir '{}' update-ref refs/pull/1/head {head}\n{more}\n",
                self.origin.display()
            ),
        )
        .unwrap();
    }

    fn post_answers(&self) {
        let answer = json!({"number": 1, "base": {"repo": {"full_name": self.repo}}});
        std::fs::write(self.answers.join("post-answer"), answer.to_string()).unwrap();
    }

    fn write(&self) -> StateWriter {
        StateWriter::open(&self.state.join("state.db")).unwrap()
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    /// Ask for the push, as the secretary does, and wait for the command's end.
    fn push(&mut self) {
        let finished = "SELECT count(*) FROM commands WHERE verb = 'push' AND status != 'accepted'";
        let before = self.count(finished);
        let r = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.name}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        wait("the push", || self.count(finished) > before);
        assert_eq!(
            self.count("SELECT count(*) FROM commands WHERE verb = 'push' AND status = 'failed'"),
            0,
            "{:?}",
            self.notices()
        );
    }

    fn conn(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn()
            .and_then(|c| c.query_row(sql, [], |r| r.get(0)).ok())
            .unwrap_or(0)
    }

    /// The outcome of the attempt to open, once it has ended.
    fn ended(&self) -> String {
        let read = || -> Option<String> {
            self.conn()?
                .query_row(
                    "SELECT json_extract(payload_json, '$.outcome') FROM events
                     WHERE kind = 'pr_open_ended'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .ok()?
        };
        wait("the end of the attempt to open", || read().is_some());
        read().unwrap()
    }

    fn posts(&self) -> usize {
        std::fs::read_to_string(self.answers.join("posts")).map_or(0, |t| t.lines().count())
    }

    fn posted(&self, field: &str) -> String {
        std::fs::read_to_string(self.answers.join(format!("post.{field}")))
            .unwrap_or_else(|e| panic!("no {field} was posted: {e}; {:?}", self.notices()))
    }

    /// makibad's notices of the push.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' AND body LIKE '%pushed to origin at%' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The notice of a successful push that makibad does not record.
    fn plain_notice(&self, head: &str) -> String {
        format!(
            "The branch {} of {} is pushed to origin at {head}. Record it with pr (opened or \
             pushed) and this head.",
            self.branch, self.name
        )
    }

    /// The notice after an attempt that did not end recorded.
    fn assert_handed_back(&self, head: &str) {
        let notices = self.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let said = &notices[0];
        let start = format!(
            "The branch {} of {} is pushed to origin at {head}. makibad did not open or record \
             its pull request, or cannot tell that it did (",
            self.branch, self.name
        );
        assert!(said.starts_with(&start), "{said}");
        let end = format!(
            "); it will not send it again. Look with gh pr list --head {} --state all, open one \
             only if none is there, and record it with pr opened and this head.",
            self.branch
        );
        assert!(said.ends_with(&end), "{said}");
    }

    /// The heads recorded for the run, in order.
    fn recorded(&self) -> Vec<(String, String)> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT kind, payload_json FROM events
                 WHERE kind IN ('pr_opened', 'fix_pushed') ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|r| {
                let (kind, payload) = r.unwrap();
                let p: Value = serde_json::from_str(&payload).unwrap();
                (kind, p["head_oid"].as_str().unwrap().to_string())
            })
            .collect()
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < until, "{what} is not there after {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn opened_only(head: &str) -> Vec<(String, String)> {
    vec![("pr_opened".into(), head.into())]
}

#[test]
fn a_first_push_opens_the_pull_request_and_records_it() {
    let mut o = org("opens");
    o.commit(
        "Widgets name their owner (#8)\n\nThanks @octo, see #8, o/x#9, GH-10 and \
         https://github.com/o/x/issues/11.\n\nCloses #8",
    );
    let head = o.commit("A second commit\n\n```\nfenced\n```");
    // Another owner's fork with a branch of the same name does not count.
    std::fs::write(
        o.answers.join("list"),
        o.listed(vec![o.entry(3, "open", "o/fork")]),
    )
    .unwrap();
    o.on_post_opens(&head, "");
    o.post_answers();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    assert_eq!(o.posts(), 1);
    assert_eq!(o.posted("base"), "main");
    assert_eq!(o.posted("head"), o.branch);
    assert_eq!(o.posted("title"), "Widgets name their owner (no. 8)");
    let body = o.posted("body");
    assert!(
        body.starts_with(
            "Closes #7\n\nAt opening: no review\n\nCommit messages at opening:\n\n````\n"
        ),
        "{body}"
    );
    assert!(body.ends_with("\n````"), "{body}");
    assert!(
        body.contains(
            "Thanks (at)octo, see no. 8, o/xno. 9, GH 10 and https://github.com /o/x/issues/11."
        ),
        "{body}"
    );
    assert!(body.contains("\nCloses no. 8\n"), "{body}");
    assert!(body.contains("A second commit"), "{body}");
    for left in ["@", "#8", "#9", "GH-", "github.com/"] {
        assert!(!body.contains(left), "{left} is left: {body}");
    }
    assert_eq!(o.recorded(), opened_only(&head));
    assert_eq!(
        o.count("SELECT count(*) FROM pr_watches WHERE pr = 1"),
        1,
        "the pull request is not watched"
    );
    assert_eq!(o.notices(), Vec::<String>::new());
}

#[test]
fn a_commit_that_closes_the_runs_issue_and_a_review_are_said() {
    let mut o = org("closes");
    o.commit("One change\n\nCloses #7");
    let head = o.commit("More of it");
    let answer = json!({"result": {"kind": "diff", "verdict": "passed", "reader": "codex",
        "head": head, "findings": {"blocker": 0, "major": 1, "minor": 2}}});
    o.write()
        .conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, result_json)
             VALUES (?1, 'review', 'done', ?2)",
            [worker_agent_id(&o.name), answer.to_string()],
        )
        .unwrap();
    o.on_post_opens(&head, "");
    o.post_answers();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    let body = o.posted("body");
    assert!(
        body.starts_with(
            "Closes #7\n\nAt opening: review found (reader: codex; blocker 0, major 1, minor 2)\n"
        ),
        "{body}"
    );
    assert!(body.contains("\nCloses no. 7\n"), "{body}");
}

#[test]
fn the_fixed_words_follow_the_artifact_language() {
    let mut o = org("japanese");
    let head = o.commit("One change");
    o.write()
        .append_event(&NewEvent {
            kind: "config_set",
            actor: Some("person"),
            payload: Some(&json!({"project": o.name, "key": "artifact_language", "value": "ja"})),
            ..Default::default()
        })
        .unwrap();
    o.on_post_opens(&head, "");
    o.post_answers();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    let body = o.posted("body");
    assert!(
        body.starts_with(&format!("Closes #7\n\n{}\n\n```\n", JA.trim_end())),
        "{body}"
    );
}

#[test]
fn a_run_that_says_it_builds_a_part_leaves_its_issue_open() {
    let mut o = org("part");
    let head = o.commit("The first half\n\nLeft: the second half.\n\nPart of #7");
    o.on_post_opens(&head, "");
    o.post_answers();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    let body = o.posted("body");
    assert!(
        body.starts_with("Part of #7\n\nAt opening: no review\n"),
        "{body}"
    );
    assert!(body.contains("\nLeft: the second half.\n"), "{body}");
}

#[test]
fn a_closing_line_holds_beside_a_part_line() {
    let mut o = org("both-lines");
    o.commit("The test\n\nCloses #7");
    let head = o.commit("The change\n\nPart of #7");
    o.on_post_opens(&head, "");
    o.post_answers();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    let body = o.posted("body");
    assert!(body.starts_with("Closes #7\n\n"), "{body}");
}

#[test]
fn a_run_with_no_issue_names_none() {
    let mut o = org("no-issue");
    o.write()
        .conn()
        .execute("UPDATE runs SET issue_refs = NULL", [])
        .unwrap();
    let head = o.commit("One change");
    o.on_post_opens(&head, "");
    o.post_answers();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    let body = o.posted("body");
    assert!(body.starts_with("At opening: no review\n"), "{body}");
}

#[test]
fn a_pull_request_that_is_there_already_is_not_opened_again() {
    let mut o = org("already");
    let head = o.commit("One change");
    std::fs::write(
        o.answers.join("list"),
        o.listed(vec![o.entry(4, "closed", &o.repo)]),
    )
    .unwrap();
    o.start();
    o.push();
    assert_eq!(o.posts(), 0);
    assert_eq!(o.recorded(), Vec::new());
    assert_eq!(
        o.notices(),
        vec![format!(
            "{} A pull request of this branch is there already: \
             https://github.com/{}/pull/4 (closed).",
            o.plain_notice(&head),
            o.repo
        )]
    );
}

#[test]
fn exactly_one_open_pull_request_of_the_branch_is_recorded_without_a_new_attempt() {
    let mut o = org("one-open");
    let head = o.commit("One change");
    o.on_post_opens(&head, "");
    // The pull request is there already: its pull ref appears when the list is read.
    std::fs::rename(o.answers.join("on-post"), o.answers.join("on-list")).unwrap();
    std::fs::write(
        o.answers.join("list"),
        o.listed(vec![
            o.entry(1, "open", &o.repo),
            o.entry(5, "closed", &o.repo),
            o.entry(6, "open", "o/fork"),
        ]),
    )
    .unwrap();
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    assert_eq!(o.posts(), 0);
    assert_eq!(o.recorded(), opened_only(&head));
    assert_eq!(o.notices(), Vec::<String>::new());
}

#[test]
fn more_than_one_open_pull_request_of_the_branch_stays_with_the_notice() {
    let mut o = org("two-open");
    let head = o.commit("One change");
    std::fs::write(
        o.answers.join("list"),
        o.listed(vec![
            o.entry(1, "open", &o.repo),
            o.entry(2, "open", &o.repo),
        ]),
    )
    .unwrap();
    o.start();
    o.push();
    assert_eq!(
        o.notices(),
        vec![format!(
            "{} A pull request of this branch is there already: \
             https://github.com/{}/pull/1 (open).",
            o.plain_notice(&head),
            o.repo
        )]
    );
    assert_eq!(o.posts(), 0);
    assert_eq!(o.recorded(), Vec::new());
}

#[test]
fn a_failed_post_is_handed_back_and_never_sent_again() {
    let mut o = org("failed");
    let first = o.commit("One change");
    o.start();
    o.push();
    assert_eq!(o.ended(), "unknown");
    assert_eq!(o.posts(), 1);
    assert_eq!(o.recorded(), Vec::new());
    o.assert_handed_back(&first);
    let second = o.commit("Another");
    o.push();
    assert_eq!(o.posts(), 1, "the POST was sent again");
    assert_eq!(o.notices().last(), Some(&o.plain_notice(&second)));
}

#[test]
fn a_lost_answer_is_read_back_and_recorded() {
    let mut o = org("lost");
    let head = o.commit("One change");
    std::fs::write(
        o.answers.join("opened"),
        o.listed(vec![o.entry(1, "open", &o.repo)]),
    )
    .unwrap();
    let copy = format!(
        "cat '{}' > '{}'",
        o.answers.join("opened").display(),
        o.answers.join("list").display()
    );
    o.on_post_opens(&head, &copy);
    o.start();
    o.push();
    assert_eq!(o.ended(), "recorded");
    assert_eq!(o.posts(), 1);
    assert_eq!(o.recorded(), opened_only(&head));
    assert_eq!(o.notices(), Vec::<String>::new());
}

#[test]
fn an_attempt_left_open_by_a_restart_is_only_read() {
    let mut o = org("restarted");
    let head = o.commit("One change");
    o.write()
        .append_event(&NewEvent {
            kind: "pr_open_attempted",
            actor: Some("makibad"),
            payload: Some(
                &json!({"task_id": o.name, "repo": o.repo, "branch": o.branch,
                                  "base": "main", "head": head}),
            ),
            run_task_id: Some(&o.name),
            ..Default::default()
        })
        .unwrap();
    o.start();
    assert_eq!(o.ended(), "unknown");
    assert_eq!(o.posts(), 0);
    assert_eq!(o.recorded(), Vec::new());
    o.assert_handed_back(&head);
}
