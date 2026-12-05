//! Issue 1024 (follow-up of 542): the worker rule on a re-cut after the pull request exists says
//! what docs/design/task-cut.md says since PR 997.
//!
//! PR 997 built the re-cut wait and removed task-cut.md's conservative rule ("work that #N's
//! definition of done names does not leave #N once its pull request exists"): such work may now
//! leave, by a re-cut the secretary decides (section 5.2, third row; section 5.4). The worker rules,
//! section "The review", still keep it in the task as far as the worker's own done report goes, and
//! name the route by which it leaves. This test pins the rule as the worker reads it
//! (`write_rules` into a temporary share folder) and the two sentences of task-cut.md it cites, so
//! that an edit of either side fails here.

use makiba::agents::{Role, rules_path, write_rules};
use std::path::Path;

/// `text` with every run of whitespace collapsed to one space, so that line wrapping does not
/// matter.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_carries(what: &str, text: &str, phrases: &[&str]) {
    for phrase in phrases {
        assert!(
            text.contains(phrase),
            "{what} does not carry the re-cut rule: {phrase:?} is missing"
        );
    }
}

#[test]
fn the_worker_rules_send_definition_of_done_work_out_only_by_a_secretary_re_cut() {
    let share = tempfile::tempdir().expect("temporary share folder");
    // SAFETY: this test file holds one test, so no other thread of this binary reads the
    // environment while it is set.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(Role::Worker).expect("write the worker rules");
    let path = rules_path(Role::Worker);
    assert!(
        path.starts_with(share.path()),
        "the rules were not written into the temporary share folder: {}",
        path.display()
    );
    let text = collapse(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display())),
    );
    let at = text
        .find("## The review")
        .expect("the worker rules have a section \"The review\"");
    let review = &text[at..];
    let review = &review[..review[3..].find("## ").map_or(review.len(), |e| e + 3)];
    assert_carries(
        "the section \"The review\" of the worker rules",
        review,
        &[
            "Work that #N's definition of done names stays in the task once its pull request exists: it never leaves by your done report, only by a re-cut the secretary decides on your `blocked` report (task-cut.md, sections 5.2 and 5.4)",
            "a behaviour #N never asked for leaves by your done report",
        ],
    );

    let rel = "docs/design/task-cut.md";
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    let doc = collapse(
        &std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display())),
    );
    assert_carries(
        rel,
        &doc,
        &[
            "the re-cut is then a new task with its own test commit (abandon and rebuild), which the secretary decides",
            "work that #N's definition of done names may leave #N after its pull request exists",
        ],
    );
}
