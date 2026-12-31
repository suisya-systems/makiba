//! The acceptance gate (Issue 47): the ledger rows it reads, its warnings, the language approval.

use super::*;

// ---- the acceptance gate (Issue 47) ------------------------------------------------------------

/// What the gate reads from `state.db` for one PR.
#[derive(Default)]
pub(super) struct GateRows {
    /// `(status, head_oid)` of the PR's latest `ci_completed`.
    pub(super) latest_ci: Option<(String, String)>,
    /// The heads with a failed `ci_completed` for the PR.
    pub(super) failed: std::collections::BTreeSet<String>,
    /// Issue 2329: the PR's test commits whose CI did not fail and that may go on without the
    /// test-first proof (`unproven_heads`); read again when the verdict is recorded, a difference
    /// there is "ask again". Issue 2479: under `limits`, with the task's test commits of
    /// `push_gate::local_proofs`.
    pub(super) unproven: std::collections::BTreeSet<String>,
    pub(super) pin: Option<super::gate::Pin>,
    pub(super) projects: Vec<(String, Option<String>)>,
    /// Issue 2394: the lists the person set at the door, for each active project (by slug); read
    /// again when the verdict is recorded, a difference there is "ask again".
    pub(super) doors: Vec<(String, super::design_approval::Door)>,
    /// Issue 2395: the active projects (by slug) whose `repository_mode` is `limits`; read again
    /// when the verdict is recorded, a difference there is "ask again".
    pub(super) limits: Vec<String>,
    pub(super) task: Option<String>,
    pub(super) review: ReviewRows,
    /// The other open pull requests of the repository (Issue 331), as `prwatch::followed` reads
    /// them; read again when the verdict is recorded, a difference there is "ask again".
    pub(super) others: Vec<OpenPr>,
    /// Issue 2246: for each task of `others`, its branch's newest push refusal for protected paths
    /// changed after the test commit (`check_change_first`); read again with `others`.
    pub(super) sent_first: Vec<super::gate::SentFirst>,
    /// The merge orders the person set on the PR (Issue 338); the copy read again inside the
    /// verdict's transaction is the one judged.
    pub(super) orders: Vec<super::gate::After>,
    /// Issue 592: the PR's `acceptance_approved` events, oldest first, and the ids and heads of
    /// its `merge_attempted` events; read again when the verdict is recorded, a difference there
    /// is "ask again".
    pub(super) approvals: Vec<(i64, Value)>,
    pub(super) attempts: Vec<(i64, String)>,
    /// Issue 663: the newest answered `tests` stop makibad wrote for the PR on its task's run (id,
    /// answer, who answered, context); read again when the verdict is recorded, a difference
    /// there is "ask again".
    pub(super) tests_answer: Option<(i64, String, String, Value)>,
    /// Issue 843: the pending entries of the PR's task that the person answered yes and that name,
    /// in `edits_tests`, the existing test files the design edits (id, paths), oldest first; read
    /// again when the verdict is recorded, a difference there is "ask again".
    pub(super) design_tests: Vec<(i64, Vec<String>)>,
    /// Issue 1530: what `state.db` says of a repository without CI.
    pub(super) no_ci: NoCiRows,
    /// Issue 1759: the person's newest approval of a landing of the PR, when it is the newest
    /// answer the person gave to a merge entry of the PR; read again when the verdict is
    /// recorded, a difference there is "ask again".
    pub(super) merge_yes: Option<MergeYes>,
}

/// Issue 1759: the person's approval of a landing (`merge_attempted` with `approved_by` person
/// and the merge entry the person approved), which may carry to a later head.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MergeYes {
    /// The attempt's event and the head it was made at.
    pub(super) attempt: i64,
    pub(super) head: String,
    /// The merge entry the person approved, its method and the warnings it showed.
    pub(super) pending: i64,
    pub(super) method: String,
    pub(super) warnings: Vec<String>,
}

/// Issue 1530: the conditions of a repository without CI that `state.db` answers. All are read
/// again when the verdict is recorded; a difference there is "ask again" for a verdict `no_ci`.
#[derive(Default, PartialEq)]
pub(super) struct NoCiRows {
    /// The newest watch result of the PR (`ci_completed` or `ci_watch_failed`): its kind, head
    /// and reason.
    watch: Option<(String, Option<String>, Option<String>)>,
    /// A `ci_completed` was ever recorded for the repository, on any pull request.
    had_ci: bool,
    /// Per active project: slug, recorded default branch, and why a required check stands.
    projects: Vec<(String, Option<String>, Option<String>)>,
}

impl NoCiRows {
    /// Why the records do not show a repository without CI at `head` (conditions a and b).
    fn not_watched(&self, head: &str) -> Option<&'static str> {
        let no_checks = matches!(&self.watch, Some((kind, Some(h), Some(reason)))
            if kind == "ci_watch_failed" && h == head && reason.starts_with("no_checks:"));
        if !no_checks {
            Some("the newest CI watch result of the pull request is not `no_checks:` at this head")
        } else if self.had_ci {
            Some("a ci_completed was recorded for this repository")
        } else {
            None
        }
    }
}

fn no_ci_rows(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<NoCiRows> {
    let watch = c
        .query_row(
            "SELECT kind, json_extract(payload_json, '$.head_oid'),
                    json_extract(payload_json, '$.reason') FROM events
             WHERE kind IN ('ci_completed', 'ci_watch_failed')
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    // The rest is read only where a watch ended without a result.
    if !matches!(&watch, Some((kind, ..)) if kind == "ci_watch_failed") {
        return Ok(NoCiRows {
            watch,
            ..Default::default()
        });
    }
    let had_ci = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM events WHERE kind = 'ci_completed'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1))",
        [repo],
        |r| r.get(0),
    )?;
    let named: Vec<(String, Option<String>)> = c
        .prepare("SELECT slug, default_branch FROM projects WHERE status = 'active'")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut projects = Vec::new();
    for (slug, branch) in named {
        let set = super::required_checks::expected(c, &slug)?.is_some_and(|e| !e.is_empty());
        // The newest good read of the default branch; none is no evidence either way.
        let read = super::required_checks::surface(c, &slug)["read"]
            .as_array()
            .is_some_and(|r| !r.is_empty());
        let required = if set {
            Some(format!(
                "project {slug}'s {} expects a required check",
                super::required_checks::KEY
            ))
        } else {
            read.then(|| "the default branch has a required check".to_string())
        };
        projects.push((slug, branch, required));
    }
    Ok(NoCiRows {
        watch,
        had_ci,
        projects,
    })
}

/// Issue 663: the person's own yes to a `tests` stop that recorded what it asked (the edited
/// tests, `tests`, and the Issue 513 lines, `helpers`); a stop written before Issue 663 has
/// neither and approves nothing that carries.
struct TestsApproval {
    id: i64,
    head: String,
    tests: Vec<String>,
    helpers: Vec<String>,
}

/// What changed in the rows the gate judged from while it ran (read again in the verdict's
/// transaction): the reason to ask again, or `None`.
pub(super) fn changed_while_gate_ran(
    rows: &GateRows,
    now: &GateRows,
    v: &super::gate::Verdict,
) -> Option<&'static str> {
    if now.latest_ci != rows.latest_ci {
        Some("the PR's CI result changed while the gate ran; ask again")
    } else if now.unproven != rows.unproven {
        Some(
            "what the records say of a test commit whose CI did not fail changed while the gate ran; ask again",
        )
    } else if is_no_ci(&v.result) && now.no_ci != rows.no_ci {
        Some("what the records say of CI for the repository changed while the gate ran; ask again")
    } else if rows.pin.is_none()
        && let Some(p) = &now.pin
        && Some(&p.digest) != v.manifest_digest.as_ref()
    {
        Some("another verdict pinned a different test commit while the gate ran; ask again")
    } else if now.doors != rows.doors {
        Some("a list the person set at the door changed while the gate ran; ask again")
    } else if now.limits != rows.limits {
        Some("the project's repository_mode changed while the gate ran; ask again")
    } else if now.task != rows.task || now.review != rows.review {
        Some("the PR's task or its reviews changed while the gate ran; ask again")
    } else if now.others != rows.others || now.sent_first != rows.sent_first {
        Some("the open pull requests of the repository changed while the gate ran; ask again")
    } else if now.tests_answer != rows.tests_answer || now.design_tests != rows.design_tests {
        Some("the answers to the PR's tests stops changed while the gate ran; ask again")
    } else if now.approvals != rows.approvals
        || now.attempts != rows.attempts
        || now.merge_yes != rows.merge_yes
    {
        Some(
            "the PR's acceptance approvals or merge attempts changed while the gate ran; ask again",
        )
    } else {
        None
    }
}

/// Issue 1530: the warning of a verdict `no_ci`.
const NO_CI_WARNING: &str = "this repository has no CI: nothing but the worker has run this change";

/// The verdicts of a pull request that goes on without CI (Issues 1530 and 1539).
pub(super) fn is_no_ci(verdict: &str) -> bool {
    verdict == "no_ci" || verdict == "no_ci_publish"
}

/// A warning of the gate: the English line, which the approval is bound to, and the parts it was
/// made of (Issue 1603), which `crate::warning_words` words in the person's language. Each
/// function that composes a line gives both.
pub(crate) struct Warned {
    pub(crate) line: String,
    pub(crate) part: Value,
}

/// The one warning of such a verdict. Issue 1539: for a repository whose workflows only publish
/// it says what the person's yes also says, and names each with its id, so that the yes is of
/// those contents (`merge approve` compares the warnings).
pub(crate) fn no_ci_warning(result: &str, publishes: &[String]) -> Warned {
    if result == "no_ci" {
        return Warned {
            line: NO_CI_WARNING.to_string(),
            part: json!({"key": "no_ci"}),
        };
    }
    let files = publishes.join(", ");
    Warned {
        line: format!(
            "nothing checked this change before landing: only the worker has run it. Approving also says that this repository's automation only publishes ({files})"
        ),
        part: json!({"key": "no_ci_publish", "files": files}),
    }
}

/// Issue 2329: the warning of a verdict `ci_not_failed`, word for word the Issue's.
pub(crate) fn ci_not_failed_warning() -> Warned {
    Warned {
        line: CI_NOT_FAILED_WARNING.to_string(),
        part: json!({"key": "ci_not_failed"}),
    }
}

const CI_NOT_FAILED_WARNING: &str =
    "CI did not fail at the test commit: the test was not shown to fail first";

/// The first twelve characters of a commit id.
fn short_of(v: &Value) -> String {
    let s = v.as_str().unwrap_or_default();
    s[..s.len().min(12)].to_string()
}

/// The warning of a review state that asks the person (`none`, `not-established`, `blockers`).
pub(crate) fn review_warning(r: &Value) -> Warned {
    let head: String = r["head"]
        .as_str()
        .map(|s| s[..s.len().min(12)].to_string())
        .unwrap_or_default();
    let part = match r["state"].as_str().unwrap_or_default() {
        "none" => json!({"key": "review_none", "head": head}),
        "blockers" => json!({"key": "review_blockers", "head": head,
                             "reader": r["reader"].as_str().unwrap_or("?"),
                             "n": r["findings"]["blocker"].to_string()}),
        // Issue 2829: a round whose answer was lost.
        "not-established" if r["lost"].is_object() => {
            let l = &r["lost"];
            json!({"key": "review_lost", "head": head, "round": l["round"].to_string(),
                   "of": short_of(&l["head"]), "start": l["start"].to_string()})
        }
        "not-established" => json!({"key": "review_not_established", "head": head,
                                    "reason": r["reason"].as_str().unwrap_or("no reason")}),
        _ => Value::Null,
    };
    Warned {
        line: gate_review_line(r),
        part,
    }
}

