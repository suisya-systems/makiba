| Line | In paddock | Held in makiba by |
| --- | --- | --- |
| L-N9 Workers do not read the base's state or the window's files. | `Read` deny and sandbox `denyRead`. | `roles/worker/settings.json: Read(~/.local/state/herdr-core/**)`, `roles/worker/settings.json: Read(~/.config/herdr-app/**)`, `roles/worker/settings.json: ~/.local/state/herdr-core` (sandbox), `tests/base_denied.rs::every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run` |
