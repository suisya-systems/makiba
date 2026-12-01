| Kind | Written when | Payload |
| --- | --- | --- |
| `observation_lost` | The monitor dropped a record it could not write within the retry window (Issue 181), or one an event still queued when `makibad` stopped would have written and did not (Issue 1204) | `kind` (the record lost), `task_id`, `role`, `spawn_id`, `observed_at`, `error` |
