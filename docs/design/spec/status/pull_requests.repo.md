| Status field | Source |
| --- | --- |
| `pull_requests[].repo` | the current pull request (section 5.8) of each run not `completed` or `abandoned`, in run order, then each `pr_merged` whose `merged_at` (else its `occurred_at`) is at or after the local midnight of the reading process, in event order, one not listed yet (repository in any case, and number) (Issue 405) |
