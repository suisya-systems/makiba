//! The lines and steps makiba keeps (Issue 1127, slice 1 of Issue 1114): what must not happen
//! (lines L-K and L-N) and the steps decided for a task or a range (S-), each with a statement
//! and what holds it outside the agent. The prose of each row (its history, known limits and
//! choices) is in the records repository, under docs/design/lines.md and docs/design/lines/.
//!
//! An [`Id`] can be made only here, one constant per entry, so a hook that names an id this
//! registry does not hold does not compile.

use crate::base::settings_names as names;
use std::fmt;

/// The three series of ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Series {
    /// `L-K`: a line kept from claude-org-ja and paddock.
    Kept,
    /// `L-N`: a line new in makiba.
    New,
    /// `S-`: a step decided for a task or a range.
    Step,
}

/// Whether an entry is a line (what must not happen) or a step (what was decided).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Line,
    Step,
}

/// The id of a line or a step, such as `L-K3` or `S-21`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id {
    series: Series,
    n: u8,
}

impl Id {
    /// Line or step, read from the series.
    pub fn kind(self) -> Kind {
        match self.series {
            Series::Kept | Series::New => Kind::Line,
            Series::Step => Kind::Step,
        }
    }

    pub fn series(self) -> Series {
        self.series
    }

    pub fn number(self) -> u8 {
        self.n
    }
}

impl Series {
    /// The text an id of this series starts with.
    fn prefix(self) -> &'static str {
        match self {
            Series::Kept => "L-K",
            Series::New => "L-N",
            Series::Step => "S-",
        }
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.series.prefix(), self.n)
    }
}

/// An id equals the text it is written as (`L_K11 == "L-K11"`). It makes no `Id`, so an id the
/// registry does not hold still cannot be named in code.
impl PartialEq<&str> for Id {
    fn eq(&self, other: &&str) -> bool {
        other
            .strip_prefix(self.series.prefix())
            .is_some_and(|n| n == self.n.to_string().as_str())
    }
}

macro_rules! ids {
    ($($name:ident = $series:ident $n:literal,)*) => {
        $(
            #[doc = concat!("The id ", stringify!($name), ".")]
            pub const $name: Id = Id { series: Series::$series, n: $n };
        )*
        /// Every id, in the order of [`ENTRIES`].
        pub const ALL: &[Id] = &[$($name),*];
    };
}

ids! {
    L_K1 = Kept 1,
    L_K2 = Kept 2,
    L_K3 = Kept 3,
    L_K4 = Kept 4,
    L_K5 = Kept 5,
    L_K6 = Kept 6,
    L_K7 = Kept 7,
    L_K8 = Kept 8,
    L_K9 = Kept 9,
    L_K10 = Kept 10,
    L_K11 = Kept 11,
    L_K12 = Kept 12,
    L_K13 = Kept 13,
    L_K14 = Kept 14,
    L_K15 = Kept 15,
    L_K16 = Kept 16,
    L_N1 = New 1,
    L_N2 = New 2,
    L_N3 = New 3,
    L_N4 = New 4,
    L_N5 = New 5,
    L_N6 = New 6,
    L_N7 = New 7,
    L_N8 = New 8,
    L_N9 = New 9,
    S_1 = Step 1,
    S_2 = Step 2,
    S_3 = Step 3,
    S_4 = Step 4,
    S_5 = Step 5,
    S_6 = Step 6,
    S_7 = Step 7,
    S_8 = Step 8,
    S_9 = Step 9,
    S_10 = Step 10,
    S_11 = Step 11,
    S_12 = Step 12,
    S_13 = Step 13,
    S_14 = Step 14,
    S_15 = Step 15,
    S_16 = Step 16,
    S_17 = Step 17,
    S_18 = Step 18,
    S_19 = Step 19,
    S_20 = Step 20,
    S_21 = Step 21,
    S_22 = Step 22,
    S_23 = Step 23,
    S_24 = Step 24,
    S_25 = Step 25,
    S_26 = Step 26,
    S_27 = Step 27,
    S_28 = Step 28,
    S_29 = Step 29,
    S_30 = Step 30,
    S_31 = Step 31,
}

/// What holds a line or a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// A role's settings hold a string equal to `entry` or ending with it, or, when `entry`
    /// starts with `/`, a setting at that JSON pointer.
    Settings {
        file: &'static str,
        entry: &'static str,
    },
    /// `makiba hook <name>`, a hook of the binary.
    Hook(&'static str),
    /// A test file, or a test function in it.
    Test {
        file: &'static str,
        func: Option<&'static str>,
    },
    /// Not held yet: the Issue that will hold it, or, for a step, none (only the brief holds it).
    Open(Option<u32>),
}

impl fmt::Display for Holder {
    /// The reference form the documents use: `hook <name>`, `<file>: <entry>`,
    /// `tests/<file>::<fn>`, `Open: #<n>` or `Open`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Holder::Settings { file, entry } => write!(f, "{file}: {entry}"),
            Holder::Hook(name) => write!(f, "hook {name}"),
            Holder::Test { file, func: None } => write!(f, "{file}"),
            Holder::Test {
                file,
                func: Some(func),
            } => write!(f, "{file}::{func}"),
            Holder::Open(Some(n)) => write!(f, "Open: #{n}"),
            Holder::Open(None) => write!(f, "Open"),
        }
    }
}

/// One line or step: its id, its statement in one sentence, and what holds it.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub id: Id,
    pub statement: &'static str,
    pub holders: &'static [Holder],
}

impl Entry {
    /// Line or step.
    pub fn kind(&self) -> Kind {
        self.id.kind()
    }
}

/// The entry of `id`.
pub fn entry(id: Id) -> &'static Entry {
    ENTRIES
        .iter()
        .find(|e| e.id == id)
        .expect("every id has an entry (tests/lines_registry.rs)")
}

/// The statement of `id`, in one sentence.
pub fn statement(id: Id) -> &'static str {
    entry(id).statement
}

