| Kind | Written when | Payload |
| --- | --- | --- |
| `observation_lost` | The monitor dropped a record it could not write within the retry window (Issue 181) | `kind` (the record lost), `task_id`, `role`, `spawn_id`, `observed_at`, `error` |
