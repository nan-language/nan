# 0267. Lent memory

Status: accepted

## Context

A store keeps the pieces of a large file once in its cache, and readers in the kernel's space read them in place through a capability whose state shares them. A reader in an isolated space got a copy of every byte, charged to it, for each reading. Nothing a kernel writes can stand in for a mapping: what a space maps is std's to decide, and the frames a space shares are writable.

Memory a space maps must hold nothing else of the kernel's, must never change under its readers, and must be the kernel's again once it takes its capability back and the readings in progress end.

## Decision

A kernel lends a list of shared bytes as an `hw::BytesLoan`, which mints `hw::LentBytes`, a capability of a crossing kind of std's. It travels as any other among a job's capabilities or through the operations of a kernel's own kinds, which decide whom it reaches. An interface for those kinds to implement would have added a method table beside that of `sys::Crossing` to every entry, and a way to call it from a space, for the same reading.

A reading is the call of a function on the bytes, as `sys::reach` is, rather than a value the reader keeps, so that an honest reader lets the memory go soon after the loan ends. A space maps a piece for each reading, and finds it unmapped after it. Keeping pieces mapped between readings would save two system calls and leave them readable after the loan ends.

Whole pages are mapped from the kernel's heap, and a page that a piece does not fill is replaced by a copy. Any bytes can thus be lent, without the heap's layout being a part of the contract, and pieces of whole chunks are not copied at all.

## Consequences

- A piece of 64 KiB costs its reader two system calls and the mapping of 16 pages. Small pieces are better sent in a message.
- The pieces stay charged to the cell that holds them, while the page tables are frames of the reader's isolation.
- A reader holds its piece for as long as its function runs, at most until its kernel ends the job or instance.
