| Probe | Date | `hc --version` | `claude --version` | Result | Notes |
| --- | --- | --- | --- | --- | --- |
| P11 (rerun, M4-2) | 2026-11-19 | 0.1.21 | 2.1.328 | PASS (2 of 2 port cases; the token case is counted in `proc-keys`) | the port of the real `makibad` refused from Bash (errno 111, direct and through the default proxy) while it answered from outside; the token `makibad` put in the launch arguments not found in any readable proc file. Commit 4f95687 (section 2, P1) |
