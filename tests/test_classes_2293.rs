//! Issue 2293: the merge gate classes every path of the one table `tests/fixtures/test_classes.tsv`
//! as the table says. The acceptance checker is held to the same table by
//! tests/test_acceptance_classes_2293.py, so the two cannot drift apart unseen.
//!
//! Per row: `gate::is_test` is the `test` column; `gate::is_infra` holds for the class `setup`
//! alone; the class `plain` is a path neither `is_test` nor `is_infra` takes; under `tests/`,
//! `gate::is_test_file` (a file the checker runs as no test) holds for the run `no` alone, and
//! outside it the run is `no`; `gate::is_native_test_name` of the file name is the `native` column;
//! and `gate::is_support_file` (the checker's `is_test_file && ! is_native`) holds exactly for a
//! row under `tests/` whose run is `no` and whose name is not native.
//!
//! Issue 2313: the commit-msg hook's `is_test_target` (the Cargo targets it scans) holds for the
//! run `cargo` alone, so the hook's copy of the rule follows the same table.

use makiba::daemon::gate;
use std::collections::BTreeSet;
use std::path::Path;

struct Row {
    path: String,
    class: String,
    test: bool,
    run: String,
    native: bool,
}

fn yes_no(v: &str, line: usize) -> bool {
    match v {
        "yes" => true,
        "no" => false,
        _ => panic!("line {line}: {v:?} is neither yes nor no"),
    }
}

/// The table's rows, with every check of its form: a header, five columns, each value from its
/// column's set, no path twice, at least 30 rows.
fn rows() -> Vec<Row> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/test_classes.tsv");
    let text = std::fs::read_to_string(&file).expect("read the table");
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(|(_, l)| !l.starts_with('#') && !l.trim().is_empty());
    let (_, header) = lines.next().expect("a header row");
    assert_eq!(header, "path\tclass\ttest\trun\tnative", "header");
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (n, line) in lines {
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 5, "line {n}: five columns: {line:?}");
        let (path, class, run) = (cols[0], cols[1], cols[3]);
        assert!(
            ["test", "helper", "setup", "plain"].contains(&class),
            "line {n}: class {class:?}"
        );
        assert!(
            ["cargo", "pytest", "no"].contains(&run),
            "line {n}: run {run:?}"
        );
        assert!(seen.insert(path.to_string()), "line {n}: {path} twice");
        out.push(Row {
            path: path.to_string(),
            class: class.to_string(),
            test: yes_no(cols[2], n),
            run: run.to_string(),
            native: yes_no(cols[4], n),
        });
    }
    assert!(out.len() >= 30, "the table holds {} rows", out.len());
    out
}

#[test]
fn the_gate_classes_every_row_of_the_table_as_it_says() {
    let mut wrong = Vec::new();
    for r in rows() {
        let p = r.path.as_str();
        let name = p.rsplit('/').next().unwrap_or(p);
        let under_tests = p.starts_with("tests/");
        let mut check = |what: &str, want: bool, got: bool| {
            if want != got {
                wrong.push(format!("{p}: {what}: table {want}, gate {got}"));
            }
        };
        check("is_test (test)", r.test, gate::is_test(p));
        check(
            "is_infra (class setup)",
            r.class == "setup",
            gate::is_infra(p),
        );
        check(
            "neither is_test nor is_infra (class plain)",
            r.class == "plain",
            !gate::is_test(p) && !gate::is_infra(p),
        );
        if under_tests {
            check(
                "is_test_file (run no)",
                r.run == "no",
                gate::is_test_file(p),
            );
        } else {
            check("run outside tests/ is no", true, r.run == "no");
        }
        check(
            "is_native_test_name (native)",
            r.native,
            gate::is_native_test_name(name),
        );
        check(
            "is_support_file (under tests/, run no, not native)",
            under_tests && r.run == "no" && !r.native,
            gate::is_support_file(p),
        );
    }
    assert!(
        wrong.is_empty(),
        "rows the gate classes otherwise:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn the_commit_msg_hook_takes_as_cargo_targets_the_rows_the_table_runs_with_cargo() {
    use makiba::hooks::test_commit::is_test_target;
    let wrong: Vec<String> = rows()
        .into_iter()
        .filter(|r| is_test_target(&r.path) != (r.run == "cargo"))
        .map(|r| {
            format!(
                "{}: run {}, is_test_target {}",
                r.path,
                r.run,
                is_test_target(&r.path)
            )
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "rows the commit-msg hook takes otherwise:\n{}",
        wrong.join("\n")
    );
}
