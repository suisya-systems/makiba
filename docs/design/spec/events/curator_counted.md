| Kind | Written when | Payload |
| --- | --- | --- |
| `curator_counted` | `makibad` added a curator launch, with the raw notes it counted (in the launch's transaction; section 5.3) | `spawn_id`, `knowledge`, `notes`; since Issue 1576 also `closed_through`, the newest `run_closed` event id of an account of closed tasks written for this launch or an earlier reported one, 0 when none ever was (section 5.3). A row from before has none, read as 0 |
