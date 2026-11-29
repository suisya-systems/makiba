| Kind | Written when | Payload |
| --- | --- | --- |
| `ci_rerun` | `makiba pr rerun` took a decided watch of the head up again (section 5.6, Issue 375), or `makibad` did on a newer attempt it saw (Issue 427) | `repo`, `pr`, `head_oid`, `watch_id`, `started_at` (of the new activation); `run_id`, `run_attempt` when `makibad` saw the attempt (`pr rerun` writes neither) |