/// Issue 2829: the warning beside `review_none` when the task's only diff rounds were lost: an
/// entry shown before the loss had `review_none` alone.
pub(super) fn lost_warning(rv: &Value, lost: Option<&Lost>) -> Option<Warned> {
    let l = lost.filter(|_| rv["state"] == json!("none"))?;
    let mut r = rv.clone();
    r["state"] = json!("not-established");
    r["reason"] = json!(l.words());
    Some(review_warning(&r))
}

/// Issue 2810: the warning of a `passed` review state that left findings to fix (`left`: a Major,
/// or a finding an extension carried and its reader did not answer), else `None`.
pub(crate) fn left_warning(r: &Value) -> Option<Warned> {
    let left = &r["left"];
    let n = left["n"].as_i64()?;
    // Issue 2829: `left` names its own round where the state does not hold it (`left_behind`).
    let of = |k: &str| left[k].as_str().or(r[k].as_str());
    let head = of("head").unwrap_or_default();
    let head = &head[..head.len().min(12)];
    let reader = of("reader").unwrap_or("?");
    let id = left["review"].to_string();
    let lines: Vec<&str> = left["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let line = format!(
        "review of {head}: passed by {reader} but it left {n} finding(s) to fix (review {id})"
    );
    let mut part = json!({"key": "review_left_unlisted", "head": head, "reader": reader,
                          "n": n.to_string(), "review": id});
    if lines.is_empty() {
        let line = format!("{line}, which its answer does not list");
        return Some(Warned { line, part });
    }
    let findings = lines.join("; ");
    part["key"] = json!("review_left");
    part["findings"] = json!(findings);
    let line = format!("{line}: {findings}");
    Some(Warned { line, part })
}

/// Issue 2810: `left` of a review state: what the passed round `l`, recorded as `id`, left to fix.
/// Null for none, or a round that did not pass.
fn left_of(id: i64, l: &Value) -> Value {
    match left_findings(l) {
        Some((n, lines)) if l["verdict"] == json!("passed") => {
            json!({"n": n, "findings": lines, "review": id})
        }
        _ => Value::Null,
    }
}

/// Issues 2829 and 2848: `left` where the review state is not that of the newest passed round
/// `read`: what that round left to fix, its Blockers included, since the state does not hold them.
/// The round's own head and reader go with it, which `left_of` does not give: `head` in `left`
/// says that the state does not hold it. Null for nothing left.
fn left_behind(read: Option<&(i64, Value)>) -> Value {
    let Some((id, l)) = read else {
        return Value::Null;
    };
    let (n, lines) = all_left(l);
    if n == 0 {
        return Value::Null;
    }
    json!({"n": n, "findings": lines, "review": id, "head": l["head"], "reader": l["reader"]})
}

/// Issue 2810: what the task's newest passed diff review left, for a refusal before the gate read
/// the review, in the form `left_warning` takes. Issue 2848: no state holds anything then.
pub(super) fn left_of_rows(rows: &ReviewRows) -> Value {
    json!({"left": left_behind(rows.read.as_ref())})
}

/// Issue 2865: what the newest round, whose state `r` was judged from `rows`, left to fix, whole,
/// for a refusal whose `reason` does not name it yet: `gate_review_line` gives only how many
/// findings there are. That is so for Blockers alone, which `left` leaves to the state, and under
/// `human` for everything the state holds.
pub(super) fn unnamed_left(r: &Value, rows: &ReviewRows, reason: &str) -> Option<String> {
    if !["passed", "blockers"].contains(&r["state"].as_str().unwrap_or_default()) {
        return None;
    }
    let line = if r["left"].is_null() {
        left_warning(&json!({"left": left_behind(rows.row.as_ref())}))
    } else {
        left_warning(r)
    }?
    .line;
    (!reason.contains(&line)).then_some(line)
}

/// Issue 2848: the newest diff review `rows` hold, by its own record, for a refusal whose review
/// ended while the gate ran.
pub(super) fn newest_review_line(rows: &ReviewRows) -> String {
    match &rows.row {
        Some((id, l)) => format!(
            "the newest diff review now is of {}: {} (review {id})",
            short_of(&l["head"]),
            l["verdict"].as_str().unwrap_or("no verdict")
        ),
        None => "no diff review is recorded now".to_string(),
    }
}

/// Issue 2810: the review state the gate will read for `head` of `task`'s pull request, for a
/// notice: `gate_review` on the task's rows now, against the fetched `base` in `clone`, and
/// `lists_only` true for a change of makiba's lists alone, which the person decides (Issue 2331).
pub(in crate::daemon) fn review_at(
    c: &Connection,
    clone: &Path,
    base: &str,
    head: &str,
    task: &str,
) -> rusqlite::Result<Value> {
    let rows = GateRows {
        task: Some(task.to_string()),
        // Issue 2829: a notice cannot know whether the newest round still runs.
        review: review_rows(c, task, Now::Unknown)?,
        ..Default::default()
    };
    let docs = super::gate::docs_only(clone, base, head);
    let mut r = gate_review(&rows, clone, base, head, docs);
    r["lists_only"] = json!(super::gate::lists_only(clone, base, head).is_some());
    Ok(r)
}

/// The warning of Issue 282: the existing tests `edited`.
pub(crate) fn edited_warning(edited: &[String]) -> Warned {
    let files = edited.join(", ");
    Warned {
        line: format!(
            "tests that were there before the test commit and are edited (after it and not declared, or in the test commit itself): {files}"
        ),
        part: json!({"key": "tests_edited", "files": files}),
    }
}

/// The warning of Issue 592: the failure set of an acceptance that failed by construction, with
/// the pending entry that approved it when one did.
pub(crate) fn failed_warning(failures: &[String], approved_in: Option<i64>) -> Warned {
    let records = failures.join("; ");
    match approved_in {
        None => Warned {
            line: super::gate::acceptance_warning(failures),
            part: json!({"key": "acceptance_ask", "records": records}),
        },
        Some(pending) => Warned {
            line: format!(
                "acceptance failed by construction, approved in pending {pending}: {records}"
            ),
            part: json!({"key": "acceptance_approved", "id": pending.to_string(),
                         "records": records}),
        },
    }
}

/// The warning of Issue 1535: the pull request changes the list of safety tests (`.github/`'s).
#[cfg(test)]
pub(crate) fn safety_list_warning() -> Warned {
    safety_list_warning_of(super::design_approval::TRUST_FILE)
}

/// `safety_list_warning`, naming the trust list `file` the pull request changes (Issue 2330: of
/// `design_approval::TRUST_FILES`).
pub(crate) fn safety_list_warning_of(file: &str) -> Warned {
    Warned {
        line: format!("the pull request changes the list of safety tests ({file})"),
        part: json!({"key": "safety_list", "file": file}),
    }
}

/// The warning of Issue 2331: a pull request whose own change is only makiba's lists changes the
/// list `file` (one of `gate::makiba_lists`), which no CI runs.
pub(crate) fn makiba_list_warning(file: &str) -> Warned {
    Warned {
        line: format!("the pull request changes makiba's own list {file}, which no CI runs"),
        part: json!({"key": "makiba_list", "file": file}),
    }
}

/// The warning of Issue 2053: the pull request drops tests `src/lines.rs` named.
pub(crate) fn safety_names_warning() -> Warned {
    let file = super::design_approval::LINES_FILE;
    Warned {
        line: format!("the pull request drops tests from the list of safety tests ({file})"),
        part: json!({"key": "safety_names", "file": file}),
    }
}

/// The warning of Issue 282: a range approved under another mode than the one now.
pub(crate) fn range_warning(id: i64, approved: &str, mode: &str) -> Warned {
    Warned {
        line: format!(
            "range {id} was approved under merge_approval_mode {approved} and the mode now is {mode}"
        ),
        part: json!({"key": "range_mode", "id": id.to_string(), "approved": approved,
                     "mode": mode}),
    }
}

/// How many times a `merge` request or approval runs the gate while only the open pull requests of
/// the repository change under it (Issue 1506).
pub(super) const GATE_RUNS: u32 = 3;

/// Issue 1506: whether the list of the other open pull requests is all that changed while the gate
/// ran. `changed_while_gate_ran` names the first change alone, so it is asked again with the list
/// made equal. `rows` is as it was given when this returns.
pub(super) fn only_open_prs_changed(
    rows: &mut GateRows,
    now: &GateRows,
    v: &super::gate::Verdict,
) -> bool {
    if rows.others == now.others && rows.sent_first == now.sent_first {
        return false;
    }
    // Issue 2246: the push refusals of those pull requests are read with them.
    let seen = std::mem::replace(&mut rows.others, now.others.clone());
    let seen_first = std::mem::replace(&mut rows.sent_first, now.sent_first.clone());
    let only = changed_while_gate_ran(rows, now, v).is_none();
    rows.others = seen;
    rows.sent_first = seen_first;
    only
}

/// A verdict whose rows changed while the gate ran is `rejected` with `why`. Issue 663: whatever
/// changed, the carry of a `tests` approval was judged from rows that no longer stand, so neither
/// the reason nor `acceptance_gate` names it.
pub(super) fn ask_again(v: &mut super::gate::Verdict, why: &str) {
    v.result = "rejected".into();
    v.reason = why.into();
    v.tests_carried = None;
    v.merge_carried = None;
    v.tests_designed = None;
    v.declared_designed = None;
    v.owner_lift = false;
    v.protected_path = false;
}

impl GateRows {
    fn tests_approval(&self) -> Option<TestsApproval> {
        let (id, answer, by, c) = self.tests_answer.as_ref()?;
        if answer != "yes" || !crate::spec::approved_for_the_person(by) {
            return None;
        }
        let c = PendingContext::of(c.clone());
        Some(TestsApproval {
            id: *id,
            head: c.head()?.to_string(),
            tests: c.tests()?,
            helpers: c.helpers()?,
        })
    }
}

/// One other open pull request of the repository (Issue 331, merge-order.md 3.3): its task,
/// number and generations, so that a registration, a close or a reopen while the gate ran is seen.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct OpenPr {
    pub(super) task: String,
    pub(super) pr: i64,
    pub(super) gen_reg: i64,
    pub(super) gen_close: i64,
}

/// What the gate read of the PR's task's reviews (Issue 263): the kind of its newest launch and
/// its worker's newest diff review row (`commands.id`, the answer), and its newest passed diff
/// review row that names a head (Issue 557: a round is passed only when its reader read the change,
/// Issue 280; an attempt that read nothing, with or without a head, must not hide the head an
/// earlier review read; for code too since Issue 564). Read again when the verdict is recorded; a
/// difference there is "ask again". Issue 2829: and the diff round whose answer was lost.
#[derive(Clone, Default, PartialEq)]
pub(super) struct ReviewRows {
    pub(super) kind: Option<String>,
    pub(super) row: Option<(i64, Value)>,
    pub(super) read: Option<(i64, Value)>,
    pub(super) lost: Option<Lost>,
}

