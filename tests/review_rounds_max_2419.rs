//! Declared test of Issue 2419: the most review rounds of a task without the person's yes are the
//! person's settings `review_diff_rounds_max` and `review_design_rounds_max`, per project with an
//! organization default (5 and 3 when not set). Only the person's `config` sets them; every place
//! that reads a task's cap reads them; an allowance not backed by the person's yes is held to the
//! maximum; the screen gives an organization row and a row per project of each.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the readers are stand-in scripts this test writes (the same shape
//! as tests/design_rounds_1651.rs). Each test has its own run, worktree and state folder; nothing
//! waits on a clock.

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key, sha256_hex};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const DIFF_KEY: &str = "review_diff_rounds_max";
const DESIGN_KEY: &str = "review_design_rounds_max";

/// The person key's content, which no answer may carry back.
const PERSON_KEY: &str = "2419241924192419241924192419241924192419241924192419241924192419";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        std::fs::create_dir_all(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/trust-paths"), "src/guard.rs\n").unwrap();
        git(&repo, &["add", "file.txt", ".github/trust-paths"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// What the "other" stand-in does when asked to review: it reads the diff and the design note and
/// answers with the findings kept beside it (`Org::findings`), none by default.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
found=$(cat "$0.findings" 2>/dev/null || echo 'blocker=0 major=0 minor=0')
printf '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: %s"}}\n' "$found""#;

/// What the "same" stand-in does: one successful read, then its result.
const SAME_OK: &str = r#"cat > "$0.stdin"
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// The body every design note here starts with: long enough to be a design.
const BODY: &str = "# Design\nAdd one plain source file that answers the question of the task. The \
reasons, the tests that check it and what is left out are all in this note, so that the reader \
needs nothing but the committed head and the note itself to judge the design.\n\n";

/// The plain design, with no fix stated: its files touch no trust boundary.
fn plain() -> String {
    format!("{BODY}Files:\n- src/plain.rs\n")
}

/// The same design with the fix of the one Major stated.
fn fixed() -> String {
    format!(
        "{BODY}Fixes:\n- the Major on the missing case: the test adds that case\n\nFiles:\n- src/plain.rs\n"
    )
}

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: it appends its arguments (one per line, then a line `--`) to
/// `<path>.args`, answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" -- >> \"$0.args\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    secretary: String,
    person: String,
    operator: String,
}

/// An `in_use` code run of `task` of project `p` with its own repository on `makiba/<task>`, the
/// worker's, the secretary's, the person's and an operator's keys, and the stand-in readers.
fn org(task: &str) -> Org {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, OTHER_OK);
    stand_in(&same, 0, SAME_OK);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
        secretary,
        person,
        operator,
    }
}

fn denied(r: &Response, kind: ErrorKind) -> (String, String) {
    match r {
        Err(e) if e.kind == kind => (e.message.clone(), e.hint.clone()),
        other => panic!("expected {kind:?}, got {other:?}"),
    }
}

/// Refused as a round past what the task may have: REVIEW_ROUND_DENIED.
fn round_denied(r: &Response) {
    let (m, _) = denied(r, ErrorKind::Conflict);
    assert!(m.contains("REVIEW_ROUND_DENIED"), "{m}");
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    /// `config` with `key`, as the person's command calls it (not as a tool).
    fn config(
        &self,
        key: &str,
        action: &str,
        setting: &str,
        value: Option<&str>,
        project: Option<&str>,
    ) -> Response {
        let args = json!({"action": action, "key": setting, "value": value, "project": project});
        self.door.handle(Some(key), "config", args, None, false)
    }

    /// The person sets `setting` to `value`, the organization's or `project`'s.
    fn set_max(&self, setting: &str, value: &str, project: Option<&str>) {
        self.config(&self.person, "set", setting, Some(value), project)
            .unwrap_or_else(|e| panic!("config set {setting} {value} {project:?}: {e:?}"));
    }

    fn design(&self, note: &str) -> Response {
        self.call(
            &self.worker,
            "review",
            json!({"kind": "design", "note": note}),
        )
    }

    fn diff(&self) -> Response {
        self.call(&self.worker, "review", json!({"kind": "diff"}))
    }

    /// A commit in the worktree; returns its id.
    fn commit(&self, name: &str) -> String {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// The findings the reader answers with from now on.
    fn findings(&self, blocker: u32, major: u32) {
        std::fs::write(
            self.other.with_extension("findings"),
            format!("blocker={blocker} major={major} minor=0"),
        )
        .unwrap();
    }

    /// The payloads of this task's events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = ?1
                 AND json_extract(payload_json, '$.task') = ?2 ORDER BY id",
            )
            .unwrap();
        q.query_map([kind, &self.task], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect()
    }

    fn started(&self, mode: &str) -> usize {
        self.events("codex_round_started")
            .iter()
            .filter(|p| p["mode"] == json!(mode))
            .count()
    }

    /// `key` sets the task's diff allowance.
    fn allow(&self, key: &str, allowed: Value) -> Response {
        self.call(
            key,
            "review",
            json!({"task": self.task, "kind": "diff", "allowed": allowed,
                   "reason": "the findings are not closed"}),
        )
    }

    /// `pending add` by the secretary of an entry asking for `rounds` diff rounds in all.
    fn ask_rounds(&self, rounds: i64) -> Response {
        self.call(
            &self.secretary,
            "pending",
            json!({"action": "add", "task": self.task,
                   "question": format!("Allow {rounds} diff review rounds in all?"),
                   "review_rounds": rounds}),
        )
    }

    /// Diff rounds `from..=to` run, each on a head of its own; with a Major each, so that none
    /// is the clear round a words-only short round follows.
    fn diff_rounds(&self, from: i64, to: i64) {
        self.findings(0, 1);
        for round in from..=to {
            self.commit(&format!("r{round}.txt"));
            let v = self
                .diff()
                .unwrap_or_else(|e| panic!("round {round}: {e:?}"));
            assert_eq!(v["round"], round, "{v}");
        }
    }
}

