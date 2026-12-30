# 0253. Instances under their holders' deadlines

Status: accepted

## Context

A handler that a stepper's holder calls runs on the holder's task, and so under its deadline, which the calls the handler makes carry on. The holder of a `nanos::Instance` asks the instance task to run it, and a task takes no deadline from another. A deadline is a moment of the runtime's clock, which std reads and sets only through a `Clock`: an instance's world may be denied its own, and the runtime of an isolated space counts its time from the moment that space started.

## Decision

- **Each operation of an instance runs under the deadline of the task asking for it,** as its holder's operations on a stepper do.
- **In the kernel's space the deadline crosses on a clock of the hold's own,** served by a kind that gives no reading: a deadline set on a clock is read on it as it was set.
- **Into an isolated space it crosses as a reading of the clock `isolate` gives that space,** by which its runtime keeps time, and the runtime sets it on its own clock less what the kernel's reads ahead of it.

Alternatives rejected:

- **An operation taking the deadline, `step_by(at_ns)`:** the holder would state again the deadline its task already has, on a clock of the instance's world that counts from another moment than its own.
- **Crossing on the clock of the instance's world:** an instance denied the clock would run without deadline, and the calls it makes with none.

## Consequences

- A holder paces an instance as it paces a stepper, with `task::paced` around the operation.
- A deadline that `task::within` sets around an operation reaches the handler too, while its cancellation ends the holder's wait alone.
