| Status field | Source |
| --- | --- |
| `pull_requests[].merge_state` | of an open pull request, `merge_state` of the newest `pr_read` of it when that read is of `head_oid`; else null (section 5.6: `ready`, `behind`, `conflict`, `blocked`, `draft`, `unknown`, or `other:<status>`) |
