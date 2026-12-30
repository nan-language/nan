# 0254. Served clocks keeping their kinds' readings

Status: accepted

## Context

The runtime times a deadline on a served clock itself, since the kind serving it gives readings and sleeps but no timers. It timed them from the moment of the serving, so `task::paced` and `task::deadline_ns`, which take and give readings of the clock, disagreed with `elapsed_ns` on every clock whose kind had counted before it was served, as the clock of each world of an isolated space has.

## Decision

- **`Clock.served` reads the kind once** and the clock's deadlines count on from that reading in the runtime's time, or from 0 when the kind gives none.

Alternatives rejected:

- **Reading the kind at each deadline set or read:** `task::deadline_ns` would make a system call in an isolated space and add a reading to what a recording kernel keeps, for a difference only a kind whose time runs at another rate shows.

## Consequences

- The time left before a deadline is `task::deadline_ns(clock)` less `clock.elapsed_ns()` on every clock whose kind follows the time that passes.
- Serving a clock calls its kind on the calling task, before anything reads the clock.
