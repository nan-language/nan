# 0258. Domains hold what they are handed

Status: accepted

## Context

Settlement frees the chunks an abandoned domain owns and releases its holdings ([0023](0023-host-runtime-and-domain-ownership.md)); without stack maps, it cannot walk the values its tasks held. Memory moved only to enclosing domains, so a message a supervisor handed a nested domain stayed in the supervisor's chunks, and a handle of a shared value or a cown was a bare count nobody attributed to a domain. A supervisor restarting a component that traps lost both at each restart, along with runtime records the component had made, such as the environments of its task closures.

## Decision

- **A value a nested domain takes passes its memory down.** This amends 0023 and [0216](0216-moved-values-copy-out-of-shared-chunks.md). An allocation sharing its chunk is copied into the nested domain's, and one alone passes with its chunk, charged as [0079](0079-charges-follow-chunks.md) charges a move up. An allocation that can do neither stays, since passing a shared chunk down would free its other allocations with the nested domain.
- **The handles of a shared record are counted in groups, one per owner.** A handle is the address of its group, whose holding lets settlement end the whole group at once. A record starts with a group of its own, owned by its reach, so a value shared inside one domain costs no holding. Only a handle that crosses domains is given a group.
- **A runtime record a value owns starts with a holding.** Settlement frees it, and it passes with the value.
- **A holding names the glue that settles it when what it holds has a type.** The glues of shared values, cowns and channel receivers release what they reach when it outlives the settled domain; otherwise the domain's own holdings and chunks do.
- **A domain without a parent lists no holding**, as nothing settles it, so programs without nested domains take no lock for them.
- **`make_mut` moves contents lying in another domain's reach into the caller's.** What the caller then writes into them belongs to its domain alone.

Alternatives rejected:

- **A holding per handle:** each `share` would allocate and take the lock of the holdings, where most handles stay in one domain.
- **Walking the values of the abandoned tasks:** it needs a map of the live values at every point where a task can stop.
- **Giving a domain run's captures back with its trap:** the abandoned tasks may have left them half written.

## Consequences

- A domain pays, through its own cell, for what it is handed when that cell has room.
- Reading a shared value or taking a cown loads its record through the handle.
- A handle moved inside shared storage takes its group along, so handles a domain keeps of that group outlive its settlement.
- What a task takes out of a cown or other shared storage stays with that storage's reach, as in 0023.
