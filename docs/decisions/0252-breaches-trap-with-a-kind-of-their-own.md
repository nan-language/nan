# 0252. Breaches trap with a kind of their own

Status: accepted

## Context

A job or instance of an isolated space that writes what no end of a channel writes ended with a trap of `trap.bounds` and one constant report ([0225](0225-bridges-between-isolated-spaces.md)). Its kernel told it from an index out of range in the instance's own code by the report's text alone, and learned neither the channel nor what was wrong. A breach is often the only trace of a compromised or miscompiled bundle, which NaN OS records with its channel and field.

## Decision

- **`trap.breach` is a trap kind,** as `trap.exception` is, which kernels alone meet too.
- **Its report names the channel and the flaw in an operand line.** The channel is named by the index its kernel got when it opened it, and said to be the caller's when it lies in the link of the instance calling over it.
- **The reading side's runtime tells the flaw of a bridge as an enum of numbers.** The kernel writes the report, so that a space puts no text of its own in another's.

Rejected alternatives:

- **An operand line under `trap.bounds`:** a kernel would still read the report to know a breach.
- **The breach as data beside the report in `nanos::Ended`:** a second way for a run to end trapped, which every holder would handle apart.

## Consequences

- A match over `sys::TrapKind` names one more kind.
- The kernel cannot check the flaw a bridge's reading side tells, as it could not check the breach itself.
