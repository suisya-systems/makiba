Part of [spec.md](../../spec.md) section 10: event kinds kept out of the folder [spec/events/](../events/) (Issue 822). A section named here is a section of spec.md.

The comparison of the running build (Issue 735, section 5.8) writes one kind of its own, by `makibad`, kept out of the folder spec/events/ as `landing_scanned` is: `build_behind` (`pid`, `build`, `project`, `branch`, `tip`, `landings`, `src_changes`, `newest_src`, `noticed`, and `suppressed` when the notice gate held it), with no run; `project` and what follows it null when no single project holds the build any longer.
