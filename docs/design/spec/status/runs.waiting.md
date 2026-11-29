| Status field | Source |
| --- | --- |
| `runs[].waiting` | null unless the run has an `escalated` pending entry or waits for a landing; then an object of `for` (`person`), `pending` (the ids of those entries) and `why` (the first line of the newest one's question), or, for a design-only run that reported its design (Issue 284), of `for` (`landing`), `issues` (what it waits for) and `why` |
