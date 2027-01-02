# 0266. Lent PCI functions

Status: accepted

## Context

An instance in an isolated space had no way to a device: `hw::PciFunction` is a linear value of the kernel's image, register windows and interrupts are the kernel's, and a space's memory has no stable physical address. NaN OS loads drivers from bundles and isolates those it does not trust, and one driver must run in both places. A driver in a space must reach no memory but its own, and a space that ends, whatever its driver did, must leave no DMA behind on frames the kernel reuses.

## Decision

A kernel lends a function through its `hw::PciKeeper`, which already takes it back when its driver ends. The loan mints `hw::LentPci`, a capability of a crossing kind, so functions reach jobs and instances among their capabilities, with no parameter added to `run_isolated` and `hold_isolated`. `claim` gives an `hw::PciFunction` in either place. In a space its record names what the kernel holds, and the operations of `hw` act through system calls, which the kernel checks on the function it holds.

The kernel maps DMA buffers at the bus address their place in the space gives, in the loan's I/O domain, and the space cuts them off before a frame leaves it. Buffers need no copy and no list of bus addresses, and physical addresses stay hidden from the space.

No interrupt fn runs in a space. A doorbell posts a signal instead, in the kernel's space too, so a driver waits alike in both.

Platform devices are left out: the level-triggered line of one stays raised until its driver acts, so a stalled space would silence every device sharing it. A function signals by messages of its own.

## Consequences

- A register access costs no system call. Claiming, mapping, making a DMA buffer and ringing a doorbell each do.
- A space's windows reach whole pages, so a function whose registers share a page with its MSI-X table cannot give them.
- The 1 GiB of bus addresses from `0x4000_0000` in the domain of a loan is the space's.
- A bundle's driver code carries the kernel's side of `hw`, whose imports a space binds to an address it never maps.
