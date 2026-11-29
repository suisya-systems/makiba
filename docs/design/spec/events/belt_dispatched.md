| Kind | Written when | Payload |
| --- | --- | --- |
| `belt_dispatched` | `makibad` dispatched a range's candidate | `range_id`, `issue`, `task_id`, `design_only`, and for a design-only task `waits_for` (Issues) and `waits_tasks`; for a ready task whose dependencies landed, `landed` (each `issue`, `task_id`, `merge_commit`), whose worktree starts on the clone's `origin/<default branch>` resolved to a commit that holds each (Issue 490) |
