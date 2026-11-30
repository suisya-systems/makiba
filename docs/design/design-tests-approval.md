# The person's design-stage yes to editing named existing tests

Status: design for Issue 843, 2026-11-30, on origin/main 7a720607f3420dfbcfc34a40d075d1c25e5aedaa; approved by the person (it adds the key `edits_tests`), revised after one design review (the paths on the question's first line, the withdrawal of a stop at the same head, the negative cases); built.

## 1. What happens today

A task whose design says it must edit tests that were there before its test commit asks the person first (line S-9 of `lines.md`): the secretary adds a pending entry of the task (stop kind `design`), the person answers yes. The gate does not read that entry. At the pull request it computes `edited_tests` (`gate::edited_tests`: a test the base had before the test commit, not declared, different at head) and

- under `merge_approval_mode` `acceptance` refuses with `tests_edited` (`door.rs`, Issue 282), unless the person's yes to a `tests` stop of this or an earlier head carries (Issues 663, 686);
- on a range task's pull request writes a `tests` stop (`belt::gate_stop`), so the person is asked again for what they decided at design, and lands it by hand in the GitHub web UI (#804, #808, #813, #823).

No pending entry names test files in a form the gate can read: the design entry holds only the question and its five context parts, which are free text.

## 2. The approval record

`pending add` (the door's tool) takes a new optional argument `edits_tests`: an array of repository-relative paths, the existing test files the design asks to edit. It is kept in the entry's `context_json` as `edits_tests` (an array of strings), beside `kind` and `recommend_answer`. A value that is not an array of non-blank strings is `usage`. The record must be what the person is shown: `pending list` and the status views show the question but not `context_json`, so `add` refuses (`usage`) an `edits_tests` path that the question's first line (the line every view shows) does not hold word for word, naming the paths missing. An `add` of an open question word for word writes it into that entry, as the other parts are, under the same check. A free-text question naming files is not read by the gate: only this list is the record, and every path of it is in the question the person answered.

An approval is an entry of the PR's task (`runs.task_id`), kind `question`, status `answered`, `answer` yes, `answered_by` the person (`spec::AGENT_PERSON`), with `edits_tests`. Any stop kind counts (the design entry is the expected one), and the entries makibad writes itself (`by` makibad) do not. The paths approved are the union of every such entry of the task; an entry answered no, or answered by the secretary, approves nothing.

## 3. What the gate does with it

The gate reads the approvals with its other rows (`gate_rows`), and compares them again in the verdict's transaction (`changed_while_gate_ran`: "the answers to the PR's tests stops changed while the gate ran; ask again" covers them too, read as one more part of the same rows).

When `edited_tests` is not empty and every path of it is among the approved paths, the verdict records the approval (`Verdict::tests_designed`: the ids of the entries that named them). Then:

- under `acceptance` the `tests_edited` refusal is not made; the reason names the line and "the person approved editing these tests in pending entry <ids>";
- on a range task's pull request the edited tests make no `tests` stop: the belt's condition reads the edited tests as empty for this head. The withdrawal on an allowance (`belt::gate_allowed`) reads them as empty too, so a `tests` stop still escalated for this pull request and head (written before the person answered the design entry) is withdrawn as makibad's own when no Issue 513 line remains;
- under `human` the warning stays: under that mode the person's key decides every landing, and the Issue asks to remove a repeated stop, not that key.

When one edited path is not approved, nothing changes: the refusal, the warning and the stop are as today and name every edited path.

The approval lifts only the edited existing tests. The Issue 513 lists (a helper changed after the test commit, a declared test merged from the base, a helper the base changed) are not existing test targets the design names, and stay a stop as today. A refusal for another reason (review, CI, language check, a declared test changed by the fix) stays.

## 4. A named file changed after the approval

Decision: it passes. The yes is given at design, before any content exists, so there is no content to bind it to; it approves that the task may edit those files, and the edits themselves are read by the diff review of the head (the gate refuses a head with no passed review under `acceptance`) and run by CI. Binding it to a content recorded at approval would stop every head after the first rework, which is the repeated act the Issue removes. A head whose edits go beyond the named files (another existing test) is stopped as today, which keeps the line on what the person decided: which files, not which bytes.

## 5. The test

`tests/gate_design_tests_approval.rs`, the gate in process on a local repository and a `gh` stand-in (the helpers of `tests/belt_tests_land.rs`, copied), a range task under `acceptance`, the design entry added through the door with `edits_tests` and answered yes with the person's key:

- the pull request edits only the named existing test: `merge request` is accepted, a merge is attempted, and makibad wrote no stop;
- it also edits an unnamed existing test: refused with `tests_edited`, nothing attempted, and a `tests` stop is written;
- the named test is edited again in a later commit, reviewed clean: accepted;
- the approval is answered after the gate already wrote a `tests` stop at the head: the next gate allows, the stop is withdrawn, the request is accepted;
- the same entry answered yes by the secretary, or no by the person, and an entry of another task naming the file: refused with `tests_edited`;
- a named test edited and a helper changed after the test commit (an Issue 513 line): a `tests` stop is written as today;
- under `human`: the gate allows with the warning, and the request makes a pending merge entry for the person's key;
- `pending add` with an `edits_tests` path the question does not name: `usage`, and no entry is made.

## 6. Documents

- `docs/design/lines.md`, S-9: the gate reads the person's yes to a pending entry that names the files (`edits_tests`) as what lets an edited existing test pass, with the test.
- `docs/design/spec/verbs/pending.md`: the `edits_tests` argument.

## 7. A declared edit (Issue 994)

Status: design for Issue 994, 2026-12-01, approved by the person (pending entry 246); one design review.

Sections 2 to 4 cover an existing test edited after the test commit and not declared (`edited_tests`). An edit that must be in the test commit has to be declared (the test commit changes only declared paths), and the acceptance checker then held it to fail at the test commit, which an edit that keeps what the test checked does not do; the failure was not approvable, so the pull request landed by hand.

The test commit now names such an edit in its trailer block, `Acceptance-Edit: <path>`, beside `Acceptance-Test: <path>`. The checker (`scripts/acceptance-check.sh`, [docs/acceptance-check.md](../acceptance-check.md), rule 3) does not run it at the test commit when it is declared, a test target file, and a regular file at the test commit's parent; it still must pass at head, rule 4 still protects it, and at least one other declared target must fail at the test commit. The checker runs in CI without the ledger, so the gate checks the claim: after the section 3 reading of the approvals, `gate::edits_named` reads the `Acceptance-Edit` paths of the test commit (another commit of `base..head` that names one is refused), and every path must be among the `edits_tests` of the approvals of section 2. Otherwise the verdict is rejected, under either mode: the trailer claims an approval, and a claim the ledger does not hold is refused, not asked. When every path is approved, the reason names them and the pending entries. A read that fails rejects.

The trailer is not bound by the pin (the digest covers the declared paths and their tree entries, not trailers), and need not be: each verdict reads the set from the test commit it judges and checks it against the ledger then, so adding a path needs the person's yes and removing one puts the test back under "fails at the test commit".

Tests: `tests/test_acceptance_check_approved_edit.py` (the checker, Python and Rust targets) and `tests/gate_acceptance_edit_approved.rs` (the gate: an approved edit lands; no approval, the secretary's yes or the person's no is refused, also under `human`; a later commit naming `Acceptance-Edit` is refused).
