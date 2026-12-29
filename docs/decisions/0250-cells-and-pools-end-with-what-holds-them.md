# 0250. Cells and pools end with what holds them

Status: accepted

## Context

A closed cell kept its slot and the pools carving for it stayed in their domains' lists. A program could split 65,536 budgets over its whole life, and each allocation walked the pools of every budget its domain had ever drawn from, so how long NaN OS stayed up was bounded by the jobs and instances it had run. A closed cell is still named after its closing: by the chunks charged to it, whose return walks its chain, by the cells split from it, and by any stale allocator or watch.

## Decision

- **A cell counts what holds it:** its owner, the cells split from it and the runs of chunks charged to it. When the count reaches zero its slot joins a free list and its hold of its parent ends in turn. Everything else names a cell by its handle, whose generation tells a later cell in the slot apart.
- **The charge of a closed cell is zero.** A watch outlives the budget it follows and holds only a handle, so it cannot read the last charge of a cell whose slot is taken. Zero is what the handle alone can tell, and it wakes a task waiting for memory to be given back.
- **A cell split from a stale allocator has no parent and is not open,** as its parent's slot may be another cell's. Nothing can be drawn through it either way.
- **A pool lives as long as it has a chunk to carve or freed space to reuse.** It is made with its first chunk and ends with its last; closing its cell takes it out of its domain's list at once, through a list each cell keeps of its pools, so an allocation walks only the pools of open cells. No allocation succeeds through a stale allocator, since no walk finds its pool.
- **Records of ended pools are kept for the next ones, never freed.** On host targets a pool is found without a lock ([0060](0060-threading-left-out-calls-and-pool-locks.md)), so a thread may lock the record of a pool that has just ended: the record stays one of a pool, and the thread checks under the lock that it is still the pool of its domain and cell, searching again otherwise.

Rejected alternatives:

- **Watches holding their cell:** a watch a trap leaks would hold its slot for good unless watches became holdings of their domain, for a last charge no program needs.
- **Unlisting pools of closed cells as walks meet them:** a walk without a lock cannot, and an allocation would still pass those left since the last pool was added.

## Consequences

- The memory cells and pools take follows the budgets open at once, or whose memory is still in use, at their highest number.
- A domain that alternates between one allocation and none for a cell makes its pool again each time, beside the chunk it already drew again.
