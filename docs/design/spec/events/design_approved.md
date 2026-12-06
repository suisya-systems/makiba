| Kind | Written when | Payload |
| --- | --- | --- |
| `design_approved` | `pending escalate` of a design entry that makibad answered `yes` itself, instead of escalating it: its task's newest design review passed with no blocker and no major, and the files its note lists touch no trust boundary (Issue 1422, [design-auto-approval.md](../../design-auto-approval.md)) | `pending_id`, `task_id`, `review_command` (the round's `commands` id), `round`, `reader`, `findings`, `head`, `base`, `note_sha256`, `files` |
