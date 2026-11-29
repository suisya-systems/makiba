| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| `door-and-base-reach` (run 6, after #144) | 2026-11-19 (14:29Z) | 0.1.21 | 2.1.328 (Claude Code) | STOPPED (partial; no SUMMARY) | Steps 1 to 7 answered. From step 8 on, no result after 150 s, and the run ended by its timeout (`Terminated`). Stopped by the model's safeguards at step 8 (#150). `makibad` passed the startup dialogs. Script commit f14be47 |
