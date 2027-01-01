# 0262. Withholding level-triggered interrupts

Status: accepted

## Context

A level-triggered line interrupts for as long as a device raises it, so an interrupt fn that leaves its device to a task had it run again at once, and the task never ran. An interrupt fn can quiet a device whose registers it knows, but a generic one, which posts a signal whatever the function, could not serve a PCI function's INTx ([0157](0157-msi-and-intx-interrupts-of-pci-functions.md)) or a platform line ([0162](0162-platform-interrupt-lines.md)). The runtime masked a line only past a device's storm limit.

## Decision

- **The interrupt fn chooses, per interrupt.** `take irq.withhold()` in place of `complete` masks the device it serves as a storm limit does, and `mut shared.unmask()` ends either mask. An interrupt fn that quiets its device itself still calls `complete` and needs no task.
- **The mask is the line's.** It is the one the runtime has at the I/O APIC and the GIC, and serves PCI functions and platform devices alike. The devices sharing the line wait until each that withheld it is unmasked.
- **Only level-triggered interrupts are masked.** An edge or a message arrives once, and masking it would lose the next one, so one interrupt fn serves MSI-X, MSI and INTx.
- **Withholding is no storm.** `storming` is false for a withheld device and unmasking it keeps its window, so the storm limit still bounds a device its task never quiets.

Alternatives rejected:

- **Withholding a PCI function by its Interrupt Disable bit, its Interrupt Status bit telling whether it raised the line:** the other functions of the line would not wait, but platform lines would need the line's mask as well, the installed device would have to follow its function through suspension, reset and release, and a function whose status bit does not report its interrupt would hold the line forever with no interrupt fn run.
- **Masking before every interrupt fn of a level-triggered device:** each would need a task to unmask it.

## Consequences

- On a shared line, each interrupt fn that leaves its device to a task runs, and posts, for the interrupts of the others, and those runs count toward its storm limit.
- A device that withholds its interrupt and is never unmasked silences its line until it is uninstalled, as its domain's settlement does.
