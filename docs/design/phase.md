# The project's phase: how much the person is asked (Issue 1535)

The owner approved this design, with each of its choices, before it was built. This page is the
first slice: the setting, one lift of the merge gate, and the list of what went on.

## 1. The setting

`makiba config set phase early|stable --project <slug>`. Unset is `stable`, which asks what was
asked before the setting existed. `config` is the person's verb alone, so no agent sets it. Stored
as a `config_set` event; no schema change. An older `makibad` ignores the event and asks as before.

| Kind | early | stable |
| --- | --- | --- |
| an edit of an everyday test | goes on, noted | stop and ask |
| a finished change whose only warning is about everyday test files | goes on, noted | stop and ask |
| a plan, of any kind | stop and ask | stop and ask |
| keys, the merge gate, hooks, a step auto mode refused, a safety test | stop and ask | stop and ask |

## 2. Which test files are everyday

The list of safety tests is the project's `.github/trust-paths` (Issue 1422), read at the pull
request's base. A test file is everyday only when all of this holds:

- the base holds the list and every line of it can be read;
- neither a line of the list nor a built-in trust boundary (`.github/`, `.claude/`, `.mcp.json`)
  covers its path;
- its name is not test setup (the gate's names and prefixes);
- its name does not say it guards safety: it starts with `gate_`, `acceptance_`, `test_acceptance`,
  `merge_`, `role_settings` or `secretary_surface`, or holds `hook` (the file's name, or that of the
  folder directly under `tests/` that holds it). This holds in every project, whatever its list says,
  so a new such test is covered before anyone lists it;
- the head still holds it as a regular file (a removed or moved test file is not everyday);
- the pull request changes nothing under `.github/`.

A project with no readable list is asked as before. makiba's own list names the tests the lines
registry named when the list was written, and those of the names above. Nothing checks that the list
stays complete: a check of that would stop every pull request that adds such a test until the person
had changed the list first.

## 3. The lift

All of: phase `early`; `merge_approval_mode` `acceptance`; every edited test and every test helper
changed after the test commit is everyday, and there is at least one; no declared test is held as a
merge of the base's; the diff review of this head passed with no blocker and no major; the head is
not one nothing checked (a repository without CI, Issues 1530 and 1539). Then the
`tests_edited` refusal is not applied, the changed-helper line is no warning, and no `tests` stop is
written. Otherwise the head is judged as in `stable`. Nothing else is lifted: the review, the merge
order, the language check, an acceptance that failed by construction, a range approved under another
mode, `design_first`.

In either phase and mode, a pull request that changes `.github/trust-paths` carries a warning, so
the person's key decides.

## 4. The list of what went on

- **Created** when `merge` commits an attempt that needs no person's key and whose verdict lifted
  something: its `merge_attempted` record carries `phase_passed`. A refusal, a pending merge entry,
  an approval, a stop pass and a `gate` query record none.
- **Counted** only when the PR watch ties the landing (`pr_merged`) to that attempt. A merge the PR
  watch reads as one by hand (no attempt at that head, a failed act) and a closed pull request never
  show. Where it cannot tell whether the attempt or another merge landed the head (`merged_via`
  `unknown`), the landing is listed, also if a person merged it by hand meanwhile: the list errs
  toward showing, never toward leaving out what went on.
- **Never** withdrawn or edited.
- **Read** with `config get phase`: the current early period, or the last one while the project is
  stable. A period starts at the first `early` set after a `stable` one; an attempt belongs to the
  period it was made in. The answer of a set to `stable` carries the period that ends.
- **Undone** with GitHub's revert of the pull request.

## 5. What a task is told (Issue 1548)

The brief of a new code task, from a range or a one-off `dispatch`, holds one paragraph, written
after the Issue's text and before the line of the lessons index, only when the project's phase is
`early`, `merge_approval_mode` is `acceptance`, and the list of safety tests can be read at the
clone's `refs/remotes/origin/<default branch>`. It says that the task need not ask before it edits
an everyday test file, in place of a general line of its brief that says to ask (a line that names
the file still holds), with the definition of section 2 (the names are those the gate reads), what
section 3 asks beside it, and that the push still refuses such an edit when makibad's own approval
is the task's only design approval. Otherwise the brief is as it was. The gate judges as before.

## 6. Limits

- A single test removed or switched off inside a file that stays counts as an edit: the gate does
  not read test cases, so it goes on, is listed, and the diff review is its only check.
- A safety test that neither the list nor its name marks counts as everyday, also a new one the
  lines registry names, until someone adds it to the list. makiba has many such tests (of keys,
  refused steps, the sandbox, push and review among them). The owner was shown this and the stricter
  rule (everyday only what a project names so) and chose to keep this form: makiba itself stays
  `stable`, so its own safety tests are always asked. Set `early` only on a project whose safety
  tests are all marked.
- The paragraph of section 5 is fixed when the brief is written. A later change of the phase, the
  mode or the list does not rewrite it: the gate still judges at the landing, so the person is asked
  there instead of beforehand.
- A pull request still in the merge queue is listed only once it has landed.
- A pull request that more than one run follows has one landing record per run, so its row can
  appear more than once.
