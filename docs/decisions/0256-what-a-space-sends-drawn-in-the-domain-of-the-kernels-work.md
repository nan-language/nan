# 0256. What a space sends drawn in the domain of the kernel's work

Status: accepted

## Context

The kernel's work for an isolated job or instance runs in a domain whose trap ends that job or instance alone ([0240](0240-the-kernels-work-for-an-isolated-job-in-a-domain-of-its-own.md)). The tasks relaying an instance's link stayed outside it, as they borrow the link, yet they gathered and decoded what the space sends, framed what its holder asks and drew replies through the allocators of the callers, all on the allocator the call was given. NaN OS gives that call an allocator on the instance's budget, so a space sending more than the budget holds, or a runner closing the budget of an instance it had just abandoned, trapped in the kernel's domain and halted it.

## Decision

- **The relays run in that domain.** This amends 0240. Only two tasks touch the link: one sends down the frames the domain gives it, the other gives the domain what the ring holds, at most a ring at a time, through a channel of one piece. Whatever the space or the holder decides the size of is drawn in the domain, through the allocator the call is given.
- **What stays outside draws through the isolation's allocator.** It is a fixed set of tasks and channels per job or instance, which the kernel pays for as it pays for the isolation.
- **`task::scope_on` gives a scope the allocator of its children's stacks.** Those tasks run on the job's executor, which charges their time and which a scheduler knows by its identity, while their stacks must not come from its budget.
- **The calling task copies the reply of an inbox's call through its own allocator.** The instance or its relays draw through theirs, so neither ends for an allocator the other holds.

Alternatives rejected:

- **A spawn that fails instead of trapping when no stack can be drawn:** the relays would still trap on what they decode, and on the stacks their tasks grow.
- **An account of the executor on the isolation's allocator, with `split_on`:** it is another executor, which the kernel's scheduler does not know as the job's.
- **The isolation's allocator for everything:** a space would spend the kernel's memory rather than its budget.

## Consequences

- An allocator exhausted or closed while a job or instance runs ends it `Trapped` with `trap.exhausted`, or leaves it ended as abandoned when it was abandoned first.
- What a space sends is copied once more, from the ring to the domain.
- The caller of an inbox pays one copy of each reply.
