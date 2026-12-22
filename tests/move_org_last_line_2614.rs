//! Issue 2614: `makiba move out` takes the last line of a session's file though no newline ends it:
//! every session ended, so no later pass will. A line cut short is no call and stops nothing.

use makiba::daemon::usage::Pass;
use makiba::db::writer::StateWriter;
use makiba::move_org;
use rusqlite::Connection;
use serde_json::json;
use std::fs;

fn call(id: &str) -> String {
    json!({"type": "assistant", "timestamp": "2026-12-01T10:00:00.000Z",
           "message": {"id": id, "model": "m-one", "usage": {"input_tokens": 1}}})
    .to_string()
}

#[test]
fn a_last_line_with_no_newline_is_in_the_copy_and_a_cut_one_is_no_call() {
    // SAFETY: the one test of this file; the library asks for the base as the command does.
    unsafe { std::env::set_var("MAKIBA_BASE", "stub") };
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (state, folder) = (root.join("state"), root.join("work"));
    fs::create_dir_all(folder.join(".fake-usage")).unwrap();
    fs::create_dir(&state).unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (role, spawn_id, agent, brief, worktree, stage)
             VALUES ('secretary', 's', 'fake', 'b', ?1, 'verified')",
            [folder.display().to_string()],
        )
        .unwrap();
    let write = |name: &str, text: String| {
        fs::write(folder.join(".fake-usage").join(name), text).unwrap();
    };
    write("a.jsonl", format!("{}\n{}", call("a1"), call("a2")));
    // makibad read this far already: the file's size is not news.
    Pass::new().every_zero().run(&w).unwrap();
    let count = "SELECT count(*) FROM usage_calls";
    let of = |c: &Connection| c.query_row(count, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(of(w.conn()), 1);
    // More last lines than the budget of one turn takes, and one cut short.
    for n in 0..8 {
        write(&format!("b{n}.jsonl"), call(&format!("b{n}")));
    }
    let cut = call("c1");
    write(
        "c.jsonl",
        format!("{}\n{}", call("c0"), &cut[..cut.len() / 2]),
    );

    let file = root.join("moved.db");
    let counted = move_org::take_out(&state, &file, Pass::new().caps(300, 301, 400)).unwrap();
    assert_eq!(counted["usage_calls"], 2 + 8 + 1);
    let c = Connection::open(&file).unwrap();
    assert_eq!(of(&c), 2 + 8 + 1);
}
