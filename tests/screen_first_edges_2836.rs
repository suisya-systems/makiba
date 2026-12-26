//! Issue 2836, what the review of the change found beside the declared test: names and texts of any
//! length around the lists, landings recorded in another form, and an Issue whose title changed.
//! The real program on a made ledger; no makibad, no port. Every name and number is made up.

use makiba::db::writer::StateWriter;
use rusqlite::params;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const REPO: &str = "example-org/widget";
const AT: &str = "2026-11-24T10:00:00.000Z";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        let o = Org { _tmp: tmp, root, w };
        o.project("p", REPO);
        o
    }

    fn project(&self, slug: &str, repo: &str) {
        let url = format!("https://github.com/{repo}");
        self.w.ensure_project(slug, None, Some(&url)).unwrap();
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        let conn = self.w.conn();
        conn.execute(
            "INSERT INTO events (kind, actor, occurred_at, payload_json)
             VALUES (?1, 'makibad', ?2, ?3)",
            params![kind, AT, payload.to_string()],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn screen(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_makiba"))
            .arg("screen")
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env("LANG", "C")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn read(&self, args: &[&str]) -> Value {
        let out = self.screen(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {err:.500}");
        assert!(out.stdout.len() <= 2_000_000 || args == ["model"]);
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn first(&self) -> Value {
        self.read(&["model", "--interface", "4"])["model"].take()
    }
}

#[test]
fn a_name_or_a_text_of_any_length_around_the_lists_leaves_the_answer_in_its_bound() {
    let o = Org::new();
    let long = "\u{e9}".repeat(1_000_000);
    o.project(&"n".repeat(201), "example-org/gadget");
    let sql = "INSERT INTO dispatcher (id, pid, started_at, heartbeat_at, subscribed)
               VALUES (1, 4242, '2000-01-01T00:00:00.000Z', '9999-01-01T00:00:00.000Z', 1)";
    o.w.conn().execute(sql, []).unwrap();
    o.event(
        "dispatcher_started",
        json!({"pid": 4242, "base_session": long, "version": long, "build_commit": "abc",
               "can_upgrade": true}),
    );
    o.event(
        "build_behind",
        json!({"pid": 4242, "project": "p", "build": "abc", "branch": long, "tip": "def",
               "landings": 1, "src_changes": 1}),
    );
    o.event(
        "work_discovery_scanned",
        json!({"trigger": "run_closed", "status": "candidates_found", "error": null,
               "candidate_count": 0, "candidates": [], "candidates_not_recorded": 0,
               "left_out": [], "left_out_not_recorded": 0,
               "input_truncated": format!("{},{}", "x".repeat(201), "x,".repeat(500_000))}),
    );
    let old = o.read(&["model"]);
    assert_eq!(old["model"]["top"]["organization"], json!(long));
    let names = |m: &Value| m["ready"]["truncated"].as_array().unwrap().len();
    assert_eq!(names(&old["model"]), 500_001);

    let m = o.first();
    assert!(m["top"]["organization"].is_null());
    let title = json!("\u{e9}".repeat(200));
    assert_eq!(m["top"]["organization_title"], title);
    assert_eq!(names(&m), 50);
    assert_eq!(m["ready"]["truncated"][0], json!("x"));
    assert_eq!(m["ready"]["truncated_total"], json!(500_001));
    let texts = ["/build_words", "/behind_words", "/update/now_words"];
    for at in texts {
        let text = m.pointer(at).unwrap().as_str().unwrap();
        assert_eq!(text.chars().count(), 2_000, "{at}");
        assert!(text.ends_with('\u{2026}'), "{at}");
    }
    let groups = m["settings"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    let mut titled = groups.iter().filter(|g| g.get("project_title").is_some());
    let group = titled.next().unwrap();
    assert!(titled.next().is_none());
    assert!(group["project"].is_null());
    assert_eq!(group["project_title"], json!("n".repeat(200)));
}

#[test]
fn landings_interface_3_cannot_read_are_not_counted_either() {
    let passed = json!(["tests/a.rs"]);
    let forms = [
        (passed.clone(), json!("A title"), json!(["a.rs"]), true),
        (passed.clone(), Value::Null, Value::Null, true),
        (json!(5), Value::Null, Value::Null, false),
        (passed.clone(), json!(5), Value::Null, false),
        (passed, Value::Null, json!(5), false),
    ];
    for (paths, title, why, readable) in forms {
        let o = Org::new();
        let conn = o.w.conn();
        conn.execute(
            "INSERT INTO runs (task_id, project_id, pattern, title, status, dispatched_at,
                               completed_at)
             VALUES ('t-1', (SELECT id FROM projects WHERE slug = 'p'), 'B', 'One', 'completed',
                     ?1, ?1)",
            [AT],
        )
        .unwrap();
        let case = format!("{paths} {title} {why}");
        let attempt = o.event(
            "merge_attempted",
            json!({"repo": REPO, "pr": 7, "task_id": "t-1", "phase_passed": paths,
                   "phase_passed_why": why}),
        );
        o.event(
            "pr_merged",
            json!({"repo": REPO, "pr": 7, "task_id": "t-1", "attempt": attempt, "title": title}),
        );
        let old = o.read(&["model"]);
        let new = o.first();
        let count = |v: &Value| v["projects"][0]["unseen"]["count"].clone();
        let want = if readable { json!(1) } else { Value::Null };
        assert_eq!(count(&old["model"]), want, "interface 3: {case}");
        assert_eq!(count(&new), want, "interface 4: {case}");
        let unread = !readable;
        let said = new["projects"][0]["unseen_unread"] == true;
        assert_eq!(said, unread, "{case}");
        let named = |v: &Value| !v["pages"]["unread"].as_array().unwrap().is_empty();
        assert_eq!(named(&old["model"]), unread, "interface 3: {case}");
        assert_eq!(named(&new), unread, "interface 4: {case}");
    }
}

#[test]
fn an_issue_a_new_scan_gives_another_title_is_another_entry() {
    let o = Org::new();
    let scan = |title: &str| {
        let candidates: Vec<Value> = [(5, title), (6, "Another")]
            .map(|(n, t)| json!({"repo": REPO, "issue": n, "title": t, "size": "S"}))
            .into();
        o.event(
            "work_discovery_scanned",
            json!({"trigger": "run_closed", "status": "candidates_found", "error": null,
                   "candidate_count": 2, "candidates": candidates, "candidates_not_recorded": 0,
                   "left_out": [], "left_out_not_recorded": 0}),
        );
    };
    let page = ["page", "--list", "open", "--of", "ready.rows"];
    scan("Do it");
    let first = o.read(&[&page[..], &["--limit", "1"]].concat());
    let next = first["next"].as_str().unwrap();
    let on = [&page[..], &["--from", next]].concat();
    scan("Do it");
    assert_eq!(o.read(&on)["entries"][0]["issue"], json!(6));
    scan("Do it well");
    assert_eq!(o.screen(&on).status.code(), Some(7));

    // The same of one too large to show, which its command reads by its id.
    let id = |title: &str| {
        scan(title);
        let e = o.read(&page)["entries"][0].take();
        assert_eq!(e["too_large"], json!(true));
        e["id"].as_str().unwrap().to_string()
    };
    let whole = |id: &str| {
        let args = ["entry", "--of", "ready.rows", "--id", id];
        o.screen(&args).status.code()
    };
    // Six bytes a character when printed: the time of a read goes by the characters.
    let long = "\u{1}".repeat(320_000);
    let before = id(&format!("a{long}"));
    assert_eq!(whole(&before), Some(0));
    let after = id(&format!("b{long}"));
    assert_eq!(whole(&before), Some(3));
    assert_eq!(whole(&after), Some(0));
}
