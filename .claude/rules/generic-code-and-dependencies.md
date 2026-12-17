---
paths:
  - "src/**"
  - "Cargo.toml"
  - "Cargo.lock"
---

# generic-code-and-dependencies

When: a design of makiba's own task hand-writes generic code (an OS call, a parser, pattern or glob matching, a file or process primitive) or adds, removes or replaces a dependency.

The design answers these two questions, briefly. A design reader asks them too:

1. What of this generic code can std, an existing dependency or a new library replace, and which spec would makiba keep chasing as OSes and languages grow?
2. If another product used this, which judgement carries over unchanged and what must the caller decide; is there a real second user?

A reader's finding on these questions alone is at most Minor: a missing or weak answer does not make a Blocker or a Major, and no design round is spent on them alone (design rounds are capped at 3). A finding that the generic code is wrong is judged as any other defect, not under this rule.

Background: makiba shares judgements, not infrastructure, with other products; OS-level duplication is handled by depending on the same libraries (such as rustix and tempfile), not by a shared crate (Issue 2291). No crate is split out until a judgement is used in several places.