/// The review rows of `task`, as the gate reads them; `now` is what is known of its round that
/// runs now. Issue 2829: read from one state of the ledger, the caller's transaction or one of its
/// own, so that no answer committed meanwhile clears a loss and is not itself among the rows.
fn review_rows(c: &Connection, task: &str, now: Now) -> rusqlite::Result<ReviewRows> {
    let _one = c
        .is_autocommit()
        .then(|| c.unchecked_transaction())
        .transpose()?;
    Ok(ReviewRows {
        kind: c
            .query_row(
                "SELECT l.kind FROM runs r JOIN run_launch l ON l.run_id = r.id
                 WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
                [task],
                |r| r.get(0),
            )
            .optional()?,
        row: newest_diff_review(c, task, false)?,
        read: newest_diff_review(c, task, true)?,
        lost: lost_round(c, task, now)?,
    })
}

fn same_pr(p: &Value, repo: &str, pr: i64) -> bool {
    p["pr"].as_i64() == Some(pr)
        && p["repo"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
}

/// The newest diff review of `task`'s worker, its command's id and its answer; with `read`, the
/// newest one that passed and names the head its reader read (Issue 564). Read by the merge gate
/// and by the first push's check (Issue 1487).
pub(crate) fn newest_diff_review(
    c: &Connection,
    task: &str,
    read: bool,
) -> rusqlite::Result<Option<(i64, Value)>> {
    let headed = if read {
        " AND json_extract(result_json, '$.result.verdict') = 'passed'
          AND json_type(result_json, '$.result.head') = 'text'"
    } else {
        ""
    };
    let row: Option<(i64, Option<String>)> = c
        .query_row(
            &format!(
                "SELECT id, json_extract(result_json, '$.result') FROM commands
                 WHERE verb = 'review' AND actor = ?1 AND status = 'done'
                   AND json_extract(result_json, '$.result.kind') = 'diff'{headed}
                 ORDER BY id DESC LIMIT 1"
            ),
            [crate::spec::worker_agent_id(task)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(id, t)| Some((id, serde_json::from_str(&t?).ok()?))))
}

/// The numbers of `open_others`, for a reader of what a hand-merge request waits for.
pub(crate) fn open_other_numbers(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Vec<i64>> {
    Ok(open_others(c, repo, pr)?
        .into_iter()
        .map(|o| o.pr)
        .collect())
}

/// Issue 331: the other pull requests makibad follows in this repository, not read closed.
pub(super) fn open_others(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<Vec<OpenPr>> {
    Ok(super::prwatch::followed(c, None)
        .map_err(|e| match e {
            crate::db::Error::Sqlite(e) => e,
            other => rusqlite::Error::InvalidParameterName(other.to_string()),
        })?
        .into_iter()
        .filter(|f| f.repo.eq_ignore_ascii_case(repo) && f.pr != pr && !f.closed)
        .map(|f| OpenPr {
            task: f.task,
            pr: f.pr,
            gen_reg: f.gen_reg,
            gen_close: f.gen_close,
        })
        .collect())
}

/// Issue 1663: whether a `merge_order` refusal of `repo#pr` passes by itself once other pull
/// requests land: it waits only for open pull requests that do not hold it in return. They hold
/// each other, and the person is asked, when one it waits for may add a check too, or when this
/// pull request is reached from one it waits for through the orders the person set and the waits
/// the gate recorded last at each one's head. A read refused on what it answered, and an order
/// after an Issue or after a pull request that is not open, are asked as well.
pub(super) fn order_waits(
    w: &StateWriter,
    repo: &str,
    pr: i64,
    order: &super::gate::MergeOrder,
    open: &[OpenPr],
) -> rusqlite::Result<bool> {
    let is_open = |n: i64| open.iter().any(|o| o.pr == n);
    if order.not_read.len() != order.unavailable.len()
        || order.waits_for.iter().any(|x| x.check_adding)
        || order
            .after
            .iter()
            .any(|o| o.after != "pr" || !is_open(o.number))
    {
        return Ok(false);
    }
    let mut next: Vec<i64> = order
        .waits_for
        .iter()
        .map(|x| x.pr)
        .chain(order.not_read.iter().map(|x| x.0))
        .chain(order.after.iter().map(|o| o.number))
        .collect();
    if next.is_empty() {
        return Ok(false);
    }
    let mut seen = std::collections::BTreeSet::new();
    while let Some(n) = next.pop() {
        if n == pr {
            return Ok(false);
        }
        if !seen.insert(n) || !is_open(n) {
            continue;
        }
        next.extend(
            super::gate::person_orders(w.conn(), repo, n)?
                .iter()
                .filter(|o| !o.landed && o.after == "pr")
                .map(|o| o.number),
        );
        let head = super::belt::recorded_head(w, repo, n)
            .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
        let last: Option<String> = w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'acceptance_gate'
                   AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
                   AND json_extract(payload_json, '$.pr') = ?2
                   AND json_extract(payload_json, '$.head') = ?3
                 ORDER BY id DESC LIMIT 1",
                params![repo, n, head],
                |r| r.get(0),
            )
            .optional()?;
        let last: Value = last
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        next.extend(
            last["merge_order"]["waits_for"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x["pr"].as_i64()),
        );
    }
    Ok(true)
}

pub(super) fn gate_rows(
    w: &StateWriter,
    repo: &str,
    pr: i64,
    running: &RunningRounds,
) -> rusqlite::Result<GateRows> {
    let c = w.conn();
    let ci = ci_rows(c, repo, pr)?;
    let payloads = |kind: &str| -> rusqlite::Result<Vec<(i64, Value)>> {
        let mut st =
            c.prepare("SELECT id, payload_json FROM events WHERE kind = ?1 ORDER BY id")?;
        let rows = st.query_map([kind], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, text) = row?;
            if let Some(v) = text.and_then(|t| serde_json::from_str::<Value>(&t).ok())
                && same_pr(&v, repo, pr)
            {
                out.push((id, v));
            }
        }
        Ok(out)
    };
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let pin = payloads("acceptance_gate")?
        .into_iter()
        .find(|(_, v)| v["manifest_digest"].is_string())
        .map(|(id, v)| super::gate::Pin {
            id,
            commit: text(&v, "manifest_commit"),
            paths: v["paths"].clone(),
            digest: text(&v, "manifest_digest"),
        });
    let projects: Vec<(String, Option<String>)> = c
        .prepare("SELECT slug, origin_url FROM projects WHERE status = 'active' ORDER BY slug")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let doors = projects
        .iter()
        .map(|(slug, _)| Ok((slug.clone(), super::design_approval::Door::load(c, slug)?)))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Issue 2395: unset, `adapt` and a failed read are not `limits` (today's behaviour).
    let limits: Vec<String> = projects
        .iter()
        .filter(|(slug, _)| {
            crate::daemon::language::get(c, slug, crate::daemon::settings::REPOSITORY_MODE_KEY)
                .ok()
                .flatten()
                .as_deref()
                == Some("limits")
        })
        .map(|(slug, _)| slug.clone())
        .collect();
    let task: Option<String> = c
        .query_row(
            "SELECT r.task_id FROM pr_watches p JOIN runs r ON r.id = p.run_id
             WHERE lower(p.repo) = lower(?1) AND p.pr = ?2 ORDER BY p.id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()?;
    let review = match &task {
        Some(t) => review_rows(c, t, Now::Runs(running.get(t).copied().flatten()))?,
        None => ReviewRows::default(),
    };
    let others = open_others(c, repo, pr)?;
    let sent_first = sent_first_of(c, &others)?;
    // Issue 338: the merge orders the person set on this pull request, from the ledger only.
    let orders = super::gate::person_orders(c, repo, pr)?;
    let approvals = payloads("acceptance_approved")?;
    let attempted = payloads("merge_attempted")?;
    let merge_yes = merge_yes(c, repo, pr, &attempted)?;
    let attempts = attempted
        .into_iter()
        .map(|(id, v)| (id, text(&v, "head")))
        .collect();
    // Issue 663: the newest answer decides, whatever it was.
    let tests_answer = match &task {
        None => None,
        Some(t) => c
            .query_row(
                "SELECT p.id, p.answer, p.answered_by, p.context_json FROM pending p
                   JOIN runs r ON r.id = p.run_id
                 WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
                   AND json_extract(p.context_json, '$.by') = 'makibad'
                   AND json_extract(p.context_json, '$.stop_line') = 'tests'
                   AND json_extract(p.context_json, '$.pr') = ?2
                 ORDER BY p.id DESC LIMIT 1",
                params![t, format!("{}#{pr}", repo.to_lowercase())],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        r.get::<_, PendingContext>(3)?,
                    ))
                },
            )
            .optional()?
            .map(|(id, a, by, ctx)| (id, a, by, ctx.value().clone())),
    };
    // Issue 843: the person's yes to an entry of the task that names the existing tests it edits.
    let design_tests = match &task {
        None => Vec::new(),
        Some(t) => tests_yeses(c, t)?,
    };
    // Issue 2329: the test commits that may go on without the test-first proof. Issue 2479: under
    // `limits`, with the task's test commits the local judgement proved (or the person let go on
    // without it): never a failed run, so the gate gives them `ci_not_failed`.
    let mut unproven = unproven_heads(c, repo, pr)?;
    if let Some(t) = &task {
        let of: Option<(String, String)> = c
            .query_row(
                "SELECT p.slug, COALESCE(r.branch, 'makiba/' || r.task_id)
                 FROM runs r JOIN projects p ON p.id = r.project_id WHERE r.task_id = ?1",
                [t],
                |r| r.try_into(),
            )
            .optional()?;
        if let Some((slug, branch)) = of
            && limits.contains(&slug)
        {
            unproven.extend(super::push_gate::local_proofs(c, t, &branch)?);
        }
    }
    Ok(GateRows {
        latest_ci: ci
            .last()
            .map(|(_, v)| (text(v, "status"), text(v, "head_oid"))),
        // Issue 2375: with the proof taken from a pull request this one replaces.
        failed: failed_heads(c, repo, pr)?,
        unproven,
        pin,
        projects,
        doors,
        limits,
        task,
        review,
        others,
        sent_first,
        orders,
        approvals,
        attempts,
        tests_answer,
        design_tests,
        no_ci: no_ci_rows(c, repo, pr)?,
        merge_yes,
    })
}

