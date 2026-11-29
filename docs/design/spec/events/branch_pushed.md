| Kind | Written when | Payload |
| --- | --- | --- |
| `branch_pushed` | `makibad` pushed a run's branch for `makiba push` (section 12) | `task_id`, `branch`, `head`, `test_commit` (Issue 654: `true` when `head` is the branch's test commit, `gate::find_manifest`, with `--head` or not; `false` also when that cannot be read) |
