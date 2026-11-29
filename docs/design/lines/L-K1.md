| Line | In paddock | Held in makiba by |
| --- | --- | --- |
| L-K1 Secrets are not read. | `Read()` deny rules and sandbox `denyRead` in the worker's settings. | `roles/worker/settings.json: Read(~/.config/makiba/person.key)`, `roles/worker/settings.json: Read(~/.config/gh/hosts.yml)`, `roles/worker/settings.json: ~/.config/gh/hosts.yml` (sandbox), `tests/base_denied.rs::every_role_settings_denies_the_base_the_person_key_and_an_unsandboxed_run`, `tests/launch.rs::a_launched_worker_has_its_tags_no_key_in_its_environment_and_its_token_in_its_arguments` (no key in the environment) |
