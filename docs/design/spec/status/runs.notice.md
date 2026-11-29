| Status field | Source |
| --- | --- |
| `runs[].notice` | null unless the run is `failed`; then the notice, as `anomalies[].notice` reads it, of the newest of its `worker_spawn_failed` and its `anomaly_raised` of rule `gone` not `suppressed` (Issue 406), null when none was written |
