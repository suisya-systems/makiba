//! Issue 1130: the fields of the printed read surface are defined in src/spec.rs.
//!
//! Here, the lists themselves: each path once, under its surface's prefix, with a one-line
//! meaning. That the print has exactly these paths is asserted by the tests that make each print:
//! `read_surface.rs` (status and events), `belt.rs` (a range), `candidates_read.rs` (the next
//! work) and `belt_read.rs` (the belt).

use makiba::spec::{BELT_FIELDS, EVENT_FIELDS, NEXT_WORK_FIELDS, RANGE_FIELDS, STATUS_FIELDS};
use std::collections::BTreeSet;

/// One field of a list: its path and its meaning.
type Field = (&'static str, &'static str);

/// Each list with its name and the prefix of its paths.
const LISTS: [(&str, &str, &[Field]); 5] = [
    ("STATUS_FIELDS", "", STATUS_FIELDS),
    ("EVENT_FIELDS", "events[].", EVENT_FIELDS),
    ("RANGE_FIELDS", "ranges[].", RANGE_FIELDS),
    ("NEXT_WORK_FIELDS", "next_work.", NEXT_WORK_FIELDS),
    ("BELT_FIELDS", "belt[].", BELT_FIELDS),
];

#[test]
fn each_list_names_each_path_once_under_its_prefix_with_a_one_line_meaning() {
    for (name, prefix, fields) in LISTS {
        assert!(!fields.is_empty(), "{name} is empty");
        let mut seen = BTreeSet::new();
        for (path, meaning) in fields {
            assert!(seen.insert(path), "{name} names {path} twice");
            assert!(path.starts_with(prefix), "{name}: {path}");
            assert!(!meaning.trim().is_empty(), "{name}: {path} has no meaning");
            assert!(!meaning.contains('\n'), "{name}: {path}: {meaning:?}");
        }
    }
    assert!(
        STATUS_FIELDS.iter().any(|(path, _)| *path == "next_work"),
        "STATUS_FIELDS has no next_work"
    );
}
