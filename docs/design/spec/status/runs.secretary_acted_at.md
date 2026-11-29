| Status field | Source |
| --- | --- |
| `runs[].secretary_acted_at` | `commands.received_at` of the newest `commands` row of actor `secretary` whose verb reads the run's task from its arguments, whatever its status (Issue 406): `task_id` for `dispatch`, `close`, `peek`; `task` for `pr`, `note`, `push`, `update`, `review` and `pending` `add`; `to` its worker for `send`; `id` one of its `pending` entries for `answer` and `pending` `escalate` or `withdraw`. Null when none |
