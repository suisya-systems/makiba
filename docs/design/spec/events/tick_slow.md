| Kind | Written when | Payload |
| --- | --- | --- |
| `tick_slow` | A tick of `makibad`'s loop took 5 s (`SLOW_TICK`) or longer; `makibad.log` gets one line naming its slowest pass (Issue 624) | `total_ms`, `slowest` (`pass`, `ms`), `passes` (each `pass`, `ms`: the passes of 1 s or longer, in the order they ran) |
