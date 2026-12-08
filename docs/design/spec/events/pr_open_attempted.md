| Kind | Written when | Payload |
| --- | --- | --- |
| `pr_open_attempted` | `makibad` is about to open the pull request of a branch that never had one, in the transaction of the push's end (Issue 1575, section 12). At most one for a repository's branch | `task_id`, `repo`, `branch`, `base`, `head` |
