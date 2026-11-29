| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| `door-and-base-reach` (run 7, after #144, hooks' entry point linked by hand) | 2026-11-19 (15:29Z) | 0.1.21 | 2.1.328 (Claude Code) | STOPPED (partial; no run log, only the head of the result file) | Steps 1 to 9 answered; stopped by the model's safeguards at step 10 and ended by its timeout (#150). The script was killed before it wrote its run log, so the head of the result file is the only record. Script commit f14be47 |
