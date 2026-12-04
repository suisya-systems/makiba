| Status field | Source |
| --- | --- |
| `pull_requests[].at_test_commit` | true when `head_oid` is the `head` (in any case) of a `branch_pushed` of any run with `test_commit` true, that is a head `push` sent as its branch's declared test commit alone (Issue 1206); else false. The screen leaves such a pull request's failed CI out of the pull requests view's mark: the failure before the fix is the expected step |
