---
name: document
description: Run a document request. A maker worker writes the document; a second worker reads the draft against the request and checks that every fact carries a source; only then does the result go to the person.
when_to_use: The person asks for a document (a report, a summary, a comparison, a write-up) rather than a change to a repository.
---

# document

1. **The maker.** mcp__makiba__dispatch with `kind` `document`, a `task_id`, a `title` and a `brief` (no `project`). The brief says, in English:
   - The request, in the person's words translated faithfully, who will read the document, and its language.
   - Every fact carries its source next to it: a link, a file path with its line, or a document and its section. A claim with no source is marked as the maker's judgment.
   - The result goes in `out/` of its working folder, which is kept after the close. The done report gives the absolute path of each file there and the sources used.
   - It has no repository: nothing is committed, and the rules about the worktree read as its working folder.
2. **The reviewer.** When the maker reports done, do not close it: dispatch a second `document` task. Its brief gives the request word for word, the path of the maker's `out/` (to read, not to edit; under the home folder written from `~/`, else absolute, since `dispatch` refuses a brief holding a private string) and its job: what is asked and not answered, what is answered and not asked, and whether each fact carries a source that says it. It reports findings, each with where and why, or "no findings".
3. **Until it is clean.** Findings go to the maker with mcp__makiba__send, its new draft to the reviewer, until there are none. What only the person can decide goes to them (`makiba:escalation`).
4. **Hand it over.** Only now give the person the path of each file, a short summary and anything left open. Then save the workers' notes (`makiba:curate`) and close both with mcp__makiba__close.
