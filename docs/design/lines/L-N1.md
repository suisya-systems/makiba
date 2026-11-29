| Line | In paddock | Held in makiba by |
| --- | --- | --- |
| L-N1 No agent writes the base's trusted code. | The sandbox's write surface and `Edit` denies on the base's folders. | `roles/worker/settings.json: Edit(~/.config/herdr-core/**)`, `roles/worker/settings.json: Edit(~/.config/herdr-app/**)`, `roles/worker/settings.json: ~/.config/herdr-core` (sandbox), `tests/base_denied.rs::every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run` |
