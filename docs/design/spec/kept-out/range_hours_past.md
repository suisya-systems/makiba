Part of [spec.md](../../spec.md) section 10: event kinds kept out of the folder [spec/events/](../events/) (Issue 822). A section named here is a section of spec.md.

The belt's budget-hours record (Issue 772, section 5.8) writes one kind of its own, by `makibad`, kept out of the folder spec/events/ as `build_behind` is: `range_hours_past` (`range_id`, `approved_at`, `budget_hours`), with no run, once per range, in the transaction of the fill that first sees the range's `budget_hours` past by the clock.
