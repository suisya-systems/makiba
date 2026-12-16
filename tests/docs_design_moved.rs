//! Issue 1136: the design documents moved to the records repository.
//!
//! - The folder is gone.
//! - Only the files of [`CITING`] still name its path: comment citations of the records, test data
//!   that uses such a path, and the text of tools/build_issues.py. A file may lose its citations,
//!   none may gain one. A `.rs` file of the folder of a split module root (src/daemon/door/,
//!   belt/, prwatch/), other than tests.rs, counts as its root (Issue 2241).
//! - No code outside a test module opens a path there.
//! - No Markdown file links into it by a relative path.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Put together here, so that this test is not one of the files it counts.
const FOLDER: &str = concat!("docs/", "design");

/// The folders of code the citations are counted in.
const CODE: &[&str] = &[
    "src", "tests", "scripts", "skills", "roles", "tools", ".github",
];

/// The files that may name the folder.
const CITING: &[&str] = &[
    ".github/trust-paths",
    ".github/workflows/ci.yml",
    "scripts/acceptance-check.sh",
    "scripts/probes/README.md",
    "scripts/probes/lib.sh",
    "scripts/probes/p17-addition/README.md",
    "scripts/probes/p17-addition/makiba-p17/main.js",
    "scripts/probes/p17-screen-place.sh",
    "scripts/runbooks/self-hosting.sh",
    "src/agents/version.rs",
    "src/base/mod.rs",
    "src/base/socket_len.rs",
    "src/base/upgrade.rs",
    "src/channel.rs",
    "src/cli.rs",
    "src/daemon/ahead.rs",
    "src/daemon/auto_merge.rs",
    "src/daemon/belt.rs",
    "src/daemon/call.rs",
    "src/daemon/curator.rs",
    "src/daemon/design_approval.rs",
    "src/daemon/door.rs",
    "src/daemon/gate.rs",
    "src/daemon/landing.rs",
    "src/daemon/merge.rs",
    "src/daemon/park.rs",
    "src/daemon/person_key.rs",
    "src/daemon/prwatch.rs",
    "src/daemon/ready.rs",
    "src/daemon/review.rs",
    "src/daemon/snapshot.rs",
    "src/daemon/suite.rs",
    "src/db/schema_v10.sql",
    "src/db/schema_v11.sql",
    "src/db/schema_v12.sql",
    "src/db/schema_v13.sql",
    "src/db/schema_v4.sql",
    "src/db/schema_v8.sql",
    "src/db/schema_v9.sql",
    "src/hooks/deny_base.rs",
    "src/hooks/deny_dangerous_git.rs",
    "src/hooks/deny_no_verify.rs",
    "src/hooks/deny_push.rs",
    "src/hooks/deny_workers_delete.rs",
    "src/hooks/full_suite.rs",
    "src/hooks/merge_gate.rs",
    "src/hooks/words.rs",
    "src/lines.rs",
    "src/pending.rs",
    "src/screen.rs",
    "src/screen_verb.rs",
    "src/spec.rs",
    "src/status_local.rs",
    "src/stop_pass.rs",
    "src/transport.rs",
    "src/up.rs",
    "src/words.rs",
    "tests/acceptance_approval_pass.rs",
    "tests/acceptance_approved.rs",
    "tests/acceptance_gate.rs",
    "tests/ahead_extended_no_run_notice.rs",
    "tests/approval_key.rs",
    "tests/approval_key_make.rs",
    "tests/approval_key_notice.rs",
    "tests/ask_at_once_1556.rs",
    "tests/auto_merge.rs",
    "tests/auto_merge_clock.rs",
    "tests/auto_merge_race.rs",
    "tests/auto_merge_readiness.rs",
    "tests/auto_merge_restart.rs",
    "tests/auto_merge_update.rs",
    "tests/base_list_session.rs",
    "tests/base_upgrade.rs",
    "tests/base_upgrade_foreign_curator.rs",
    "tests/belt.rs",
    "tests/belt_ahead.rs",
    "tests/belt_ahead_lands_elsewhere.rs",
    "tests/belt_ahead_recut.rs",
    "tests/belt_budget_counted.rs",
    "tests/belt_follow_up_backlog.rs",
    "tests/belt_follow_up_line_on_own_issue.rs",
    "tests/belt_issues_order.rs",
    "tests/belt_issues_order_across_clauses.rs",
    "tests/belt_landed_base.rs",
    "tests/belt_park.rs",
    "tests/belt_read.rs",
    "tests/belt_read_failed_why.rs",
    "tests/belt_read_failed_why_resume.rs",
    "tests/belt_read_why.rs",
    "tests/belt_read_why_run.rs",
    "tests/belt_stops.rs",
    "tests/brief_early_everyday_1548.rs",
    "tests/brief_lessons_index.rs",
    "tests/close_limit_pass.rs",
    "tests/common/stand_in.rs",
    "tests/cut_signals_stated.rs",
    "tests/deny_base_own_words.rs",
    "tests/design_auto_approval.rs",
    "tests/design_cut_rules.rs",
    "tests/design_first_push.rs",
    "tests/failure_notice.rs",
    "tests/gate_acceptance_approval.rs",
    "tests/gate_acceptance_bare_record.rs",
    "tests/gate_declared_test_edit_approved.rs",
    "tests/gate_design_tests_approval.rs",
    "tests/gate_helper_change.rs",
    "tests/gate_test_commit_edits_existing.rs",
    "tests/gh_failure_kept.rs",
    "tests/hand_before_update_1611.rs",
    "tests/hook_cases.json",
    "tests/hook_full_suite_own_words.rs",
    "tests/hook_no_verify_own_words.rs",
    "tests/hook_own_words.rs",
    "tests/hook_own_words_git.rs",
    "tests/landing_test_commits.rs",
    "tests/language_check_answer_order.rs",
    "tests/language_check_gate.rs",
    "tests/language_check_pass.rs",
    "tests/makibad_watch.rs",
    "tests/merge_act.rs",
    "tests/merge_approve.rs",
    "tests/merge_approve_pass.rs",
    "tests/merge_approve_pass_signed.rs",
    "tests/merge_gate_hook.rs",
    "tests/merge_gate_no_form.rs",
    "tests/merge_hold_cli.rs",
    "tests/merge_landing.rs",
    "tests/merge_order.rs",
    "tests/merge_order_checker_only.rs",
    "tests/merge_order_other_base.rs",
    "tests/merge_order_person.rs",
    "tests/merge_queue_watch.rs",
    "tests/network_allowlist.rs",
    "tests/note_issue_line.rs",
    "tests/park_typed_race.rs",
    "tests/person_call.rs",
    "tests/queue_overlap.rs",
    "tests/queue_overlap_order.rs",
    "tests/queue_overlap_unknown.rs",
    "tests/queue_ready.rs",
    "tests/queue_ready_check_change.rs",
    "tests/queue_ready_checker_landing.rs",
    "tests/queue_ready_hand_request.rs",
    "tests/queue_ready_hand_stay.rs",
    "tests/queue_ready_hand_stay_conflict.rs",
    "tests/queue_ready_rule_mark.rs",
    "tests/queue_ready_watch.rs",
    "tests/queue_unmergeable_notice.rs",
    "tests/queue_unmergeable_position.rs",
    "tests/queue_unmergeable_relisting.rs",
    "tests/range_item_current_pr.rs",
    "tests/range_item_review_since.rs",
    "tests/range_item_shared_pr.rs",
    "tests/range_rework_counts.rs",
    "tests/recut_after_pr_rule.rs",
    "tests/review_design_note.rs",
    "tests/review_design_note_paths.rs",
    "tests/review_gate.rs",
    "tests/review_home_install.rs",
    "tests/review_out_of_scope_major.rs",
    "tests/review_read_boundary.rs",
    "tests/review_read_proof.rs",
    "tests/rework_counts.rs",
    "tests/screen_model.rs",
    "tests/screen_verb.rs",
    "tests/screen_words_1192.rs",
    "tests/secret_scan.rs",
    "tests/slice_filing_rules.rs",
    "tests/sql_names_close.rs",
    "tests/sql_names_pending.rs",
    "tests/sql_names_spec.rs",
    "tests/sql_names_writers.rs",
    "tests/startup_dialog.rs",
    "tests/status_pull_requests.rs",
    "tests/stop_pass.rs",
    "tests/suite_grant.rs",
    "tests/suite_left_to_ci.rs",
    "tests/suite_queue.rs",
    "tests/test_acceptance_approval.py",
    "tests/test_acceptance_helper_change.py",
    "tests/test_acceptance_scope.py",
    "tests/test_ci_acceptance_approval.py",
    "tests/test_ci_merge_group.py",
    "tests/test_ci_test_commit_scope.py",
    "tests/test_commit_hook.rs",
    "tests/test_commit_hook_translated_verbose.rs",
    "tests/test_transport.rs",
    "tests/test_transport_profile.rs",
    "tests/unix_socket_path_len.rs",
    "tests/up_approval_key_lost_race.rs",
    "tests/up_approval_key_pass.rs",
    "tests/up_base_version.rs",
    "tests/web_ui_refusals_do_not_pause.rs",
    "tests/web_ui_test_only_edits.rs",
    "tests/worktree_mcp_json_deny.rs",
    "tests/worktree_snapshot.rs",
    "tools/build_issues.py",
];

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The paths `git` names, NUL-delimited. `git grep` exits 1 when nothing matches.
fn git_paths(args: &[&str]) -> Vec<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        matches!(out.status.code(), Some(0 | 1)),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .split_terminator('\0')
        .map(str::to_string)
        .collect()
}

