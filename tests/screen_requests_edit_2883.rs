//! Issue 2883: an Issue that an edit through the door gives the line `Request:` is one of the
//! request's Issues as soon as GitHub has taken the edit, with no later read of GitHub; one whose
//! edit GitHub refused is not. `gh` is a stand-in; no makibad, no port.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use serde_json::json;
use std::sync::Arc;

/// The one Issue is `issue.json`; a PATCH changes its body, or is refused while `refuse` is there.
const STAND_IN: &str = r##"#!/usr/bin/env python3
import json, os, sys

a = sys.argv[1:]
root = os.path.dirname(os.path.abspath(__file__))
path = os.path.join(root, "issue.json")
if a[:3] != ["api", "--hostname", "github.com"]:
    sys.exit("unexpected call: %r" % a)
rest = a[3:]
if rest[0] == "--method":
    if os.path.exists(os.path.join(root, "refuse")):
        sys.stderr.write("gh: Validation Failed (HTTP 422)\n")
        sys.exit(1)
    issue = json.load(open(path))
    issue["body"] = json.load(open(rest[4]))["body"]
    json.dump(issue, open(path, "w"))
print(open(path).read())
"##;

#[test]
fn an_edit_github_took_lists_the_issue_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    common::exe::write(&root.join("gh"), STAND_IN);
    // SAFETY: the one test of this file has started no thread yet.
    unsafe { std::env::set_var("MAKIBA_GH", root.join("gh")) };
    let body = "## Why\nIt is slow.\n";
    let issue = json!({"number": 7, "title": "Make it faster", "body": body, "labels": [],
        "state": "open", "comments": 0, "user": {"login": "someone"},
        "created_at": "2026-11-01T00:00:00Z", "updated_at": "2026-11-01T00:00:00Z",
        "html_url": "https://github.com/o/p/issues/7"});
    std::fs::write(root.join("issue.json"), issue.to_string()).unwrap();

    let db = root.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let args = json!({"key": "0".repeat(32), "from": "sample-dm", "words_by": "ai",
                      "text": "Make the page faster."});
    door.handle(Some(&person), "request", args, None, false)
        .unwrap();

    let issues = || makiba::status_local::requests(&db).unwrap()[0]["issues"].clone();
    let edit = || {
        let new = format!("{body}Request: (makiba-request-1)\n");
        let args = json!({"action": "edit", "repo": "o/p", "number": 7,
                          "body_sha": sha256_hex(body), "body": new});
        door.handle(Some(&secretary), "issue", args, None, true)
    };

    std::fs::write(root.join("refuse"), "").unwrap();
    assert!(edit().is_err());
    assert_eq!(issues(), json!([]));

    std::fs::remove_file(root.join("refuse")).unwrap();
    edit().unwrap();
    assert_eq!(issues(), json!(["o/p#7"]));
}
