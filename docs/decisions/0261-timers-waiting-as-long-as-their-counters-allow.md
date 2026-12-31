# 0261. Timers waiting as long as their counters allow

Status: accepted

## Context

Every CPU's timer fired at least once a second, so that the clock missed no wrap of a counter of 24 or 32 bits ([0121](0121-kernel-clock-sources.md)). An idle kernel so woke each of its CPUs every second, on machines whose clock is a 64-bit counter too. That second also bounded two other limits: AArch64's timer value holds 31 bits of ticks, and a local APIC timer counts at a rate measured over 1 ms, which would end a long wait late ([0123](0123-tsc-deadline-timers.md)).

## Decision

- **A timer counting the clock's own counter waits for the deadline.** The TSC-deadline mode does, and so does AArch64's virtual timer, programmed by its 64-bit compare value. A wait stops at 1,000 s, whose ticks a multiplication in 64 bits holds.
- **A timer whose rate was measured waits seven eighths of a delay longer than a second,** then the rest: each firing leaves an eighth, so a few reach any deadline, and an error of the rate below an eighth never makes it late.
- **The second stays where the clock's counter is narrow,** an HPET of 32 bits or the PM timer, since only a reading counts its wraps.

Alternatives rejected:

- **Measuring the local APIC timer for longer:** each CPU's start would wait for it, and the rate would still drift.
- **Having one CPU read a narrow counter for all:** its going idle or offline would hand that duty over, for machines that have become rare.

## Consequences

- An idle CPU of a machine with an invariant time-stamp counter and the TSC-deadline mode, or of an AArch64 one, sleeps until a deadline or for 1,000 s.
- The emulator under TCG, whose clock is a 64-bit HPET, wakes each idle CPU a few times on the way to a far deadline.
