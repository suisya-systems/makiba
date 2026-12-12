//! Issue 1996: a setup read whose tool group's folder crosses a line in makibad's home as it stands
//! at the apply (here `~/.cache/deno` made a link into `~/.ssh` after the proposal) is refused
//! whole, and nothing of it is set: not the owner, not the project, not its hosts, not the list.
//! The same read with the folder a plain one applies, so the refusal is the line's and no other.
//!
//! The door runs in this process; `HOME` is a folder of the test's own (one test in this file).

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn an_apply_whose_tool_folder_crosses_a_line_sets_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(home.join(".cache/deno")).unwrap();
    // SAFETY: the only test of this process, before anything reads the environment.
    unsafe { std::env::set_var("HOME", &home) };

    let w = StateWriter::open(&root.join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let call = |verb: &str, args: Value| {
        door.handle(Some(&person), verb, args, None, false)
            .map_err(|e| (e.kind, e.message))
    };
    let count = |sql: &str| -> i64 {
        StateWriter::open(&root.join("state.db"))
            .unwrap()
            .conn()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    };
    let sets = || {
        count(
            "SELECT count(*) FROM events WHERE kind IN ('config_set', 'setup_applied')
             OR kind LIKE 'project%'",
        ) + count("SELECT count(*) FROM commands WHERE verb = 'project'")
    };
    let read_of = |repo: &str, slug: &str| {
        let kept = call(
            "setup",
            json!({"action": "propose", "repo": repo, "slug": slug, "slug_why": "given",
                "register": true, "ci_reported": false, "add_owner": true,
                "owners_read": call("config", json!({"action": "get", "key": "allowed_repo_owners"}))
                    .unwrap()["value"].as_str().unwrap_or_default(),
                "hosts_read": "", "hosts": [{"host": "registry.example.com", "sources": []}],
                "notes": [], "reads_read": "",
                "reads": [{"group": "deno", "sources": ["deno.json"]}]}),
        )
        .unwrap_or_else(|e| panic!("the proposal of {repo} was refused: {e:?}"));
        kept["read"].clone()
    };
    let apply = |repo: &str, slug: &str, read: Value| {
        call(
            "setup",
            json!({"action": "apply", "repo": repo, "slug": slug, "read": read}),
        )
    };
    let get = |key: &str, project: &str| {
        call(
            "config",
            json!({"action": "get", "key": key, "project": project}),
        )
        .unwrap()["value"]
            .clone()
    };

    // The folder a plain one: the read applies and keeps the list.
    let read = read_of("acme/plain", "plain");
    apply("acme/plain", "plain", read)
        .unwrap_or_else(|e| panic!("the plain read was refused: {e:?}"));
    assert_eq!(get("read_paths", "plain"), json!("~/.cache/deno"));

    // Made a link into ~/.ssh after the proposal: refused at the apply, for that line.
    let read = read_of("acme/shop", "shop");
    std::fs::remove_dir(home.join(".cache/deno")).unwrap();
    std::os::unix::fs::symlink(home.join(".ssh"), home.join(".cache/deno")).unwrap();
    let before = sets();
    let owners = call(
        "config",
        json!({"action": "get", "key": "allowed_repo_owners"}),
    )
    .unwrap()["value"]
        .clone();
    let refused = apply("acme/shop", "shop", read);
    match &refused {
        Err((ErrorKind::Conflict, why)) => {
            assert!(why.contains("~/.cache/deno"), "{why}");
            assert!(why.contains("nothing set"), "{why}");
        }
        other => panic!("a group into ~/.ssh was not refused for its line: {other:?}"),
    }
    assert_eq!(sets(), before, "the refused apply set something");
    assert!(get("read_paths", "shop").is_null());
    assert!(get("network_hosts", "shop").is_null());
    assert_eq!(
        call(
            "config",
            json!({"action": "get", "key": "allowed_repo_owners"})
        )
        .unwrap()["value"],
        owners
    );
}