#[test]
fn config_sets_the_organizations_maximum_without_a_project_and_a_projects_with_one() {
    let o = org("m1");
    for key in [DIFF_KEY, DESIGN_KEY] {
        o.set_max(key, "4", None);
        o.set_max(key, "6", Some("p"));
        let org_v = o.config(&o.person, "get", key, None, None).unwrap();
        assert_eq!(org_v["value"], "4", "{org_v}");
        let p = o.config(&o.person, "get", key, None, Some("p")).unwrap();
        assert_eq!(p["value"], "6", "{p}");
        assert_eq!(p["effective"], 6, "{p}");
        for bad in ["0", "x", "-1", "1.5", ""] {
            let r = o.config(&o.person, "set", key, Some(bad), None);
            assert!(r.is_err(), "{key} {bad:?}: {r:?}");
        }
        // Only the person's own config sets it.
        let r = o.config(&o.operator, "set", key, Some("9"), None);
        assert!(r.is_err(), "{key} by another: {r:?}");
        let again = o.config(&o.person, "get", key, None, None).unwrap();
        assert_eq!(again["value"], "4", "{again}");
    }
    let c = o.conn();
    let stored: Vec<(String, String, String)> = c
        .prepare(
            "SELECT json_extract(payload_json, '$.project'), json_extract(payload_json, '$.key'),
                    json_extract(payload_json, '$.value')
             FROM events WHERE kind = 'config_set' ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        stored,
        [
            ("".into(), DIFF_KEY.into(), "4".into()),
            ("p".into(), DIFF_KEY.into(), "6".into()),
            ("".into(), DESIGN_KEY.into(), "4".into()),
            ("p".into(), DESIGN_KEY.into(), "6".into()),
        ]
    );
    // Unset, the effective maximums are 5 and 3.
    let fresh = org("m1b");
    let d = fresh
        .config(&fresh.person, "get", DIFF_KEY, None, Some("p"))
        .unwrap();
    assert_eq!(
        (&d["value"], &d["effective"]),
        (&Value::Null, &json!(5)),
        "{d}"
    );
    let d = fresh
        .config(&fresh.person, "get", DESIGN_KEY, None, None)
        .unwrap();
    assert_eq!(
        (&d["value"], &d["effective"]),
        (&Value::Null, &json!(3)),
        "{d}"
    );
}

#[test]
fn a_projects_diff_maximum_holds_over_the_organizations() {
    let o = org("m2");
    o.set_max(DIFF_KEY, "4", None);
    o.set_max(DIFF_KEY, "2", Some("p"));
    o.diff_rounds(1, 2);
    // The default allowance of 3 is held to the maximum of 2, and an unread head gets no round.
    o.commit("r3.txt");
    round_denied(&o.diff());
    assert_eq!(o.started("diff"), 2);
}

