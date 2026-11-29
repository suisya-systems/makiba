| Kind | Written when | Payload |
| --- | --- | --- |
| `approval_key_made` | The person's `makiba approval-key --make` made the approval key (Issue 673, section 12), actor `person`; written by the command itself, not by `makibad` | `path` (the key's path), `scan` (why `makiba up`'s scan would not have made it, or null), `public` (its line for `.github/acceptance-approvers`, or null with `public_error`) |
