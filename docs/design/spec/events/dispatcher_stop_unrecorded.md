| Kind | Written when | Payload |
| --- | --- | --- |
| `dispatcher_stop_unrecorded` | `makibad` starts and the dispatcher row is of a `makibad` that stopped without recording it: no `dispatcher_stopped` of its pid at or after its `started_at`. Written in the transaction that overwrites the row, so its last heartbeat is kept (Issue 563) | `pid`, `started_at`, `heartbeat_at` (of that row) |
