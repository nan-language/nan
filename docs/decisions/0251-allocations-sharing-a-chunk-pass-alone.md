# 0251. Allocations sharing a chunk pass alone

Status: accepted

## Context

A moved value copies the small allocations only it points to out of the chunks they share ([0216](0216-moved-values-copy-out-of-shared-chunks.md)). Storage that several handles reach cannot move, so its chunk passed whole, with whatever else the sender held in it. A NaN OS instance that keeps a little of each request and sends the sender of its answer with it lost a chunk per request.

## Decision

- **An allocation that cannot be copied passes alone when its chunk holds another live one.** This amends 0216, whose shared storage passed whole. The chunk stays in the sender's pool and charge, the allocation's mark records that it passed, and the chunk records its heir, the outermost domain an allocation in it passed to.
- **The chunk passes to its heir when its domain is freed.** The marks tell which allocations passed; the others end with the domain, as they would in any of its chunks.
- **The outermost domain inherits,** since it outlives the others an allocation passed to, so no allocation is freed while its domain runs.
- **On `x86_64-linux` a domain's chunks leave it under the locks of their pools,** as tasks of other domains may free what passed to them while the domain ends. The lowering of a domain's end calls a routine for it, which each compiler writes for its own locks.

Rejected alternatives:

- **Pools of their own for shared storage:** the allocations a box, list or map makes do not know that a shared value will hold them, and shared storage sent beside shared storage kept would still pass its chunk.
- **A chunk for each shared value:** 64 KiB for a few bytes.

## Consequences

- The sender pays for shared storage its receivers keep while it runs, bounded by the bytes it sent instead of a chunk for each.
- What passed to an inner domain, in a chunk whose heir is an outer one, stays allocated until the outer one ends when a trap leaks it.
