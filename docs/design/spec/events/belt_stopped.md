| Kind | Written when | Payload |
| --- | --- | --- |
| `belt_stopped` | A range task's pending entry was escalated (actor `makibad` in both cases), or `makibad` wrote a stop itself (section 5.8: line `gate`, `tests` or `budget`): a stop for the person | `range_id`, `task_id` (null for a stop of the whole range), `line`, `reason` (the question's first line), `pending_id` |
