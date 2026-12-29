# 0249. Headers crossing with log lines

Status: accepted

## Context

[0237](0237-headers-crossing-with-calls.md) had the calls and messages of an isolated space reach its kernel under the header of the task making them, and the operations a kernel serves at once under the isolation task's own, as they start no work. A log line starts none either, but a log keeps it with what it was written for: NaN OS records each line under the cause its header names. Every line of an isolated space was recorded under the cause of the task that called `isolate`. A kernel can serve a log made for each job, but the tasks of an instance write lines for several messages at once through one log.

## Decision

- **A log line carries the header of the task writing it,** in the encoding it already crosses as, and its kernel calls its log service under that header through `sys::run_headed`.
- **The other operations served at once stay without one.** No record of a stream's bytes, a reading or a file's operation is kept by what it was made for.

Alternatives rejected:

- **The header as a word of every system call:** a cost for operations with no use for it, as 0237 found.
- **A log service told the instance's task by number:** the kernel would have to learn from the space which message each task handles, which is what a header says.

## Consequences

- A log service sees the same header for a line whether it was written in the kernel's domain or in an isolated space.
- Each log line crosses with up to 33 more bytes.
