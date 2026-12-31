# 0257. A doorbell wakes every task waiting on one

Status: accepted

## Context

The runtime of an isolated space kept one doorbell waiter, a later wait taking its place ([0131](0131-links-and-handle-tables-of-isolated-spaces.md)), when a space ran one job. A space now holds several instances and jobs, each with a link whose tasks wait on its own doorbell, and the kernel's `wait` call tells only that one rang. A task whose place was taken looked at its ring after its recheck, up to a second late.

## Decision

- **A ring wakes every task waiting on a doorbell.** This amends 0131. Each looks at its ring again and waits again when nothing came.
- **The waiters are the timers their waits arm, marked.** The runtime walks its armed timers and expires the marked ones, so a wait that ends, is cancelled or is abandoned with its domain leaves nothing behind.

Rejected alternatives:

- **Waking the waiters of the doorbells whose word holds bits:** a task of the link that has just looked clears the bits of every channel, another's included.
- **Naming the link that rang in the kernel's answer to `wait`:** the answer would hold as many links as the space, to save each other task one look at its ring.

## Consequences

- A ring costs the space one look at a ring per waiting task, and a walk of its armed timers.