#[test]
fn the_organizations_diff_maximum_holds_where_the_project_sets_none() {
    let o = org("m3");
    o.set_max(DIFF_KEY, "4", None);
    o.diff_rounds(1, 4);
    let ext = o.events("review_round_extended");
    assert_eq!(ext.len(), 1, "{ext:?}");
    assert_eq!(ext[0]["round"], 4, "{ext:?}");
    assert_eq!(ext[0]["cap"], 4, "{ext:?}");
    o.commit("r5.txt");
    let r = o.diff();
    round_denied(&r);
    let (_, h) = denied(&r, ErrorKind::Conflict);
    assert!(h.contains("person's yes"), "{h}");
    assert_eq!(o.started("diff"), 4);
}

#[test]
fn the_design_maximum_is_the_tasks_design_rounds() {
    let o = org("m4");
    o.set_max(DESIGN_KEY, "4", Some("p"));
    o.findings(1, 0);
    for round in 1..=4 {
        let v = o.design(&plain()).unwrap();
        assert_eq!(v["round"], round, "{v}");
        assert_eq!(v["allowed"], 4, "{v}");
    }
    let r = o.design(&plain());
    round_denied(&r);
    let (_, h) = denied(&r, ErrorKind::Conflict);
    assert!(h.contains("person's yes"), "{h}");

    let o = org("m4b");
    o.set_max(DESIGN_KEY, "2", None);
    o.findings(1, 0);
    for round in 1..=2 {
        let v = o.design(&plain()).unwrap();
        assert_eq!(v["round"], round, "{v}");
        assert_eq!(v["allowed"], 2, "{v}");
    }
    round_denied(&o.design(&plain()));
    assert_eq!(o.started("design"), 2);
}

#[test]
fn the_secretarys_allowance_is_bounded_by_the_tasks_maximum() {
    // Above the default of 5 a pending yes is needed; under a maximum of 7, six is the
    // secretary's to set.
    let o = org("m5");
    let r = o.allow(&o.secretary, json!(6));
    let (m, h) = denied(&r, ErrorKind::Denied);
    assert!(format!("{m} {h}").contains("5 diff rounds"), "{m} {h}");
    o.set_max(DIFF_KEY, "7", Some("p"));
    o.allow(&o.secretary, json!(6)).unwrap();
    let r = o.allow(&o.secretary, json!(8));
    let (m, h) = denied(&r, ErrorKind::Denied);
    assert!(format!("{m} {h}").contains("7 diff rounds"), "{m} {h}");

    // An allowance granted before is held to a lowered maximum.
    let o = org("m6");
    o.allow(&o.secretary, json!(5)).unwrap();
    o.set_max(DIFF_KEY, "3", None);
    o.findings(0, 1);
    o.commit("a.txt");
    for round in 1..=3 {
        let v = o.diff().unwrap();
        assert_eq!(v["round"], round, "{v}");
        assert_eq!(v["allowed"], 3, "{v}");
    }
    round_denied(&o.diff());
    o.commit("b.txt");
    round_denied(&o.diff());
    assert_eq!(o.started("diff"), 3);

    // The person's own allowance is their yes, and the maximum does not hold it.
    let o = org("m7");
    o.set_max(DIFF_KEY, "3", None);
    o.allow(&o.person, json!(6)).unwrap();
    o.findings(0, 1);
    o.commit("a.txt");
    for round in 1..=4 {
        let v = o.diff().unwrap();
        assert_eq!(v["round"], round, "{v}");
        assert_eq!(v["allowed"], 6, "{v}");
    }
}

#[test]
fn an_entry_for_more_rounds_asks_for_more_than_the_tasks_maximum() {
    let o = org("m8");
    o.set_max(DIFF_KEY, "7", Some("p"));
    let r = o.ask_rounds(6);
    let (m, _) = denied(&r, ErrorKind::Usage);
    assert!(m.contains("above 7"), "{m}");
    o.ask_rounds(8).unwrap();

    let o = org("m9");
    o.set_max(DIFF_KEY, "2", None);
    o.ask_rounds(3).unwrap();
}

#[test]
fn the_extra_design_round_follows_the_last_round_of_the_maximum() {
    let o = org("m10");
    o.set_max(DESIGN_KEY, "2", Some("p"));
    o.findings(0, 1);
    for round in 1..=2 {
        assert_eq!(o.design(&plain()).unwrap()["round"], round);
    }
    o.findings(0, 0);
    let v = o.design(&fixed()).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 3, "{v}");
    assert!(v["extra"].is_string(), "{v}");
    assert_eq!(o.started("design"), 3);
}

#[test]
fn the_installed_worker_rules_say_the_tasks_maximum() {
    root();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "the task's maximum of design rounds",
        "`review_design_rounds_max`",
        "three design rounds in all when it is not set",
    ] {
        assert!(text.contains(phrase), "{phrase:?} is missing");
    }
    assert!(!text.contains("If round 3 left"), "the old rule stays");
}

