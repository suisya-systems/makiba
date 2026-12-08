# The person's design-stage yes to editing named existing tests

Status: design for Issue 843, 2026-11-30, on origin/main 7a720607f3420dfbcfc34a40d075d1c25e5aedaa; approved by the person (it adds the key `edits_tests`), revised after one design review (the paths on the question's first line, the withdrawal of a stop at the same head, the negative cases); built.

## 1. What happens today

A task whose design says it must edit tests that were there before its test commit asks the person first (line S-9 of `lines.md`): the secretary adds a pending entry of the task (stop kind `design`), the person answers yes. The gate does not read that entry. At the pull request it computes `edited_tests` (`gate::edited_tests`: a test the base had before the test commit, not declared, different at head; since Issue 1233 also a declared test the test commit itself changed, section 8) and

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

## 7. The declared test edited after its test commit (Issue 1169)

Status: design for Issue 1169, 2026-12-01, on origin/main a0810a19e2714b8568a94a0c34aa55fc92e342f4; approved by the person (one slice); built.

The approvals of section 2 were read only for `edited_tests`, which leaves out the declared paths, so a yes naming the task's own declared test was read by nothing: condition (a) of the gate refused an edit of it after the test commit as "protected paths changed after the test commit" (makiba-screen#7, range 65).

- The form: the same record. An `edits_tests` path of an approval of section 2 (the person's yes, an entry of the pull request's task, not makibad's own) that names the declared test word for word.
- The rule (`gate::evaluate_designed`, through `check_protected_held`): a path condition (a) would refuse is lifted when it is named so, lies under a declared path, is not test infrastructure, was held by the test commit, and is a regular file at head. The lift comes after the split of `merged_tests` (a declared path the base merged in cleanly stays an Issue 513 line). When any other path is refused, the refusal is today's and names every path.
- The verdict carries the lifted paths and the entries that named them (`Verdict::declared_designed`); the gate's reason names them. A change of the approvals while the gate ran asks again, as in section 3.
- Only the route of a head whose CI passed and that has no acceptance approval (`evaluate`) reads it. A head whose CI failed (`evaluate_failed`) or that lands on a signed acceptance approval (`evaluate_approved`) is judged as before.
- Every other rule still runs: the rest of condition (a), condition (b), the pin, the diff review of the head, `edited_tests` and section 3, the Issue 513 lines, the merge orders and the language check. Under `human` the person's key still decides the landing.
- A new file the design adds after the test commit (a helper with no version at the test commit) is judged as before, named or not: an Issue 513 line for the person's key.
- Not covered: in a repository whose CI runs `scripts/acceptance-check.sh` (makiba itself), a declared path changed after the test commit fails the acceptance job, so the head is judged by `evaluate_failed`; a pull request with no test commit (`no_manifest`) is judged as before.
- The test: `tests/gate_declared_test_edit_approved.rs`.

## 8. An existing test the test commit itself edits and declares (Issue 1233)

Status: design for Issue 1233, 2026-12-04, on origin/main aa764ee9273a8fbf02c0740a05d806dcdf19df48; approved by the person (pending entry 418, one slice), revised after one design review (the holder in `src/lines.rs`, the case of an approved edit merged cleanly with the base); built.

`edited_tests` left out every declared path and every path the test commit changed, and neither condition (a) (which compares the test commit with head) nor `scripts/acceptance-check.sh` (which checks that a declared path exists at the test commit) read whether a declared path was already there before it. So a test the base had could be edited, weakened or rewritten inside the test commit, declared, and land under `acceptance` with no stop (makiba-screen#80, range 90: the approval of section 2 was given, but nothing outside the agents held it).

- The rule (`gate::edited_tests`, with a test commit): a path under a declared path that the test commit's parent holds, whose entry the test commit changes (an edit, a rewrite, a mode change or a deletion), that head does not hold exactly as the base does, and that the pull request's own change does not leave alone (Issue 1609: head holds it as every merge base of the base and the head does), is an edited existing test, named by its path, as a whole file. It joins the other edited tests, so every rule that reads them applies: under `acceptance` the `tests_edited` refusal and, on a range task, the `tests` stop; under `human` the warning and the person's key at the merge; the lift by the person's yes to an entry of the task naming it in `edits_tests` (section 3) and the carry of Issue 663.
- Not counted: a declared file the test commit adds (a new test); an undeclared path the test commit changes, which is a test helper (Issue 513: a helper is no edited test); a pull request with no test commit.
- The words: the gate's line reads "tests that were there before the test commit and are edited (after it and not declared, or in the test commit itself)", and the `tests` stop's question "edits tests that were there before its test commit".
- `scripts/acceptance-check.sh` is unchanged: CI cannot read the person's approval, so the gate holds the step.
- The test: `tests/gate_test_commit_edits_existing.rs`. `tests/gate_helper_change.rs` (a declared test the base had, merged cleanly with the base) now expects `tests_edited` under `acceptance`.