/// Issue 2246: for each task of `others`, the newest `check_change_first` (the push refusal of
/// Issue 1436, `push::before_ci`) of a run of that task, or of a run of the same project on the
/// same branch (a fix task goes on with another task's pull request): `(task, test commit,
/// paths)`. A record that cannot be read is left out, so its pull request holds as before.
fn sent_first_of(
    c: &Connection,
    others: &[OpenPr],
) -> rusqlite::Result<Vec<super::gate::SentFirst>> {
    let mut st = c.prepare(
        "SELECT e.payload_json FROM events e JOIN runs r ON r.id = e.run_id
           JOIN runs o ON o.task_id = ?1
         WHERE e.kind = 'check_change_first'
           AND (r.id = o.id OR (o.branch IS NOT NULL AND r.branch = o.branch
                                AND r.project_id = o.project_id))
         ORDER BY e.id DESC LIMIT 1",
    )?;
    let mut out: Vec<super::gate::SentFirst> = Vec::new();
    for o in others {
        if out.iter().any(|(t, _, _)| *t == o.task) {
            continue;
        }
        let Some(text) = st
            .query_row([&o.task], |r| r.get::<_, String>(0))
            .optional()?
        else {
            continue;
        };
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        let (Some(m), Some(paths)) = (v["test_commit"].as_str(), v["paths"].as_array()) else {
            continue;
        };
        let paths = paths
            .iter()
            .filter_map(|p| p.as_str().map(String::from))
            .collect();
        out.push((o.task.clone(), m.to_string(), paths));
    }
    Ok(out)
}

/// Issue 843: the pending entries of `task` answered yes, by the person or (Issue 1201) the
/// operator, that name in `edits_tests` the existing test files they let the gate pass (id,
/// paths), oldest first. The gate's reader (`gate_rows`), and makibad's when it asks again for a
/// head the gate refused as `tests_edited` (Issue 2252, `auto_merge`).
pub(crate) fn tests_yeses(c: &Connection, task: &str) -> rusqlite::Result<Vec<(i64, Vec<String>)>> {
    let mut st = c.prepare(
        "SELECT p.id, json_extract(p.context_json, '$.edits_tests') FROM pending p
           JOIN runs r ON r.id = p.run_id
         WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
           AND p.answer = 'yes' AND p.answered_by IN (?2, ?3)
           AND coalesce(json_extract(p.context_json, '$.by'), '') != 'makibad'
           AND json_type(p.context_json, '$.edits_tests') = 'array'
         ORDER BY p.id",
    )?;
    // Issue 1201: the operator's yes counts as the person's here.
    Ok(st
        .query_map(
            params![task, crate::spec::AGENT_PERSON, crate::spec::AGENT_OPERATOR],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(id, list)| {
            let paths: Vec<String> = serde_json::from_str(&list).unwrap_or_default();
            (id, paths)
        })
        .collect())
}

/// Issue 1759: the person's newest approval of a landing of `repo#pr`: the newest of its
/// `attempted` events (oldest first) made on a merge entry the person approved, when that entry
/// is the newest merge entry of the PR the person answered (a later refusal ends it).
fn merge_yes(
    c: &Connection,
    repo: &str,
    pr: i64,
    attempted: &[(i64, Value)],
) -> rusqlite::Result<Option<MergeYes>> {
    let Some((attempt, a)) = attempted
        .iter()
        .rfind(|(_, a)| a["approved_by"] == "person" && a["pending_id"].is_i64())
    else {
        return Ok(None);
    };
    let newest: Option<(i64, Option<String>, PendingContext)> = c
        .query_row(
            "SELECT id, answer, context_json FROM pending
             WHERE kind = 'merge' AND status = 'answered' AND answered_by = 'person'
               AND lower(json_extract(context_json, '$.repo')) = lower(?1)
               AND json_extract(context_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, PendingContext>(2)?)),
        )
        .optional()?;
    let Some((pending, answer, context)) = newest else {
        return Ok(None);
    };
    if Some(pending) != a["pending_id"].as_i64() || answer.as_deref() != Some("approved") {
        return Ok(None);
    }
    let (Some(head), Some(method)) = (a["head"].as_str(), context.method()) else {
        return Ok(None);
    };
    Ok(Some(MergeYes {
        attempt: *attempt,
        head: head.to_string(),
        pending,
        method: method.to_string(),
        warnings: context.warnings(),
    }))
}

