| Status field | Source |
| --- | --- |
| `pull_requests[].merged_via` | `merged_via` of its `pr_merged` as written (section 10: since Issue 424 the PR watch writes `hand` for every merge, an allowance of the gate being no proof that its command ran; `gate` comes only from `makibad`'s own act records, docs/design/merge-act.md section 7, and from rows written before Issue 424), else null |
