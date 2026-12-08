| Kind | Written when | Payload |
| --- | --- | --- |
| `pr_open_ended` | An attempt of `pr_open_attempted` ended (Issue 1575, section 12) | `attempt` (that event's id), `task_id`, `repo`, `pr` (null when no pull request is known), `outcome` (`recorded`, `not_recorded` or `unknown`), `why` (null when recorded) |