/// The id of the newest record of `repo#pr` (`pr_opened` or `fix_pushed`, which every
/// `prwatch::register` writes, also when it takes up an older watch row again), if any.
pub(in crate::daemon) fn newest_watch(
    w: &StateWriter,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Option<i64>> {
    w.conn().query_row(
        "SELECT max(id) FROM events WHERE kind IN ('pr_opened', 'fix_pushed')
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2",
        params![repo, pr],
        |r| r.get(0),
    )
}

/// The head of the newest record of `repo#pr` (`pr_opened` or `fix_pushed`), if any.
pub(in crate::daemon) fn newest_head(
    w: &StateWriter,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Option<String>> {
    w.conn()
        .query_row(
            "SELECT json_extract(payload_json, '$.head_oid') FROM events
             WHERE kind IN ('pr_opened', 'fix_pushed')
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2
             ORDER BY id DESC LIMIT 1",
            params![repo, pr],
            |r| r.get(0),
        )
        .optional()
        .map(Option::flatten)
}

/// The heads of the failed `ci_completed` events among `ci` (one pull request's).
fn failed_of(ci: &[(i64, Value)]) -> std::collections::BTreeSet<String> {
    ci.iter()
        .filter(|(_, v)| v["status"] == json!("failed"))
        .filter_map(|(_, v)| v["head_oid"].as_str().map(String::from))
        .collect()
}

/// The `ci_completed` payloads of `repo#pr`, oldest first.
fn ci_rows(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<Vec<(i64, Value)>> {
    let mut st =
        c.prepare("SELECT id, payload_json FROM events WHERE kind = 'ci_completed' ORDER BY id")?;
    let rows = st.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, text) = row?;
        if let Some(v) = text.and_then(|t| serde_json::from_str::<Value>(&t).ok())
            && same_pr(&v, repo, pr)
        {
            out.push((id, v));
        }
    }
    Ok(out)
}

/// The heads with a failed `ci_completed` for `repo#pr`: what the merge gate takes as the failed
/// run at a test commit (`GateRows::failed`), and what Issue 307's check before CI reads. Issue
/// 2375: with them, the test commit whose proof the pull request took from one it replaces
/// (`replaced_proofs`).
pub(crate) fn failed_heads(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    let mut failed = failed_of(&ci_rows(c, repo, pr)?);
    failed.extend(replaced_proofs(c, repo, pr)?);
    Ok(failed)
}

/// Issue 2329: the test commits of `repo#pr` whose CI did not fail (`test_commit_unproven`) and
/// that may go on without the test-first proof: the record was made under `repository_mode`
/// `limits`, or the person's own yes answers the entry it names. Never a failed run: the merge
/// gate gives such a commit `ci_not_failed`, a warning only the person's key lands, and Issue
/// 307's check before CI lets the rest of the branch go after it.
pub(crate) fn unproven_heads(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    c.prepare(
        "SELECT DISTINCT json_extract(e.payload_json, '$.test_commit') FROM events e
         WHERE e.kind = 'test_commit_unproven'
           AND lower(json_extract(e.payload_json, '$.repo')) = lower(?1)
           AND json_extract(e.payload_json, '$.pr') = ?2
           AND json_type(e.payload_json, '$.test_commit') = 'text'
           AND (json_extract(e.payload_json, '$.mode') = 'limits'
                OR EXISTS (SELECT 1 FROM pending p
                           WHERE p.id = json_extract(e.payload_json, '$.pending')
                             AND p.status = 'answered' AND p.answer = 'yes'
                             AND p.answered_by = ?3))",
    )?
    .query_map(params![repo, pr, crate::spec::AGENT_PERSON], |r| r.get(0))?
    .collect()
}

/// The heads with a failed `ci_completed` of `repo#pr` itself, read by the pull request's own rows
/// (never a proof it took from another).
fn own_failed_heads(
    c: &Connection,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    c.prepare(
        "SELECT DISTINCT json_extract(payload_json, '$.head_oid') FROM events
         WHERE kind = 'ci_completed'
           AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
           AND json_extract(payload_json, '$.pr') = ?2
           AND json_extract(payload_json, '$.status') = 'failed'
           AND json_extract(payload_json, '$.head_oid') IS NOT NULL",
    )?
    .query_map(params![repo, pr], |r| r.get(0))?
    .collect()
}

/// Issue 2375: the test commits whose proof `repo#pr` took from a pull request it replaces: the
/// `proof_head` of each `pr_opened` of it that names `replaces`, kept only while that pull request
/// has a failed `ci_completed` of its own there (the record claims, the ledger proves).
fn replaced_proofs(c: &Connection, repo: &str, pr: i64) -> rusqlite::Result<Vec<String>> {
    let payloads: Vec<Option<String>> = c
        .prepare(
            "SELECT payload_json FROM events
             WHERE kind = 'pr_opened'
               AND lower(json_extract(payload_json, '$.repo')) = lower(?1)
               AND json_extract(payload_json, '$.pr') = ?2",
        )?
        .query_map(params![repo, pr], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for v in payloads
        .into_iter()
        .flatten()
        .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
    {
        let (Some(n1), Some(m)) = (v["replaces"].as_i64(), v["proof_head"].as_str()) else {
            continue;
        };
        if n1 != pr && own_failed_heads(c, repo, n1)?.contains(m) {
            out.push(m.to_string());
        }
    }
    Ok(out)
}

/// Issue 2375: the pull requests `pr` of task `task` may replace: each other pull request of
/// `repo` watched by the task's run that is not merged and that the ledger reads closed (its
/// newest `pr_closed`, `pr_reopened`, `pr_opened` or `fix_pushed` is `pr_closed`), with its own
/// failed heads (never a proof it took itself: no chains), oldest first. One with none is left
/// out. Whether its head branch is the pull request's own is read at GitHub (`pr_before_ci`).
pub(in crate::daemon) fn replaced_candidates(
    c: &Connection,
    task: &str,
    repo: &str,
    pr: i64,
) -> rusqlite::Result<Vec<(i64, std::collections::BTreeSet<String>)>> {
    let prs: Vec<i64> = c
        .prepare(
            "SELECT p.pr FROM pr_watches p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND lower(p.repo) = lower(?2) AND p.pr != ?3
               AND NOT EXISTS (SELECT 1 FROM events m WHERE m.kind = 'pr_merged'
                 AND json_valid(m.payload_json)
                 AND lower(json_extract(m.payload_json, '$.repo')) = lower(?2)
                 AND json_extract(m.payload_json, '$.pr') = +p.pr)
               AND coalesce((SELECT e.kind = 'pr_closed' FROM events e
                 WHERE e.kind IN ('pr_closed', 'pr_reopened', 'pr_opened', 'fix_pushed')
                   AND json_valid(e.payload_json)
                   AND lower(json_extract(e.payload_json, '$.repo')) = lower(?2)
                   AND json_extract(e.payload_json, '$.pr') = +p.pr
                 ORDER BY e.id DESC LIMIT 1), 0)
             GROUP BY p.pr ORDER BY min(p.id)",
        )?
        .query_map(params![task, repo, pr], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for n1 in prs {
        let failed = own_failed_heads(c, repo, n1)?;
        if !failed.is_empty() {
            out.push((n1, failed));
        }
    }
    Ok(out)
}

/// What `pr_before_ci` let through.
pub(in crate::daemon) struct Passed {
    /// `head` is a merge commit of the base onto the head recorded last (Issues 358, 1194).
    pub(in crate::daemon) base_merge: bool,
    /// Issue 2375: the pull request replaced and the test commit whose failed run there is the
    /// proof taken.
    pub(in crate::daemon) replaces: Option<(i64, String)>,
}

/// Issue 307, before `pr opened|pushed` is recorded (outside the door's lock: it reads GitHub and
/// git). Let through only what the merge gate can never pass: a repository that is no project's,
/// or a project clone whose origin does not name it (the gate fetches only through such an
/// origin). Otherwise the pull request is read and fetched as the gate does, and
/// `gate::before_ci` judges the head against the failed runs recorded for this pull request; what
/// cannot be read refuses. Let through, the answer says whether `head` is a merge commit of the
/// base onto `prev`, the head recorded last (Issues 358, 1194: also one that resolved a
/// conflict); unchecked, it is not. Issue 2375: a test commit with no failed run of this pull
/// request's own is taken from the first of `replaced` (`replaced_candidates`) that failed there
/// and whose head branch at GitHub is this pull request's; one whose branch differs or cannot be
/// read is passed over. The one taken is in the answer.
#[allow(clippy::too_many_arguments)]
pub(in crate::daemon) fn pr_before_ci(
    projects: &[(String, Option<String>)],
    failed: &std::collections::BTreeSet<String>,
    replaced: &[(i64, std::collections::BTreeSet<String>)],
    repo: &str,
    pr: i64,
    head: &str,
    prev: Option<&str>,
    mine: Option<&str>,
) -> Result<Passed, Before> {
    use super::gate;
    let Some(clone) = read_clone(projects, repo) else {
        return Ok(Passed {
            base_merge: false,
            replaces: None,
        });
    };
    let why = |e: gate::Reject| {
        Before::Ci(format!(
            "{repo}#{pr} cannot be checked before CI (Issue 307): {}; nothing was recorded",
            e.0
        ))
    };
    let program = super::gh::program();
    let (_url, base_branch, api_head, head_branch) = gate::pr_view_branch_read(&program, repo, pr)
        .map_err(gate::Reject::from)
        .map_err(why)?;
    // Issue 1189: the task named is the one whose branch the pull request is from.
    if mine.is_some_and(|m| m != head_branch) {
        return Err(Before::Branch(head_branch));
    }
    let (base, fetched) = gate::fetch(&clone, repo, pr, &base_branch).map_err(why)?;
    if fetched != head {
        // Issue 2351: GitHub's pull ref can lag behind the head the API reports. The head is
        // judged when the API names it and the head branch at origin is at it too.
        let held = gate::branch_holds(
            &clone,
            repo,
            pr,
            head,
            &fetched,
            &api_head,
            &head_branch,
            None,
        );
        if let Err(lag) = held {
            return Err(Before::Ci(format!(
                "{repo}#{pr} has the head {}; record the head the pull request has (once makibad's push notice names it)",
                lag.names(head)
            )));
        }
    }
    let taken: std::cell::RefCell<Option<(i64, String)>> = std::cell::RefCell::new(None);
    let proof = |sha: &str| {
        if failed.contains(sha) {
            return true;
        }
        // Issue 2375: a closed pull request of the task, from this head branch, that failed here.
        let found = replaced
            .iter()
            .filter(|(_, heads)| heads.contains(sha))
            .find(|(n1, _)| {
                gate::pr_view_branch_read(&program, repo, *n1)
                    .is_ok_and(|(_, _, _, branch)| branch == head_branch)
            });
        match found {
            Some((n1, _)) => {
                *taken.borrow_mut() = Some((*n1, sha.to_string()));
                true
            }
            None => false,
        }
    };
    gate::before_ci(&clone, &base, head, &proof, &format!("for {repo}#{pr}"))
        .map_err(|e| Before::Ci(e.0))?;
    Ok(Passed {
        base_merge: prev
            .is_some_and(|p| p != head && gate::merge_of_base_onto(&clone, &base, p, head)),
        replaces: taken.into_inner(),
    })
}

/// Why `pr` was refused by what it read outside the door's lock.
pub(in crate::daemon) enum Before {
    /// Issue 307's check before CI, or a read it needs that failed.
    Ci(String),
    /// Issue 1189: the pull request's head branch at GitHub, which is not the task's.
    Branch(String),
}

/// The project clone the `pr` verb reads `repo` through: a project's clone whose `origin` names
/// it. None: GitHub is not read (the merge gate can never pass such a pull request).
fn read_clone(projects: &[(String, Option<String>)], repo: &str) -> Option<PathBuf> {
    use super::gate;
    let repos = super::prepare::Places::from_env(Path::new("")).repos;
    let clone = gate::clone_of(projects, &repos, &repo.to_lowercase())?;
    gate::origin_of(&clone, repo).ok()?;
    Some(clone)
}

/// Issue 1189, for `pr rerun`: the pull request's head branch at GitHub, read as `pr_before_ci`
/// reads it and for the same repositories (None for the others). A read that fails refuses.
pub(super) fn pr_head_branch(
    projects: &[(String, Option<String>)],
    repo: &str,
    pr: i64,
) -> Result<Option<String>, String> {
    if read_clone(projects, repo).is_none() {
        return Ok(None);
    }
    let program = super::gh::program();
    match super::gate::pr_view_branch_read(&program, repo, pr) {
        Ok((_, _, _, branch)) => Ok(Some(branch)),
        Err(e) => Err(format!(
            "{repo}#{pr}: its head branch cannot be read: {}; nothing was recorded",
            super::gate::Reject::from(e).0
        )),
    }
}

/// The active projects (slug, origin URL), as the `pr` verb's reads outside the lock take them.
pub(in crate::daemon) fn active_projects(
    w: &StateWriter,
) -> rusqlite::Result<Vec<(String, Option<String>)>> {
    w.conn()
        .prepare("SELECT slug, origin_url FROM projects WHERE status = 'active' ORDER BY slug")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

/// The run's branch: `makiba/<task>` when it has none, as push.rs takes it. None: no such run.
pub(super) fn run_branch(c: &Connection, task: &str) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT COALESCE(branch, 'makiba/' || task_id) FROM runs WHERE task_id = ?1",
        [task],
        |r| r.get(0),
    )
    .optional()
}

/// Issue 1189: the refusal of a `pr` whose task's branch `mine` is not `branch`, the pull
/// request's head branch at GitHub; it names the newest run of a project of `repo` on `branch`.
pub(super) fn branch_refusal(
    w: &StateWriter,
    args: &Value,
    repo: &str,
    pr: i64,
    mine: Option<&str>,
    branch: &str,
) -> Result<DoorError, DoorError> {
    let task = args.get("task").and_then(Value::as_str).unwrap_or_default();
    let runs: Vec<(String, Option<String>)> = w
        .conn()
        .prepare(
            "SELECT r.task_id, p.origin_url FROM runs r JOIN projects p ON p.id = r.project_id
              WHERE COALESCE(r.branch, 'makiba/' || r.task_id) = ?1 ORDER BY r.id DESC",
        )
        .and_then(|mut st| {
            st.query_map([branch], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()
        })
        .map_err(internal)?;
    let owner = runs.into_iter().find_map(|(t, url)| {
        url.as_deref()
            .and_then(super::triage::owner_repo_from_url)
            .is_some_and(|r| r.eq_ignore_ascii_case(repo))
            .then_some(t)
    });
    Ok(refuse(
        ErrorKind::Conflict,
        format!(
            "{repo}#{pr}: its head branch at GitHub is {branch}, not {}, the branch of {task}; nothing was recorded",
            mine.unwrap_or_default()
        ),
        owner.map_or(String::new(), |o| format!("record it with task {o}")),
    ))
}

/// `(repo, pr, head)` of a `gate` request.
/// The argument `repo` as the gate takes it: `owner/name`, each part letters, digits, `.`, `_`
/// or `-` (shared by `merge` action `order`, Issue 338).
pub(super) fn repo_arg(args: &Value) -> Result<&str, DoorError> {
    let repo = str_arg(args, "repo")?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if !repo.split_once('/').is_some_and(|(o, n)| ok(o) && ok(n)) {
        return Err(usage(format!("repo is owner/name, not {repo:?}")));
    }
    Ok(repo)
}

pub(super) fn gate_args(args: &Value) -> Result<(String, i64, String), DoorError> {
    let repo = repo_arg(args)?;
    let pr = args["pr"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(|| usage("the argument pr (a number) is missing"))?;
    let head = str_arg(args, "head")?;
    if head.len() != 40
        || !head
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(usage(
            "head is the full 40-character commit id, in lowercase",
        ));
    }
    Ok((repo.to_string(), pr, head.to_string()))
}

/// What the gate found outside the door's lock: refused before the git checks, a read of GitHub
/// that still failed after its tries (Issue 512: nothing about the pull request), or the verdict.
pub(super) enum Found {
    Before(String),
    Unavailable(String),
    Ran(Box<super::gate::Verdict>, bool, Value),
}

/// The review state of the PR's head `head` (`review_state`) and `left`, what is left to fix, for
/// the warning the person approves; its `review` is the round's own record, so that the approval
/// holds for no other round. Issue 2810: a state `passed` or `blockers` is the newest round's, and
/// so is what is left; Blockers alone are the state `blockers`, with its own warning; with more
/// beside them, all are listed. Issue 2848: in every other state it is what the newest passed round
/// left, so that no later attempt and no new commit hides it. A docs-only change needs no review.
fn gate_review(rows: &GateRows, clone: &Path, base: &str, head: &str, docs: bool) -> Value {
    let mut r = review_state(rows, clone, base, head, docs);
    let rv = &rows.review;
    let left = match r["state"].as_str().unwrap_or_default() {
        "passed" | "blockers" => rv
            .row
            .as_ref()
            .map_or(Value::Null, |(id, l)| left_of(*id, l)),
        "not-required" => Value::Null,
        _ => left_behind(rv.read.as_ref()),
    };
    if !left.is_null() {
        r["left"] = left;
    }
    r
}

/// The review state of the PR's head `head` (Issue 263), from the task's last diff review: `state`
/// is `passed`, `blockers` (passed, with blockers found: not a pass), `none`, `stale`,
/// `not-established` or `not-required` (only Markdown or `docs/` changed). A review of another
/// head is carried to this one only when the PR's own changes are byte-equal (a join commit of
/// the base, a rebase); otherwise it is stale. Issue 564: for code, the head the PR is held to is
/// that of the newest passed diff review that names one (its reader read the change), so a later
/// attempt that read nothing does not hide it; with none, the last diff review's. Issue 557: a
/// docs-only PR needs no review, but when its task's worker ran a passed diff review of a head, a
/// head after it is held the same way (stale unless carried), whatever that review found.
fn review_state(rows: &GateRows, clone: &Path, base: &str, head: &str, docs: bool) -> Value {
    let mut r = json!({"state": "not-established", "head": head});
    if docs {
        r["state"] = json!("not-required");
        if rows.task.is_some()
            && let Some((_, l)) = &rows.review.read
        {
            r["reviewed_head"] = l["head"].clone();
            if let Some(rh) = l["head"].as_str()
                && rh != head
            {
                carry(&mut r, clone, base, rh, head, true);
            }
        }
        return r;
    }
    let rv = &rows.review;
    if rows.task.is_none() {
        r["reason"] = json!("no task of makiba is tied to this PR by a watch");
        return r;
    }
    match rv.kind.as_deref() {
        None => {
            r["reason"] = json!("the PR's task has no launched run");
            return r;
        }
        Some("code") => {}
        Some(_) => {
            r["reason"] =
                json!("the PR's task is not a code task, and the PR changes more than docs");
            return r;
        }
    }
    let lost = rv
        .lost
        .as_ref()
        .map(|l| json!({"round": l.round, "head": l.head, "start": l.start}));
    let Some((_, l)) = &rv.row else {
        r["state"] = json!("none");
        // Issue 2829: a warning of its own beside the state's (`lost_warning`).
        if let Some(lost) = lost {
            r["lost"] = lost;
        }
        return r;
    };
    // Issue 564: the stale check judges from the newest passed round that names a head, as for
    // docs (Issue 557), so a later attempt that read nothing cannot hide the head a reader read;
    // with no such round, from the newest row as before.
    let (judged, passed) = match &rv.read {
        Some((_, p)) => (p, true),
        None => (l, l["verdict"] == json!("passed")),
    };
    r["reviewed_head"] = judged["head"].clone();
    if let Some(rh) = judged["head"].as_str()
        && rh != head
    {
        carry(&mut r, clone, base, rh, head, passed);
    }
    if r["state"] == json!("stale") {
        return r;
    }
    for k in ["reader", "round", "allowed", "findings", "reason", "tests"] {
        if !l[k].is_null() {
            r[k] = l[k].clone();
        }
    }
    r["state"] = json!(match l["verdict"].as_str() {
        Some("passed") if l["findings"]["blocker"].as_i64().unwrap_or(0) > 0 => "blockers",
        Some("passed") => "passed",
        _ => "not-established",
    });
    // Issue 2829: a round whose answer was lost stands against every earlier one.
    if let (Some(l), Some(lost)) = (&rv.lost, lost) {
        r["state"] = json!("not-established");
        r["reason"] = json!(l.words());
        r["lost"] = lost;
    }
    // Issue 1849: a carry over a resolved merge vouches for no test edit and no refactor claim.
    let resolved = !r["resolved"].is_null();
    // Issue 1694: the verdict is the round's whose head the state was judged from.
    if r["state"] == json!("passed")
        && !resolved
        && l["head"] == judged["head"]
        && l["same_checks"] == json!(true)
    {
        r["same_checks"] = json!(true);
    }
    // Issue 1103: the round judged from was asked to check a refactor-only claim.
    if passed && !resolved && judged["refactor_claimed"] == json!(true) {
        r["refactor_claimed"] = json!(true);
    }
    r
}

/// Issue 344: a review of `rh` is carried to `head` only over clean merges of the base (and, for
/// code, only a passed one: `passed`). Issue 857: `rh` must be an ancestor of `head`, and the own
/// changes need not be byte-equal (a clean merge brings nothing beyond the base, even into a file
/// the pull request changes); `same_changes` still says whether they are. Not carried, `r` becomes
/// `stale` and names the commits no review read.
fn carry(r: &mut Value, clone: &Path, base: &str, rh: &str, head: &str, passed: bool) {
    // Issue 1849: also over merges of the base that resolved only their conflicts; those are
    // named in `resolved`, and nothing the reader alone vouched for is carried over them.
    let after = super::gate::after_review_resolved(clone, base, rh, head);
    let merges_only = matches!(&after, Ok((_, not_merges)) if not_merges.is_empty());
    let carried = merges_only && passed && super::gate::descends(clone, rh, head);
    if carried {
        match super::gate::after_review(clone, base, rh, head) {
            Ok((_, strict)) if strict.is_empty() => {}
            Ok((_, strict)) => r["resolved"] = json!(strict),
            Err(e) => r["resolved"] = json!([e.0]),
        }
    }
    let same = carried && super::gate::same_changes(clone, base, rh, head);
    if !carried {
        r["state"] = json!("stale");
        match after {
            Ok((all, not_merges)) => {
                let unread = if not_merges.is_empty() {
                    all
                } else {
                    not_merges
                };
                r["unread"] = json!(unread);
            }
            Err(e) => r["unread_error"] = json!(e.0),
        }
    }
    r["same_changes"] = json!(same);
}

/// The line the gate's answer carries for a review state.
fn gate_review_line(r: &Value) -> String {
    let short = |v: &Value| {
        v.as_str()
            .map(|s| s[..s.len().min(12)].to_string())
            .unwrap_or_default()
    };
    let head = short(&r["head"]);
    match r["state"].as_str().unwrap_or_default() {
        "blockers" => format!(
            "review of {head}: passed by {} but with {} blocker(s) found",
            r["reader"].as_str().unwrap_or("?"),
            r["findings"]["blocker"]
        ),
        "stale" => {
            let unread: Vec<String> = r["unread"]
                .as_array()
                .map(|a| a.iter().map(short).collect())
                .unwrap_or_default();
            let named = match unread.len() {
                0 => "unknown".to_string(),
                n if n > 20 => format!("{}, and {} more", unread[..20].join(", "), n - 20),
                _ => unread.join(", "),
            };
            format!(
                "review of {head}: stale (the last diff review read {}; commits no diff review read: {named})",
                short(&r["reviewed_head"])
            )
        }
        // Issue 2829: word for word the row `review_lost`.
        "not-established" if r["lost"].is_object() => format!(
            "review of {head}: {}",
            r["reason"].as_str().unwrap_or_default()
        ),
        "not-required" => {
            format!("review of {head}: not required (only Markdown or docs/ changed)")
        }
        "passed" if r["same_changes"] == json!(true) => format!(
            "{} (read {}, same changes)",
            review_line(r),
            short(&r["reviewed_head"])
        ),
        "passed" if r["same_changes"] == json!(false) => format!(
            "{} (read {}, only clean merges of the base since)",
            review_line(r),
            short(&r["reviewed_head"])
        ),
        _ => review_line(r),
    }
}

/// The warning of the merge order, with its parts (Issue 1603).
pub(crate) fn order_warning(repo: &str, pr: i64, m: &super::gate::MergeOrder) -> Warned {
    let short = |sha: &str| sha[..sha.len().min(7)].to_string();
    let waits: Vec<Value> = m
        .waits_for
        .iter()
        .map(|w| {
            json!({"n": w.pr.to_string(), "task": w.task, "commit": short(&w.test_commit),
                   "files": w.declared.join(", ")})
        })
        .collect();
    let unread: Vec<Value> = m
        .not_read
        .iter()
        .map(|(n, t, why)| json!({"n": n.to_string(), "task": t, "why": why}))
        .collect();
    let mutual: Vec<String> = m
        .waits_for
        .iter()
        .filter(|w| w.check_adding)
        .map(|w| format!("#{}", w.pr))
        .collect();
    Warned {
        line: merge_order_line(repo, pr, m),
        part: json!({
            "key": "order", "pr": format!("{repo}#{pr}"),
            "paths": &m.paths[..m.paths.len().min(10)],
            "more": (m.paths.len() > 10).then(|| (m.paths.len() - 10).to_string()),
            "waits": waits, "unread": unread,
            "mutual": (!mutual.is_empty()).then(|| mutual.join(", ")),
        }),
    }
}

/// The line of the merge order (Issue 331): the check paths, the open pull requests that hold
/// the pull request and those that could not be read.
fn merge_order_line(repo: &str, pr: i64, m: &super::gate::MergeOrder) -> String {
    let paths = if m.paths.len() > 10 {
        format!(
            "{}, and {} more",
            m.paths[..10].join(", "),
            m.paths.len() - 10
        )
    } else {
        m.paths.join(", ")
    };
    let mut line = format!(
        "{repo}#{pr} changes {paths}, the project's check paths (it may add or tighten a check over its tests); open pull requests have test commits whose declared tests cannot change"
    );
    let waiting: Vec<String> = m
        .waits_for
        .iter()
        .map(|w| {
            format!(
                "#{} (task {}, test commit {}: {})",
                w.pr,
                w.task,
                &w.test_commit[..w.test_commit.len().min(7)],
                w.declared.join(", ")
            )
        })
        .collect();
    if !waiting.is_empty() {
        line = format!("{line}: {}", waiting.join(", "));
    }
    if !m.not_read.is_empty() {
        let unread: Vec<String> = m
            .not_read
            .iter()
            .map(|(n, t, why)| format!("#{n} (task {t}: {why})"))
            .collect();
        line = format!(
            "{line}; not read, so held as if waiting: {}",
            unread.join(", ")
        );
    }
    let mutual: Vec<String> = m
        .waits_for
        .iter()
        .filter(|w| w.check_adding)
        .map(|w| format!("#{}", w.pr))
        .collect();
    if !mutual.is_empty() {
        line = format!(
            "{line}; {} may add a check too: the two hold each other, and the person decides their order",
            mutual.join(", ")
        );
    }
    line
}

/// The gate's reads of GitHub and git: no lock is held while they run.
pub(super) fn gate_outside(rows: &GateRows, repo: &str, pr: i64, head: &str) -> Found {
    use super::gate;
    let program = super::gh::program();
    let (url, base_branch, view_head) = match gate::pr_view_read(&program, repo, pr) {
        Ok(v) => v,
        Err(gate::Fault::Refused(why)) => return Found::Before(why),
        Err(gate::Fault::Unavailable(why)) => return Found::Unavailable(why),
    };
    if view_head != head {
        return Found::Before(format!(
            "the PR head is {}, not {}; wait for CI on the current head",
            &view_head[..view_head.len().min(12)],
            &head[..12]
        ));
    }
    let latest_ci = rows
        .latest_ci
        .as_ref()
        .map(|(s, h)| (s.as_str(), h.as_str()));
    let latest = rows
        .latest_ci
        .as_ref()
        .map_or("none".to_string(), |(s, h)| {
            format!("{s} at {}", &h[..h.len().min(12)])
        });
    let no_pass = format!(
        "no passed ci_completed for {repo}#{pr} at {} (latest: {latest})",
        &head[..12]
    );
    // Issue 592: a head whose CI failed there is judged on, as one whose acceptance check may
    // have failed by construction (`gate::evaluate_failed`); its refusal starts with today's.
    let failed_here = latest_ci == Some(("failed", head));
    // Issue 1530: with no CI result at the head, the pull request goes on only as one of a
    // repository without CI, and every condition of that reading holds.
    let no_result = latest_ci != Some(("passed", head)) && !failed_here;
    let refused = |which: &str| {
        Found::Before(format!(
            "{no_pass}; record the head with the pr tool and wait for the CI notice. Not taken as a repository without CI: {which}; if it has none, the person merges it in the GitHub web UI"
        ))
    };
    if no_result && let Some(which) = rows.no_ci.not_watched(head) {
        return refused(which);
    }
    let repos = super::prepare::Places::from_env(Path::new("")).repos;
    let Some(clone) = gate::clone_of(&rows.projects, &repos, &repo.to_lowercase()) else {
        return Found::Before(format!(
            "no project's repository in {} is {repo}",
            repos.display()
        ));
    };
    let project = rows
        .no_ci
        .projects
        .iter()
        .find(|(slug, ..)| clone.file_name().is_some_and(|n| n == slug.as_str()));
    if no_result && project.and_then(|(_, b, _)| b.as_deref()) != Some(base_branch.as_str()) {
        return refused(&format!(
            "the base {base_branch} is not the project's recorded default branch"
        ));
    }
    let (base, fetched) = match gate::fetch_read(&clone, repo, pr, &base_branch) {
        Ok(ids) => ids,
        Err(gate::Fault::Refused(why)) => return Found::Before(why),
        Err(gate::Fault::Unavailable(why)) => return Found::Unavailable(why),
    };
    if fetched != head {
        // Issue 2360: GitHub's pull ref can lag behind the head; the head is judged when GitHub's
        // API, read again now, names it and the head branch at origin is at it too.
        if let Err(lag) =
            gate::past_lagging_pull_ref(&clone, &program, repo, pr, head, &fetched, None)
        {
            return Found::Before(format!(
                "{repo}#{pr} has the head {}; ask again",
                lag.names(head)
            ));
        }
    }
    // Issue 2394: the lists the person set at the door for this project.
    let door = rows
        .doors
        .iter()
        .find(|(slug, _)| clone.file_name().is_some_and(|n| n == slug.as_str()))
        .map(|(_, d)| d.clone())
        .unwrap_or_default();
    // Issue 2395: whether the project is under `repository_mode` `limits`, as the rows read it.
    let limits = rows
        .limits
        .iter()
        .any(|slug| clone.file_name().is_some_and(|n| n == slug.as_str()));
    let mut v = gate::Verdict {
        base: base.clone(),
        head: head.to_string(),
        github_repo: gate::github_repo_of(&url, repo, pr),
        door: door.clone(),
        limits,
        ..Default::default()
    };
    let mut ci = gate::Ci::new(&program);
    let failed = |sha: &str| Ok(rows.failed.contains(sha));
    // Issue 592: the newest acceptance approval of this head, of any method, is the one judged.
    // Issue 1801: with none of this head, the newest of an earlier head that this head carries
    // (only clean merges of the base after it, the set's paths and the checker as they were).
    let approval = rows
        .approvals
        .iter()
        .rfind(|(_, a)| a["head"].as_str() == Some(head))
        .or_else(|| {
            if no_result || failed_here {
                return None;
            }
            rows.approvals.iter().rev().find(|(_, a)| {
                a["head"].as_str().is_some_and(|signed| {
                    gate::acceptance_carries(&clone, &base, signed, head, &approval_set(a))
                })
            })
        });
    let judged = if no_result {
        let required = project.and_then(|(.., r)| r.clone());
        let pin = rows.pin.as_ref();
        let branch = &base_branch;
        match gate::without_ci(&clone, &base, head, branch, repo, required, pin, &mut ci) {
            Ok(gate::WithoutCi::Plain) => {
                v.result = "no_ci".into();
                v.reason = no_pass.clone();
                Ok(())
            }
            Ok(gate::WithoutCi::Publishing(files)) => {
                v.result = "no_ci_publish".into();
                v.reason = no_pass.clone();
                v.publishes = files;
                Ok(())
            }
            Ok(gate::WithoutCi::No(which)) => return refused(&which),
            Err(e) => match ci.unavailable() {
                Some(why) => return Found::Unavailable(why.to_string()),
                None => return refused(&e.0),
            },
        }
    } else if failed_here {
        let judged =
            gate::evaluate_failed(&clone, &base, head, repo, rows.pin.as_ref(), &mut ci, &mut v)
                .and_then(|()| match &v.github_repo {
                    Some(_) => Ok(()),
                    None => Err(gate::Reject(format!(
                        "the pull request's url {url:?} does not name {repo}#{pr} on GitHub, so no approval text can name it"
                    ))),
                })
                .map_err(|e| {
                    gate::Reject(format!("{no_pass}; not failed by construction: {}", e.0))
                });
        // Issue 2395: under `limits` no CI reads `.github/acceptance-approvers`, so makibad checks
        // the newest approval of this very head itself, against the person's approval key.
        if judged.is_ok()
            && v.limits
            && let (Some((id, a)), Some(github)) = (approval, v.github_repo.clone())
        {
            let pending = a["pending_id"].as_i64().unwrap_or_default();
            match gate::limits_approval(&github, pr, head, &v.acceptance_failures, a) {
                Ok(p) => {
                    v.approved_in = Some((*id, p));
                    v.reason = format!(
                        "{}; makibad checked the signature of the acceptance approval in pending {p} against the person's approval key (repository_mode limits)",
                        v.reason
                    );
                }
                Err(why) => {
                    v.reason = format!(
                        "{}; the acceptance approval in pending {pending} is not taken under repository_mode limits: {why}",
                        v.reason
                    );
                }
            }
        }
        judged
    } else if let Some((id, a)) = approval {
        let set = approval_set(a);
        let pending = a["pending_id"].as_i64().unwrap_or_default();
        gate::evaluate_approved(
            &clone,
            &base,
            head,
            repo,
            rows.pin.as_ref(),
            &mut ci,
            &set,
            (*id, pending),
            &mut v,
        )
    } else {
        // Issue 1169: the person's yes naming the declared test lifts condition (a) for it.
        // Issue 2329: a test commit whose CI did not fail and that may go on is `ci_not_failed`.
        gate::evaluate_unproven(
            &clone,
            &base,
            head,
            repo,
            rows.pin.as_ref(),
            &mut ci,
            &failed,
            &|sha| rows.unproven.contains(sha),
            &rows.design_tests,
            &mut v,
        )
    };
    if let Err(e) = judged {
        // A read of GitHub that still failed is the cause of the error: not a refusal (Issue 512).
        // The verdict goes on, so that the test commit found is recorded (the pin) and the rules
        // on the content still apply; `judge` answers `unavailable` only if none refuses.
        v.result = if ci.unavailable().is_some() {
            "unavailable"
        } else {
            "rejected"
        }
        .into();
        v.reason = e.0;
    }
    // The tests edited after the test commit (Issue 282). A comparison that cannot be made is
    // never read as "none edited".
    match gate::edited_test_lines(&clone, &base, head, v.manifest_commit.as_deref(), &v.paths) {
        Ok(mut edited) => {
            // Issue 1757: the release-version test moved to the next release, exactly as
            // Cargo.toml says, is no edited test to ask about.
            if edited.iter().any(|(p, _)| p == gate::RELEASE_TEST)
                && gate::release_bump(&clone, &base, head)
            {
                edited.retain(|(p, _)| p != gate::RELEASE_TEST);
            }
            v.edited_tests = edited.iter().map(|(p, _)| p.clone()).collect();
            // Issue 2410: what changed in each, for the person's question.
            v.edited_lines = edited;
        }
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the tests at head could not be compared with those before the test commit: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    // Issue 513: helpers changed after the test commit and helpers the base changed after it,
    // with the diff stat of the first and of the declared paths the base merged in. A comparison that
    // cannot be made is never read as "none".
    if let Some(m) = v.manifest_commit.clone() {
        let read = gate::helper_changes(&clone, &base, head, &m, &v.paths).and_then(|(c, b)| {
            v.helpers_changed = c;
            v.base_helpers = b;
            let own: Vec<&gate::Change> = v
                .helpers_changed
                .iter()
                .chain(v.merged_tests.iter())
                .collect();
            gate::diff_stat(&clone, &m, head, &own)
        });
        match read {
            Ok(stats) => {
                v.helper_stats = stats;
            }
            Err(e) => {
                v.helpers_changed.clear();
                v.base_helpers.clear();
                if v.result != "rejected" {
                    v.result = "rejected".into();
                    v.reason = format!(
                        "the test helpers at head and at the base could not be compared with those of the test commit: {}",
                        e.0
                    );
                }
            }
        }
    }
    // Issue 843 (design-tests-approval.md): the person's yes to entries of the task that name the
    // existing tests it edits covers this head when every edited test is among them. The content
    // is not bound: the yes was given at design, before any.
    if !v.edited_tests.is_empty()
        && v.edited_tests
            .iter()
            .all(|p| rows.design_tests.iter().any(|(_, l)| l.contains(p)))
    {
        let ids: Vec<i64> = rows
            .design_tests
            .iter()
            .filter(|(_, l)| v.edited_tests.iter().any(|p| l.contains(p)))
            .map(|(id, _)| *id)
            .collect();
        v.tests_designed = Some(ids);
    }
    // Issue 663: the person's yes to a `tests` stop of an earlier head holds for this one when the
    // head would be asked the same thing again over clean merges of the base: the same Issue 513
    // lines (their object ids bind the contents), the edited tests among those approved with the
    // same own change. A git that fails is "does not hold": the stop is asked as before. Issue
    // 686: it holds at the approved head itself too, when what is asked there now (judged again
    // against the base as it is) is among what was approved.
    // Issue 867: the edited tests the person approved at design are not asked in the stop (the
    // door's `stop_edited`), so they are not compared with its tests either.
    let asked: &[String] = if v.tests_designed.is_some() {
        &[]
    } else {
        &v.edited_tests
    };
    if let Some(a) = rows.tests_approval()
        && (!v.edited_tests.is_empty() || !helper_lines(&v).is_empty())
        && helper_lines(&v) == asked_before(&a.helpers)
        && ((a.head == head && asked.iter().all(|p| a.tests.contains(p)))
            || gate::tests_carry(&clone, &base, &a.head, head, &a.tests, asked))
    {
        v.tests_carried = Some((a.id, a.head));
    }
    // Issue 1759: the person's approval of a landing at an earlier head carries to this one when
    // only merges of the base came after it and the branch's own change is the same patch.
    if let Some(y) = &rows.merge_yes
        && gate::approval_carries(&clone, &base, &y.head, head)
    {
        v.merge_carried = Some((y.pending, y.head.clone()));
    }
    // Issue 1535: whether what this head asks about its tests is only about everyday test files,
    // and whether it changes the list that says which are not.
    let asked_files: Vec<&str> = v
        .edited_tests
        .iter()
        .map(String::as_str)
        .chain(v.helpers_changed.iter().map(|c| c.path.as_str()))
        .collect();
    let everyday = v.merged_tests.is_empty()
        && gate::everyday_only_with(&clone, &base, head, &asked_files, &door);
    v.everyday = everyday;
    match gate::own_paths(&clone, &base, head) {
        Ok(own) => {
            use super::design_approval::{drops_lines_name, trust_list_changed};
            v.list_changed = trust_list_changed(&own);
            // Not asked of `own`, which is read against one merge base alone.
            v.names_dropped = drops_lines_name(&clone, &base, head);
        }
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the gate could not read whether this pull request changes the list of safety tests: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    // Issue 2900: the design-hold lists it changes. A read that fails refuses, and is named beside
    // an earlier refusal too, so that no pass of that refusal hides it.
    match super::design_approval::hold_lists_changed(&clone, &base, head) {
        Some(files) => v.hold_changed = files,
        None => {
            let why =
                "the gate could not read whether this pull request changes a design-hold list";
            v.reason = if v.result == "rejected" {
                format!("{}; {why}", v.reason)
            } else {
                why.into()
            };
            v.result = "rejected".into();
        }
    }
    // The merge order (Issue 331): read here, with no lock held, as every fetch of the gate. A
    // read that fails is never read as "not check-adding".
    let others: Vec<(String, i64)> = rows.others.iter().map(|o| (o.task.clone(), o.pr)).collect();
    let mut seen = std::collections::BTreeSet::new();
    let others: Vec<(String, i64)> = others
        .into_iter()
        .filter(|(_, n)| seen.insert(*n))
        .collect();
    match gate::merge_order_with(
        &program,
        &clone,
        repo,
        &base,
        &base_branch,
        head,
        &others,
        &rows.sent_first,
        &door,
    ) {
        // A pull request that could not be read from GitHub (Issue 512) is kept in the order:
        // `judge` decides what it means once every rule on the content has been applied.
        Ok(m) => v.merge_order = m,
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the gate could not read whether this pull request may add a check over tests/: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    // The language check (Issue 339): a read that fails is never read as "no change".
    match gate::language_change(&clone, &base, head) {
        Ok(l) => v.language_change = l,
        Err(e) if v.result != "rejected" => {
            v.result = "rejected".into();
            v.reason = format!(
                "the gate could not read whether this pull request changes the language check: {}",
                e.0
            );
        }
        Err(_) => {}
    }
    let docs = gate::docs_only(&clone, &base, head);
    let review = gate_review(rows, &clone, &base, head, docs);
    // Issue 2331: the lists a change of makiba's lists alone touches, whatever the verdict, so
    // that the door names each (only `no_manifest` is spared a test, below).
    let lists = gate::lists_only(&clone, &base, head);
    v.makiba_lists = lists.clone().unwrap_or_default();
    // Issue 1103: a pull request with no test commit that changes only tests, or that declares a
    // refactor the passed diff review of this head was asked to check (and leaves `.github/`
    // alone), lands under acceptance as a docs-only one does; every later rule still applies.
    if v.result == "no_manifest" && !docs {
        if gate::test_only(&clone, &base, head) {
            v.without_test = Some("test_only");
        } else if lists.is_some() {
            // Issue 2331: only makiba's lists, which no CI runs: under acceptance the door makes
            // it the person's entry, with a warning for each list; under human it drops the kind.
            v.without_test = Some(gate::LISTS_ONLY);
        } else if review["refactor_claimed"] == json!(true)
            && gate::refactor_declared(&clone, &base, head).is_some()
            && gate::leaves_github(&clone, &base, head)
        {
            v.without_test = Some("refactor_only");
        }
    }
    let docs_pass = v.result == "no_manifest" && (docs || v.without_test.is_some());
    Found::Ran(Box::new(v), docs_pass, review)
}

/// The question the person answers for a change to the language check of `repo`#`pr` (Issue
/// 339), word for word: each file of `language` with its mode and object id at head. The
/// repository is written in lower case, as the gate matches repositories in any case, so that
/// one approval holds however the repository was named.
pub(super) fn language_question(
    repo: &str,
    pr: i64,
    language: &[super::gate::LanguageEntry],
) -> String {
    let words: Vec<String> = language.iter().map(|e| e.words()).collect();
    format!(
        "{LANGUAGE_PREFIX}{}#{pr}: {}",
        repo.to_lowercase(),
        words.join(", ")
    )
}

/// The words `language_question` begins with.
const LANGUAGE_PREFIX: &str = "Approve the change to the language check of ";

/// The repository and pull request of a question `language_question` wrote, read back exactly
/// (Issue 1371): the prefix, a lower-case repository, `#`, the number in its own digits, `: ` and
/// a file list that is not empty. `None` for any other text.
pub(super) fn language_subject(question: &str) -> Option<(String, i64)> {
    let rest = question.strip_prefix(LANGUAGE_PREFIX)?;
    let (subject, files) = rest.split_once(": ")?;
    let (repo, number) = subject.rsplit_once('#')?;
    let pr: i64 = number.parse().ok()?;
    let exact = !repo.is_empty()
        && repo == repo.to_lowercase()
        && pr.to_string() == number
        && !files.is_empty();
    exact.then(|| (repo.to_string(), pr))
}

/// The pending entry that approves `question` on the run of `task` (Issue 339): the newest
/// answered entry of that question there decides, and it approves only when the person answered
/// it yes with their own key (a relayed answer is the secretary's).
/// Issue 1521: the newest by the door's own record of what answered it (the `answer`, or the
/// `pending escalate` at which makibad answered a design itself), never by `answered_at`: a wall
/// clock that steps back would put the person's older yes over their newer no. Nor by the entry's
/// id: two entries of one question may be answered in either order. An answered entry with no such
/// record counts as the newest.
pub(super) fn language_approval(
    w: &StateWriter,
    task: Option<&str>,
    question: &str,
) -> rusqlite::Result<Option<i64>> {
    let Some(task) = task else {
        return Ok(None);
    };
    let newest: Option<(i64, Option<String>, Option<String>)> = w
        .conn()
        .query_row(
            "SELECT p.id, p.answer, p.answered_by FROM pending p JOIN runs r ON r.id = p.run_id
             WHERE r.task_id = ?1 AND p.kind = 'question' AND p.status = 'answered'
               AND p.question = ?2
             ORDER BY (SELECT max(c.id) FROM commands c
                        WHERE c.status IN ('accepted', 'done')
                          AND (c.verb = 'answer' OR (c.verb = 'pending'
                               AND json_extract(c.args_json, '$.action') = 'escalate'))
                          AND json_extract(c.args_json, '$.id') = p.id) DESC NULLS FIRST,
                      p.id DESC LIMIT 1",
            params![task, question],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(newest.and_then(|(id, answer, by)| {
        (answer.as_deref() == Some("yes") && by.as_deref() == Some(crate::spec::AGENT_PERSON))
            .then_some(id)
    }))
}

/// What `Door::judge` decided and recorded (the `acceptance_gate` row `event`), in the open
/// transaction.
pub(super) struct Judged {
    /// The answer `gate` gives.
    pub(super) answer: Value,
    pub(super) allow: bool,
    pub(super) warn: bool,
    /// Each warning of `warn`, one line each.
    pub(super) warnings: Vec<String>,
    /// The parts of each of `warnings`, in the same order (Issue 1603).
    pub(super) parts: Vec<Value>,
    /// The line of the helpers the base changed (Issue 1499): shown, asking nothing.
    pub(super) noted: Option<String>,
    /// The `git diff --stat` lines of the paths of the Issue 513 warnings, for the entry's text.
    pub(super) stats: Vec<String>,
    pub(super) verdict: String,
    pub(super) reason: String,
    pub(super) mode: &'static str,
    pub(super) review: Option<Value>,
    pub(super) event: i64,
    /// Issue 592: the verdict asks the person to sign an acceptance approval of `failures`.
    pub(super) ask: bool,
    /// The failure set of a head whose acceptance failed by construction (`gate::Verdict`).
    pub(super) failures: Vec<String>,
    /// The `acceptance_approved` event and pending entry the head is judged on, and its warning.
    pub(super) approved_in: Option<(i64, i64)>,
    pub(super) approved_line: Option<String>,
    /// GitHub's spelling of the repository, which the approval text names.
    pub(super) github_repo: Option<String>,
    /// Issue 2395: the project is under `repository_mode` `limits` (`gate::Verdict::limits`).
    pub(super) limits: bool,
    /// Issue 686: the person's answered `tests` stop the verdict rests on and the head it was
    /// given at (`acceptance_gate`'s `tests_approved`), which an attempt names too.
    pub(super) tests_approved: Option<(i64, String)>,
    /// Issue 948: the person's pass (`stop_passed` event, its entry, the case's sum) that allowed
    /// this merge request; its attempt claims it.
    pub(super) pass: Option<(i64, i64, String)>,
    /// Issue 1371: the pending entry whose yes approved the change to the language check
    /// (`acceptance_gate`'s `language_check.approved`); an attempt claims its pass.
    pub(super) language: Option<i64>,
    /// Issue 1535: the everyday test files this verdict lets through by the project's phase; an
    /// attempt that needs no person's key records them (`merge_attempted`'s `phase_passed`).
    pub(super) let_through: Vec<String>,
    /// Issue 1765: the reason of each path of `let_through` (`phase_passed_why`).
    pub(super) let_why: serde_json::Map<String, Value>,
    /// Issue 1694: the edited tests this verdict lets through by the diff review's verdict;
    /// recorded as `let_through` is (`merge_attempted`'s `same_checks_passed`).
    pub(super) same_through: Vec<String>,
    /// Issue 1759: the person's approval of a landing at an earlier head that carries to this
    /// head (`gate::approval_carries`), as read inside the verdict's transaction.
    pub(super) merge_carried: Option<MergeYes>,
}

#[cfg(test)]
mod unnamed_left_tests {
    use super::{ReviewRows, gate_review_line, json, left_of, unnamed_left};
    use serde_json::Value;

    const BLOCKER: &str = "[Blocker] b:2 - it is wrong - a fix";
    const MAJOR: &str = "[Major] a:1 - a finding - a fix";

    /// The state and the rows of a passed round of the head that found `lines`.
    fn round(lines: &[&str]) -> (Value, ReviewRows) {
        let count = |k: &str| lines.iter().filter(|l| l.starts_with(k)).count();
        let (blocker, major) = (count("[Blocker]"), count("[Major]"));
        let answer = json!({"verdict": "passed", "head": "a".repeat(40), "reader": "codex",
                            "round": 1, "text": lines.join("\n"),
                            "findings": {"blocker": blocker, "major": major, "minor": 0}});
        let state = if blocker > 0 { "blockers" } else { "passed" };
        let mut r = json!({"state": state, "head": "a".repeat(40), "reader": "codex",
                           "round": 1, "allowed": 3, "findings": answer["findings"],
                           "left": left_of(7, &answer)});
        if r["left"].is_null() {
            r.as_object_mut().unwrap().remove("left");
        }
        let rows = ReviewRows {
            row: Some((7, answer)),
            ..Default::default()
        };
        (r, rows)
    }

    /// Issue 2865: a refusal whose reason only counts the findings names them all, whatever kinds
    /// are left, and once.
    #[test]
    fn a_refusal_names_every_finding_its_reason_only_counts() {
        for lines in [&[BLOCKER][..], &[MAJOR], &[BLOCKER, MAJOR]] {
            let (r, rows) = round(lines);
            let reason = format!("refused; {}", gate_review_line(&r));
            let line = unnamed_left(&r, &rows, &reason).unwrap();
            for finding in lines {
                assert!(!reason.contains(finding), "{reason}");
                assert!(line.contains(finding), "{line}");
            }
            let named = format!("{reason}; {line}");
            assert_eq!(unnamed_left(&r, &rows, &named), None);
        }
        let (r, rows) = round(&[]);
        assert_eq!(unnamed_left(&r, &rows, "refused"), None);
    }

    /// What a state that is not the newest round's leaves is named elsewhere (`left_behind`).
    #[test]
    fn a_state_that_does_not_hold_the_round_names_nothing_here() {
        let (mut r, rows) = round(&[BLOCKER, MAJOR]);
        for state in ["none", "stale", "not-established", "not-required"] {
            r["state"] = json!(state);
            assert_eq!(unnamed_left(&r, &rows, "refused"), None, "{state}");
        }
    }
}
