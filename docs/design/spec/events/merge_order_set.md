| Kind | Written when | Payload |
| --- | --- | --- |
| `merge_order_set` | `merge` action `order` recorded a merge order the person decided (Issue 338, section 12; docs/design/merge-order.md section 6), actor the caller | `repo`, `pr` (the pull request that waits), `after` (`pr` or `issue`), `number`, `project` (for an Issue, the project whose recorded repository is `repo`; else null), `reason`, `by` |
