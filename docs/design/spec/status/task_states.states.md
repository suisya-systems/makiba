| Status field | Source |
| --- | --- |
| `task_states[].states[]` | the task's changes of state, oldest first by `occurred_at` then `id`, two equal keys in a row written once: `delegate_sent` and `belt_dispatched` give `in_progress`, `pr_opened` `in_review`, `belt_stopped` `needs_you`, `worker_spawn_failed`, `anomaly_raised` and a `ci_completed` of status `failed` give `failed`, `pr_merged` `merged` (Issue 1406); the screen model draws them as a task row's `row.bar` |
