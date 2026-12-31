# 0260. A space waits for its kernel without a deadline

Status: accepted

## Context

A task of an isolated space's runtime that waited on the doorbell, or for the other end of a bridge, looked at its ring again every second ([0131](0131-links-and-handle-tables-of-isolated-spaces.md), [0225](0225-bridges-between-isolated-spaces.md)), which covered the waits another took the doorbell from. A ring now wakes every waiter ([0257](0257-a-doorbell-wakes-every-task-waiting-on-one.md)). The runtime reads the link of each instance it holds, so a kernel holding one instance nobody asks anything never found its CPU at rest, and its [policy](../spec/24-kernel.md#policies) could not tell a machine with nothing to do.

## Decision

- **A wait on a doorbell or for a bridge's other end lasts until the kernel's ring or notice.** None is lost: the kernel keeps a ring until the space next waits, a task looks at its ring after its writer wrote and before it waits, with no other task of the space running between, and a bridge's end marks that it waits before it looks a last time.
- **A doorbell's waiter stays a timer, due at the end of time.** The kernel arms nothing for that deadline, and still tells a space waiting on a link, which it can wake, from one that nothing can.

Alternatives rejected:

- **A longer recheck:** the machine would still wake, for nothing.
- **A list of waiters apart from the timers, the space waiting with no deadline:** a wait's end, cancellation and abandonment would each take it out of that list, and the kernel would need another way to know that a ring can wake the space.

## Consequences

- A space whose kernel or neighbour never rings waits for good, where it would have seen the bytes within a second.
