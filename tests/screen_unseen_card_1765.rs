//! Declared test of Issue 1765: the screen model says what the look-later card is, and gives each
//! landing's title and address, and each file's path, address and reason where one is recorded.
//!
//! No `makibad` runs here: the state is written with `StateWriter`, the model is that of
//! `status_local::read`.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};
use std::path::PathBuf;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/acme"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "acme-1",
            project_slug: "acme",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        Org { _tmp: tmp, db }
    }

    fn event(&self, kind: &str, payload: Value) -> i64 {
        StateWriter::open(&self.db)
            .unwrap()
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("acme-1"),
                ..Default::default()
            })
            .unwrap()
    }

    /// An attempt that the phase let `passed` through, with the reasons it recorded, and its landing.
    fn landing(&self, repo: &str, pr: i64, passed: Value, why: Option<Value>, title: Option<&str>) {
        let mut a = json!({"repo": repo, "pr": pr, "head": "a", "task_id": "acme-1",
                           "phase_passed": passed});
        if let Some(w) = why {
            a["phase_passed_why"] = w;
        }
        let attempt = self.event("merge_attempted", a);
        let mut m = json!({"pr": pr, "task_id": "acme-1", "attempt": attempt});
        if let Some(t) = title {
            m["title"] = json!(t);
        }
        self.event("pr_merged", m);
    }

    fn unseen(&self, lang: &str) -> Value {
        let status = makiba::status_local::read(&self.db).unwrap();
        let model = screen::model(&status, 0, &Words::new(lang));
        model["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["slug"] == "acme")
            .unwrap()["unseen"]
            .clone()
    }
}

#[test]
fn the_card_says_what_it_is_and_each_landing_gives_title_and_addresses() {
    let org = Org::new();
    org.landing(
        "acme/acme",
        20,
        json!([
            "tests/test_frame.py",
            "tests/common/mod.rs",
            "tests/a b\n.rs"
        ]),
        Some(json!({"tests/test_frame.py": "test_edited",
                    "tests/common/mod.rs": "helper_changed"})),
        Some("Draw the frame"),
    );
    let en = org.unseen("en");
    assert_eq!(
        en["about"],
        "Changes that landed without you looking at them, in this project's early phase."
    );
    // What was there stays.
    assert_eq!(en["count"], 1);
    assert_eq!(en["words"], "1 to look at later");
    assert_eq!(en["mark"]["words"], "Mark seen");
    let row = &en["rows"][0];
    assert_eq!(row["title"], "acme/acme#20");
    assert_eq!(row["paths"][0], "tests/test_frame.py");
    // New.
    assert_eq!(row["pr_title"], "Draw the frame");
    assert_eq!(row["url"], "https://github.com/acme/acme/pull/20");
    let files = row["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["path"], "tests/test_frame.py");
    let url = files[0]["url"].as_str().unwrap();
    assert!(
        url.starts_with("https://github.com/acme/acme/pull/20/files#diff-"),
        "{url}"
    );
    // GitHub's anchor of a file is the SHA-256 of its path.
    assert_eq!(
        url.len(),
        "https://github.com/acme/acme/pull/20/files#diff-".len() + 64
    );
    assert_eq!(files[0]["why"], "a test file changed");
    assert_eq!(files[1]["why"], "a test helper file changed");
    assert_ne!(files[0]["url"], files[1]["url"]);
    // A path that cannot be linked carries no address, and no reason was recorded for it.
    assert!(files[2].get("url").is_none(), "{}", files[2]);
    assert!(files[2].get("why").is_none(), "{}", files[2]);

    let ja = org.unseen("ja");
    assert_eq!(
        ja["about"],
        "\u{3053}\u{306e}\u{30d7}\u{30ed}\u{30b8}\u{30a7}\u{30af}\u{30c8}\u{306e}\u{521d}\u{671f}\u{306e}\u{6bb5}\u{968e}\u{3067}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{898b}\u{306a}\u{3044}\u{307e}\u{307e}\u{53d6}\u{308a}\u{8fbc}\u{307e}\u{308c}\u{305f}\u{5909}\u{66f4}\u{3067}\u{3059}\u{3002}"
    );
    assert_eq!(
        ja["rows"][0]["files"][0]["why"],
        "\u{30c6}\u{30b9}\u{30c8}\u{306e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{304c}\u{5909}\u{308f}\u{308a}\u{307e}\u{3057}\u{305f}"
    );
    assert_eq!(
        ja["rows"][0]["files"][1]["why"],
        "\u{30c6}\u{30b9}\u{30c8}\u{306e}\u{88dc}\u{52a9}\u{30d5}\u{30a1}\u{30a4}\u{30eb}\u{304c}\u{5909}\u{308f}\u{308a}\u{307e}\u{3057}\u{305f}"
    );
}

#[test]
fn a_record_of_an_older_makiba_stays_without_the_new_fields() {
    let org = Org::new();
    // No title and no reasons recorded, and a repository that cannot be linked.
    org.landing("acme/acme", 7, json!(["tests/a.rs"]), None, None);
    org.landing("not a repo", 8, json!(["tests/b.rs"]), None, Some("t"));
    let en = org.unseen("en");
    let rows = en["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].get("pr_title").is_none(), "{}", rows[0]);
    assert!(rows[0]["files"][0].get("why").is_none(), "{}", rows[0]);
    assert_eq!(rows[0]["files"][0]["path"], "tests/a.rs");
    assert!(rows[0]["files"][0]["url"].is_string());
    // A reason is never guessed.
    assert!(rows[1].get("url").is_none(), "{}", rows[1]);
    assert!(rows[1]["files"][0].get("url").is_none(), "{}", rows[1]);
    assert_eq!(rows[1]["pr_title"], "t");
}
