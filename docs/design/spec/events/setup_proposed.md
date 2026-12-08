| Kind | Written when | Payload |
| --- | --- | --- |
| `setup_proposed` | The person ran `makiba setup <repo>` (section 12, Issue 1580); the event's id is the read number | `repo`, `slug` (null when none could be chosen), `slug_why`, `register`, `ci_reported` (the `project` it applies carries it), `add_owner`, `owners_read`, `hosts_read` (the stored values it was built on), `hosts` (each new host with `sources`: `kind`, `path`, `n`), `notes` (`kind`, `x`, `path`) |