// ---- the screen ---------------------------------------------------------------------------------

const SCREEN_PERSON_KEY: &str = "person-key-2419";

/// A state with two projects and the person's key, read as the screen reads it.
struct Screen {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
}

impl Screen {
    fn new() -> Screen {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.conn()
            .execute(
                "INSERT INTO agents (agent_id, role, key_sha256) VALUES ('person', 'person', ?1)",
                [sha256_hex(SCREEN_PERSON_KEY)],
            )
            .unwrap();
        for slug in ["acme", "loom"] {
            let url = format!("https://github.com/acme/{slug}");
            w.ensure_project(slug, None, Some(&url)).unwrap();
        }
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        Screen {
            _tmp: tmp,
            db,
            door,
        }
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        self.door
            .handle(Some(SCREEN_PERSON_KEY), "config", args, None, false)
            .unwrap_or_else(|e| panic!("{key} {value}: {e:?}"));
    }

    fn status_row(&self, key: &str, project: Option<&str>) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        status["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == key && s["project"] == json!(project))
            .cloned()
            .unwrap_or_else(|| panic!("no {key} {project:?} row: {}", status["settings"]))
    }

    /// The model's entry of `key` in the group of `project` (null: the organization's).
    fn entry(&self, lang: &str, project: Option<&str>, key: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        let model = screen::model(&status, 0, &Words::new(lang));
        let groups = model["settings"]["groups"].as_array().unwrap().clone();
        let g = groups
            .iter()
            .find(|g| g["project"] == json!(project))
            .unwrap_or_else(|| panic!("no group {project:?}"));
        ["main", "rest"]
            .iter()
            .flat_map(|part| g[*part].as_array().cloned().unwrap_or_default())
            .find(|e| e["key"] == key)
            .unwrap_or_else(|| panic!("no {key} entry in group {project:?} ({lang})"))
    }
}

#[test]
fn the_screen_gives_an_organization_row_and_a_row_per_project() {
    let s = Screen::new();
    // Not set anywhere: no value, and the words say the default.
    for (key, default) in [(DIFF_KEY, "5"), (DESIGN_KEY, "3")] {
        for project in [None, Some("acme"), Some("loom")] {
            let row = s.status_row(key, project);
            assert_eq!(row["value"], Value::Null, "{row}");
            assert_eq!(row["set"], false, "{row}");
        }
        let e = s.entry("en", Some("acme"), key);
        assert_eq!(e["value_words"], "Not set", "{e}");
        let does = e["does"].as_str().unwrap();
        assert!(does.contains(&format!("{default} when not set")), "{does}");
    }
    s.set(DIFF_KEY, "4", None);
    s.set(DIFF_KEY, "7", Some("acme"));
    let org_row = s.status_row(DIFF_KEY, None);
    assert_eq!(
        (&org_row["value"], &org_row["set"]),
        (&json!("4"), &json!(true))
    );
    let acme = s.status_row(DIFF_KEY, Some("acme"));
    assert_eq!((&acme["value"], &acme["set"]), (&json!("7"), &json!(true)));
    // A project that sets none shows the organization's, as not set of its own.
    let loom = s.status_row(DIFF_KEY, Some("loom"));
    assert_eq!((&loom["value"], &loom["set"]), (&json!("4"), &json!(false)));

    for key in [DIFF_KEY, DESIGN_KEY] {
        let org_e = s.entry("en", None, key);
        assert_eq!(org_e["kind"], "number", "{org_e}");
        assert_eq!(org_e["loosens"], true, "{org_e}");
        assert!(org_e["confirm_words"].is_string(), "{org_e}");
        assert_eq!(
            screen::confirmed(&org_e, "4"),
            json!(format!("makiba config set {key} '4'"))
        );
        let acme_e = s.entry("en", Some("acme"), key);
        assert_eq!(
            screen::confirmed(&acme_e, "6"),
            json!(format!("makiba config set {key} '6' --project acme"))
        );
        assert_eq!(screen::confirmed(&acme_e, "0"), Value::Null);
        assert_eq!(screen::confirmed(&acme_e, "x"), Value::Null);
        let ja = s.entry("ja", None, key);
        for part in ["name", "does", "confirm_words"] {
            assert!(org_e[part].is_string(), "{part}: {org_e}");
            assert_ne!(org_e[part], ja[part], "{part}");
            assert!(
                !org_e[part].as_str().unwrap().starts_with("setting"),
                "{part}: {org_e}"
            );
        }
    }
}