#[test]
fn the_folder_is_gone() {
    assert!(!root().join(FOLDER).exists(), "{FOLDER} is still here");
}

#[test]
fn only_the_listed_files_name_the_folder() {
    let mut args = vec!["grep", "-l", "-z", "-F", FOLDER, "--"];
    args.extend(CODE);
    let new = not_allowed(git_paths(&args), CITING);
    assert!(
        new.is_empty(),
        "these files name {FOLDER}, which moved to the records repository; cite the code \
         instead:\n{}",
        new.join("\n")
    );
}

/// The module roots whose folders the splits of Issues 2227-2229 move parts into.
const MODULE_ROOTS: [&str; 3] = [
    "src/daemon/belt.rs",
    "src/daemon/door.rs",
    "src/daemon/prwatch.rs",
];

/// The path `path` is checked as: the module root, for a `.rs` file at any depth under the folder
/// of one of [`MODULE_ROOTS`] not named `tests.rs`; else `path` itself (Issue 2241).
fn as_root(path: &str) -> &str {
    let rust =
        path.ends_with(".rs") && Path::new(path).file_name().is_some_and(|n| n != "tests.rs");
    MODULE_ROOTS
        .into_iter()
        .find(|r| {
            rust && path
                .strip_prefix(r.strip_suffix(".rs").unwrap())
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .unwrap_or(path)
}

/// The paths of `paths` that `allowed` does not list, a file of a module folder checked as its
/// root.
fn not_allowed(paths: Vec<String>, allowed: &[&str]) -> Vec<String> {
    let allowed: BTreeSet<&str> = allowed.iter().copied().collect();
    paths
        .into_iter()
        .filter(|f| !allowed.contains(as_root(f)))
        .collect()
}

#[test]
fn a_file_of_a_module_folder_cites_as_its_root() {
    for (path, root) in [
        ("src/daemon/door/a.rs", "src/daemon/door.rs"),
        ("src/daemon/belt/x/y.rs", "src/daemon/belt.rs"),
        ("src/daemon/prwatch/a.rs", "src/daemon/prwatch.rs"),
        ("src/daemon/prwatch/tests.rs", "src/daemon/prwatch/tests.rs"),
        ("src/daemon/door/x/tests.rs", "src/daemon/door/x/tests.rs"),
        ("src/daemon/door/notes.md", "src/daemon/door/notes.md"),
        ("src/daemon/belt/a.sql", "src/daemon/belt/a.sql"),
        ("src/daemon/other/a.rs", "src/daemon/other/a.rs"),
        ("src/daemon/doors/a.rs", "src/daemon/doors/a.rs"),
        ("src/daemon/door.rs", "src/daemon/door.rs"),
    ] {
        assert_eq!(as_root(path), root, "{path}");
    }
    let paths = [
        "src/daemon/door.rs",
        "src/daemon/door/a.rs",
        "src/daemon/belt/a.rs",
        "src/daemon/door/tests.rs",
        "src/daemon/door/notes.md",
        "src/daemon/other/a.rs",
    ];
    assert_eq!(
        not_allowed(
            paths.iter().map(|p| p.to_string()).collect(),
            &["src/daemon/door.rs"]
        ),
        [
            "src/daemon/belt/a.rs",
            "src/daemon/door/tests.rs",
            "src/daemon/door/notes.md",
            "src/daemon/other/a.rs",
        ]
    );
}

/// The reading sites in `text`: a quoted path into the folder, or the same path put together.
fn sites(text: &str) -> usize {
    let quoted = text
        .match_indices(FOLDER)
        .filter(|(at, _)| {
            text[..*at]
                .trim_end_matches(['.', '/'])
                .ends_with(['"', '\''])
        })
        .count();
    let packed: String = text.split_whitespace().collect();
    quoted
        + packed.matches(r#"join("docs").join("design"#).count()
        + packed.matches(r#""docs"/"design"#).count()
}

/// `text` without its test modules: from `#[cfg(test)]` and `mod ... {` at the margin to the next
/// `}` at the margin, as rustfmt lays them out.
fn outside_test_modules(text: &str) -> String {
    let mut kept = String::new();
    let mut attributed = false;
    let mut inside = false;
    for line in text.lines() {
        if inside {
            inside = line != "}";
        } else if line == "#[cfg(test)]" {
            attributed = true;
        } else if attributed && line.starts_with("mod ") && line.ends_with('{') {
            attributed = false;
            inside = true;
        } else {
            attributed = attributed && line.starts_with("#[");
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

#[test]
fn the_finder_sees_a_read_outside_a_test_module_only() {
    let read = format!("fn f() {{\n    read(\"{FOLDER}/x.md\");\n}}\n");
    let test = format!("#[cfg(test)]\nmod tests {{\n    const P: &str = \"{FOLDER}/x.md\";\n}}\n");
    assert_eq!(sites(&outside_test_modules(&read)), 1);
    assert_eq!(sites(&outside_test_modules(&test)), 0);
    assert_eq!(sites(&outside_test_modules(&format!("{test}{read}"))), 1);
    assert_eq!(sites(&format!("// see {FOLDER}/x.md")), 0);
}

#[test]
fn no_code_outside_a_test_module_opens_a_path_there() {
    let opening: Vec<String> = git_paths(&[
        "ls-files", "-z", "--", "src", "scripts", "tools", "build.rs",
    ])
    .into_iter()
    .filter(|f| [".rs", ".py", ".sh"].iter().any(|e| f.ends_with(e)))
    .filter(|f| {
        let text = fs::read_to_string(root().join(f)).unwrap();
        sites(&outside_test_modules(&text)) > 0
    })
    .collect();
    assert!(opening.is_empty(), "these open {FOLDER}: {opening:?}");
}

/// `link`, written in a file of the folder `dir`, as a path from the repository's root.
fn resolved(dir: &Path, link: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in dir.join(link).components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[test]
fn no_markdown_file_links_into_the_folder() {
    let mut links = Vec::new();
    for file in git_paths(&["ls-files", "-z", "--", "*.md"]) {
        // A file removed and not yet staged is still listed.
        if file.starts_with(FOLDER) || !root().join(&file).exists() {
            continue;
        }
        let text = fs::read_to_string(root().join(&file)).unwrap();
        let dir = Path::new(&file).parent().unwrap();
        for after in text.split("](").skip(1) {
            let link = after.split([')', '#', ' ']).next().unwrap();
            if !link.is_empty() && !link.contains("://") && resolved(dir, link).starts_with(FOLDER)
            {
                links.push(format!("{file}: {link}"));
            }
        }
    }
    assert!(
        links.is_empty(),
        "these link into {FOLDER}; link the records repository instead:\n{}",
        links.join("\n")
    );
}