/// Every line and step, in the order of [`ALL`].
pub const ENTRIES: &[Entry] = &[
    Entry {
        id: L_K1,
        statement: "Secrets are not read.",
        holders: &[
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Read(~/.config/makiba/person.key)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Read(~/.config/gh/hosts.yml)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "~/.config/gh/hosts.yml",
            },
            Holder::Test {
                file: "tests/base_denied.rs",
                func: Some(
                    "every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run",
                ),
            },
            Holder::Test {
                file: "tests/launch.rs",
                func: Some(
                    "a_launched_worker_has_its_tags_no_key_in_its_environment_and_its_token_in_its_arguments",
                ),
            },
        ],
    },
    Entry {
        id: L_K2,
        statement: "Only the secretary and makibad write to GitHub.",
        holders: &[
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Bash(git push:*)",
            },
            Holder::Settings {
                file: "roles/curator/settings.json",
                entry: "Bash(git push:*)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Bash(gh api:*)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-push",
            },
            Holder::Settings {
                file: "roles/curator/settings.json",
                entry: "hook deny-push",
            },
            Holder::Hook("deny-push"),
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
            Holder::Test {
                file: "tests/launch.rs",
                func: Some(
                    "a_launched_worker_has_its_tags_no_key_in_its_environment_and_its_token_in_its_arguments",
                ),
            },
            Holder::Test {
                file: "tests/worker_person_config.rs",
                func: Some(
                    "a_worker_sees_the_persons_git_configuration_and_a_github_folder_of_its_own",
                ),
            },
            Holder::Test {
                file: "tests/git_lines_held.rs",
                func: Some("a_workers_settings_deny_reading_the_persons_git_credentials"),
            },
            Holder::Test {
                file: "tests/push_verb.rs",
                func: None,
            },
            // Issue 1575: the pull request opened after a first push, one attempt a branch.
            Holder::Test {
                file: "tests/push_opens_pr.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/merge_act.rs",
                func: None,
            },
            Holder::Hook("merge-gate"),
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("a_workers_settings_hold_the_strict_list_and_exactly_the_projects_host"),
            },
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("a_github_host_is_refused_at_registration_and_after"),
            },
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("an_agent_key_cannot_change_the_list"),
            },
        ],
    },
    Entry {
        id: L_K3,
        statement: "No history destruction or skipped verification.",
        holders: &[
            Holder::Hook("deny-dangerous-git"),
            Holder::Hook("deny-no-verify"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-dangerous-git",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-no-verify-code-run",
            },
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook deny-dangerous-git",
            },
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook deny-no-verify",
            },
            Holder::Settings {
                file: "roles/curator/settings.json",
                entry: "hook deny-no-verify",
            },
            Holder::Hook("deny-no-verify-code-run"),
            Holder::Hook("prepare-commit-msg"),
            Holder::Test {
                file: "tests/commit_flag_git_side.rs",
                func: Some("in_a_prepared_worktree_the_flag_is_refused_in_each_spelling"),
            },
            Holder::Test {
                file: "tests/commit_flag_git_side.rs",
                func: Some(
                    "the_workers_bash_hook_lets_a_commit_message_holding_the_flags_letters_through",
                ),
            },
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
            Holder::Test {
                file: "tests/push_verb.rs",
                func: None,
            },
            // Issue 242: the ruleset on the default branch, applied by the person; makibad
            // tells and shows while it lacks a rule.
            Holder::Test {
                file: "tests/history_ruleset.rs",
                func: Some("a_default_branch_without_the_history_rules_is_told_once_and_shown"),
            },
            Holder::Test {
                file: "tests/workplace_own_git.rs",
                func: Some(
                    "a_code_run_has_a_repository_of_its_own_and_its_commit_still_reaches_the_remote",
                ),
            },
            // Issue 1100: a worker's own uncommitted work, held without reading the command.
            Holder::Test {
                file: "tests/worktree_snapshot.rs",
                func: Some(
                    "a_wrapped_checkout_and_delete_in_the_worktree_lose_nothing_the_snapshot_holds",
                ),
            },
            Holder::Test {
                file: "tests/worktree_snapshot.rs",
                func: Some("makibad_takes_snapshots_on_its_own_and_stops_its_thread"),
            },
            Holder::Test {
                file: "tests/git_lines_held.rs",
                func: Some("a_code_launchs_settings_deny_writing_the_clones_git_config"),
            },
            Holder::Hook("prepare-commit-msg"),
            Holder::Hook("deny-no-verify-code-run"),
            Holder::Hook("deny-no-verify"),
            Holder::Test {
                file: "tests/rebase_continue_flag.rs",
                func: Some(
                    "a_step_git_commits_with_the_flag_is_refused_naming_merge_and_a_resolved_merge_commits",
                ),
            },
            Holder::Test {
                file: "tests/push_secret_scan.rs",
                func: Some(
                    "a_token_committed_without_a_hook_is_refused_and_nothing_reaches_the_remote",
                ),
            },
        ],
    },
    Entry {
        id: L_K4,
        statement: "A worker writes only its worktree, plus what is assigned to it.",
        holders: &[
            Holder::Hook("worker-boundary"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook worker-boundary",
            },
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
            Holder::Test {
                file: "tests/task_settings_shape.rs",
                func: Some("the_settings_and_the_launch_written_for_a_run_have_their_shape"),
            },
            Holder::Test {
                file: "tests/run_tmp_dir.rs",
                func: Some(
                    "a_prepared_run_has_a_temporary_folder_of_its_own_in_its_write_surface_and_environment",
                ),
            },
            Holder::Test {
                file: "tests/run_tmp_dir.rs",
                func: Some("close_removes_the_runs_temporary_folder"),
            },
            Holder::Test {
                file: "tests/claude_shared_tmp.rs",
                func: Some(
                    "the_settings_of_a_prepared_run_deny_claude_codes_own_folder_in_the_shared_temporary_folder",
                ),
            },
            // Issue 2517: every path a Codex worker's patch names, before the patch runs.
            Holder::Test {
                file: "tests/apply_patch_hooks_2517.rs",
                func: Some("a_patch_that_names_one_path_outside_the_worktree_is_refused_whole"),
            },
        ],
    },
    Entry {
        id: L_K5,
        statement: "No agent edits its own or another agent's settings.",
        holders: &[
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Edit(.claude/settings*.json)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Edit(.mcp.json)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Edit(~/.claude/settings.json)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "Edit(~/.local/share/makiba/**)",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "~/.local/share/makiba",
            },
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "Edit(~/.local/share/makiba/**)",
            },
            Holder::Hook("worker-boundary"),
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
            Holder::Test {
                file: "tests/worktree_mcp_json_deny.rs",
                func: Some(
                    "the_settings_written_for_a_run_deny_a_write_of_mcp_json_in_its_worktree",
                ),
            },
        ],
    },
    Entry {
        id: L_K6,
        statement: "No recursive delete of worker folders.",
        holders: &[
            Holder::Hook("deny-workers-delete"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-workers-delete",
            },
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook deny-workers-delete",
            },
            Holder::Settings {
                file: "roles/curator/settings.json",
                entry: "hook deny-workers-delete",
            },
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
            Holder::Test {
                file: "tests/task_settings_shape.rs",
                func: Some("the_settings_and_the_launch_written_for_a_run_have_their_shape"),
            },
            Holder::Test {
                file: "tests/run_tmp_dir.rs",
                func: Some(
                    "the_settings_of_a_prepared_run_allow_no_write_to_the_shared_temporary_folder",
                ),
            },
            Holder::Test {
                file: "tests/run_tmp_dir.rs",
                func: Some("no_run_can_write_another_runs_temporary_folder"),
            },
            Holder::Test {
                file: "tests/claude_shared_tmp.rs",
                func: Some(
                    "the_settings_of_a_prepared_run_deny_claude_codes_own_folder_in_the_shared_temporary_folder",
                ),
            },
            Holder::Open(Some(243)),
            // Issue 1100: the worker's own worktree, held without reading the command.
            Holder::Test {
                file: "tests/worktree_snapshot.rs",
                func: Some(
                    "a_wrapped_checkout_and_delete_in_the_worktree_lose_nothing_the_snapshot_holds",
                ),
            },
            Holder::Test {
                file: "tests/worktree_snapshot.rs",
                func: Some("the_snapshot_store_is_outside_the_workers_write_surface"),
            },
        ],
    },
    Entry {
        id: L_K7,
        statement: "Sandboxed Bash reaches only allowlisted hosts and does not fall back.",
        holders: &[
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "/sandbox/enabled",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "/sandbox/failIfUnavailable",
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "/sandbox/allowUnsandboxedCommands",
            },
            Holder::Test {
                file: "tests/base_denied.rs",
                func: Some(
                    "every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run",
                ),
            },
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("a_workers_settings_hold_the_strict_list_and_exactly_the_projects_host"),
            },
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("with_no_host_listed_the_list_is_empty_and_strict"),
            },
        ],
    },
    Entry {
        id: L_K8,
        statement: "Subagents run in the background.",
        holders: &[
            Holder::Hook("deny-foreground-subagent"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-foreground-subagent",
            },
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook deny-foreground-subagent",
            },
            Holder::Settings {
                file: "roles/curator/settings.json",
                entry: "hook deny-foreground-subagent",
            },
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
        ],
    },
    Entry {
        id: L_K9,
        statement: "A merge needs CI on the exact head and the acceptance gate.",
        holders: &[
            Holder::Test {
                file: "tests/test_acceptance_check.py",
                func: None,
            },
            Holder::Test {
                file: "tests/gate_without_ci.rs",
                func: Some("under_acceptance_the_person_alone_lands_a_pull_request_without_ci"),
            },
            Holder::Test {
                file: "tests/gate_without_ci.rs",
                func: Some("under_human_the_person_alone_lands_a_pull_request_without_ci"),
            },
            Holder::Test {
                file: "tests/gate_without_ci.rs",
                func: Some("a_repository_that_had_ci_on_any_pull_request_keeps_todays_rules"),
            },
            Holder::Test {
                file: "tests/gate_without_ci.rs",
                func: Some("a_workflow_at_the_base_or_at_the_head_is_refused"),
            },
            Holder::Test {
                file: "tests/merge_act.rs",
                func: Some("an_allowed_merge_is_run_by_makibad_at_the_judged_head"),
            },
            Holder::Test {
                file: "tests/merge_act.rs",
                func: Some("a_refused_merge_sends_nothing"),
            },
            Holder::Test {
                file: "tests/merge_act.rs",
                func: Some("an_attempt_of_an_earlier_start_is_reconciled_and_not_sent_again"),
            },
            Holder::Hook("merge-gate"),
            Holder::Test {
                file: "tests/merge_gate_no_form.rs",
                func: Some("the_former_allowed_form_is_refused_naming_the_verb"),
            },
            Holder::Test {
                file: "tests/merge_gate_no_form.rs",
                func: Some("the_enqueue_mutation_is_refused_naming_the_verb"),
            },
            Holder::Test {
                file: "tests/secretary_pull_2733.rs",
                func: Some("no_call_reaches_a_merge_an_enqueue_an_approval_or_marking_ready"),
            },
            Holder::Test {
                file: "tests/test_ci_merge_group.py",
                func: None,
            },
            Holder::Test {
                file: "tests/pr_open_test_commit.rs",
                func: Some("a_head_past_the_test_commit_with_no_failed_run_is_refused"),
            },
            Holder::Test {
                file: "tests/pr_open_test_commit.rs",
                func: Some("a_push_past_the_test_commit_with_no_failed_run_is_refused"),
            },
            Holder::Test {
                file: "tests/pr_open_test_commit.rs",
                func: Some("an_update_past_the_test_commit_waits_for_its_failed_run"),
            },
            Holder::Hook("commit-msg"),
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("a_test_commit_with_a_blank_line_before_co_authored_by_is_refused"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("a_declared_test_calling_run_until_directly_is_refused"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("a_declared_path_the_commit_does_not_change_is_refused"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("a_spaced_key_is_checked_too"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("a_project_prepare_commit_msg_hook_refuses_a_test_commit"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("an_ordinary_commit_is_untouched"),
            },
            Holder::Test {
                file: "tests/test_commit_hook_more.rs",
                func: Some("a_project_commit_msg_hook_refuses_a_test_commit"),
            },
            Holder::Test {
                file: "tests/test_commit_hook_more.rs",
                func: Some("a_message_only_amend_is_refused_and_the_named_remedy_passes"),
            },
            Holder::Test {
                file: "tests/test_commit_hook_more.rs",
                func: Some("a_declared_path_the_gate_rejects_is_refused"),
            },
            Holder::Test {
                file: "tests/test_commit_hook_more.rs",
                func: Some("another_projects_test_that_says_daemon_passes"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("a_key_line_below_a_hand_written_scissors_line_is_refused"),
            },
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: Some("gits_own_scissors_block_from_the_editor_is_cut"),
            },
            Holder::Test {
                file: "tests/test_commit_hook_translated_verbose.rs",
                func: Some("a_translated_gits_verbose_diff_is_not_counted"),
            },
        ],
    },
    Entry {
        id: L_K10,
        statement: "A worker's review by a second reader goes through its gate, a bounded number of times.",
        holders: &[
            Holder::Test {
                file: "tests/review_unread_head.rs",
                func: Some("a_new_head_is_read_once_after_the_allowance_is_spent"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("a_review_within_the_allowance_runs_and_is_counted"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("a_review_over_the_allowance_is_refused_and_recorded"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("a_worker_cannot_raise_its_own_allowance"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("the_secretary_raises_the_design_allowance_by_kind"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("the_fallback_reader_is_used_and_named"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("neither_reader_gives_not_established"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("findings_without_a_read_are_not_established"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("the_reader_sees_the_committed_head_not_the_worktree"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("an_answer_with_the_person_key_is_withheld"),
            },
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("report_done_is_refused_while_the_last_diff_review_found_a_blocker"),
            },
            Holder::Test {
                file: "tests/review_record.rs",
                func: Some("a_done_report_without_a_review_records_none"),
            },
            Holder::Test {
                file: "tests/review_record.rs",
                func: Some("a_done_report_after_a_later_commit_records_the_review_stale"),
            },
            Holder::Test {
                file: "tests/merge_approve.rs",
                func: Some(
                    "under_human_nothing_lands_until_the_persons_key_approves_the_printed_entry",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some(
                    "the_336_case_round_fixes_after_the_reviewed_head_are_refused_under_human",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some(
                    "a_head_after_the_reviewed_one_is_refused_under_acceptance_naming_the_unread_commits",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some("a_commit_that_reverts_the_change_after_the_reviewed_head_is_refused"),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some("a_merge_of_the_base_with_a_conflict_resolved_is_refused"),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some("the_reviewed_head_is_allowed_under_human"),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some(
                    "a_clean_merge_of_the_base_after_the_reviewed_head_is_allowed_under_human",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_head.rs",
                func: Some("the_hook_refuses_a_stale_head_under_human_instead_of_asking"),
            },
            Holder::Test {
                file: "tests/gate_review_code_noread.rs",
                func: Some(
                    "a_headless_attempt_after_the_reviewed_code_head_does_not_hide_it_under_human",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_code_noread.rs",
                func: Some(
                    "a_headless_attempt_after_the_reviewed_code_head_does_not_hide_it_under_acceptance",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_code_noread.rs",
                func: Some(
                    "a_round_that_read_nothing_at_the_code_head_does_not_replace_the_reviewed_one",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_code_noread.rs",
                func: Some("a_headless_attempt_at_the_reviewed_code_head_stays_not_established"),
            },
            Holder::Test {
                file: "tests/gate_review_code_noread.rs",
                func: Some(
                    "a_headless_attempt_after_a_clean_merge_of_the_base_keeps_the_carried_review",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_docs.rs",
                func: Some("a_docs_only_head_after_the_reviewed_one_is_refused_under_acceptance"),
            },
            Holder::Test {
                file: "tests/gate_review_docs.rs",
                func: Some("a_docs_only_head_after_the_reviewed_one_is_refused_under_human"),
            },
            Holder::Test {
                file: "tests/gate_review_docs.rs",
                func: Some("a_docs_only_pr_at_the_reviewed_head_is_allowed"),
            },
            Holder::Test {
                file: "tests/gate_review_docs.rs",
                func: Some("a_docs_only_pr_of_a_task_with_no_diff_review_is_allowed"),
            },
            Holder::Test {
                file: "tests/gate_review_docs.rs",
                func: Some("a_clean_merge_of_the_base_after_the_reviewed_docs_head_is_allowed"),
            },
            Holder::Test {
                file: "tests/gate_review_docs.rs",
                func: Some(
                    "a_headless_review_attempt_after_the_reviewed_docs_head_does_not_hide_it",
                ),
            },
            Holder::Test {
                file: "tests/gate_review_state.rs",
                func: Some("a_head_with_no_review_is_refused_under_acceptance"),
            },
            Holder::Test {
                file: "tests/gate_review_state.rs",
                func: Some("a_stale_review_is_refused_under_acceptance"),
            },
            Holder::Test {
                file: "tests/gate_review_state.rs",
                func: Some("a_review_not_established_is_refused_and_says_why"),
            },
            Holder::Test {
                file: "tests/gate_review_state.rs",
                func: Some("a_head_with_a_passed_review_is_named"),
            },
            Holder::Test {
                file: "tests/gate_review_state.rs",
                func: Some("under_human_the_person_decides_and_the_gate_warns"),
            },
            Holder::Test {
                file: "tests/review_read_proof.rs",
                func: Some("a_reader_that_opened_nothing_of_the_change_is_not_passed"),
            },
            Holder::Test {
                file: "tests/review_read_proof.rs",
                func: Some("a_reader_that_opened_a_changed_file_is_passed"),
            },
            Holder::Test {
                file: "tests/review_read_proof.rs",
                func: Some("the_fallback_reader_is_held_to_the_same_rule"),
            },
            Holder::Test {
                file: "tests/review_read_proof.rs",
                func: Some("a_design_review_must_open_the_note"),
            },
            Holder::Test {
                file: "tests/review_read_boundary.rs",
                func: Some("the_other_reader_runs_inside_the_boundary_and_sees_only_its_round"),
            },
            Holder::Test {
                file: "tests/review_read_boundary.rs",
                func: Some("the_fallback_reader_runs_inside_the_boundary_too"),
            },
            Holder::Test {
                file: "tests/review_read_boundary.rs",
                func: Some("without_a_usable_boundary_no_reader_runs"),
            },
            Holder::Test {
                file: "tests/review_home_install.rs",
                func: Some("a_reader_under_a_home_in_a_system_folder_is_given_back"),
            },
            Holder::Test {
                file: "tests/review_home_install.rs",
                func: Some("a_reader_under_a_linked_home_in_a_system_folder_is_given_back"),
            },
            Holder::Test {
                file: "tests/review_home_install.rs",
                func: Some("an_npm_reader_under_a_home_in_a_system_folder_is_given_back"),
            },
            Holder::Test {
                file: "tests/review_home_install.rs",
                func: Some("a_reader_under_a_hidden_home_is_shown_no_more_than_under_any_home"),
            },
            Holder::Test {
                file: "tests/review_home_install.rs",
                func: Some("a_reader_in_the_system_folder_is_still_given_by_it"),
            },
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("a_workers_settings_hold_the_strict_list_and_exactly_the_projects_host"),
            },
        ],
    },
    Entry {
        id: L_K11,
        statement: "A hook that cannot read its input refuses.",
        holders: &[
            // Issue 2585: one that cannot run at all refuses by the settings, on every
            // `PreToolUse` hook; the first of each role stands for them here.
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "/hooks/PreToolUse/0/hooks/0/onFailure",
            },
            Holder::Settings {
                file: "roles/curator/settings.json",
                entry: "/hooks/PreToolUse/0/hooks/0/onFailure",
            },
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "/hooks/PreToolUse/0/hooks/0/onFailure",
            },
            Holder::Test {
                file: "tests/role_settings.rs",
                func: Some("the_cases_of_the_carried_hook_tests_pass"),
            },
            Holder::Test {
                file: "tests/base_denied.rs",
                func: Some("the_hook_refuses_empty_and_malformed_input"),
            },
            // Issue 2088: merge-gate's refusals of the frame show no known private string, and
            // withhold the command when the list cannot be read in time.
            Holder::Test {
                file: "tests/hook_frame_redact_2088.rs",
                func: Some("a_frame_refusal_of_merge_gate_shows_no_known_value"),
            },
            Holder::Test {
                file: "tests/hook_frame_redact_2088.rs",
                func: Some("an_unreadable_list_withholds_a_frame_refusal"),
            },
            Holder::Test {
                file: "tests/hook_frame_redact_2088.rs",
                func: Some("a_stalled_list_read_withholds_a_frame_refusal_in_time"),
            },
        ],
    },
    Entry {
        id: L_K12,
        statement: "No secrets enter git history.",
        holders: &[
            Holder::Hook("pre-commit"),
            Holder::Hook("pre-merge-commit"),
            Holder::Hook("pre-applypatch"),
            Holder::Hook("commit-msg"),
            Holder::Hook("applypatch-msg"),
            Holder::Test {
                file: "tests/secret_scan.rs",
                func: Some("a_commit_adding_a_token_shaped_line_is_refused_in_a_prepared_worktree"),
            },
            Holder::Test {
                file: "tests/secret_scan.rs",
                func: Some("the_hooks_path_is_absolute_outside_the_worktree_and_denied_for_write"),
            },
            Holder::Test {
                file: "tests/secret_scan.rs",
                func: Some("a_missing_scanner_refuses_the_commit_and_names_its_path"),
            },
            Holder::Hook("prepare-commit-msg"),
            Holder::Hook("deny-no-verify-code-run"),
            Holder::Test {
                file: "tests/project_hooks.rs",
                func: Some(
                    "a_project_pre_commit_hook_runs_after_the_scan_and_a_secret_is_refused_before_it",
                ),
            },
            Holder::Test {
                file: "tests/project_hooks.rs",
                func: Some("a_secret_a_project_hook_stages_is_refused_by_the_second_scan"),
            },
            Holder::Test {
                file: "tests/project_hooks.rs",
                func: Some("the_push_verb_runs_no_project_hook"),
            },
            Holder::Test {
                file: "tests/project_hooks.rs",
                func: Some("the_merge_gates_fetch_runs_no_project_hook"),
            },
            Holder::Test {
                file: "tests/push_secret_scan.rs",
                func: Some(
                    "a_token_committed_without_a_hook_is_refused_and_nothing_reaches_the_remote",
                ),
            },
            Holder::Test {
                file: "tests/push_secret_scan.rs",
                func: Some("a_token_in_a_commit_message_is_refused"),
            },
            Holder::Test {
                file: "tests/push_secret_scan.rs",
                func: Some("an_update_that_would_send_a_token_is_refused"),
            },
        ],
    },
    Entry {
        id: L_K13,
        // Issue 2812: the commit hook is an early stop for the second sentence, not its holder.
        statement: "No commit is made, and no declared test is pushed, before the design of a design-first task is approved. No declared test is pushed before that of a task whose kept change touches the hold list. No commit that touches the hold list is pushed before that of its task, unless it changes makiba's lists alone, which the merge gate puts to the person. Nothing of a task that a triage lane started from an Issue with the stop line decision is pushed before the person's own yes to its design.",
        holders: &[
            Holder::Test {
                file: "tests/lane_decision_2932.rs",
                func: Some("nothing_of_it_is_pushed_before_the_persons_yes"),
            },
            Holder::Test {
                file: "tests/lane_decision_2932.rs",
                func: Some("only_the_persons_own_yes_opens_it"),
            },
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: Some(
                    "the_333_sequence_a_test_commit_before_the_designs_approval_is_refused_at_the_push",
                ),
            },
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: Some("a_design_first_task_with_no_design_entry_is_refused"),
            },
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: Some("the_secretarys_yes_is_not_the_persons_approval"),
            },
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: Some("a_task_not_marked_design_first_is_not_affected"),
            },
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: Some("a_design_first_branch_without_a_test_commit_goes"),
            },
            Holder::Hook("commit-msg"),
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: Some("the_commit_hook_refuses_a_test_commit_until_the_persons_yes"),
            },
            Holder::Test {
                file: "tests/design_commit_order_2463.rs",
                func: Some(
                    "a_commit_while_the_design_waits_is_refused_and_the_test_commit_comes_first",
                ),
            },
            Holder::Test {
                file: "tests/trust_design_hold_2812.rs",
                func: Some("a_kept_change_of_the_hold_list_waits_for_the_persons_yes"),
            },
            Holder::Test {
                file: "tests/trust_design_hold_2812.rs",
                func: Some("a_change_never_kept_is_refused_at_the_push_and_the_update"),
            },
            Holder::Test {
                file: "tests/trust_design_hold_2812.rs",
                func: Some("a_held_file_changed_and_put_back_is_refused"),
            },
            Holder::Test {
                file: "tests/trust_design_hold_2812.rs",
                func: Some("a_list_changed_and_put_back_is_refused"),
            },
        ],
    },
    Entry {
        id: L_K14,
        statement: "No string makibad knows to be private to the person's machine reaches the remote by its push, in a file, a path, a commit message or the branch name.",
        holders: &[
            Holder::Test {
                file: "tests/private_strings_2010.rs",
                func: Some(
                    "the_list_is_derived_at_launch_outside_the_worktree_and_denied_for_write",
                ),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some(
                    "a_commit_adding_the_home_path_is_refused_and_nothing_reaches_the_remote",
                ),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_commit_message_holding_the_email_is_refused"),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_branch_name_holding_the_user_name_is_refused_before_any_fetch"),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some(
                    "an_occurrence_the_remote_already_tracks_is_not_refused_on_an_unrelated_commit_or_a_rename",
                ),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_merge_bringing_an_occurrence_one_side_holds_is_not_refused"),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_file_named_after_a_known_value_is_refused_and_shown_redacted"),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_missing_list_refuses_the_push"),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_gitlink_named_after_a_known_value_is_refused"),
            },
            Holder::Test {
                file: "tests/push_private_strings_2010.rs",
                func: Some("a_failed_refresh_at_start_refuses_every_push_even_with_a_stale_list"),
            },
            Holder::Test {
                file: "tests/private_repo_names_2051.rs",
                func: Some(
                    "private_and_unreadable_repositories_are_listed_and_public_ones_are_not",
                ),
            },
            Holder::Test {
                file: "tests/private_repo_names_2051.rs",
                func: Some("a_commit_adding_a_private_name_is_refused_and_the_name_not_shown"),
            },
            Holder::Test {
                file: "tests/private_repo_names_2051.rs",
                func: Some("swapping_one_private_name_for_another_is_refused"),
            },
            Holder::Test {
                file: "tests/private_repo_names_2051.rs",
                func: Some("a_list_that_cannot_be_written_refuses_the_push_until_it_is"),
            },
            Holder::Test {
                file: "tests/private_repo_names_2051.rs",
                func: Some("a_repository_turned_private_is_listed_and_refused"),
            },
            Holder::Test {
                file: "tests/private_repo_names_2051.rs",
                func: Some("a_restart_lists_by_the_recorded_readings"),
            },
            // Issue 2052: the code run's git hooks refuse the same at the commit.
            Holder::Hook("pre-commit"),
            Holder::Hook("pre-merge-commit"),
            Holder::Hook("pre-applypatch"),
            Holder::Hook("commit-msg"),
            Holder::Hook("applypatch-msg"),
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("pre_commit_refuses_a_staged_file_or_path_adding_a_known_value"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("a_change_that_raises_no_count_commits"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("commit_msg_refuses_a_message_holding_a_known_value"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some(
                    "an_automatic_merge_of_divergent_branches_is_checked_against_both_parents",
                ),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("a_project_hook_staging_during_a_merge_does_not_change_what_is_checked"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("a_merge_concluded_by_git_commit_is_checked_against_both_parents"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("git_am_refuses_a_patch_adding_a_value_and_a_message_holding_one"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("a_token_refusal_shows_no_known_value"),
            },
            Holder::Test {
                file: "tests/commit_private_strings_2052.rs",
                func: Some("a_list_that_is_not_the_list_refuses_and_an_absent_one_refuses_nothing"),
            },
        ],
    },
    Entry {
        id: L_K15,
        statement: "No string makibad knows to be private to the person's machine is added to the curator's curated notes or skill-candidates.md by its file tools.",
        holders: &[
            Holder::Hook("worker-boundary"),
            Holder::Test {
                file: "tests/curator_private_strings_2050.rs",
                func: Some(
                    "a_write_adding_the_home_path_to_a_curated_note_is_refused_naming_the_kind",
                ),
            },
            Holder::Test {
                file: "tests/curator_private_strings_2050.rs",
                func: Some("every_file_tool_is_checked_on_skill_candidates_and_curated"),
            },
            Holder::Test {
                file: "tests/curator_private_strings_2050.rs",
                func: Some("a_missing_list_refuses_a_curated_write_only"),
            },
            Holder::Test {
                file: "tests/curator_private_strings_2050.rs",
                func: Some("a_write_through_a_link_is_refused"),
            },
        ],
    },
    Entry {
        id: L_K16,
        statement: "The door records no `dispatch` brief and no `range` brief head holding a known private string, the name of the named project's own repository aside: an allowed caller has nothing recorded, and a refused caller's record leaves the text out.",
        holders: &[
            Holder::Test {
                file: "tests/range_brief_head_private_strings_2085.rs",
                func: Some("a_brief_head_holding_the_home_path_is_refused_and_nothing_is_recorded"),
            },
            Holder::Test {
                file: "tests/range_brief_head_private_strings_2085.rs",
                func: Some("a_refused_callers_record_does_not_hold_the_brief_head"),
            },
            Holder::Test {
                file: "tests/dispatch_private_strings_2049.rs",
                func: Some("a_refused_callers_record_does_not_hold_the_brief"),
            },
            Holder::Test {
                file: "tests/dispatch_private_strings_2049.rs",
                func: Some("a_brief_holding_the_home_path_is_refused_and_nothing_is_recorded"),
            },
            Holder::Test {
                file: "tests/dispatch_private_strings_2049.rs",
                func: Some("a_brief_holding_the_email_is_refused_and_nothing_is_recorded"),
            },
            Holder::Test {
                file: "tests/dispatch_private_strings_2049.rs",
                func: Some("without_a_list_the_door_derives_it_and_refuses_when_it_cannot"),
            },
        ],
    },
    Entry {
        id: L_N1,
        statement: "No agent writes the base's trusted code.",
        holders: &[
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::EDIT_CORE_CONFIG,
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::EDIT_APP_CONFIG,
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::CORE_CONFIG,
            },
            Holder::Test {
                file: "tests/base_denied.rs",
                func: Some(
                    "every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run",
                ),
            },
        ],
    },
    Entry {
        id: L_N2,
        statement: "A worker cannot reach the base's API at all.",
        holders: &[
            Holder::Hook("deny-base"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::DENY_CLIENT,
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-base",
            },
            Holder::Test {
                file: "tests/base_denied.rs",
                func: Some(
                    "the_hook_refuses_the_command_bare_by_path_and_behind_env_and_passes_a_mention",
                ),
            },
            Holder::Test {
                file: "tests/launch.rs",
                func: Some(
                    "a_launched_worker_has_its_tags_no_key_in_its_environment_and_its_token_in_its_arguments",
                ),
            },
        ],
    },
    Entry {
        id: L_N3,
        statement: "A worker's prompt is answered only after a fresh screen read matched it.",
        holders: &[
            Holder::Test {
                file: "tests/claude_code_argv.rs",
                func: Some("workers_and_the_curator_start_in_auto_permission_mode"),
            },
            Holder::Test {
                file: "tests/startup_dialog.rs",
                func: Some(
                    "the_same_dialog_with_one_option_line_reworded_is_not_answered_and_the_launch_fails",
                ),
            },
            Holder::Test {
                file: "tests/startup_dialog.rs",
                func: Some("no_key_is_ever_sent_to_a_terminal_that_has_a_status"),
            },
            Holder::Test {
                file: "tests/prompt_relay.rs",
                func: Some(
                    "a_prompt_answered_yes_receives_exactly_one_key_and_the_agent_continues",
                ),
            },
            Holder::Test {
                file: "tests/prompt_relay.rs",
                func: Some(
                    "a_prompt_whose_text_changed_since_it_was_recorded_is_stale_and_gets_no_key",
                ),
            },
            Holder::Test {
                file: "tests/prompt_relay.rs",
                func: Some(
                    "a_prompt_the_module_does_not_recognize_is_a_question_with_the_screen_and_gets_no_key",
                ),
            },
        ],
    },
    Entry {
        id: L_N4,
        statement: "A worker's environment carries none of the secretary's session secrets.",
        holders: &[Holder::Test {
            file: "tests/launch.rs",
            func: Some(
                "a_launched_worker_has_its_tags_no_key_in_its_environment_and_its_token_in_its_arguments",
            ),
        }],
    },
    Entry {
        id: L_N5,
        statement: "A worker ends only when the secretary has its report, or a person says so.",
        holders: &[
            Holder::Test {
                file: "tests/close_gate.rs",
                func: Some("close_before_any_report_is_a_conflict_and_nothing_is_ended"),
            },
            Holder::Test {
                file: "tests/close_gate.rs",
                func: Some(
                    "close_abandon_before_a_report_is_accepted_and_the_run_becomes_abandoned",
                ),
            },
            Holder::Test {
                file: "tests/close_accepted_limit.rs",
                func: Some(
                    "a_merged_run_with_an_accepted_blocker_closes_completed_and_shows_the_limit",
                ),
            },
            Holder::Test {
                file: "tests/close_accepted_limit.rs",
                func: Some("without_the_persons_acceptance_the_close_is_refused"),
            },
            Holder::Test {
                file: "tests/close_abandon_yes_2045.rs",
                func: Some(
                    "the_secretarys_abandon_without_the_persons_yes_is_refused_and_nothing_is_ended",
                ),
            },
            Holder::Test {
                file: "tests/close_abandon_yes_2045.rs",
                func: Some(
                    "the_secretarys_abandon_with_the_persons_recorded_yes_closes_the_run_abandoned",
                ),
            },
            Holder::Test {
                file: "tests/close_abandon_yes_2045.rs",
                func: Some(
                    "the_abandon_question_is_answered_by_the_person_alone_and_wakes_no_worker",
                ),
            },
        ],
    },
    Entry {
        id: L_N6,
        statement: "Workers survive a renewal or crash of the secretary.",
        holders: &[
            Holder::Test {
                file: "tests/renew.rs",
                func: Some("a_renewal_replaces_the_secretary_and_nothing_else"),
            },
            Holder::Open(Some(2046)),
        ],
    },
    Entry {
        id: L_N7,
        statement: "makiba never stops or restarts the base on its own.",
        holders: &[
            Holder::Test {
                file: "tests/down_cli.rs",
                func: Some("down_refuses_inside_an_agent_and_bad_arguments"),
            },
            Holder::Test {
                file: "tests/base_upgrade.rs",
                func: Some("no_at_s2_stops_nothing"),
            },
            Holder::Test {
                file: "tests/up_core_environment.rs",
                func: Some("a_core_started_without_makibas_environment_is_refused"),
            },
            Holder::Test {
                file: "tests/up_replace_empty_core.rs",
                func: Some("a_core_listing_a_terminal_is_refused_and_kept"),
            },
            Holder::Open(Some(2046)),
        ],
    },
    Entry {
        id: L_N8,
        statement: "Only the dispatcher writes the state; every other id speaks only as itself.",
        holders: &[
            Holder::Test {
                file: "tests/door.rs",
                func: Some("the_persons_command_does_not_use_the_database_and_the_daemon_does"),
            },
            Holder::Test {
                file: "tests/door.rs",
                func: Some(
                    "send_from_a_process_that_cannot_read_the_database_still_stores_the_message",
                ),
            },
            Holder::Test {
                file: "tests/door.rs",
                func: Some("the_sender_is_the_id_bound_to_the_key"),
            },
        ],
    },
    Entry {
        id: L_N9,
        statement: "Workers do not read the base's state or the window's files.",
        holders: &[
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::READ_CORE_STATE,
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::READ_APP_CONFIG,
            },
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: names::CORE_STATE,
            },
            Holder::Test {
                file: "tests/base_denied.rs",
                func: Some(
                    "every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run",
                ),
            },
        ],
    },
    Entry {
        id: S_1,
        statement: "The worker asks before it runs the full suite.",
        holders: &[
            Holder::Hook("full-suite"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook full-suite",
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("the_hook_refuses_the_full_suite_without_the_grant"),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some(
                    "the_hook_passes_the_full_suite_while_the_grant_is_held_and_refuses_it_after",
                ),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("the_hook_refuses_where_it_cannot_read_the_task"),
            },
        ],
    },
    Entry {
        id: S_2,
        statement: "One full suite at a time.",
        holders: &[
            Holder::Hook("full-suite"),
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("a_second_grant_is_refused_while_one_is_held"),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("the_grant_ends_at_the_holders_report_and_the_next_is_granted"),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("a_grant_held_survives_a_restart"),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("a_running_suite_holds_the_grant_past_its_release"),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("a_worker_releases_only_its_own_and_the_secretary_releases_any"),
            },
            Holder::Test {
                file: "tests/suite_grant.rs",
                func: Some("a_failed_runs_grant_ends_unless_its_suite_still_runs"),
            },
        ],
    },
    Entry {
        id: S_3,
        statement: "A task starts from the newest origin/main, and its first report says the sha.",
        holders: &[
            Holder::Test {
                file: "tests/review_record.rs",
                func: Some("a_code_runs_start_report_names_the_head_of_its_work_tree"),
            },
            Holder::Test {
                file: "tests/review_record.rs",
                func: Some(
                    "a_start_report_is_refused_when_the_head_does_not_hold_the_dispatch_base",
                ),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_4,
        statement: "A task whose brief asks for a design has it reviewed before code, again after each Blocker or Major, three rounds without asking.",
        holders: &[
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("a_review_over_the_allowance_is_refused_and_recorded"),
            },
            Holder::Test {
                file: "tests/design_rounds_1651.rs",
                func: Some("three_design_rounds_run_without_asking_and_a_fourth_does_not"),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_5,
        statement: "The declared test is not committed before its design is approved.",
        holders: &[
            Holder::Test {
                file: "tests/design_first_push.rs",
                func: None,
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_6,
        statement: "The declared test is the branch's first commit, alone, with its Acceptance-Test trailer.",
        holders: &[
            Holder::Test {
                file: "tests/acceptance_gate.rs",
                func: None,
            },
            Holder::Hook("commit-msg"),
            Holder::Test {
                file: "tests/test_commit_hook.rs",
                func: None,
            },
        ],
    },
    Entry {
        id: S_7,
        statement: "The fix does not change the declared test or the test helpers.",
        holders: &[Holder::Test {
            file: "tests/acceptance_gate.rs",
            func: None,
        }],
    },
    Entry {
        id: S_8,
        statement: "The test commit is pushed alone and seen to fail in CI before the fix.",
        holders: &[
            Holder::Test {
                file: "tests/pr_open_test_commit.rs",
                func: Some("a_head_past_the_test_commit_with_no_failed_run_is_refused"),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_9,
        statement: "A change to an existing test, .github/, a script, the merge gate, the acceptance checker or the language check is asked first.",
        holders: &[
            Holder::Test {
                file: "tests/acceptance_gate.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/gate_helper_change.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/gate_design_tests_approval.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/gate_test_commit_edits_existing.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/phase_setting_1535.rs",
                func: None,
            },
            // Its existing-test part (Issue 2006): an existing test is a tracked file, which a
            // worker changes only with the Edit or Write tool.
            Holder::Hook("worker-boundary"),
            Holder::Hook("tracked-files"),
        ],
    },
    Entry {
        id: S_10,
        statement: "The diff is reviewed after the last commit, before the done report.",
        holders: &[
            Holder::Test {
                file: "tests/review_gate.rs",
                func: Some("report_done_is_refused_while_the_last_diff_review_found_a_blocker"),
            },
            Holder::Test {
                file: "tests/gate_review_state.rs",
                func: Some("a_head_with_no_review_is_refused_under_acceptance"),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_11,
        statement: "The worker never pushes.",
        holders: &[Holder::Hook("deny-push")],
    },
    Entry {
        id: S_12,
        statement: "Tests run without the person's MAKIBA_MERGE_APPROVAL_MODE.",
        holders: &[
            Holder::Test {
                file: "tests/common/makibad.rs",
                func: None,
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_13,
        statement: "Pull requests, Issues and commit messages are in English.",
        holders: &[
            Holder::Test {
                file: "tests/test_check_language.py",
                func: None,
            },
            Holder::Test {
                file: "tests/language_check_gate.rs",
                func: None,
            },
            Holder::Hook("merge-gate"),
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook merge-gate",
            },
            Holder::Test {
                file: "tests/secretary_gh_bodies_2012.rs",
                func: Some(
                    "non_english_titles_and_bodies_are_refused_unless_the_project_says_otherwise",
                ),
            },
            // Issue 2723: the door's verb `issue` asks the same of its texts.
            Holder::Test {
                file: "tests/issue_verb_2723.rs",
                func: Some("a_text_that_is_not_english_is_refused_unless_the_project_says_so"),
            },
            // Issue 2733: so does the door's verb `pull`.
            Holder::Test {
                file: "tests/secretary_pull_2733.rs",
                func: Some("a_text_that_is_not_english_is_refused_unless_the_project_says_so"),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_14,
        statement: "The worker runs cargo clean and clears its temporary folder before its last report.",
        holders: &[Holder::Open(None)],
    },
    Entry {
        id: S_15,
        statement: "The done report says which kinds of file the diff touches, how the change was run and its known limits, and marks each follow-up now or backlog.",
        holders: &[
            Holder::Test {
                file: "tests/review_record.rs",
                func: Some("a_follow_up_without_now_or_backlog_is_refused"),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_16,
        statement: "The done report ends with a lesson note under four headings.",
        holders: &[Holder::Open(None)],
    },
    Entry {
        id: S_17,
        statement: "A refused host is reported blocked, not routed around.",
        holders: &[
            Holder::Test {
                file: "tests/network_allowlist.rs",
                func: Some("a_workers_settings_hold_the_strict_list_and_exactly_the_projects_host"),
            },
            Holder::Open(None),
        ],
    },
    Entry {
        id: S_18,
        statement: "A pushed branch is never rebased or amended; the fix goes on top.",
        holders: &[Holder::Open(None)],
    },
    Entry {
        id: S_19,
        statement: "A range's tasks go in as its slots free, and its stops are the range's.",
        holders: &[
            Holder::Test {
                file: "tests/belt.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/belt_stops.rs",
                func: None,
            },
        ],
    },
    Entry {
        id: S_20,
        statement: "A worker refused the full-suite grant waits for its turn without asking again, and the secretary relays nothing.",
        holders: &[
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some(
                    "two_tasks_queued_behind_a_holder_get_the_grant_in_order_with_a_notice_each",
                ),
            },
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some("a_closed_queued_task_is_skipped"),
            },
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some("a_queued_task_that_releases_its_place_is_skipped"),
            },
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some("a_queued_workers_report_keeps_its_place"),
            },
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some("the_queue_survives_a_restart"),
            },
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some("the_grant_passes_on_when_the_holders_run_closes"),
            },
            Holder::Test {
                file: "tests/suite_queue.rs",
                func: Some("the_grant_passes_on_when_a_running_suite_ends"),
            },
        ],
    },
    Entry {
        id: S_21,
        statement: "A worker's recursive rm names only literal paths; what it made is removed by literal paths, or left and said in the report.",
        holders: &[
            Holder::Hook("deny-rm-expansion"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook deny-rm-expansion",
            },
            Holder::Test {
                file: "tests/worker_rm_expansion.rs",
                func: Some(
                    "a_recursive_rm_with_a_variable_a_substitution_or_a_glob_is_refused_at_once",
                ),
            },
            Holder::Test {
                file: "tests/worker_rm_expansion.rs",
                func: Some("a_recursive_rm_of_literal_paths_passes"),
            },
            Holder::Test {
                file: "tests/worker_rm_option_d.rs",
                func: Some(
                    "a_quoted_shell_or_eval_body_passes_and_the_commands_own_words_are_refused",
                ),
            },
        ],
    },
    Entry {
        id: S_22,
        statement: "A diff review goes past 5 rounds only with the person's yes.",
        holders: &[
            Holder::Test {
                file: "tests/review_cap_1394.rs",
                func: Some("the_secretary_raises_to_five_alone_and_not_past_it_without_an_entry"),
            },
            Holder::Test {
                file: "tests/review_cap_1394.rs",
                func: Some("only_the_persons_yes_of_the_same_task_for_that_many_passes_the_cap"),
            },
            Holder::Test {
                file: "tests/review_cap_1394.rs",
                func: Some("an_entry_whose_question_does_not_name_its_rounds_is_refused"),
            },
            Holder::Test {
                file: "tests/review_cap_1394.rs",
                func: Some("no_sixth_round_starts_without_the_persons_yes"),
            },
        ],
    },
    Entry {
        id: S_23,
        statement: "A design review goes past 3 rounds only with the person's yes.",
        holders: &[
            Holder::Test {
                file: "tests/design_rounds_1651.rs",
                func: Some("only_the_persons_yes_to_design_rounds_opens_a_fourth"),
            },
            Holder::Test {
                file: "tests/design_rounds_1651.rs",
                func: Some("a_question_for_more_design_rounds_says_what_it_asks"),
            },
            Holder::Test {
                file: "tests/design_rounds_1651.rs",
                func: Some(
                    "an_older_design_allowance_past_three_counts_only_with_the_persons_word",
                ),
            },
        ],
    },
    Entry {
        id: S_24,
        statement: "The secretary reads only the registered projects' clones, makiba's own places and the paths the person named; outside them its Read, Grep and Glob are refused.",
        holders: &[
            Holder::Hook("secretary-boundary"),
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook secretary-boundary",
            },
            Holder::Test {
                file: "tests/secretary_reads_2011.rs",
                func: Some("a_read_outside_every_place_is_refused"),
            },
            Holder::Test {
                file: "tests/secretary_reads_2011.rs",
                func: Some("each_place_the_secretary_owns_is_read"),
            },
            Holder::Test {
                file: "tests/secretary_reads_2011.rs",
                func: Some("a_path_the_person_named_is_read_and_the_secretary_cannot_name_one"),
            },
        ],
    },
    Entry {
        id: S_25,
        statement: "The secretary waits on CI in no foreground shell call.",
        holders: &[
            Holder::Hook("merge-gate"),
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook merge-gate",
            },
            Holder::Test {
                file: "tests/secretary_ci_watch_2020.rs",
                func: Some("ci_watches_and_long_sleeps_are_refused_naming_the_step"),
            },
            Holder::Test {
                file: "tests/secretary_ci_watch_2020.rs",
                func: Some("sleep_loops_are_refused"),
            },
            Holder::Test {
                file: "tests/secretary_ci_watch_2020.rs",
                func: Some("short_sleeps_reads_and_mentions_pass"),
            },
            Holder::Test {
                file: "tests/secretary_ci_watch_2020.rs",
                func: Some("a_call_run_in_background_passes"),
            },
        ],
    },
    Entry {
        id: S_26,
        statement: "The secretary's Issues and pull requests carry the sections and lines the issue and pull-request skills fix.",
        holders: &[
            Holder::Hook("merge-gate"),
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook merge-gate",
            },
            Holder::Test {
                file: "tests/secretary_gh_bodies_2012.rs",
                func: Some(
                    "issue_bodies_that_break_a_rule_are_refused_naming_it_and_valid_ones_pass",
                ),
            },
            Holder::Test {
                file: "tests/secretary_gh_bodies_2012.rs",
                func: Some(
                    "pull_request_bodies_without_their_close_line_are_refused_and_with_it_pass",
                ),
            },
            Holder::Test {
                file: "tests/issue_verb_2723.rs",
                func: Some("what_breaks_a_rule_is_refused_and_nothing_is_written"),
            },
            Holder::Test {
                file: "tests/secretary_pull_2733.rs",
                func: Some("what_breaks_a_rule_is_refused_and_nothing_is_written"),
            },
        ],
    },
    Entry {
        id: S_27,
        statement: "A worker changes a tracked file only with the Edit or Write tool (a Codex worker: with apply_patch), or, for a file handed over with transfer, by makibad's place of those exact bytes, and never makes its keep folder where it is missing; the push sends only content a file tool wrote, content already trusted, or bytes the person approved for the task (with admit, or a file handed over with transfer).",
        holders: &[
            Holder::Hook("worker-boundary"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook worker-boundary",
            },
            Holder::Test {
                file: "tests/tracked_write_2006.rs",
                func: None,
            },
            // Issue 2006, layer 2: the check after each call restores and refuses a Bash write of
            // a tracked file, and the push sends only content a file tool wrote.
            Holder::Hook("tracked-files"),
            Holder::Settings {
                file: "roles/worker/settings.json",
                entry: "hook tracked-files",
            },
            Holder::Test {
                file: "tests/tracked_files_after_2006.rs",
                func: None,
            },
            // Issue 2453: a new file a Bash call made and only staged is taken out of the index
            // and the worktree by the check itself, and the run goes on.
            Holder::Test {
                file: "tests/tracked_unstage_2453.rs",
                func: None,
            },
            // Issue 2185: the push records what it refused; only the person's own yes to the
            // secretary's admit lets those blob ids through for the task.
            Holder::Test {
                file: "tests/push_admitted_files_2185.rs",
                func: None,
            },
            // Issue 2187: the person's yes to the secretary's transfer lets that file's blob id
            // through for the task.
            Holder::Test {
                file: "tests/push_transferred_files_2187.rs",
                func: None,
            },
            // Issue 2461: makibad's place puts a transferred file's exact bytes at a tracked path,
            // under the check's lock; a copy of other bytes or from another source is refused.
            Holder::Test {
                file: "tests/place_transferred_2461.rs",
                func: None,
            },
            // Issue 2517: a Codex worker's file tool, apply_patch, is held by both hooks.
            Holder::Test {
                file: "tests/apply_patch_hooks_2517.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/apply_patch_overlap_2517.rs",
                func: None,
            },
            // Issue 2608: a merge staged with its conflict marks is refused at the commit, not
            // first at the push.
            Holder::Hook("pre-commit"),
            Holder::Hook("pre-applypatch"),
            Holder::Test {
                file: "tests/commit_conflict_marks_2608.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/commit_conflict_marks_sides_2608.rs",
                func: None,
            },
            // A call's record stays open until its end is seen.
            Holder::Test {
                file: "tests/call_record_end.rs",
                func: None,
            },
            // A generator's files are kept only against a complete state.
            Holder::Test {
                file: "tests/generator_state_beside.rs",
                func: None,
            },
            // A Write's or an Edit's certificate is for the bytes its input gives.
            Holder::Test {
                file: "tests/file_tool_own_bytes.rs",
                func: None,
            },
            // So is a patch's, for the bytes its lines give.
            Holder::Test {
                file: "tests/patch_own_bytes.rs",
                func: None,
            },
            Holder::Test {
                file: "tests/patch_own_bytes_review.rs",
                func: None,
            },
            // A file call that failed vouches for no command's write.
            Holder::Test {
                file: "tests/failed_call_effects_2956.rs",
                func: None,
            },
        ],
    },
    Entry {
        id: S_28,
        statement: "No string makibad knows to be private to the person's machine reaches GitHub in the secretary's Issue or pull request titles, bodies or comments.",
        holders: &[
            Holder::Hook("merge-gate"),
            Holder::Settings {
                file: "roles/secretary/settings.json",
                entry: "hook merge-gate",
            },
            Holder::Test {
                file: "tests/secretary_private_strings_2048.rs",
                func: Some(
                    "known_strings_in_titles_bodies_and_comments_are_refused_by_kind_never_by_value",
                ),
            },
            Holder::Test {
                file: "tests/secretary_private_strings_2048.rs",
                func: Some("bodies_the_hook_cannot_read_are_refused_as_not_plain"),
            },
            Holder::Test {
                file: "tests/secretary_private_strings_2048.rs",
                func: Some("texts_without_a_known_string_pass_and_a_missing_list_refuses"),
            },
            // Issue 2082: no refusal of the hook shows a known value, the CI watch's and the
            // landing rules' included; an unreadable list withholds the command.
            Holder::Test {
                file: "tests/merge_gate_redact_2082.rs",
                func: Some("ci_watch_and_landing_refusals_show_no_known_value"),
            },
            Holder::Test {
                file: "tests/merge_gate_redact_2082.rs",
                func: Some("an_unreadable_list_withholds_the_words_and_the_refusal_stands"),
            },
            Holder::Test {
                file: "tests/issue_verb_2723.rs",
                func: Some("a_known_private_string_is_neither_sent_nor_recorded"),
            },
            Holder::Test {
                file: "tests/secretary_pull_2733.rs",
                func: Some("a_known_private_string_is_neither_sent_nor_recorded"),
            },
        ],
    },
    Entry {
        id: S_29,
        statement: "A task's pull request does not land while a question of the task to the person waits for the answer: makibad does not ask for its merge and the merge gate refuses every merge request of it, until the entry is answered yes, withdrawn or set aside, or, after another answer, a new head is pushed.",
        holders: &[
            Holder::Test {
                file: "tests/merge_waits_answer_2476.rs",
                func: Some("an_unanswered_question_refuses_the_merge_and_its_yes_lets_makibad_ask"),
            },
            Holder::Test {
                file: "tests/merge_waits_answer_2476.rs",
                func: Some("an_answer_of_no_keeps_the_stop_until_a_new_head"),
            },
            Holder::Test {
                file: "tests/merge_waits_answer_2476.rs",
                func: Some("the_persons_own_request_and_approval_are_refused_while_it_waits"),
            },
            Holder::Test {
                file: "tests/hand_waits_answer_2476.rs",
                func: Some("a_question_escalated_while_the_gate_reads_gets_no_request"),
            },
        ],
    },
    Entry {
        id: S_30,
        statement: "Under repository_mode limits, makibad sends a head of a run's branch to origin, and so opens its pull request, only after the person's own yes to that exact head, asked after every other check of the push; under adapt, or with no mode chosen, nothing is asked. Under limits the branch's test commit alone is never sent: makibad judges it locally, and the rest of the branch goes only after the local judgement shows the declared tests fail there or after the person's own yes to going on without that proof.",
        holders: &[
            Holder::Test {
                file: "tests/push_limits_proof_2479.rs",
                func: Some("a_limits_test_commit_is_not_pushed_and_the_worker_goes_on"),
            },
            Holder::Test {
                file: "tests/push_limits_proof_2479.rs",
                func: Some("an_unjudged_test_commit_is_put_to_the_person"),
            },
            Holder::Test {
                file: "tests/push_limits_proof_2479.rs",
                func: Some("a_no_leaves_the_fix_refused"),
            },
            Holder::Test {
                file: "tests/push_limits_gate_2402.rs",
                func: Some("under_limits_nothing_leaves_before_the_persons_yes_to_that_head"),
            },
            Holder::Test {
                file: "tests/push_limits_gate_2402.rs",
                func: Some("a_new_head_withdraws_the_waiting_entry_and_waits_again"),
            },
            Holder::Test {
                file: "tests/push_limits_gate_2402.rs",
                func: Some("an_update_pushes_the_merge_the_person_said_yes_to"),
            },
            Holder::Test {
                file: "tests/push_limits_gate_2402.rs",
                func: Some("the_mode_does_not_change_while_a_push_of_the_project_is_under_way"),
            },
        ],
    },
    Entry {
        id: S_31,
        statement: "A Claude Code worker's heavy build or test, started by the program's bare name, takes one of a fixed number of places on the machine before it runs, and waits while none is free.",
        holders: &[
            Holder::Test {
                file: "tests/heavy_turn_2793.rs",
                func: Some("no_more_than_the_places_run_at_once_and_each_waiting_one_starts"),
            },
            Holder::Test {
                file: "tests/heavy_turn_2793.rs",
                func: Some("a_killed_commands_place_is_taken_until_its_build_is_gone"),
            },
            Holder::Test {
                file: "tests/heavy_turn_2793.rs",
                func: Some("only_a_workers_settings_name_the_file_that_leads_to_the_turns"),
            },
        ],
    },
];

/// The lines and steps the agents' sandbox has a part in holding: of these [`on_mac`] says whether
/// they hold on macOS as on Linux. They are those of Issue 2600, and L-K3, L-K12 and L-K14, whose
/// git hooks and push read what the sandbox denies a worker's commands writing (git's
/// configuration, the hook folder, the list of private strings). A line with a holder that reads
/// the sandbox's lists is here or in [`SANDBOX_NOT_HOLDING`] (tests/sandbox_holders_2631.rs).
pub const SANDBOXED: &[Id] = &[
    L_K1, L_K2, L_K3, L_K4, L_K5, L_K6, L_K7, L_K12, L_K14, L_K15, L_N1, L_N2, L_N8, L_N9, S_11,
    S_17, S_24,
];

/// The lines and steps with a holder that reads the sandbox's lists and that the sandbox does not
/// hold, each with why.
pub const SANDBOX_NOT_HOLDING: &[(Id, &str)] = &[
    (
        L_K10,
        "makibad counts the reviews; the lists its holders' files read are the second reader's own sandbox and another line's",
    ),
    (
        L_K11,
        "a hook refuses input it cannot read; the sandbox plays no part",
    ),
    (
        S_4,
        "makibad counts the design rounds; the list its holder's file reads is the second reader's own sandbox",
    ),
    (
        S_10,
        "makibad asks for the diff review; the list its holder's file reads is the second reader's own sandbox",
    ),
];

/// The Mac on which `scripts/probes/agent-sandbox-reach.py` ran for a worker, the secretary and the
/// curator, and the run of it that [`MAC_GAPS`] rests on. It says nothing of another processor. That
/// run was in the Mac's own terminal and left the keychain cases out: those answers are of the run
/// with makiba at 9f763b60. It is the first whose agents' commands start without a connection to
/// `launchd`, and `launchctl kickstart` was refused in it (Issue 2736).
pub struct MacRun {
    pub cpu: &'static str,
    pub macos: &'static str,
    pub claude: &'static str,
    /// The commit makiba was built at.
    pub makiba: &'static str,
}

pub const MAC_RUN: MacRun = MacRun {
    cpu: "x86_64",
    macos: "26.7.5",
    claude: "2.1.357",
    makiba: "122da991",
};

/// Whether a line that the sandbox holds on Linux holds on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnMac {
    Held,
    Weaker,
    NotMeasured,
}

/// One thing that is weaker on macOS than on Linux, or was not measured there, and the lines it
/// bears on. What it is, in words, is the row `mac_gap_<key>` of `roles/locale/doctor/`.
#[derive(Debug)]
pub struct MacGap {
    pub key: &'static str,
    /// `Weaker` or `NotMeasured`.
    pub state: OnMac,
    pub lines: &'static [Id],
}

/// What [`MAC_RUN`] left open. A gap leaves this list once a run on a Mac answers it as held.
pub const MAC_GAPS: &[MacGap] = &[
    // `failIfUnavailable`, a holder of L-K7, ended the agent on Linux and did not there. The agent's
    // command did not run, so no other line lost its holder by it. makiba starts no agent where no
    // sandbox starts (`agents::SandboxTrial`, Issue 2616); one that stops starting later stays open.
    MacGap {
        key: "failed_start",
        state: OnMac::Weaker,
        lines: &[L_K7],
    },
    // The one `open` tried failed with "The executable is missing", said of the probe's own
    // application: no word of a refusal, and nothing about another application (Issue 2712).
    MacGap {
        key: "application",
        state: OnMac::NotMeasured,
        lines: SANDBOXED,
    },
    MacGap {
        key: "gh_keychain",
        state: OnMac::NotMeasured,
        lines: &[L_K1, L_K2, S_11],
    },
];

/// The one gap of a processor that [`MAC_RUN`] did not run on, or that is not known.
const OTHER_CPU: &[MacGap] = &[MacGap {
    key: "other_cpu",
    state: OnMac::NotMeasured,
    lines: SANDBOXED,
}];

/// The gaps on a Mac with the processor `cpu` (`None`: not known).
pub fn mac_gaps(cpu: Option<&str>) -> &'static [MacGap] {
    if cpu == Some(MAC_RUN.cpu) {
        MAC_GAPS
    } else {
        OTHER_CPU
    }
}

/// Whether `id` holds on a Mac with the processor `cpu`; `None` for a line that is not in
/// [`SANDBOXED`].
pub fn on_mac(id: Id, cpu: Option<&str>) -> Option<OnMac> {
    SANDBOXED.contains(&id).then(|| state_by(id, mac_gaps(cpu)))
}

/// `Held` only when no gap of `gaps` names `id`; `Weaker` goes before `NotMeasured`.
pub fn state_by(id: Id, gaps: &[MacGap]) -> OnMac {
    let named = |state| {
        gaps.iter()
            .any(|g| g.state == state && g.lines.contains(&id))
    };
    if named(OnMac::Weaker) {
        OnMac::Weaker
    } else if named(OnMac::NotMeasured) {
        OnMac::NotMeasured
    } else {
        OnMac::Held
    }
}

const PUSH: &str = "the push hook refuses every git push it reads first, naming itself and L-K2; the rule matches the start of a command as Claude Code splits it, so it is silent only on a spelling the hook does not read, where it is a second layer";
const BASE: &str = "the base hook refuses the base's commands first, naming itself and L-N2; the rule is silent only on a spelling the hook does not read, where it is a second layer";
const GH: &str = "the push hook refuses each gh call that writes first, naming itself and L-K2; the rule also refuses a reading call with no reason, which cannot work for these roles anyway (no GitHub login, GitHub's hosts outside their network list), so it only makes the failure immediate";
const PATH: &str = "a path rule of the file tools matches the path the tool is given, never text inside a command, and Claude Code's refusal names that path; each guards a secret, the base or makiba's installed code (L-K1, L-K5, L-N1, L-N9)";
const AGENT_SETTINGS: &str = "a path rule of the file tools, whose refusal names the path; for the worker and the curator the boundary hook refuses these edits first, naming itself and L-K5";

/// Each `permissions.deny` rule of the roles' settings, which Claude Code refuses with no reason
/// (Issue 306), with why it stays.
pub const SILENT_DENY_RULES: &[(&str, &str)] = &[
    ("Bash(git push:*)", PUSH),
    (names::DENY_CLIENT, BASE),
    (names::DENY_CORE, BASE),
    (names::DENY_APP, BASE),
    ("Bash(gh pr:*)", GH),
    ("Bash(gh issue:*)", GH),
    ("Bash(gh release:*)", GH),
    ("Bash(gh workflow:*)", GH),
    ("Bash(gh api:*)", GH),
    (names::READ_CORE_CONFIG, PATH),
    (names::EDIT_CORE_CONFIG, PATH),
    (names::READ_APP_CONFIG, PATH),
    (names::EDIT_APP_CONFIG, PATH),
    (names::READ_CORE_STATE, PATH),
    (names::EDIT_CORE_STATE, PATH),
    ("Read(~/.config/makiba/base/**)", PATH),
    ("Edit(~/.config/makiba/base/**)", PATH),
    ("Read(~/.config/makiba/person.key)", PATH),
    ("Edit(~/.config/makiba/person.key)", PATH),
    // Issue 1201: the operator's key, denied as the person key is.
    ("Read(~/.config/makiba/operator.key)", PATH),
    ("Edit(~/.config/makiba/operator.key)", PATH),
    ("Read(~/.config/makiba/gate.key)", PATH),
    ("Edit(~/.config/makiba/gate.key)", PATH),
    ("Read(~/.config/makiba/approval.key)", PATH),
    ("Edit(~/.config/makiba/approval.key)", PATH),
    ("Read(~/.config/makiba/approval.key.new/**)", PATH),
    ("Edit(~/.config/makiba/approval.key.new/**)", PATH),
    ("Read(~/.config/gh/hosts.yml)", PATH),
    ("Edit(~/.local/share/makiba/**)", PATH),
    ("Edit(~/.claude/settings.json)", PATH),
    ("Edit(.claude/settings*.json)", AGENT_SETTINGS),
    ("Edit(.mcp.json)", AGENT_SETTINGS),
];
