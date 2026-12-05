| Status field | Source |
| --- | --- |
| `task_states[].task_id` | a task this read lists (the `task_id` of a `runs[]` entry or of a `ranges[].items[]` entry) with at least one event that changes its state (Issue 1406); one entry per task, in task id order, and no entry for a task with none |
