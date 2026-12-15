//! Issue 987: the v8 migration's comment on `range_candidates.position` states the order the
//! belt writes it in since Issue 754: the range's issues as named first, then goal clause, then
//! number; a triage lane (Issue 1430) by the clause's place in the ledger, then number.

use makiba::db;

/// The comment written beside `position` in `range_candidates`, with its continuation lines.
fn position_comment() -> String {
    let table = db::SCHEMA_V8
        .split("CREATE TABLE range_candidates (")
        .nth(1)
        .expect("schema_v8.sql creates range_candidates");
    let mut lines = table
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("position "));
    let first = lines
        .next()
        .expect("range_candidates has a position column");
    let mut comment = first
        .split_once("--")
        .map(|(_, c)| c.trim().to_string())
        .expect("the position column has a comment");
    for line in lines {
        match line.trim_start().strip_prefix("--") {
            Some(rest) => {
                comment.push(' ');
                comment.push_str(rest.trim());
            }
            None => break,
        }
    }
    comment
}

#[test]
fn the_position_comment_states_the_issues_first_order() {
    let comment = position_comment();
    for words in [
        "the range's issues as named, then goal clause, then number",
        "a triage lane: the clause's place in the ledger, then number",
    ] {
        assert!(
            comment.contains(words),
            "the comment on range_candidates.position should name {words:?}, it reads {comment:?}"
        );
    }
}
