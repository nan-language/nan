# Kernel execution model

This chapter defines how NaN code runs as a kernel on the machine targets: the anchor and the entry contexts that reach it; interrupt fns with their contexts, frames, exits, implied limits, binding and stacks; user mode, which kernel tasks run user threads in, with split tables and user frames; interrupt state and `hw::without_irqs`; signals; spin locks and installed devices; PCI functions and ports; the CPU signal and shootdowns; thread context, per-CPU state, scheduling policies, the kernel lowering of waiting, preemption and the kernel clock; physical memory; firmware services, the hand-off to a loaded bare image and the start information; loading bundles into a running kernel; floating point and extended state; kernel halts; and the properties of the kernel types.

## Anchor

The **anchor** is the one value per kernel that `boot::Kernel.anchor` installs. An **entry context** is code entered directly through a [machine seam](23-low-level.md#machine-seams): the body of an interrupt fn or of a [landing fn](23-low-level.md#landing-functions), closures written in it included. Only entry contexts reach the anchor; every other value reaches kernel code as a parameter or a capture ([authority](14-authority.md#authority)).

```nan-api
// module: boot

pub fn Kernel.alloc(self) -> mem::Alloc

pub fn Kernel.clock(self) -> sys::Clock

pub fn Kernel.wall_clock(self) -> Option[sys::WallClock]

pub fn Kernel.heap(self) -> HeapMeter

pub fn Kernel.regions(mut self) -> mem::List[hw::Region]

pub fn Kernel.grow_heap(self, take region: hw::Region)

pub fn Kernel.ring0(mut self) -> Option[hw::Ring0]

pub fn Kernel.iommu(mut self) -> Option[hw::Iommu]

pub fn Kernel.pci_functions(mut self) -> mem::List[hw::PciFunction]

pub fn Kernel.pci_ports(mut self) -> mem::List[hw::PciPort]

pub fn Kernel.anchor[S: Any and Send](take self, take state: S, take run: task fn(exec: task::Executor) fails task::Cancelled uses wait) -> Never

pub open struct HeapMeter derives Copy, Send {
} HeapMeter

pub fn HeapMeter.read(self) -> HeapUse

pub closed struct HeapUse derives Copy, Eq {
    pub size: u64
    pub drawn: u64
    pub peak: u64
    pub records: u64
    pub stacks: u64
    pub chunks: u64
} HeapUse
```

```nan-api
// module: hw

pub open struct Anchor[S: Any and Send] {
} Anchor

pub fn Anchor.with[R: Any, E](body: fn(state: S) -> R fails E) -> Option[R] fails E limits notrap, terminates, noalloc

pub fn cpu_count() -> u32 limits pure, notrap, terminates

pub fn cpu_hardware_id(cpu: u32) -> Option[u64] limits pure, notrap, terminates
```

- The [entry function](27-program-model.md#entry) of a bare target's image starts on the boot CPU with maskable interrupts disabled and every other CPU stopped, on `x86_64-bare` with SSE enabled and AVX enabled when the CPU has it, and on `aarch64-bare` with floating point and Advanced SIMD enabled.
- On the x86_64 machine targets, the boot CPU runs the entry function, and every other CPU step 2 of `anchor`, with `CR0.WP` and `EFER.NXE` set, so that kernel writes honour read-only pages and execute-disable bits take effect.
- `k.alloc()` is the root allocator of `boot::Kernel` ([allocators](12-memory.md#allocators)). Its root cell's supply is the **boot heap**: the heap the [boot area](#physical-memory) holds in the size its target's [descriptor](27-program-model.md#descriptors) states, and the regions `k.grow_heap` adds. Every call returns the same handle.
- `k.grow_heap(take region)` adds to the boot heap the 64 KiB-aligned chunks lying wholly inside `region`, from which the runtime draws its records, task stacks and runtime memory and the chunks of `k.alloc()`'s cells once the boot area's heap has no run of them free, the last region added first. It draws the record of their use from the boot heap, trapping (`trap.exhausted`) when it cannot. Memory of the region outside those chunks is never used, and the region's memory never returns to the platform.
- `k.heap()` returns the boot heap's meter, through which `meter.read()` reads the boot heap without drawing from it. `size` is its bytes, those of the regions `k.grow_heap` added included, `drawn` the bytes of its chunks in use and `peak` the most `drawn` has been. Of `drawn`, `records` is the bytes of the runtime's live records other than task stacks, such as capability record blocks and task records, `stacks` that of the live task stacks and stack segments it holds as records, and `chunks` that of the chunks drawn whole: through `k.alloc()` and the cells split from it ([budgets](12-memory.md#budgets)), and for CPU stacks and device tables. The rest holds freed records kept for later ones.
- `k.clock()` is the kernel's clock ([kernel time](#kernel-time)), whose nanoseconds count from the minting of the root grant. Every call returns the same handle.
- `k.wall_clock()` returns `Some` of the kernel's wall clock when the wall clock source of its target's [descriptor](27-program-model.md#descriptors) gave a time as the root grant was minted, the same handle on every call, and `None` otherwise. Its reading is that time, taken as UTC, advanced by the kernel clock.
- The first call of `k.regions()` returns, in address order, a region for each range of usable memory below 128 TiB outside the image, which holds the boot stack, outside the [boot area](#physical-memory) and the [entry root](#physical-memory)'s tables, outside the first MiB on x86_64, outside the [start information](#start-information) with its module list, memory map, command line, modules and their names on a bare target, and outside the device tree and the ranges its memory reservation block lists on `aarch64-bare`; the list is drawn through `k.alloc()` and traps on exhaustion (`trap.exhausted`). Usable memory is, on a bare target with a start information, the entries of type 1 of its memory map, on `aarch64-bare` without one, the ranges of the device tree's memory nodes and, on the UEFI targets, the `EfiConventionalMemory`, `EfiBootServicesCode` and `EfiBootServicesData` entries of the firmware's final memory map. Later calls return an empty list.
- The first call of `k.ring0()` returns `Some` of the machine's one `hw::Ring0` ([privileged intrinsics](23-low-level.md#privileged-intrinsics)); later calls return `None`.
- The first call of `k.iommu()` enables the machine's IOMMU and returns `Some` of its `hw::Iommu` ([I/O domains](23-low-level.md#io-domains)) when the runtime drives it, and `None` otherwise; later calls return `None`. From then on the DMA of every PCI function the IOMMU translates reaches no memory until the function is attached ([PCI functions](#pci-functions)). The runtime drives:
    - on x86_64, Intel VT-d when the ACPI DMAR table lists one remapping unit, in segment 0, and no reserved memory region, the platform remaps interrupts, and the unit queues invalidations, remaps interrupts and walks four-level tables. It translates the functions of segment 0 that the unit includes: every one when the unit includes every PCI function, and otherwise each endpoint a device scope names one hop below its start bus and the functions of the buses below each bridge a device scope names so. It enables interrupt remapping: the machine then delivers no message-signalled interrupt in the format it delivers without remapping, such as those `install_msi` gave before ([locks](#locks));
    - on AArch64, the SMMUv3 of the device tree's `arm,smmu-v3` node when it translates stage 1 through AArch64 tables of 4 KiB pages, walks them coherently, has 8 stream id bits or more and takes an event queue of 128 entries. It translates the functions of segment 0 on the buses of the device tree's PCI host whose requester ids its stream id bits reach, the first four alone when it walks no two-level stream table, each function's stream id being its requester id.
- The first call of `k.pci_functions()` or `k.pci_ports()` finds what lies below each **host bridge**, drawn through `k.alloc()`: `k.pci_functions()` returns the endpoints, functions of header type 0 and not of the bridge class, and `k.pci_ports()` the bridges, of header type 1, each in the order a depth-first scan finds them; later calls of each return an empty list. The scan reads each bus in the order of its requester ids and enters each bridge where it finds it, from a host's first bus, then from each later bus of the host's range that no bridge holds and a function answers on, the root bus of another host bridge. Each endpoint has bus mastering and memory decoding off and INTx disabled; each bridge entered decodes memory and masters the bus, forwarding the accesses to and the DMA of what lies below it. The hosts are, on x86_64, those of the ACPI MCFG table whose ECAM lies in memory the entry root maps uncached ([physical memory](#physical-memory)), and segment 0 through the configuration mechanism #1 ports, which reach no extended capability, when none of them is in segment 0; on AArch64, segment 0 through the ECAM of the device tree's `pci-host-ecam-generic` node, on the buses its `bus-range` and that ECAM both hold, and no host when the ECAM lies outside the memory the entry root maps as device memory. The scan keeps the bus numbers and BAR addresses the firmware assigned. A bridge whose secondary bus is zero is given the next bus numbers of the host's range and a memory window of whole MiBs, at least one, from its bus's window, its I/O and prefetchable windows closed. A memory BAR that holds no address is given one from its bus's window, aligned to its size, above every BAR and bridge window the window holds, or keeps none when the window has no room. A bus's window is the memory window of the bridge whose secondary bus it is and, for a host's root buses, the 32-bit memory window of the node's `ranges` on AArch64 and none on x86_64.
- `hw::cpu_count()` is the number of CPUs the platform reports as usable, on AArch64 those [machine discovery](27-program-model.md#descriptors) finds. CPUs are numbered from 0, the boot CPU being 0.
- `hw::cpu_hardware_id(n)` returns `Some` of the hardware id of CPU n, its local APIC id on x86_64 and its affinity on AArch64, the `MPIDR_EL1` affinity fields at the positions `GICD_IROUTER` holds them, and `None` when n is not below `hw::cpu_count()`. On the host targets the hardware id of CPU n is n.
- `hw::Anchor[S]` has no values; it names the anchor of type S.
- On x86_64, each CPU's **CPU tables** are a global descriptor table holding a null descriptor, 64-bit code and data segments of privilege level 0, data and 64-bit code segments of privilege level 3, and the CPU's task-state segment, whose interrupt stack table entries 1 to 7 hold the tops of the CPU's interrupt stacks. On `x86_64-bare` the program entry seam loads the boot CPU's tables; on `x86_64-uefi`, `exit_services` does ([firmware services](#firmware-services)). Step 2 of `anchor` loads those of every other CPU. AArch64 has no CPU tables.

`take k.anchor(take state, run: f)` performs these steps and never returns:

1. It moves `state` into storage the image reserves and installs it as the anchor, visible to every CPU from then on.
2. On each CPU, the boot CPU included, it installs the vector seams and starts the kernel executor, disabling the CPU's [extended state](#floating-point) and enabling maskable interrupts as that executor starts. On x86_64 it loads the CPU's tables where they are not loaded, enables XSAVE with the x87, SSE and AVX state components where the CPU has AVX, and loads an interrupt descriptor table equal to `hw::Idt.of_vectors()`, held in storage the image reserves, and enables `syscall`, with the syscall seam as its target and the trap, interrupt, direction, I/O privilege, nested task and alignment check flags cleared on entry. On AArch64 it makes the vector seams the CPU's exception vectors, which an exception enters on the CPU's interrupt stack, and enables the CPU's interface of the interrupt controller. Each other CPU starts in long mode on x86_64 and at EL1 on AArch64, on the [entry root](#physical-memory).
3. It runs `f` as the first kernel task on that executor, whose value it passes as `exec`. The executor draws task stacks and records through `k.alloc()` ([executors](16-concurrency.md#executors)), and `f` is a [task closure](16-concurrency.md#task-closures), capturing by `take` and Copy only; the executor records `k.clock()` ([capability tables](14-authority.md#capability-tables)).
4. When `f` returns or fails, the kernel halts ([kernel halts](#kernel-halts)).

The anchor is never moved, released or accessed by `mut` or `take`. Its parts change only through their own operations, so its mutable parts are values with [interior mutability](12-memory.md#interior-mutability) such as `hw::SpinLock`, `hw::PerCpu` and the `core::atomic` types.

`hw::Anchor[S].with(body)` calls `body` with the anchor and returns `Some` of its result, or returns `None` when no anchor is installed.

- A call of `hw::Anchor.with` outside an entry context is an error (`kernel.anchor-outside-entry`).
- The **anchor type** of a [final build](27-program-model.md#final-builds) is the S of the calls of `boot::Kernel.anchor` it lowers. Lowered calls of `boot::Kernel.anchor` with two or more distinct S are an error (`kernel.anchor-type`), reported at each of them; so is a lowered call of `hw::Anchor.with` whose S is not the anchor type, reported at that call. A final build lowering no call of `boot::Kernel.anchor` has no anchor type, and its calls of `with` return `None`.

```nan
// file: kernel/package.nan
//! A bare kernel counting timer ticks.

package kernel {
    language 1
    targets x86_64-bare
    entry main
} kernel

// file: kernel/kernel.nan
//! Boot, the anchor and the timer interrupt.

struct State {
    ticks: core::atomic::AtomicU64
    tick: mem::Shared[hw::Signal[u64]]
} State

pub interrupt fn on_timer(take irq: hw::IrqContext) -> hw::IrqExit limits stack 1_024 {
    let t = irq.irqs_disabled()
    discard hw::Anchor[State].with(fn(state: State) {
        let Some(count) = state.ticks.fetch_add(1) else {
            return
        }
        state.tick.contents().post(t, value: count)
    })
    take irq.complete()
    return hw::IrqExit.Reschedule
} on_timer

fn main(take k: boot::Kernel) -> Never limits stack 16_384 {
    let tick = mem::Shared.of(hw::Signal[u64].empty(), alloc: k.alloc())
    let wake = tick.share()
    let state = State(ticks: core::atomic::AtomicU64.of(0), tick: take tick)
    take k.anchor(take state, run: fn[take wake](exec: task::Executor) fails task::Cancelled uses wait limits stack 16_384 {
        loop {
            discard try await wake.contents().wait()
        }
    })
} main

contribute hw::vectors timer = hw::Vector(vector: 0x20, ist: 0, handler: hw::VectorHandler.Irq(on_timer))
```

```nan
// file: kernel/package.nan
//! Tick reporting for a bare kernel.

package kernel {
    language 1
    targets x86_64-bare
} kernel

// file: kernel/kernel.nan
//! Reads the tick count kept in the anchor.

struct State {
    ticks: core::atomic::AtomicU64
} State

pub fn tick_count() -> Option[u64] {
    return hw::Anchor[State].with(fn(state: State) -> u64 { // error: kernel.anchor-outside-entry
        return state.ticks.load()
    })
} tick_count
```

## Interrupt functions

An **interrupt fn** is a function with the `interrupt` [modifier](02-items.md#modifiers), run by a seam when its vector fires. The [descriptor](27-program-model.md#descriptors) of each machine target divides the vectors into **exception vectors** and **interrupt vectors**, and names its **abort vectors**: 8 and 18 on x86_64, 2 on AArch64.

```nan-api
// module: hw

pub open linear struct IrqContext {
} IrqContext

pub fn IrqContext.vector(self) -> u8 limits pure, notrap, terminates

pub proj fn IrqContext.irqs_disabled(self) -> IrqsDisabled limits pure, notrap, terminates

pub fn IrqContext.complete(take self) limits notrap, terminates, noalloc

pub fn IrqContext.withhold(take self) limits notrap, terminates, noalloc

pub open struct TrapFrame[V] {
} TrapFrame

pub fn TrapFrame.info(self) -> V limits pure, notrap, terminates

pub fn TrapFrame.ip(self) -> u64 limits pure, notrap, terminates

pub proj fn TrapFrame.irqs_disabled(self) -> IrqsDisabled limits pure, notrap, terminates

pub fn TrapFrame.set_ip(mut self, ip: u64) limits notrap, terminates, noalloc

pub closed struct NoCode derives Copy, Eq {
} NoCode

pub closed struct ErrorCode derives Copy, Eq {
    pub code: u64
} ErrorCode

pub closed struct PageFault derives Copy, Eq {
    pub code: u64
    pub address: u64
} PageFault

pub closed enum IrqExit derives Copy, Eq {
    Resume
    Reschedule
    Abandon
} IrqExit
```

A vector's class is the one its target's [descriptor](27-program-model.md#descriptors) assigns. The interrupt fn of an exception vector of class `Trap` receives an `hw::TrapFrame[hw::NoCode]`, of class `TrapWithCode` an `hw::TrapFrame[hw::ErrorCode]` and of class `PageFault` an `hw::TrapFrame[hw::PageFault]`; a vector without a class is never bound. `frame.info()` holds the error code the CPU pushed on x86_64 or the exception's syndrome on AArch64 and, for `hw::PageFault`, the faulting address.

The head of an interrupt fn has no generic parameters, `fails` or `uses wait`, its result is `hw::IrqExit`, and its parameters take one of three forms:

| Form | Parameters | Bound to |
| --- | --- | --- |
| interrupt | `take irq: hw::IrqContext` | an interrupt vector, by contribution |
| device | a `mut` parameter of the device type T, which may be `mut self`, then `take irq: hw::IrqContext` | an interrupt vector, by `hw::IrqShared.install` ([locks](#locks)) |
| exception | `mut frame: hw::TrapFrame[V]`, V being `hw::NoCode`, `hw::ErrorCode` or `hw::PageFault` | an exception vector whose class gives `hw::TrapFrame[V]`, by contribution |

- A head of any other shape is an error (`kernel.irq-head`).
- A body that may wait is an error (`kernel.irq-wait`), reported instead of `item.wait-missing`.
- An interrupt fn's digest is checked as if its head stated `limits notrap, terminates, noalloc` ([limits](10-effects-digests.md#limits)). Its limits clause states only the `stack N` that [static bounds](17-suspension-io.md#static-bounds) requires and a [class](10-effects-digests.md#reversibility); any other limit there is an error (`kernel.irq-limit`) whose exact fix deletes it.
- An `interrupt fn` [function type](10-effects-digests.md#function-types) has the parameters and result of one form and no `fails` or `uses wait` (`kernel.irq-head`), and its limits clause states at most `stack N` (`kernel.irq-limit`). Its values carry the implied limits.
- A call of an interrupt fn, or of a value of an `interrupt fn` type, is an error (`kernel.irq-call`).
- `irq.vector()` is the vector of the interrupt it serves, 0 for a message-signalled interrupt on AArch64, which has no vector ([locks](#locks)).
- `irq.complete()` ends the interrupt it serves, writing the end-of-interrupt register of the CPU's local APIC on x86_64 and of the CPU's interface of the interrupt controller on AArch64. For a device that `hw::IrqShared` installs, the seam ends the interrupt instead, once the interrupt fn of every device the interrupt reaches has returned. `irq.withhold()` ends the interrupt as `complete` does and, when it serves a device installed on a level-triggered interrupt, masks that device until `mut shared.unmask()` ([locks](#locks)), so that an interrupt fn may leave to a task a device that still raises it. `hw::IrqContext` is [linear](05-properties.md#linear-types), so every path completes or withholds it.
- `frame.set_ip(ip)` makes the interrupted code resume at `ip`. It is a [trusted primitive](23-low-level.md#trusted-primitives) whose soundness condition is that execution may continue at `ip` with the saved state.

Contributions bind the interrupt and exception forms through `hw::vectors`, whose entries [platform registries](25-registries.md#platform-registries) check against the class of their vector (`registry.platform-entry`).

When a vector fires while the CPU runs in **kernel mode**, at privilege level 0 on x86_64 and at EL1 on AArch64, the CPU enters its seam with maskable interrupts disabled, and:

1. The seam saves the interrupted code's general registers on its interrupt stack, and no [extended state](#floating-point).
2. For an interrupt that reaches devices `hw::IrqShared` installs ([locks](#locks)), it calls the interrupt fn of each in turn, acquiring that device's lock around the call, with the device and a new `hw::IrqContext`, then ends the interrupt. For a vector bound by contribution, it calls the interrupt fn with a new `hw::IrqContext` or with the `hw::TrapFrame` of the interrupted code. An unbound exception vector other than an abort vector and x86_64's vector 2, the non-maskable interrupt's, makes the interrupted code trap when it may; any other unbound vector, and one whose code may not trap, halts the kernel.
3. On `hw::IrqExit.Reschedule` from any interrupt fn it called, when the interrupted code ran in [thread context](#scheduling) with maskable interrupts enabled, outside `hw::Ring0.wait_for_interrupt`, and the anchor is installed, the interrupted thread is [preempted](#preemption); under the same conditions it is also preempted, whatever the interrupt fns gave, once its CPU's policy switches from it. Otherwise `Reschedule` acts as `Resume`. On `hw::IrqExit.Abandon` from an interrupt fn of an exception vector, the interrupted code traps when it may, and the kernel halts otherwise; from any other interrupt fn, `Abandon` acts as `Resume`.
4. The seam restores the saved state and resumes the interrupted code. After an interrupt fn for an abort vector returns, the kernel halts instead.

Code **may trap** where a vector interrupted it when it is a kernel task's that ran with maskable interrupts enabled on the task's own stack, and the anchor is installed. Its trap there, of kind `trap.exception`, abandons the task's domain ([abandoning a domain](11-errors-domains.md#abandoning-a-domain)); its report locates the interrupted instruction as if it called the trap, with the operand line `vector = v, code = c`, followed by `, address = a` for a page fault, v being the vector, c the error code the CPU pushed on x86_64 or the exception's syndrome on AArch64, and a the faulting address. An exception in a kernel task means that trusted code broke a soundness condition or that the hardware faulted: abandoning the task's domain restores none of the guarantees that broke.

Each CPU has an interrupt stack, reserved by the image, for each `ist` value that its bindings use, those of `hw::IrqShared.install` using 0 ([platform registries](25-registries.md#platform-registries)). A seam entered while its stack is in use on its CPU continues on it below the frames in use.

- The stack of `ist` 0 holds at least the largest stack use among the lowered interrupt fns that run on it for interrupt vectors, plus the largest among those for exception vectors, plus two [seam frames](27-program-model.md#descriptors), plus a call of a [policy](#policies) hook.
- The stack of a nonzero `ist` holds at least the largest stack use among the lowered interrupt fns that run on it, plus one seam frame, plus a call of a policy hook.

On AArch64 the interrupt controller delivers an interrupt only while it is enabled: the anchor enables the timer's vector and each interrupt vector a contribution binds, on every CPU, routing those from 32 up to the boot CPU; installing the first device on a vector enables it and routes it to that device's CPU ([locks](#locks)), and uninstalling the last one disables it.

```nan
// file: timer/package.nan
//! Spurious interrupt handling for a bare kernel.

package timer {
    language 1
    targets x86_64-bare
} timer

// file: timer/timer.nan
//! Completes spurious interrupts.

pub interrupt fn on_spurious(take irq: hw::IrqContext) -> hw::IrqExit limits stack 256 {
    take irq.complete()
    return hw::IrqExit.Resume
} on_spurious
```

```nan
// file: timer/package.nan
//! Spurious interrupt handling for a bare kernel.

package timer {
    language 1
    targets x86_64-bare
} timer

// file: timer/timer.nan
//! Completes spurious interrupts.

pub interrupt fn on_spurious(take irq: hw::IrqContext) -> hw::IrqExit limits notrap, stack 256 { // error: kernel.irq-limit
    take irq.complete()
    return hw::IrqExit.Resume
} on_spurious
```

```nan
// file: timer/package.nan
//! Spurious interrupt handling for a bare kernel.

package timer {
    language 1
    targets x86_64-bare
} timer

// file: timer/timer.nan
//! Completes spurious interrupts.

pub interrupt fn on_spurious(take irq: hw::IrqContext) limits stack 256 { // error: kernel.irq-head
    take irq.complete()
} on_spurious
```

```nan
// file: timer/package.nan
//! Tick counting for a bare kernel.

package timer {
    language 1
    targets x86_64-bare
} timer

// file: timer/timer.nan
//! Reads the tick count of a device.

pub interrupt fn on_tick(mut ticks: task::Cown[u64], take irq: hw::IrqContext) -> hw::IrqExit limits stack 256 { // error: kernel.irq-wait
    discard await when ticks => ticks
    take irq.complete()
    return hw::IrqExit.Resume
} on_tick
```

```nan
// file: timer/package.nan
//! Spurious interrupt handling for a bare kernel.

package timer {
    language 1
    targets x86_64-bare
} timer

// file: timer/timer.nan
//! Completes spurious interrupts.

pub interrupt fn on_spurious(take irq: hw::IrqContext) -> hw::IrqExit limits stack 256 {
    take irq.complete()
    return hw::IrqExit.Resume
} on_spurious

pub fn replay_spurious(take irq: hw::IrqContext) -> hw::IrqExit {
    return on_spurious(take irq) // error: kernel.irq-call
} replay_spurious
```

## User mode

**User mode** is execution at privilege level 3 on x86_64 and at EL0 on AArch64, which reaches only the memory the running CPU's root maps for it ([privileged intrinsics](23-low-level.md#privileged-intrinsics)). A kernel task runs a **user thread**, user code in an `hw::UserState`, through `hw::Ring0.run_user`, which returns at the thread's next system call, exception or interrupt. The task then chooses which thread runs next: the same one, another one, or none.

```nan-api
// module: hw

pub closed struct UserState derives Copy {
    pub regs: Array[Untrusted[u64], 31]
    pub sp: Untrusted[u64]
    pub ip: Untrusted[u64]
    pub flags: Untrusted[u64]
} UserState

pub closed enum UserExit derives Copy, Eq {
    Syscall
    Fault(UserFault)
    Interrupted
} UserExit

pub closed struct UserFault derives Copy, Eq {
    pub vector: u8
    pub code: u64
    pub address: u64
} UserFault
```

- `state.regs` holds the general registers: on x86_64 `rax`, `rcx`, `rdx`, `rbx`, `rbp`, `rsi`, `rdi` and `r8` to `r15` in its first 15 entries, the others unused, and on AArch64 `x0` to `x30`. `sp` is the stack pointer, `ip` the address of the next instruction, and `flags` the flags: `RFLAGS` on x86_64, and on AArch64 the condition flags at their `SPSR_EL1` positions. User code sets them, so they are [untrusted](15-untrusted.md#sources).
- `cpu.run_user(mut state, mut extended)` runs the thread on the running CPU, under its root, from `state`, with maskable interrupts enabled and of its flags only the arithmetic and direction flags on x86_64 and the condition flags on AArch64. At the thread's next exit it writes the thread's state into `state` and returns:
    - `Syscall` for the system call instruction, `syscall` on x86_64 and `svc` on AArch64. `state.ip` addresses the instruction after it; on x86_64 `rcx` and `r11` hold what `syscall` leaves in them, that address and the flags.
    - `Fault(f)` for an exception the thread raises: `f.vector` is its vector, `f.code` the error code the CPU pushed or 0 on x86_64 and the syndrome on AArch64, and `f.address` the faulting address for a vector of class `PageFault` and 0 for other vectors ([interrupt functions](#interrupt-functions)). On x86_64, vectors 2, 8 and 18 are interrupts for this rule, and an `ip` outside the canonical lower half gives `Fault` with vector 13 and code and address 0 without running the thread.
    - `Interrupted` for an interrupt, once its seam has served it as one interrupting the calling task in the call, with the interrupt state the task called with, where the task may be [preempted](#preemption).
- `run_user` returns `Interrupted` at once inside an interrupt fn and before the anchor is installed. It restores the caller's interrupt state as it returns.
- Until the call returns, the calling task owns the [extended state](#floating-point) `extended` holds, as `hw::ExtendedState.with` makes it, and the thread runs with it: its registers start as the state holds them, and the state holds them as the thread leaves them. With `None` the task owns none, so the thread runs with the extended state disabled and its first floating-point or vector instruction raises an exception: vector 7 on x86_64, and on AArch64 vector 0 with a syndrome of class `0x07`. On x86_64 a thread runs at I/O privilege level 0 with the CPU tables' privilege-level-3 segments. The seams save a thread's state and serve its interrupts on the kernel stack of the task running it, and no register or flag of kernel code reaches the thread.
- A thread runs for a **tenant**, a number its kernel chooses so that one tenant's user code never steers the speculation of another's: `run_user` runs its thread for tenant 0, and `run_user_split` for the tenant it is given ([split tables](#split-tables)). Before a thread runs on a CPU whose last user code ran for another tenant, the user path keeps the branch predictions earlier code trained from steering it: on x86_64 by an indirect branch prediction barrier, on a CPU whose `cpuid` reports one (leaf 7 `edx` bit 26, or leaf `0x8000_0008` `ebx` bit 12), and on AArch64 by `cfp`, `dvp` and `cpp` restricting the predictions of every ASID at EL0, on a CPU whose `ID_AA64ISAR1_EL1` reports them.
- On x86_64 the user path overwrites the CPU buffers as `hw::Ring0.clear_cpu_buffers` does ([privileged intrinsics](23-low-level.md#privileged-intrinsics)) just before each entry to user mode on a CPU affected by microarchitectural data sampling, so a thread samples nothing kernel code or another thread left there: one whose `cpuid` reports that `verw` overwrites them (leaf 7 `edx` bit 10) and whose `IA32_ARCH_CAPABILITIES` does not report it immune to both MDS and TSX asynchronous abort (bits 5 and 8).

```nan
// file: kernel/package.nan
//! User threads for a bare kernel.

package kernel {
    language 1
    targets x86_64-bare
    allow priv in kernel
} kernel

// file: kernel/kernel.nan
//! Runs two user threads, each with the extended state it may own, in turn until one faults, answering each system call with 0.

pub fn run_pair(cpu: hw::Ring0, mut threads: Array[hw::UserState, 2], mut extended: Array[Option[hw::ExtendedState], 2]) -> hw::UserFault {
    var next: usize = 0
    loop {
        match cpu.run_user(mut threads[next], extended: mut extended[next]) {
            hw::UserExit.Syscall => {
                threads[next].regs[0] = Untrusted.of(0)
            }
            hw::UserExit.Fault(fault) => return fault
            hw::UserExit.Interrupted => {
            }
        }
        next = 1 - next
    }
} run_pair
```

```nan
// file: kernel/package.nan
//! User threads for a bare kernel.

package kernel {
    language 1
    targets x86_64-bare
} kernel

// file: kernel/kernel.nan
//! Runs a user thread until it faults.

pub fn run_thread(cpu: hw::Ring0, mut thread: hw::UserState, mut extended: Option[hw::ExtendedState]) {
    while cpu.run_user(mut thread, mut extended) != hw::UserExit.Fault(hw::UserFault(vector: 6, code: 0, address: 0)) { // error: authority.ungranted
    }
} run_thread
```

### Split tables

A **user root** is a page-table root under which `hw::Ring0.run_user_split` runs a thread, in place of the running root, which stays installed for kernel code. A CPU affected by Meltdown reads through the running root's supervisor mappings speculatively from user mode; under a user root that maps little beyond the thread's own pages it reads nothing more.

```nan-api
// module: hw

pub closed struct EntryArea derives Copy, Eq {
    pub base: u64
    pub len: u64
} EntryArea
```

- The **entry area** is the memory the seams use before they reinstall the running root: the image and the memory it reserves, which hold the vector seams and their user paths, the CPU records with each CPU's tables and entry stack, the interrupt descriptor table and the stacks of nonzero `ist`. `cpu.entry_area()` gives its first address as `base` and its length in bytes as `len`.
- `cpu.run_user_split(mut state, mut extended, root, tenant)` runs the thread as `run_user` does, for `tenant`, but the user path installs `root` just before the thread runs and reinstalls the running root at the thread's exit before any other kernel code runs. Each CPU holds 63 **user tags**, numbered from 1, for the user roots it last ran threads under: the user path gives `root` the tag the CPU holds for it or, when it holds none, a tag it has given no root or else the tag of the root it ran a thread under longest ago, dropping every translation the CPU caches under that tag. On x86_64 with PCIDs enabled, translations the CPU caches from `root` are tagged with the PCID 2,048 plus its tag's number, and on AArch64 with the ASID 128 plus that number, so a thread running under a root its CPU holds a tag for finds the translations earlier threads under it left, and the running root keeps its own across the switches.
- `run_user_split` is a trusted primitive whose soundness condition is that `root` maps the entry area at the addresses and with the attributes the running root maps it, that no page `root` maps for user mode holds what the soundness condition of `write_cr3` keeps out of such pages ([privileged intrinsics](23-low-level.md#privileged-intrinsics)), and that each translation a CPU caches under the tag it holds for `root` maps as `root` does: a kernel unmapping or remapping a page a root maps for user mode, or making a root of the frame of another, first removes every CPU's translations, as `hw::Ring0.invalidate_everywhere(hw::TlbScope.All)` does ([cross-CPU operations](#cross-cpu-operations)). `root` need map nothing else: unlike a root `write_cr3` installs, it need not map the frames, regions and windows of the kernel.
- A translation that the running root marks global on x86_64, or does not mark non-global on AArch64, stays usable under the user root, so the running root keeps out of the user root's reach only what it maps non-globally.
- On AArch64 the user path disables `TTBR1_EL1` walks, setting `TCR_EL1.EPD1`, from installing `root` until it reinstalls the running root, and the [load window](#loading) maps its pages non-globally, so code running under `root` translates nothing `TTBR1_EL1` maps: its accesses there raise translation faults.

### User frames

A **user frame** is an `hw::UserFrame`, a physical frame of 4 KiB that the kernel holds while user threads map it, such as a doorbell or a ring shared with them. User code may change its words at any time, so the kernel reads them as untrusted.

```nan-api
// module: hw

pub open linear struct UserFrame {
} UserFrame

pub fn UserFrame.of(take frame: PhysFrame[4_096]) -> UserFrame

pub fn UserFrame.base(self) -> u64 limits pure, notrap, terminates

pub fn UserFrame.load(self, at: Offset[u64]) -> Untrusted[u64]

pub fn UserFrame.store(self, at: Offset[u64], value: u64)

pub fn UserFrame.fetch_or(self, at: Offset[u64], bits: u64) -> Untrusted[u64]

pub fn UserFrame.into_frame(take self) -> PhysFrame[4_096]
```

- `hw::UserFrame.of(take frame)` makes `frame` a user frame, and `base()` gives its physical address.
- `frame.load(at)` reads the word `at.bytes` bytes into the frame with acquire ordering, `frame.store(at, value)` writes it with release ordering, and `frame.fetch_or(at, bits)` sets `bits` in it with acquire and release ordering in one atomic step and gives the word it held. Each traps (`trap.bounds`) when `at.bytes` is not a multiple of 8 or the word does not lie inside the frame, and has the sync fact ([digests](10-effects-digests.md#digests)).
- `take frame.into_frame()` gives the frame back. It is a trusted primitive whose soundness condition is that no root maps the frame for user mode and no CPU caches a translation of it for user mode.

## Interrupt state

`hw::IrqsDisabled` is the [state token](05-properties.md#state-tokens) standing for maskable interrupts being disabled on the CPU running its holder, which therefore never changes CPU. `hw::Ring0.wait_for_interrupt` enables them while its CPU halts, so interrupt fns may run there meanwhile, but no preemption moves the holder.

```nan-api
// module: hw

pub open view struct IrqsDisabled {
} IrqsDisabled

pub fn without_irqs[T: Any, E](body: fn(t: IrqsDisabled) -> T fails E limits notrap, terminates) -> T fails E
```

- Its values come only from `IrqContext.irqs_disabled`, `TrapFrame.irqs_disabled` and `hw::without_irqs`.
- `hw::without_irqs(body)` saves whether maskable interrupts are enabled on the current CPU, disables them, calls `body` with a token, restores the saved state and returns what `body` returned or fails with its failure. As `body` terminates, a task asked to stop reaches a point where it stops ([abandoning a domain](11-errors-domains.md#abandoning-a-domain)).
- On the host targets, each executor thread is a CPU for this chapter and has no maskable interrupts: `hw::cpu_count()` is the number of executor threads, `without_irqs` only calls `body`, `IrqContext.complete` does nothing and `hw::IrqShared` installs devices on no interrupt ([locks](#locks)).

```nan
// file: ticker/package.nan
//! Tick counting for a bare kernel.

package ticker {
    language 1
    targets x86_64-bare
} ticker

// file: ticker/ticker.nan
//! An IRQ-safe tick counter.

pub closed struct Ticks {
    pub count: u64
} Ticks

pub fn add_ticks(lock: hw::SpinLock[Ticks], extra: u64) -> u64 {
    return hw::without_irqs(fn(t: hw::IrqsDisabled) -> u64 limits notrap {
        return lock.with(t, body: fn(mut ticks: Ticks) -> u64 limits notrap, terminates, noalloc {
            ticks.count = ticks.count.saturating_add(extra)
            return ticks.count
        })
    })
} add_ticks
```

## Signals

A **signal** is an `hw::Signal[T]`, a one-slot mailbox through which interrupt fns wake tasks. A signal holds at most one value and at most one waiting task.

```nan-api
// module: hw

pub open struct Signal[T: Send] {
} Signal

pub fn Signal.empty() -> Signal[T] limits pure, notrap, terminates

pub fn Signal.post(self, t: IrqsDisabled, take value: T) limits notrap, terminates, noalloc

pub fn Signal.wait(self) -> T fails task::Cancelled uses wait
```

- `post` hands `value` to the waiting task and makes that task ready on its executor when one waits; otherwise it stores `value`, releasing a value already stored.
- `wait` takes the stored value and returns it at once when one is stored; otherwise it suspends until a `post`. A `wait` on a signal another task already waits on traps (`trap.duplicate-access`).
- `wait` is a waiting primitive whose cancellation the runtime acknowledges at once ([acknowledged cancellation](17-suspension-io.md#acknowledged-cancellation)): a `wait` cancelled when it starts fails at once, and when a suspended `wait` becomes cancelled, a value posted before the acknowledgement is returned instead of the cancellation.
- A device's completion operation that waits on a signal handles the cancellation of that wait as [completion I/O](17-suspension-io.md#completion-io) states.
- Both take the signal by read, so a signal shared by an interrupt fn and a task lives in a [`mem::Shared`](12-memory.md#shared-values), one share on each side.

```nan
// file: ticker/package.nan
//! Tick waiting for a bare kernel.

package ticker {
    language 1
    targets x86_64-bare
} ticker

// file: ticker/ticker.nan
//! Waits for the next tick an interrupt fn posts.

pub fn next_tick(tick: mem::Shared[hw::Signal[u64]]) -> u64 fails task::Cancelled uses wait {
    return try await tick.contents().wait()
} next_tick
```

```nan
// file: ticker/package.nan
//! Tick waiting for a bare kernel.

package ticker {
    language 1
    targets x86_64-bare
} ticker

// file: ticker/ticker.nan
//! Waits for the next tick an interrupt fn posts.

pub fn next_tick(tick: mem::Shared[hw::Signal[u64]]) -> u64 fails task::Cancelled uses wait limits notrap {
    return try await tick.contents().wait() // error: limit.may-trap
} next_tick
```

## Locks

An **IRQ-safe lock** is an `hw::SpinLock[T]` taken with an `hw::IrqsDisabled` token, including the lock inside an `hw::IrqShared[T]`.

```nan-api
// module: hw

pub open struct SpinLock[T: Send] {
} SpinLock

pub fn SpinLock.of(take value: T) -> SpinLock[T] limits notrap, terminates, noalloc

pub fn SpinLock.with[R: Any](self, t: IrqsDisabled, body: fn(mut value: T) -> R limits notrap, terminates, noalloc) -> R limits notrap, terminates, noalloc

pub open linear struct IrqShared[T: Any and Send] {
} IrqShared

pub fn IrqShared.install(take dev: T, vector: u8, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> IrqShared[T]
    requires vector >= 32

pub fn IrqShared.install_on(take dev: T, cpu: u32, vector: u8, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> IrqShared[T]
    requires vector >= 32

pub fn IrqShared.install_msi(take dev: T, cpu: u32, source: u32, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> Result[IrqShared[T], MsiRefusal[T]]

pub fn IrqShared.install_platform(take dev: T, line: u32, edge: bool, active_low: bool, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> Result[IrqShared[T], MsiRefusal[T]]

pub fn IrqShared.message(self) -> Option[MsiMessage]

pub fn IrqShared.with[R: Any](self, t: IrqsDisabled, body: fn(mut dev: T) -> R limits notrap, terminates, noalloc) -> R limits notrap, terminates, noalloc

pub fn IrqShared.limit(mut self, per_second: u32)

pub fn IrqShared.storming(self) -> bool

pub fn IrqShared.unmask(mut self)

pub fn IrqShared.uninstall(take self) -> T

pub closed struct MsiMessage derives Copy, Eq {
    pub address: u64
    pub data: u32
} MsiMessage

pub closed enum MsiError derives Copy, Eq, Render {
    Exhausted
    Unreachable
    Unsupported
} MsiError

pub closed struct MsiRefusal[T: Any and Send] {
    pub dev: T
    pub error: MsiError
} MsiRefusal
```

- `with` spins until it acquires the lock, calls `body` with exclusive `mut` access to the value, releases the lock and returns `body`'s result. Acquisition orders `body` after every earlier holder's accesses.
- A `with` on a lock that the calling CPU already holds never returns: the kernel halts, and on the host targets the innermost process or test [domain](11-errors-domains.md#domains) holding the call is [abandoned](11-errors-domains.md#abandoning-a-domain), with the halt report ([kernel halts](#kernel-halts)) in place of a trap report.
- A spin lock is never [poisoned](11-errors-domains.md#poisoning): its bodies cannot trap and run with maskable interrupts disabled, where no task stops.

`hw::IrqShared[T]` keeps a device of type T behind an IRQ-safe lock that the interrupt path also takes:

- `install(take dev, vector: v, on_irq: f)` keeps `dev`, installs it with f on interrupt vector v of every CPU and returns the linear `hw::IrqShared[T]`. `install_on(take dev, cpu: n, vector: v, on_irq: f)` installs it on vector v of CPU n alone, and traps when n is not below `hw::cpu_count()` (`trap.bounds`).
- Installing on a vector a contribution binds, or on `hw::SIGNAL_VECTOR`, traps (`trap.duplicate-access`). Devices installed on the same vector of a CPU share it, as devices on one level-triggered line do: when it fires there, the interrupt fn of each runs, those `install_on` installed on that CPU first, each group in the order of installation.
- On AArch64 a vector from 32 up is a shared peripheral interrupt, which the interrupt controller routes to one CPU: CPU n for `install_on`, the boot CPU for `install`. Installing on a vector whose devices are installed for another CPU traps (`trap.duplicate-access`).
- `install_msi(take dev, cpu: n, source: s, on_irq: f)` installs `dev` with f on a new **message-signalled interrupt** delivered to CPU n and returns `Ok` of the `hw::IrqShared[T]`, whose `message()` returns `Some` of the address and data a device writes to raise it; for every other installed device it returns `None`. Otherwise it returns `Err` of an `hw::MsiRefusal[T]` holding `dev` and an `hw::MsiError`: `Exhausted` when no such interrupt is free, `Unreachable` when no message reaches CPU n, and `Unsupported` when the machine delivers none, as on the host targets. It traps when n is not below `hw::cpu_count()` (`trap.bounds`).
- On x86_64 the interrupt is the lowest vector from `0x21` to `0xFD` that no contribution binds and no device is installed on for CPU n; its message is a fixed, edge-triggered interrupt to CPU n's local APIC in physical destination mode, with address `0xFEE0_0000 | id << 12` and the vector as data, and is `Unreachable` when that APIC id exceeds 255. `source` is unused. Once `boot::Kernel.iommu` has enabled interrupt remapping, the message names instead the remapping entry of CPU n and the vector, in the remapped format with data 0, which reaches APIC ids past 255 when the CPUs run in x2APIC mode.
- On AArch64 the interrupt is one of the 8,192 LPIs of the interrupt controller's ITS, which translates the event the data names, for device id s, to it; `source` is the device id the ITS receives with the device's writes, a PCI function's requester id on the emulator's machine. Its message's address is that of the ITS's `GITS_TRANSLATER` and its data the event. A device id the ITS does not accept, or a machine without an ITS, is `Unsupported`; an ITS keeps at most 256 device ids.
- `install_platform(take dev, line: l, edge: e, active_low: a, on_irq: f)` installs `dev` with f on the **line** l of a platform device and returns `Ok` of the `hw::IrqShared[T]`: on x86_64 the global system interrupt its ACPI resources give, an ISA interrupt being the one the MADT's interrupt source overrides give it, and on AArch64 the identifier of the shared peripheral interrupt its device tree's `interrupts` gives. A line is delivered to the boot CPU, edge-triggered when e holds and level-triggered otherwise. A level-triggered device joins the devices installed on a level-triggered line of its polarity, which share it as devices on one vector do; a line holding a device takes no other. On x86_64 the line is the pin holding l of the MADT's I/O APIC with the greatest first interrupt not above l; the runtime points the pin, active low when a holds and active high otherwise, at a vector of the boot CPU while a device is installed on the line and masks it once none is, and once the IOMMU remaps interrupts the pin's interrupts reach that vector through a remapping entry accepting the I/O APIC's requester id alone. On AArch64 the runtime makes the interrupt edge-triggered or level-sensitive while no device is installed on it, and a has no effect, the interrupt controller taking level-sensitive interrupts active high. It refuses with `Unsupported` when the line holds a device and either one is edge-triggered or, on x86_64, they differ in polarity; on x86_64 when no such I/O APIC lies in memory the entry root maps uncached or has the pin, or the IOMMU remaps interrupts and no device scope of its remapping unit names the I/O APIC; and on AArch64 when l is below 32, past 255 or a vector a contribution binds. It refuses with `Unreachable` when on x86_64 the pin cannot name the boot CPU's local APIC id, as for `install_msi`, or on AArch64 devices are installed on l for another CPU; and with `Exhausted` when on x86_64 a line no device is installed on finds no vector that no device is installed on for any CPU.
- `with` reaches the device from other code, as `SpinLock.with` does.
- `mut shared.limit(per_second: n)` sets the device's **storm limit**, none for 0 as for a device just installed. The runtime counts the runs of the device's interrupt fn in windows of one second of the [kernel clock](#kernel-time), each from the first run after the last window ended; an interrupt reaching the device once its window holds n runs **masks** it instead of running its interrupt fn, and `shared.storming()` then returns true until the device is unmasked.
- `irq.withhold()` masks the device its interrupt fn serves when it is installed on a level-triggered line or, on AArch64, a level-sensitive shared peripheral interrupt. Any other interrupt is raised anew for each event, and `withhold` masks nothing.
- A masked device's interrupt fn no longer runs. What a masked device is installed on is masked at the interrupt controller, with every other device on it, until no device installed on it is masked: on x86_64 the I/O APIC pin of its line, and on AArch64 its shared peripheral interrupt, a vector from 32 up. Any other interrupt reaching a masked device ends without running its interrupt fn.
- `mut shared.unmask()` unmasks the device. Its next window then starts with the next run of its interrupt fn, unless `withhold` masked it. An interrupt still raised reaches the devices on its line again once none of them is masked.
- On the host targets `limit` and `unmask` do nothing, and `storming` returns false.
- `take shared.uninstall()` removes the device from its interrupt, spins until no CPU runs f for it, and returns the device.
- An installed device is a resource of the domain that holds its `hw::IrqShared`, which the domain's [settlement](11-errors-domains.md#settlement) uninstalls.
- `install`, `install_on`, `install_msi` and `install_platform` are device operations and `limit`, `unmask` and `uninstall` confined ones ([manifest grants](14-authority.md#manifest-grants)).

```nan
// file: serial/package.nan
//! Interrupt-driven serial receive for a bare kernel.

package serial {
    language 1
    targets x86_64-bare
    allow device in serial
} serial

// file: serial/serial.nan
//! A 16550 receiver installed on its interrupt vector.

const RX_VECTOR: u8 = 0x24

pub layout LineStatus: u8 {
    data_ready: bit 0
    reserved: rest
} LineStatus

pub registers SerialRegs {
    data: u8 at 0x0 read
    line_status: LineStatus at 0x5 read
} SerialRegs

pub open linear struct Serial {
    regs: hw::Mmio[SerialRegs]
    received: mem::Shared[hw::Signal[u8]]
} Serial

pub fn attach(take regs: hw::Mmio[SerialRegs], received: mem::Shared[hw::Signal[u8]]) -> hw::IrqShared[Serial] {
    let serial = Serial(regs: take regs, received: received.share())
    return hw::IrqShared.install(take serial, vector: RX_VECTOR, on_irq: Serial.on_irq)
} attach

pub fn has_byte(shared: hw::IrqShared[Serial]) -> bool {
    return hw::without_irqs(fn(t: hw::IrqsDisabled) -> bool limits notrap {
        return shared.with(t, body: fn(mut serial: Serial) -> bool limits notrap, terminates, noalloc {
            let status = mut serial.regs.read(SerialRegs.line_status)
            return status.data_ready
        })
    })
} has_byte

interrupt fn Serial.on_irq(mut self, take irq: hw::IrqContext) -> hw::IrqExit limits stack 512 {
    let status = mut self.regs.read(SerialRegs.line_status)
    if status.data_ready {
        let byte = mut self.regs.read(SerialRegs.data)
        self.received.contents().post(irq.irqs_disabled(), value: byte)
    }
    take irq.complete()
    return hw::IrqExit.Resume
} Serial.on_irq
```

```nan
// file: queues/package.nan
//! Per-CPU completion queues for a bare kernel.

package queues {
    language 1
    targets x86_64-bare
    allow device in queues
} queues

// file: queues/queues.nan
//! A completion queue whose interrupt reaches the CPU that owns it.

const QUEUE_VECTOR: u8 = 0x40

pub closed struct Queue {
    pub completed: u64
} Queue

/// Installs CPU `cpu`'s queue on a message-signalled interrupt of that CPU, whose message the
/// device `source` is then given, or on vector `QUEUE_VECTOR` of that CPU without one.
pub fn attach(cpu: u32, source: u32) -> hw::IrqShared[Queue] {
    match hw::IrqShared.install_msi(Queue(completed: 0), cpu, source, on_irq: Queue.on_irq) {
        Ok(shared) => return shared
        Err(refusal) => return hw::IrqShared.install_on(take refusal.dev, cpu, vector: QUEUE_VECTOR, on_irq: Queue.on_irq)
    }
} attach

interrupt fn Queue.on_irq(mut self, take irq: hw::IrqContext) -> hw::IrqExit limits stack 256 {
    self.completed = self.completed.wrapping_add(1)
    take irq.complete()
    return hw::IrqExit.Resume
} Queue.on_irq
```

## PCI functions

A **PCI function** is an `hw::PciFunction`, an endpoint below a host bridge that `boot::Kernel.pci_functions` lists ([anchor](#anchor)) or a port's rescan finds ([PCI ports](#pci-ports)). Its DMA reaches the memory of the space it is attached to, through the IOMMU when one is enabled ([I/O domains](23-low-level.md#io-domains)), and its register windows and interrupts derive from it with no trusted premise.

```nan-api
// module: hw

pub open linear struct PciFunction derives Send {
} PciFunction

pub closed struct PciAddress derives Copy, Eq, Ord, Hash, Render {
    pub segment: u16
    pub bus: u8
    pub device: u8
    pub function: u8
} PciAddress

pub closed enum PciError derives Copy, Eq, Render {
    NotMemory
    Misaligned
    TooSmall
    Taken
    Unmapped
    Removed
    Unsupported
    Unresponsive
} PciError

pub closed struct PciBar derives Copy, Eq, Render {
    pub size: u64
    pub wide: bool
    pub address: Option[u64]
} PciBar

pub closed enum PowerState derives Copy, Eq, Render {
    On
    Suspended
} PowerState

pub open linear struct PciKeeper derives Send {
} PciKeeper

pub fn PciFunction.address(self) -> PciAddress

pub fn PciFunction.group(self) -> PciAddress

pub fn PciFunction.config_read(self, offset: u8) -> u32
    requires offset % 4 == 0

pub fn PciFunction.bar(self, index: u8) -> Option[PciBar]

pub fn PciFunction.removed(self) -> bool

pub fn Mmio.of_bar(mut function: PciFunction, index: u8, offset: u64) -> Mmio[R] fails PciError

pub fn PciFunction.attach(mut self, space: IoSpace) fails IommuError

pub fn PciFunction.attach_physical(mut self) fails IommuError

pub fn PciFunction.msix[T: Any and Send](mut self, entry: u16, cpu: u32, take dev: T, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> Result[IrqShared[T], MsiRefusal[T]]

pub fn PciFunction.msi[T: Any and Send](mut self, cpu: u32, take dev: T, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> Result[IrqShared[T], MsiRefusal[T]]

pub fn PciFunction.intx[T: Any and Send](mut self, line: u32, take dev: T, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> Result[IrqShared[T], MsiRefusal[T]]

pub fn PciFunction.set_power(mut self, state: PowerState) fails PciError

pub fn PciFunction.reset(mut self) fails PciError

pub fn PciFunction.link_power(mut self, on: bool) fails PciError

pub fn PciFunction.keeper(mut self) -> Option[PciKeeper]

pub fn PciFunction.release(take self)

pub fn PciKeeper.address(self) -> PciAddress

pub fn PciKeeper.reclaim(mut self) -> Option[PciFunction]

pub fn PciKeeper.release(take self)
```

- `function.address()` is its **bus path**: its segment and its bus, device and function numbers; its **requester id** is `bus << 8 | device << 3 | function` in its segment. Its **DMA requester id**, under which its requests reach the IOMMU, is its requester id or, below a bridge other than a PCIe port, the one the highest such bridge gives the requests it forwards: that of function 0 of device 0 of the bridge's secondary bus for a PCIe-to-PCI bridge, and the bridge's own otherwise. `function.config_read(offset)` reads the double word at `offset` of its configuration space, all ones once the function is removed. Nothing writes its configuration but the runtime.
- `function.bar(index: i)` gives the function's BAR i when it is a memory BAR: its size, whether it is a 64-bit BAR, and the CPU address it holds, `None` when it holds none. It gives `None` for an I/O BAR, a BAR the function does not implement, the second half of a 64-bit BAR, and i of 6 or more.
- `hw::Mmio[R].of_bar(mut function, index: i, offset: o)` enables the function's memory decoding and returns a window over R at offset o of its BAR i, the window `hw::Mmio.map` would give at that address ([register windows](23-low-level.md#register-windows)); the window's bytes are those R spans from o to past its last register. It fails with `Removed` when the function is removed, with `NotMemory` when BAR i is not a memory BAR or holds no address, with `Misaligned` when o is not a multiple of the size of R's widest register or element, with `TooSmall` when the window's bytes do not lie within the BAR, with `Taken` when they overlap those of a window an earlier call gave that has not ended, or the function's MSI-X table or pending bit array, and with `Unmapped` when the BAR does not lie wholly in memory the entry root maps uncached ([physical memory](#physical-memory)). The window ends when it is unmapped, or when settlement ends it.
- `mut function.attach(space)` attaches the function to the domain of a space and enables its bus mastering: from then on the IOMMU translates its requester id and DMA requester id to the domain, so that its DMA reaches the domain's pages at their own addresses, and on AArch64 the page of the ITS's `GITS_TRANSLATER`, which its message-signalled interrupts write. It fails with `Physical` for the physical space, with `Closed` for a stale one, with `Grouped` when another function of its group is attached to another space, with `Exhausted` when no memory for the IOMMU's tables is left, and with `Unsupported` when the function is removed or the IOMMU does not translate its requester id or DMA requester id. `mut function.attach_physical()` attaches it to physical memory, which its DMA then reaches whole, and enables its bus mastering; it fails with `Grouped` and `Exhausted` as `attach` does, and with `Unsupported` when the function is removed, or the IOMMU translates it and cannot pass its accesses through or does not translate its DMA requester id. A function attached anew leaves the space it was attached to, and a removed one stays attached until released.
- A bus is **grouped** when a bus above it is, when it is the secondary bus of a bridge other than a PCIe port, or when a PCIe root or downstream port on it has no ACS capability that validates the source of the requests from below and redirects their peer requests and completions upstream and forwards them there, which the runtime enables. A function's **group** holds, for a function on a grouped bus, every function on the highest grouped bus at or above its own and on the buses below that one; for a function of a multi-function device on another bus, the functions of the device when one of them has no ACS capability redirecting its peer requests and completions upstream, which the runtime enables; and otherwise the function alone. The functions of a group may share a DMA requester id or reach each other without the IOMMU, so `attach` and `attach_physical` keep the attached functions of a group attached to one space. The runtime reads ACS capabilities through an ECAM alone. `function.group()` names the group by the bus path of function 0 of device 0 of that highest grouped bus, of function 0 of the device, or of the function alone.
- `mut function.msix(entry: e, cpu: n, take dev, on_irq: f)` installs `dev` as `install_msi` does with the function's DMA requester id as `source` ([locks](#locks)), then writes the interrupt's message to entry e of the function's MSI-X table, unmasked, and enables MSI-X. Once the IOMMU remaps interrupts on x86_64, the remapping entry accepts the messages of that requester id alone; on AArch64 the ITS translates the events of that device id alone. It refuses with `Unsupported` when the function is not attached or is removed, has no MSI-X capability or entry e, or its table lies outside the memory the entry root maps uncached, and otherwise as `install_msi` does.
- `mut function.msi(cpu: n, take dev, on_irq: f)` installs `dev` as `msix` does, then writes the interrupt's message to the function's MSI capability, with the 32-bit or 64-bit address the capability takes, unmasks its vector where the capability masks vectors, and enables MSI with that one vector. It refuses with `Unsupported` when the function is not attached or is removed or has no MSI capability, with `Unreachable` when the message's address lies above 4 GiB and the capability takes 32-bit addresses alone, and otherwise as `install_msi` does.
- `mut function.intx(line: l, take dev, on_irq: f)` installs `dev` with f as `install_platform` does, level-triggered and active low, on the line l that the platform routes the function's INTx pin to, the global system interrupt ACPI's `_PRT` gives on x86_64 and the identifier of the shared peripheral interrupt the device tree's `interrupt-map` gives on AArch64, then enables the function's INTx. It also refuses with `Unsupported` when the function is removed or has no INTx pin.
- A function signals its interrupts through the last of `msix`, `msi` and `intx` that installed an interrupt for it, which disables the other two; the interrupts installed for it before stay installed. Uninstalling an interrupt leaves the function signalling as before until another of these operations or `release`.
- `mut function.set_power(state)` puts the function in D0 for `On` and in D3hot for `Suspended`, through the power state field of its power management capability. Suspending it saves its MSI-X table and command, ends its memory decoding, bus mastering and INTx, enters D3hot and waits 10 ms: a suspended function decodes no memory, so its windows reach no register, masters no bus, so its DMA reaches no memory, and signals no interrupt. The operations of this section act on a suspended function as on one that is on, the decoding, bus mastering, INTx and MSI-X entries they enable reaching it once it is on. Turning it on enters D0, waits 10 ms and until it answers, as `reset` does, then gives it back the configuration the runtime writes, which the transition may reset: its BARs, cache line size and latency timer, interrupt line, PCIe device control, link control and device control 2, ACS control, MSI and MSI-X capabilities, MSI-X table and, last, its command. A state the function is in changes nothing. It fails with `Removed` when the function is removed, with `Unsupported` when it has no power management capability, and with `Unresponsive` as `reset` does.
- `mut function.reset()` resets the function by a function level reset, through its PCIe capability's device control, when its device capabilities report one, and otherwise through its power management capability by a transition from D3hot to D0, when the capability's No_Soft_Reset bit is clear. It saves the function's configuration as `set_power` does, ends its memory decoding, bus mastering and INTx, so that it reaches no memory while it is reset, then turns a suspended function on, waits up to 1 s for its transactions to complete and initiates the function level reset, waiting 100 ms after it, or makes the transition, waiting 10 ms after each state. It then waits until the function **answers**, its first double word of configuration being neither all ones nor a vendor id of 1, which asks the read to be retried, and gives it back its configuration as turning it on does: the function is on, attached as before, its windows reach its registers and its interrupts are signalled as before. It fails with `Removed` when the function is removed, with `Unsupported` when it has neither way to reset, and with `Unresponsive` when it does not answer within 1 s; the function is then removed, its decoding, bus mastering and INTx stay ended, and its DMA reaches no memory once the IOMMU no longer caches its attachment.
- `mut function.link_power(on)` turns the Active State Power Management of the function's link on or off. It writes the ASPM control field of the link control of the function's PCIe capability, and of the port above its bus, to the states, L0s and L1, that the link capabilities of both support when `on`, and to none otherwise, the port's first when it enables L1 and last otherwise. A suspended function's saved link control takes the same states, so that `set_power` and `reset` give them back. It fails with `Removed` when the function is removed, and with `Unsupported` when no port lies above its bus or either has no PCIe capability.
- `mut function.keeper()` returns `Some` of a **keeper** for the function, an `hw::PciKeeper`, and `None` when the function has one. From then on its release and settlement hand it, cut off, back to its keeper in place of freeing it. `keeper.address()` is the function's bus path. `mut keeper.reclaim()` returns `Some` of the function once it is handed back, which it then is no longer until it is again, and `None` otherwise. `take keeper.release()` gives the keeper up: a function handed back to it is freed, and a function not handed back has no keeper from then on.
- `take function.release()` cuts the function off: its bus mastering, memory decoding, INTx, MSI and MSI-X end, it is attached to no space, and its DMA reaches no memory once the IOMMU no longer caches its attachment; a suspended function stays in D3hot.
- A function is **removed** once the rescan or powering off of a port above it cuts it off ([PCI ports](#pci-ports)), the IOMMU then translating the requester ids of that port's buses, and the port's own when it is the DMA requester id of the functions below it, to no memory until a function found anew there is attached, or once it does not answer after `set_power` or `reset`. From then on the operations of this section write no configuration, and `function.removed()` returns true. Its windows reach no function, as no BAR is given an address a window of a function a port removed reaches and a function that did not answer decodes no memory; an interrupt `msix`, `msi` or `intx` installed for it stays installed until uninstalled, and a function later found at its requester id or on its line may raise it. Its `release` only frees it or hands it back to its keeper.
- An `hw::PciFunction`, an `hw::PciKeeper` and a window `of_bar` gives are resources of the domain run holding them, which its [settlement](11-errors-domains.md#settlement) cuts off, releases and ends as `release` and `unmap` do.
- Every operation of this section is a confined operation ([I/O domains](23-low-level.md#io-domains)) but `attach_physical`, which is a device operation (`authority.ungranted`). Each has the device fact.

```nan
// file: driver/package.nan
//! An entropy driver confined to an I/O domain.

package driver {
    language 1
    targets x86_64-bare
    allow confined in driver
} driver

// file: driver/driver.nan
//! Finds a modern virtio entropy device and maps its common configuration at the offset in its BAR that its capability gives.

const VIRTIO_ENTROPY: u32 = 0x1044_1AF4

pub registers Common {
    device_status: u8 at 0x14 read write
} Common

pub fn is_entropy(function: hw::PciFunction) -> bool {
    return function.config_read(0) == VIRTIO_ENTROPY
} is_entropy

pub fn reset(mut function: hw::PciFunction, bar: u8, offset: u64) fails hw::PciError {
    var common = try hw::Mmio[Common].of_bar(mut function, index: bar, offset)
    mut common.write(Common.device_status, value: 0)
    take common.unmap()
} reset
```

```nan
// file: driver/package.nan
//! A driver confined to an I/O domain.

package driver {
    language 1
    targets x86_64-bare
    allow confined in driver
} driver

// file: driver/driver.nan
//! Counts a function's completions on MSI-X entry 0, else on its MSI vector, else on its INTx line, withheld until the task serving the function unmasks the count.

interrupt fn completed(mut count: u64, take irq: hw::IrqContext) -> hw::IrqExit limits stack 256 {
    count = count.wrapping_add(1)
    take irq.withhold()
    return hw::IrqExit.Resume
} completed

/// Installs the count on CPU 0, or on `line`, the line the platform routes the function's INTx
/// pin to.
pub fn counted(mut function: hw::PciFunction, line: u32) -> Result[hw::IrqShared[u64], hw::MsiRefusal[u64]] {
    match mut function.msix(entry: 0, cpu: 0, dev: 0u64, on_irq: completed) {
        Ok(shared) => return Ok(take shared)
        Err(refusal) => {
            match mut function.msi(cpu: 0, dev: refusal.dev, on_irq: completed) {
                Ok(shared) => return Ok(take shared)
                Err(again) => return mut function.intx(line, dev: again.dev, on_irq: completed)
            }
        }
    }
} counted
```

```nan
// file: driver/package.nan
//! An entropy driver confined to an I/O domain.

package driver {
    language 1
    targets x86_64-bare
    allow confined in driver
} driver

// file: driver/driver.nan
//! Lets a device reach all physical memory.

pub fn unconfine(mut function: hw::PciFunction) -> hw::PciAddress fails hw::IommuError {
    try mut function.attach_physical() // error: authority.ungranted
    return function.address()
} unconfine
```

```nan
// file: manager/package.nan
//! A device manager restarting the drivers that trap.

package manager {
    language 1
    targets x86_64-bare
    allow confined in manager
} manager

// file: manager/manager.nan
//! Reclaims the function a trapped driver's settlement handed back, then resets it for the driver's next incarnation, or suspends it when it has no reset.

pub fn restarted(mut keeper: hw::PciKeeper) -> Option[hw::PciFunction] {
    let Some(function) = mut keeper.reclaim() else {
        return None
    }
    var reclaimed = function
    match attempt mut reclaimed.reset() {
        Ok(_) => return Some(take reclaimed)
        Err(error) => {
            if error == hw::PciError.Unsupported {
                discard attempt mut reclaimed.set_power(hw::PowerState.Suspended)
            }
        }
    }
    take reclaimed.release()
    return None
} restarted
```

```nan
// file: manager/package.nan
//! A device manager.

package manager {
    language 1
    targets x86_64-bare
} manager

// file: manager/manager.nan
//! Takes back a function from its keeper outside a confined module.

pub fn reclaimed(mut keeper: hw::PciKeeper) -> Option[hw::PciFunction] {
    return mut keeper.reclaim() // error: authority.ungranted
} reclaimed
```

## Lent functions

A kernel **lends** a PCI function through its keeper to whoever holds an `hw::LentPci`, a capability of a [crossing kind](14-authority.md#crossing-kinds), so that a driver drives it by the same code in the kernel's space and in an [isolated space](#isolated-spaces).

```nan-api
// module: hw

pub open struct LentPci {
} LentPci

pub open linear struct PciLoan derives Send {
} PciLoan

pub open linear struct PciDoorbell derives Send {
} PciDoorbell

pub open linear struct PciWindow derives Send {
} PciWindow

pub fn PciKeeper.lend(self, space: IoSpace, alloc: mem::Alloc) -> PciLoan

pub fn PciLoan.lent(self) -> LentPci

pub fn PciLoan.end(take self)

pub fn LentPci.claim(self, alloc: mem::Alloc) -> Option[PciFunction]

pub fn PciFunction.space(self) -> Option[IoSpace]

pub fn PciFunction.doorbell(mut self, entry: u16, cpu: u32, take signal: mem::Shared[Signal[u64]], value: u64) -> PciDoorbell fails MsiError

pub fn PciDoorbell.release(take self)

pub fn PciFunction.window(mut self, index: u8, offset: u64, bytes: u64) -> PciWindow fails PciError

pub fn PciWindow.base(self) -> u64

pub fn PciWindow.release(take self)

pub fn IoSpace.expose(self, bus: u64, frames: Slice[u64]) -> bool

pub fn IoSpace.conceal(self, bus: u64, pages: u64)
```

- `keeper.lend(space, alloc)` makes a loan of the keeper's function in the space of an I/O domain, `loan.lent()` a capability of it, and `take loan.end()` ends it: its capabilities are stale from then on, and a function claimed through them stays with its holder.
- `lent.claim(alloc)` returns `Some` of the function once it is handed back to its keeper, attached to the loan's space as `attach` attaches it, and `None` while it is not handed back, when its keeper was released, when it does not attach, or when `lent` is stale. Released or settled, the function is handed back to its keeper, which reclaims it or lends it on.
- `function.space()` is the space the function is attached to, in which its driver makes its DMA buffers, and `None` for a function attached to none or to physical memory.
- `mut function.doorbell(entry: e, cpu: n, take signal, value: v)` makes the interrupt of entry e of the function's MSI-X table, or for e of 0 the one of the MSI capability of a function without MSI-X, a **doorbell**, which posts v to `signal` ([signals](#signals)) each time it arrives, delivered to CPU n. It fails as `msix` and `msi` refuse. Releasing the doorbell, or settlement, ends the interrupt as `uninstall` does.
- A function claimed in an isolated space is **held** by its kernel for the space, and the operations of a driver on it act through system calls. `of_bar` maps the pages its window reaches into the space, at addresses of its own, and fails with `Unsupported` for a BAR of less than 4 KiB, with `Taken` too when one of those pages holds registers of a window of the kernel's own or of the function's MSI-X table or pending bit array, and with `Unmapped` when the space's isolation has no frame left for the tables mapping them. A DMA buffer made in the function's space has the bus address `0x4000_0000` plus its offset in the space's [user window](#isolated-spaces), at which the kernel maps its pages in the loan's domain for as long as the buffer lives; no other buffer's bus address in that domain may lie in the 1 GiB from `0x4000_0000`. A doorbell posts once for the arrivals since its last post, and the kernel masks an interrupt arriving more than 50,000 times a second until the space has taken its post. `msix`, `msi` and `intx` refuse with `Unsupported`, as no interrupt fn runs in the space; `attach` accepts the function's own space alone, and `attach_physical` and `keeper` give `Unsupported` and `None`.
- A function the space held is cut off and handed back to its keeper when its driver releases it, when the job or instance that claimed it ends, and when the space ends, before any frame its DMA reached leaves the space.
- `mut function.window(index, offset, bytes)` reserves the `bytes` bytes from `offset` of BAR `index` for a kernel that maps them elsewhere, failing as `of_bar` does of a claimed function; `window.base()` is their CPU address, and `take window.release()` ends the window. `space.expose(bus, frames)` maps the 4 KiB frames at the addresses `frames` holds at the bus addresses from `bus` in the domain of `space`, readable and writable, and returns whether it mapped them all, mapping none otherwise: when `bus` is not a multiple of 4,096, when one of those pages is mapped, when no memory for the domain's tables is left, or when the space is stale. It is a trusted primitive whose soundness condition is that the frames belong to the caller until `space.conceal(bus, pages)` unmaps the `pages` pages from `bus`, after which no device reaches them.
- An `hw::PciLoan`, an `hw::PciWindow` and an `hw::PciDoorbell` are resources of the domain run holding them, which its settlement ends. The operations of this section are confined operations ([I/O domains](23-low-level.md#io-domains)) with the device fact, but `expose`, which is a device operation.

```nan
// file: sensor/package.nan
//! A driver for NaN OS.

package sensor {
    language 1
    targets x86_64-nanos
    entry main
    allow confined in sensor
} sensor

// file: sensor/sensor.nan
//! Waits for an interrupt of the function its world lends.

pub closed enum DriverError derives Render {
    Missing(nanos::CapError) from
    Unclaimed
    Doorbell(hw::MsiError) from
    Cancelled(task::Cancelled) from
} DriverError

fn main(take world: nanos::World, take entry: u16) -> u64 fails DriverError uses wait {
    let lent = try nanos::Cap[hw::LentPci].get(world.caps, key: "device")
    let Some(claimed) = lent.claim(world.alloc) else {
        fail DriverError.Unclaimed
    }
    var function = claimed
    defer take function.release()
    let signal = mem::Shared.of(hw::Signal[u64].empty(), alloc: world.alloc)
    let doorbell = try mut function.doorbell(entry, cpu: 0, signal: signal.share(), value: 1)
    defer take doorbell.release()
    return try await signal.contents().wait()
} main
```

```nan
// file: manager/package.nan
//! A device manager lending functions to drivers.

package manager {
    language 1
    targets x86_64-bare
} manager

// file: manager/manager.nan
//! Lends a function outside a confined module.

pub fn lent(keeper: hw::PciKeeper, domain: hw::IoDomain, alloc: mem::Alloc) -> hw::PciLoan {
    return keeper.lend(domain.space(), alloc) // error: authority.ungranted
} lent
```

## Lent memory

A kernel **lends** pieces of its memory to whoever holds an `hw::LentBytes`, a capability of a [crossing kind](14-authority.md#crossing-kinds), which reads them in place by the same code in the kernel's space and in an [isolated space](#isolated-spaces).

```nan-api
// module: hw

pub open struct LentBytes {
} LentBytes

pub open linear struct BytesLoan derives Send {
} BytesLoan

pub fn BytesLoan.of(take pieces: mem::List[mem::Shared[Untrusted[mem::Bytes]]], alloc: mem::Alloc) -> BytesLoan

pub fn BytesLoan.lent(self) -> LentBytes

pub fn BytesLoan.end(take self)

pub fn LentBytes.read[R: Any, E](self, index: usize, alloc: mem::Alloc, body: fn(bytes: Untrusted[Slice[u8]]) -> R fails E) -> Option[R] fails E

pub fn LentBytes.piece(self, index: usize) -> Option[mem::Shared[Untrusted[mem::Bytes]]]
```

- `hw::BytesLoan.of(pieces, alloc)` makes a loan of `pieces`, kept in storage drawn through `alloc`, `loan.lent()` a capability of it, and `take loan.end()` ends it: its capabilities are stale from then on, and each piece is released once no reading of it is in progress. An `hw::BytesLoan` is a resource of the domain run holding it, whose settlement leaves its capabilities stale.
- `lent.read(index, alloc, body)` calls `body` with the bytes of the piece of that index and returns `Some` of what it returns, its failure becoming the operation's, or `None` when `lent` is stale or its loan has no such piece. Readings nest, and any number of them read a piece at once.
- In an isolated space the kernel maps the piece, readable and never writable or executable, until `body` ends, so that a reading copies none of its bytes but those of a first or last page that the piece does not fill, whose other bytes read as zero. A reading costs two system calls, and from the frames of the space's isolation the tables of pages mapping the piece and a frame for each such page, trapping when none is left or the space's table is full (`trap.exhausted`). `alloc` holds the call's message. A reading whose `body` traps ends by the settlement of the domain its task runs in, and every reading by the end of its job or instance.
- `lent.piece(index)` shares the piece of that index, and gives `None` when `read` does and in an isolated space.

```nan
// file: lookup/package.nan
//! A job for NaN OS.

package lookup {
    language 1
    targets x86_64-nanos
    entry main
    allow validate in lookup
} lookup

// file: lookup/lookup.nan
//! Counts the lines of an index its world lends.

pub closed enum LookupError derives Render {
    Missing(nanos::CapError) from
    Ended
    Cancelled(task::Cancelled) from
} LookupError

fn main(take world: nanos::World, take piece: u32) -> u64 fails LookupError uses wait {
    let index = try nanos::Cap[hw::LentBytes].get(world.caps, key: "index")
    let Some(lines) = index.read(usize.widen(piece), alloc: world.alloc, body: fn(bytes: Untrusted[Slice[u8]]) => lines_of(bytes)) else {
        fail LookupError.Ended
    }
    return lines
} main

validator fn lines_of(raw: Untrusted[Slice[u8]]) -> u64 {
    var lines: u64 = 0
    for byte in raw.inspect() {
        if byte == b'\n' {
            lines += 1
        }
    }
    return lines
} lines_of
```

## PCI ports

A **PCI port** is an `hw::PciPort`, a bridge below a host bridge that `boot::Kernel.pci_ports` lists ([anchor](#anchor)): a PCIe root port, switch upstream port or switch downstream port, or another bridge. A root or downstream port may have a **slot**, which a card enters and leaves through native PCIe hot plug.

```nan-api
// module: hw

pub open linear struct PciPort derives Send {
} PciPort

pub closed enum PortKind derives Copy, Eq, Render {
    Root
    Upstream
    Downstream
    Bridge
} PortKind

pub closed struct PciBuses derives Copy, Eq, Render {
    pub secondary: u8
    pub subordinate: u8
} PciBuses

pub closed struct PciSlot derives Copy, Eq, Render {
    pub number: u16
    pub hot_plug: bool
    pub surprise: bool
    pub power_controller: bool
    pub attention_button: bool
} PciSlot

pub closed struct SlotEvents derives Copy, Eq, Render {
    pub present: bool
    pub link_active: bool
    pub presence_changed: bool
    pub attention_pressed: bool
    pub link_changed: bool
} SlotEvents

pub fn PciPort.address(self) -> PciAddress

pub fn PciPort.kind(self) -> PortKind

pub fn PciPort.buses(self) -> PciBuses

pub fn PciPort.slot(self) -> Option[PciSlot]

pub fn PciPort.slot_events(mut self) -> SlotEvents

pub fn PciPort.power(mut self, on: bool)

pub fn PciPort.slot_irq[T: Any and Send](mut self, cpu: u32, take dev: T, on_irq: interrupt fn(mut dev: T, take irq: IrqContext) -> IrqExit) -> Result[IrqShared[T], MsiRefusal[T]]

pub fn PciPort.rescan(mut self, alloc: mem::Alloc) -> mem::List[PciFunction]

pub fn PciPort.release(take self)
```

- `port.address()` is its bus path, as a function's is ([PCI functions](#pci-functions)), `port.kind()` its kind, `Bridge` for every bridge but a PCIe port, and `port.buses()` its secondary and subordinate bus numbers.
- `port.slot()` returns `Some` of its slot's capabilities when it is a root or downstream port with a slot and is not removed, and `None` otherwise: the slot's physical number, and whether it is hot-plug capable, may lose its card without notice, has a power controller and has an attention button.
- `mut port.slot_events()` returns whether a card is present in the slot and its link is active, and whether, since the last call, the card's presence changed, the attention button was pressed and the link changed; it then clears those events. A port without a slot reports none.
- `mut port.power(on: b)` turns the slot's power and power indicator on or off, where the slot has them, and waits until the slot completes the command. Turning them off first removes every function below the port.
- `mut port.slot_irq(cpu: n, take dev, on_irq: f)` installs `dev` on the slot's hot-plug interrupt as `PciFunction.msix` installs it on a function's MSI-X entry, with the entry the port's PCIe capability names, or for a port without an MSI-X capability as `PciFunction.msi` installs it on a function's MSI capability, and enables the interrupt on presence changes, on attention button presses where the slot has a button and on link changes where the port reports its link. The interrupt arrives once an event leaves no earlier one that `slot_events` has not cleared. It refuses with `Unsupported` when the slot is not hot-plug capable or the port is removed, has no such MSI-X entry or its table lies outside the memory the entry root maps uncached, or has neither an MSI-X nor an MSI capability, and otherwise as `msi` does. On AArch64 the port's requests, which are the messages the runtime programs alone, then bypass the IOMMU.
- `mut port.rescan(alloc)` removes every function and port below the port, then returns the endpoints its secondary bus holds, found anew as `boot::Kernel.pci_functions` finds them and drawn through `alloc`; it enters no bridge. Every memory BAR of each is given an address of the port's memory window, aligned to its size, above every address that window gave or held before, or none when the window has no room. A function or port is **removed** by the rescan or powering off of a port above it; a removed port has no slot and its rescan returns an empty list.
- `take port.release()` gives the port up. An `hw::PciPort` is a resource of the domain run holding it, which its settlement releases as `release` does.
- Every operation of this section is a confined operation ([I/O domains](23-low-level.md#io-domains)) with the device fact.

```nan
// file: manager/package.nan
//! A device manager serving a hot-plug slot.

package manager {
    language 1
    targets x86_64-bare
    allow confined in manager
} manager

// file: manager/manager.nan
//! Lists the functions of a card entering a slot, and removes those of a card about to leave it.

pub fn served(mut port: hw::PciPort, alloc: mem::Alloc) -> mem::List[hw::PciFunction] {
    let events = mut port.slot_events()
    if events.attention_pressed {
        mut port.power(on: false)
    }
    if events.presence_changed and events.present {
        mut port.power(on: true)
        return mut port.rescan(alloc)
    }
    return mem::List[hw::PciFunction].empty(alloc)
} served
```

## Cross-CPU operations

The **CPU signal** is the interrupt one CPU sends another on `hw::SIGNAL_VECTOR`, which the runtime keeps on every machine target ([descriptors](27-program-model.md#descriptors)).

```nan-api
// module: hw

pub const SIGNAL_VECTOR: u8 = 0xFE
```

- `cpu.signal_cpu(n)` sends the CPU signal to CPU n when it is a started CPU, the calling one included, and does nothing otherwise. A CPU takes the signal once it has maskable interrupts enabled; signals sent to it meanwhile may arrive as one.
- When the signal arrives, the CPU serves the shootdowns posted to it, then calls the interrupt fn that an `hw::vectors` contribution binds to `hw::SIGNAL_VECTOR`, or only ends the interrupt without one. The settlement of an abandoned domain sends it to the CPU of each running task it stops ([preemption](#preemption)), and placing a ready task sends it to a CPU that idles or runs a later task ([policies](#policies)).
- `cpu.invalidate_everywhere(scope)` removes, on every started CPU, the cached translations of the page that `Page` holds under every PCID or ASID, or every cached translation for `All`, and returns once each CPU has. On x86_64 the calling CPU removes its own, posts a **shootdown** of the scope to each other started CPU, sends it the CPU signal and waits, with maskable interrupts enabled, until each has served it; one shootdown runs at a time, and a CPU waiting to start one serves the others meanwhile. On AArch64 one broadcast invalidation reaches every CPU.
- `invalidate_everywhere` is a cancellation point ([acknowledged cancellation](17-suspension-io.md#acknowledged-cancellation)) whose invalidations acknowledge a cancellation only once done: called cancelled, it fails at once and removes nothing; once started, it completes.
- Interrupt fns and bodies with maskable interrupts disabled cannot wait, so no CPU waits for a shootdown that waits for it. A CPU that keeps maskable interrupts disabled delays every signal to it and every shootdown waiting for it.

```nan
// file: kernel/package.nan
//! Address spaces shared by every CPU of a bare kernel.

package kernel {
    language 1
    targets x86_64-bare
    allow priv in kernel
} kernel

// file: kernel/kernel.nan
//! Ends each CPU signal and drops a page's translations on every CPU.

pub interrupt fn on_signal(take irq: hw::IrqContext) -> hw::IrqExit limits stack 512 {
    take irq.complete()
    return hw::IrqExit.Resume
} on_signal

contribute hw::vectors signal = hw::Vector(vector: hw::SIGNAL_VECTOR, ist: 0, handler: hw::VectorHandler.Irq(on_signal))

pub fn unmap_everywhere(cpu: hw::Ring0, page: hw::VirtAddr) fails task::Cancelled uses wait {
    try await cpu.invalidate_everywhere(hw::TlbScope.Page(page))
} unmap_everywhere
```

## Scheduling

**Thread context** is kernel execution in a schedulable thread: every kernel task. Each kernel task runs as one **thread**, whose stack and saved registers the kernel executor owns. The boot context and interrupt fns are not thread context. A CPU **idles** while it finds no task to run.

```nan-api
// module: hw

pub open struct PerCpu[T: Send] {
} PerCpu

pub fn PerCpu.of(init: fn(cpu: u32) -> T, alloc: mem::Alloc) -> PerCpu[T]

pub fn PerCpu.with[R: Any](self, t: IrqsDisabled, body: fn(mut value: T) -> R limits notrap, terminates, noalloc) -> R limits notrap, terminates, noalloc
```

- `hw::PerCpu.of(init, alloc)` holds `hw::cpu_count()` values drawn through `alloc`, the value of CPU i being `init(i)`, and traps on exhaustion (`trap.exhausted`). `with` calls `body` with `mut` access to the current CPU's value; a `with` on a value whose `with` the calling CPU is already inside never returns, as for a spin lock.

```nan
// file: ticker/package.nan
//! Per-CPU switch counting for a bare kernel.

package ticker {
    language 1
    targets x86_64-bare
} ticker

// file: ticker/ticker.nan
//! Counts thread switches on each CPU.

pub closed struct Switches {
    pub count: u64
} Switches

pub fn count_switch(switches: hw::PerCpu[Switches]) {
    hw::without_irqs(fn(t: hw::IrqsDisabled) limits notrap {
        switches.with(t, body: fn(mut local: Switches) limits notrap, terminates, noalloc {
            local.count = local.count.wrapping_add(1)
        })
    })
} count_switch
```

### Policies

Each CPU has a **run queue** of ready tasks, ordered by key, tasks of equal keys in the order they joined it. A kernel's **policy** decides on which CPU's queue and with which key a task that becomes ready is placed, from which CPUs a CPU with an empty queue takes a task, how long a task runs before it is preempted, how a CPU idles, and how late a deadline may pass.

```nan-api
// module: boot

pub fn Kernel.policy[P: hw::Policy and Send](mut self, take policy: P)
```

```nan-api
// module: hw

pub interface Policy {
    fn place(self, t: IrqsDisabled, task: TaskView) -> Placement limits notrap, terminates, noalloc, stack 4_096
    fn steal(self, t: IrqsDisabled, cpu: u32, round: u32) -> Option[Steal] limits notrap, terminates, noalloc, stack 4_096
    fn slice(self, t: IrqsDisabled, cpu: u32, task: TaskView) -> u64 limits notrap, terminates, noalloc, stack 4_096
    fn idle(self, t: IrqsDisabled, cpu: u32, until_ns: Option[u64]) -> Idle limits notrap, terminates, noalloc, stack 4_096
    fn slack(self, t: IrqsDisabled, task: TaskView, delay_ns: u64) -> u64 limits notrap, terminates, noalloc, stack 4_096 {
        return 0
    } slack
} Policy

pub closed struct TaskView derives Copy, Eq {
    pub task: u64
    pub executor: u64
    pub account: Option[u64]
    pub share: task::Share
    pub header: Option[sys::Header]
    pub last_cpu: Option[u32]
    pub ran_ns: u64
    pub deadline_ns: Option[u64]
} TaskView

pub closed struct Placement derives Copy, Eq {
    pub cpu: u32
    pub key: u64
    pub bound: bool
} Placement

pub closed struct Steal derives Copy, Eq {
    pub cpu: u32
    pub tasks: u32
} Steal

pub closed enum Idle derives Copy, Eq {
    Halt
    Poll
    Mwait(u8)
} Idle
```

- `k.policy(take p)` makes p the kernel's policy for the rest of the run, keeping p in memory of the support routines; a second call traps (`trap.duplicate-access`), and so does a call when that memory is exhausted (`trap.exhausted`). Without a call the **default policy** applies.
- The executor calls each method of the policy, a **hook**, on the CPU it concerns, with maskable interrupts disabled and its `t` witnessing that. A task made ready while a hook runs on its CPU joins that CPU's queue last, without a call of `place`. Neither the host targets nor the seeded scheduler call hooks.
- An `hw::TaskView` shows a hook a task: `task` distinguishes it from every other live task; `executor` distinguishes the executor it was started on from every other live executor, and is the [`id`](16-concurrency.md#executors) of the account owning that executor when one does; `account` is the `id` of the outermost account whose executor that one is or derives from, which every executor that `split`, `split_on`, `serial` and `coarse` derive from an account's keeps, and `None` when there is none; `share` is that executor's [share](16-concurrency.md#executors) as the hook is called, or the share it had when the task started once it is stale; `header` is the [header](26-components.md#headers) the task has as the hook is called, a task running the thread of an [isolated space](#isolated-spaces) having its own rather than one of the space's tasks; `last_cpu` is the CPU it last ran on, `None` before it first runs; `ran_ns` is the nanoseconds of the kernel clock it has run; and `deadline_ns` is its [deadline](16-concurrency.md#deadlines-and-races) in nanoseconds of the kernel clock, `None` without one.
- When a task becomes ready, as it starts, as an event wakes it, as it is preempted and as a [serial executor](16-concurrency.md#executors)'s turn passes to it, `place(t, task)` gives its placement: the task joins the queue of the CPU `cpu` names, of the running CPU when `cpu` is not below `hw::cpu_count()`, with the key `key`, **bound** to that CPU when `bound` holds. The CPU signal ([cross-CPU operations](#cross-cpu-operations)) then goes to the CPU it names when that is another CPU that idles or runs a task placed with a greater key, or when it is the running CPU, outside an interrupt fn, running a task placed with a greater key.
- A CPU runs the first task of its queue. When its queue is empty it calls `steal(t, cpu, round)` for rounds 0, 1 and on, at most `hw::cpu_count()` − 1 of them, until a round gives `None` or a steal whose `cpu` names another CPU whose queue holds a task not bound to it. Of the n such tasks it then takes, in queue order, `tasks` of them, but at least one and at most n ÷ 2 rounded up; it runs the first and the others join its own queue with their keys. No steal takes a bound task.
- As a CPU switches to a task, `slice(t, cpu, task)` gives the task's **slice**: it is preempted once that many nanoseconds of the kernel clock have passed since, unless it suspends before; 0 gives no slice.
- A CPU finding no task calls `idle(t, cpu, until_ns)`, `until_ns` being the earliest end of the window of a deadline of the kernel clock ([kernel time](#kernel-time)), `None` when none is armed. `Halt` halts the CPU until an interrupt arrives, which the CPU signal and its timer bring; `Poll` returns at once; `Mwait(hint)` waits as `Halt` does, in `mwait` with `hint` as its C-state hint on an x86_64 CPU with `monitor` and `mwait` whose wait an interrupt ends, and halts otherwise. Either way the CPU then looks for a task again.
- As a kernel task arms a deadline of the kernel clock `delay_ns` nanoseconds ahead, `slack(t, task, delay_ns)` gives its **slack** ([kernel time](#kernel-time)); the default body gives 0.
- The default policy places a task on the CPU it last ran on when that CPU idles, otherwise on the lowest-numbered CPU that idles, otherwise on the running CPU, with a key that grows with the order in which tasks become ready, unbound; steals one task in round r from CPU `(cpu + 1 + r) % hw::cpu_count()`; gives no slice and no slack; and halts.
- Every method of a policy type is judged against the `stack 4_096` its interface method demands ([stack limits](10-effects-digests.md#stack-limits)), and every stack a hook runs on holds a call of it ([static bounds](17-suspension-io.md#static-bounds)).

```nan
// file: earliest/package.nan
//! A bare kernel running its tasks earliest deadline first.

package earliest {
    language 1
    targets x86_64-bare
    entry main
} earliest

// file: earliest/earliest.nan
//! Places every task on CPU 0, keyed by its earliest deadline, in slices of 1 ms.

struct Earliest {
} Earliest

impl Earliest: hw::Policy

fn Earliest.place(self, t: hw::IrqsDisabled, task: hw::TaskView) -> hw::Placement {
    return hw::Placement(cpu: 0, key: task.deadline_ns.value_or(0), bound: false)
} Earliest.place

fn Earliest.steal(self, t: hw::IrqsDisabled, cpu: u32, round: u32) -> Option[hw::Steal] {
    return None
} Earliest.steal

fn Earliest.slice(self, t: hw::IrqsDisabled, cpu: u32, task: hw::TaskView) -> u64 {
    return 1_000_000
} Earliest.slice

fn Earliest.idle(self, t: hw::IrqsDisabled, cpu: u32, until_ns: Option[u64]) -> hw::Idle {
    return hw::Idle.Halt
} Earliest.idle

fn main(take k: boot::Kernel) -> Never limits stack 16_384 {
    let clock = k.clock()
    mut k.policy(Earliest())
    take k.anchor(Unit, run: fn(exec: task::Executor) fails task::Cancelled uses wait limits stack 16_384 {
        loop {
            discard try await task::within_ns(clock, ns: 1_000_000, body: fn() fails task::Cancelled uses wait {
                try await clock.sleep_ns(500_000)
            })
        }
    })
} main
```

```nan
// file: weighted/package.nan
//! A bare kernel weighing its tasks.

package weighted {
    language 1
    targets x86_64-bare
    entry main
} weighted

// file: weighted/weighted.nan
//! Places every task on CPU 0, keyed by the time it ran over its executor's weight.

struct Weighted {
} Weighted

impl Weighted: hw::Policy

fn Weighted.place(self, t: hw::IrqsDisabled, task: hw::TaskView) -> hw::Placement {
    return hw::Placement(cpu: 0, key: task.ran_ns / u64.widen(task.share.weight), bound: false)
} Weighted.place

fn Weighted.steal(self, t: hw::IrqsDisabled, cpu: u32, round: u32) -> Option[hw::Steal] {
    return None
} Weighted.steal

fn Weighted.slice(self, t: hw::IrqsDisabled, cpu: u32, task: hw::TaskView) -> u64 { // error: limit.stack-exceeded
    let lengths = Array[u64, 1_024].filled(1_000_000)
    return lengths[usize.widen(cpu) % 1_024]
} Weighted.slice

fn Weighted.idle(self, t: hw::IrqsDisabled, cpu: u32, until_ns: Option[u64]) -> hw::Idle {
    return hw::Idle.Halt
} Weighted.idle

fn main(take k: boot::Kernel) -> Never limits stack 16_384 {
    let clock = k.clock()
    mut k.policy(Weighted())
    take k.anchor(Unit, run: fn(exec: task::Executor) fails task::Cancelled uses wait limits stack 16_384 {
        loop {
            try await clock.sleep_ns(1_000_000)
        }
    })
} main
```

### Kernel suspension

On the machine targets, a task suspends ([stackful tasks](17-suspension-io.md#stackful-tasks)) through the kernel executor's suspend routine, part of the stack-switching [support routine](27-program-model.md#runtime-support):

1. The waiting primitive registers the task as a waiter of the event it awaits.
2. The routine disables maskable interrupts and switches the CPU to the next task it runs, idling until it finds one ([policies](#policies)).
3. When the event occurs, its operation makes the task ready, which places it ([policies](#policies)).
4. On resumption the routine restores the saved interrupt state.

Interrupt fns make tasks ready only through `hw::Signal.post`; a task waiting for a device waits on a signal that the device's interrupt fn posts.

### Preemption

On the machine targets, the [platform package](28-stdlib.md#platform-packages) contributes the one `hw::preempt` entry ([platform registries](25-registries.md#platform-registries)). **Preemption** of a thread proceeds in this order:

1. The seam moves the thread's saved state from the interrupt stack onto the thread's own stack.
2. It calls the landing fn that the `handler` of the `hw::preempt` entry holds there, with maskable interrupts disabled. That landing fn makes the thread ready and switches the CPU to its next task as [kernel suspension](#kernel-suspension) step 2 does.
3. When a later switch resumes the thread, the landing fn returns, and the seam restores the saved state and resumes the thread.

A kernel task running with maskable interrupts enabled on its own stack, outside `hw::Ring0.wait_for_interrupt`, is preempted at an interrupt reaching its CPU when its interrupt fn gives `hw::IrqExit.Reschedule`, when its slice has ended, or when the first task of its CPU's queue was placed with a smaller key than it ([policies](#policies)), and never otherwise.

A kernel task asked to stop ([abandoning a domain](11-errors-domains.md#abandoning-a-domain)) is preempted at every interrupt reaching its CPU while it runs with maskable interrupts enabled on its own stack, outside `hw::Ring0.wait_for_interrupt` and outside every operation it completes before stopping, whatever its interrupt fn gave, and is never preempted elsewhere. It then stops instead of becoming ready. Each pacing tick of its CPU's timer is such an interrupt.

A kernel task's stack is drawn through the executor's allocator as the task starts. It holds at least the N of its entry's `limits stack N` ([task stacks](17-suspension-io.md#task-stacks)), plus the stack use of the `hw::preempt` landing fn, plus one [seam frame](27-program-model.md#descriptors), plus a call of a policy hook.

### Kernel time

The **kernel clock** is the counter the clock field of the target's [descriptor](27-program-model.md#descriptors) names, in nanoseconds since the runtime started; a reading on any CPU is never below one any CPU made before. On x86_64 that counter is the time-stamp counter where it is invariant and otherwise the HPET or the ACPI PM timer, whose narrower count the clock extends to 64 bits; on AArch64 it is the virtual counter. A **deadline** of the kernel clock is the end of a `sys::Clock` sleep or of a `task::within` or `task::within_ns` deadline; every CPU sees every deadline. Its **window** runs from it to it plus its slack ([policies](#policies)), and it passes at a moment of its window, together with every other deadline whose window holds that moment.

- Each CPU's timer fires at the earliest end of a deadline's window, at the end of the slice of the task it runs and at its **pacing ticks**, 10 ms apart, whichever comes first. A CPU has pacing ticks while it runs a task, and when idle only if a contribution binds the timer's vector, so an idle CPU of another kernel sleeps until a deadline or the CPU signal. A timer waiting more than a second may fire before that moment, passing nothing, to be programmed again: after a second where the clock extends a narrower count, after seven eighths of the wait or as long as it can count where it counts by another counter than the clock's, and after 1,000 seconds anywhere. Each firing passes the deadlines due, then calls the interrupt fn bound to the timer's vector, if any, at a pacing tick alone.
- A deadline armed on a CPU whose window ends before every other deadline's programs that CPU's timer to fire at that end.
- Cancelling a task that sleeps ends its sleep at once, and a deadline that its construct no longer needs leaves the deadlines at once.

```nan
// file: pacer/package.nan
//! A bare kernel pausing on its clock.

package pacer {
    language 1
    targets x86_64-bare
    entry main
} pacer

// file: pacer/pacer.nan
//! The first task pauses for 500 µs at a time, each pause under a 1 ms deadline.

fn main(take k: boot::Kernel) -> Never limits stack 16_384 {
    let clock = k.clock()
    take k.anchor(Unit, run: fn(exec: task::Executor) fails task::Cancelled uses wait limits stack 16_384 {
        loop {
            discard try await task::within_ns(clock, ns: 1_000_000, body: fn() fails task::Cancelled uses wait {
                try await clock.sleep_ns(500_000)
            })
        }
    })
} main
```

## Physical memory

A **physical frame** is an `hw::PhysFrame[S]`, an owned range of S bytes of physical memory aligned to S. An `hw::Region` is an owned range of physical memory.

```nan-api
// module: hw

pub open linear struct Region {
} Region

pub fn Region.base(self) -> u64 limits pure, notrap, terminates

pub fn Region.byte_len(self) -> u64 limits pure, notrap, terminates

pub fn Region.frames[S: u64 where S == 4_096 or S == 2_097_152 or S == 1_073_741_824](take self, mut frames: mem::List[PhysFrame[S]])

pub fn Region.split(mut self, at: u64) -> Option[Region] limits notrap, terminates, noalloc

pub open linear struct PhysFrame[S: u64 where S == 4_096 or S == 2_097_152 or S == 1_073_741_824] {
} PhysFrame

pub fn PhysFrame.base(self) -> u64 limits pure, notrap, terminates

pub fn PhysFrame.split[T: u64 where (T == 4_096 or T == 2_097_152) and T < S](take self, mut parts: mem::List[PhysFrame[T]])

pub fn PhysFrame.merge[T: u64 where (T == 4_096 or T == 2_097_152) and T < S](take parts: mem::List[PhysFrame[T]]) -> Result[PhysFrame[S], mem::List[PhysFrame[T]]]

pub proj fn PhysFrame.contents_mut[T: AnyBits](mut self, at: Offset[T]) -> T

pub fn PhysFrame.into_region(take self) -> Region

pub closed struct Offset[T: AnyBits] derives Copy, Eq {
    pub bytes: u64
} Offset
```

- On the machine targets, the **entry root** is the page-table root in use when the entry function starts on a bare target, and the one that `exit_services` installs on a UEFI target. Some of its tables lie in memory the image reserves: on x86_64 those mapping the first 4 GiB, on AArch64 its level-0 table and first level-1 table. It maps at their physical addresses the first 4 GiB on x86_64, and on AArch64 the first 512 GiB and each further 512 GiB below the top of the memory the platform lists: each 2 MiB page or block that holds memory the platform lists or the image cached, as normal memory on AArch64, and every other one uncached, as device memory that no code runs from on AArch64. The memory the platform lists is that of the device tree's memory nodes, the usable, ACPI reclaimable and ACPI NVS entries of the start information's memory map with the start information, what it holds and the device tree, or the entries of the firmware's final memory map other than reserved, unusable and memory-mapped I/O ones. Before the entry landing fn on a bare target, and in `exit_services` before installing it on a UEFI target, the runtime sets these memory types and extends the entry root in place, cached, over the usable memory above 4 GiB on x86_64, and fills it on AArch64, with tables that lie at the end of the boot area on a bare target and, on a UEFI target, at the lowest 64 KiB-aligned address of usable memory outside the image from which they lie wholly in that usable memory below 4 GiB on x86_64 and below 512 GiB on AArch64, `exit_services` trapping (`trap.exhausted`) when none holds them. It maps the image, the memory the image reserves, its tables and all usable memory below 128 TiB writable at their physical addresses, where code reaches the memory of frames and regions. The soundness condition of `write_cr3` and `write_ttbr0` keeps the image, the memory it reserves and every live frame and region mapped there ([privileged intrinsics](23-low-level.md#privileged-intrinsics)).
- On the machine targets, the **boot area** holds the boot heap and the runtime's tables, then on a bare target the entry root's other tables. On a UEFI target it is memory the image reserves. On a bare target it lies outside the image's loadable segments: before the entry landing fn, the runtime places it at the lowest 64 KiB-aligned address of usable memory outside the image from which it lies wholly in that usable memory below 4 GiB on x86_64 and below 512 GiB on AArch64, leaving out the first MiB on x86_64, the [start information](#start-information) and what it holds, and on `aarch64-bare` the device tree and the ranges its memory reservation block lists ([anchor](#anchor)). When no usable memory holds it, the run writes `nan: runtime unavailable` and a line feed to the serial port and writes the byte 71 to the [exit port](27-program-model.md#descriptors).
- By the soundness condition of `write_cr3` and `write_ttbr0`, no value that safe code reaches holds a frame of a page table that a CPU's root reaches: the trusted code linking a frame into such a table consumes it, such as by storing it through `hw::Ptr.write`.
- `take region.frames(mut frames)` appends, in address order, every S-aligned frame lying wholly inside the region. Memory of the region outside those frames is never used again.
- `mut region.split(at)` returns `Some` of the region from `at` to the end of `region`, which keeps the memory below `at`, when `at` is a multiple of 4 096 lying strictly between the region's base and its end; otherwise it returns `None` and leaves `region` unchanged.
- `take frame.split(mut parts)` appends the S ÷ T frames of size T that make up `frame`, in address order. `PhysFrame[S].merge(take parts)` returns `Ok` of the frame they make up when `parts` holds exactly S ÷ T contiguous frames in address order whose first is S-aligned, and otherwise returns `Err(parts)` unchanged. `split` and `frames` grow their list as `push` does ([growth](12-memory.md#growth)).
- `frame.contents_mut(at)` projects the T stored `at.bytes` bytes into the frame. It traps (`trap.bounds`) when T does not fit inside the frame from that offset or the offset is not aligned for T. Being AnyBits, T is valid whatever the frame holds. Its T, like that of `hw::Offset[T]`, has a fixed layout ([DMA](23-low-level.md#dma)).
- `take frame.into_region()` returns the frame's memory as a region, over which a store is created with `over` ([regions](12-memory.md#regions)).

```nan
// file: paging/package.nan
//! Page-table frames for a bare kernel.

package paging {
    language 1
    targets x86_64-bare
} paging

// file: paging/paging.nan
//! Clears page tables and splits large frames.

pub fn clear_entries(mut entries: Array[u64, 512]) {
    for entry in mut entries {
        entry = 0
    }
} clear_entries

pub fn clear_table(mut frame: hw::PhysFrame[4_096]) {
    clear_entries(mut frame.contents_mut(hw::Offset[Array[u64, 512]](bytes: 0)))
} clear_table

pub fn small_frames(take frame: hw::PhysFrame[2_097_152], alloc: mem::Alloc) -> mem::List[hw::PhysFrame[4_096]] {
    var parts = mem::List[hw::PhysFrame[4_096]].empty(alloc)
    take frame.split(mut parts)
    return parts
} small_frames
```

## Firmware services

On the UEFI targets, the [root grant](14-authority.md#root-grants) `boot::Machine` reaches the firmware's services only during the [protocol phase](14-authority.md#protocol-phases) before they exit. It leaves that phase by `exit_services`, continuing as a kernel, or by `enter`, handing the machine to a loaded bare image ([hand-off](#hand-off)).

```nan-api
// module: boot

pub fn Machine.alloc(self) -> mem::Alloc

pub fn Machine.ring0(mut self) -> Option[hw::Ring0]

pub fn Machine.with_services[T: Any, E](mut self, body: fn(services: Services) -> T fails E) -> T fails E

pub fn Machine.exit_services(take self) -> Kernel

pub open view struct Services {
} Services

pub fn Services.write_console(self, text: Str) fails ServiceError

pub fn Services.read_key(self, timeout_ms: u64) -> Option[Key] fails ServiceError

pub fn Services.read_file(self, path: Str, alloc: mem::Alloc) -> Untrusted[mem::Bytes] fails ServiceError

pub fn Services.write_file(self, path: Str, data: Slice[u8]) fails ServiceError

pub fn Services.delete_file(self, path: Str) fails ServiceError

pub fn Services.list_directory(self, path: Str, alloc: mem::Alloc) -> mem::List[DirectoryEntry] fails ServiceError

pub fn Services.boot_device(self, alloc: mem::Alloc) -> BootDevice fails ServiceError

pub fn Services.get_variable(self, name: Str, vendor: Guid, alloc: mem::Alloc) -> Variable fails ServiceError

pub fn Services.set_variable(self, name: Str, vendor: Guid, attributes: VariableAttributes, data: Slice[u8]) fails ServiceError

pub fn Services.measure(self, pcr: u32, event_type: u32, data: Slice[u8], event: Slice[u8]) fails ServiceError

pub fn Services.event_log(self, alloc: mem::Alloc) -> EventLog fails ServiceError

pub fn Services.submit_tpm(self, command: Slice[u8], alloc: mem::Alloc) -> Untrusted[mem::Bytes] fails ServiceError

pub fn Services.random(self, mut buf: SliceMut[u8]) fails ServiceError

pub fn Services.memory_map(self, alloc: mem::Alloc) -> mem::List[MemoryRange] fails ServiceError

pub fn Services.allocate(self, base: u64, byte_len: u64) -> hw::Region fails ServiceError

pub fn Services.free(self, take region: hw::Region) fails ServiceError

pub fn Services.config_table(self, table: ConfigTable, alloc: mem::Alloc) -> Untrusted[mem::Bytes] fails ServiceError

pub fn Services.acpi_table(self, signature: Array[u8, 4], alloc: mem::Alloc) -> Untrusted[mem::Bytes] fails ServiceError

pub open enum ServiceError derives Render, Send, Inert {
    NotFound
    DeviceError
    OutOfMemory
    Denied
    Unsupported
    Invalid
} ServiceError

pub closed struct Key derives Copy, Eq {
    pub text: Option[char]
    pub scan: u16
} Key

pub closed struct Guid derives Copy, Eq {
    pub data1: u32
    pub data2: u16
    pub data3: u16
    pub data4: u64
} Guid

pub layout VariableAttributes: u32 le {
    non_volatile: bit 0
    boot_service_access: bit 1
    runtime_access: bit 2
    reserved: rest
} VariableAttributes

pub closed struct Variable {
    pub attributes: VariableAttributes
    pub data: Untrusted[mem::Bytes]
} Variable

pub closed struct EventLog {
    pub bytes: Untrusted[mem::Bytes]
    pub truncated: bool
} EventLog

pub closed enum ConfigTable derives Copy, Eq {
    Acpi
    Smbios
    DeviceTree
} ConfigTable

pub closed struct DirectoryEntry {
    pub name: Untrusted[mem::Bytes]
    pub byte_len: u64
    pub directory: bool
} DirectoryEntry

pub closed struct BootDevice {
    pub file: Untrusted[mem::Bytes]
    pub partition: Option[Partition]
} BootDevice

pub closed struct Partition derives Copy, Eq {
    pub number: u32
    pub start: u64
    pub blocks: u64
    pub signature: PartitionSignature
} Partition

pub closed enum PartitionSignature derives Copy, Eq {
    Gpt(Guid)
    Mbr(u32)
    Unsigned
} PartitionSignature

pub closed struct MemoryRange derives Copy, Eq {
    pub base: u64
    pub byte_len: u64
    pub kind: u32
    pub attributes: u64
} MemoryRange
```

- `m.alloc()` is the root allocator of `boot::Machine`, whose supply is the boot heap; `exit_services` passes it on unchanged as the `boot::Kernel`'s.
- `m.ring0()` and `k.ring0()` share the machine's one `hw::Ring0`: the first call of either, before or after `exit_services`, returns `Some` of it, and every later call `None`.
- `with_services(body)` calls `body` with [`boot::Services`](#kernel-types), a view, so no capability derived from it outlives the call.
- A **path** names a file or directory from the root directory of the volume the image was loaded from, with `/` between components; the empty path names the root directory. A path or variable name holds at most 255 UTF-16 code units. A GUID's fields are the groups of its text form, `data4` the last two.
- `write_console` writes `text` to the firmware's console output, each line feed as a carriage return and a line feed. `read_key(timeout_ms)` waits at most `timeout_ms` milliseconds for a key at the firmware's console input and returns `Some` of its character, when it has one, and its scan code, or `None` when no key arrives.
- `read_file` reads a file. `write_file` makes `data` the whole contents of a file, creating it and each directory of its path that the volume lacks, and flushes it. `delete_file` deletes a file. `list_directory` returns the entries of a directory other than `.` and `..`, in the firmware's order: each one's name in UTF-8, size and whether it is a directory; it fails with `Invalid` when `path` names a file.
- `boot_device` returns the path of the image's own file, without a leading `/`, and, when the device path of its volume names a hard drive partition, that partition's number, first block, block count and signature: the unique GUID of a GPT partition or the disk signature of an MBR one.
- `get_variable` returns a firmware variable's attributes and data, and `set_variable` writes one, an empty `data` deleting it. A variable whose attributes lack `runtime_access` is reached only before boot services end.
- `measure` extends PCR `pcr` of the TPM with the digest of `data` in each of its active banks and logs an event of type `event_type` whose data is `event`, of at most 1,024 bytes, through the firmware's TCG2 protocol. `event_log` returns the firmware's crypto-agile event log, from its first entry to the end of its last, and whether the firmware truncated it; it fails with `Unsupported` when an entry's digest uses an algorithm other than SHA-1, SHA-256, SHA-384, SHA-512 and SM3-256. `submit_tpm` sends a TPM 2.0 command and returns its response, of at most the largest response the TPM states.
- `random` fills `buf` from the default algorithm of the firmware's RNG protocol.
- `memory_map` returns the firmware's current memory map, a range for each descriptor in its order, `kind` being the UEFI memory type. `allocate` allocates the pages from `base`, a multiple of 4 KiB, that hold `byte_len` bytes, as `EfiLoaderData`, and returns them as a region of whole pages, which `regions()` never gives; another `base` or an empty length fails with `Invalid`. `free` returns a region's pages to the firmware.
- `config_table` copies a table the firmware's configuration table lists: the ACPI 2.0 RSDP, the SMBIOS 3.0 entry point followed by the structure table it addresses in its stated maximum size, or the flattened device tree. `acpi_table` copies the ACPI table with a signature: the DSDT and the FACS through the FADT, any other table the XSDT lists, or the RSDT when the RSDP's revision is 0 or it has no XSDT.
- Each fails with `NotFound` when the firmware returns `EFI_NOT_FOUND` or, for `config_table` and `acpi_table`, has no such table; with `OutOfMemory` when it returns `EFI_OUT_OF_RESOURCES` or a draw through `alloc` is exhausted; with `Denied` for `EFI_ACCESS_DENIED`, `EFI_WRITE_PROTECTED` and `EFI_SECURITY_VIOLATION`; with `Unsupported` for `EFI_UNSUPPORTED` and when the firmware has no protocol the operation calls; with `Invalid` for `EFI_INVALID_PARAMETER`, `EFI_BAD_BUFFER_SIZE` and a path, name or event longer than it takes; and with `DeviceError` on any other error status.
- `take m.exit_services()` ends the firmware's boot services, installs the entry root and, on x86_64, loads the boot CPU's tables ([anchor](#anchor)), and returns the `boot::Kernel` of the machine, with maskable interrupts disabled. Its regions come from the firmware's final memory map ([anchor](#anchor)).

```nan
// file: loader/package.nan
//! A UEFI loader that announces itself.

package loader {
    language 1
    targets x86_64-uefi
    entry main
} loader

// file: loader/loader.nan
//! Entry of the loader.

fn main(take m: boot::Machine) -> Never limits stack 16_384 {
    discard attempt mut m.with_services(fn(services: boot::Services) fails boot::ServiceError {
        try services.write_console("loader started\n")
    })
    var spins: u64 = 0
    loop {
        spins = spins.wrapping_add(1)
    }
} main
```

```nan
// file: loader/package.nan
//! Kernel loading for a UEFI loader.

package loader {
    language 1
    targets x86_64-uefi
} loader

// file: loader/loader.nan
//! Reads the kernel image under limits.

pub fn kernel_image(services: boot::Services, alloc: mem::Alloc) -> Untrusted[mem::Bytes] fails boot::ServiceError limits notrap, noalloc {
    return try services.read_file("kernel.elf", alloc) // error: limit.allocates
} kernel_image
```

```nan
// file: fwwrite/package.nan
//! Firmware writes from a loader.

package fwwrite {
    language 1
    targets x86_64-uefi
} fwwrite

// file: fwwrite/fwwrite.nan
//! Records a boot attempt on the boot volume.

pub fn record_attempt(services: boot::Services, record: Slice[u8]) fails boot::ServiceError {
    try services.write_file("nanos/boot.rec", data: record)
} record_attempt
```

### Hand-off

```nan-api
// module: boot

pub fn Machine.enter(take self, take image: Image) -> Never

pub closed linear struct Image {
    pub entry: u64
    pub segments: mem::List[hw::Region]
    pub modules: mem::List[ModuleSource]
    pub command_line: mem::Bytes
} Image

pub closed struct ModuleSource {
    pub name: mem::Bytes
    pub contents: Untrusted[mem::Bytes]
} ModuleSource
```

`take m.enter(take image)` hands the machine to a loaded bare image of its architecture and never returns. It is a [trusted primitive](23-low-level.md#trusted-primitives) whose soundness condition is that `image.segments` hold such an image, placed for execution, which its target's boot protocol enters at `image.entry`: the PVH protocol's 32-bit entry on x86_64 and the image's entry on AArch64 ([descriptors](27-program-model.md#descriptors)).

1. In pages below 4 GiB that it allocates from the firmware as memory of type `0x8000_0000`, the first that UEFI leaves to OS loaders, it lays out a [start information](#start-information) of version 1 naming the RSDP the configuration table lists and the command line, address 0 for an empty one, and listing each module, its contents copied and its name as the entry's command line; on AArch64 it also copies the device tree the configuration table lists. It traps (`trap.exhausted`) when the firmware has no such pages.
2. It ends boot services as `exit_services` does and fills the start information's memory map from the firmware's final memory map: type 1 for conventional memory and the code and data of boot services and of loaders, 3 for ACPI reclaimable memory, 4 for ACPI NVS, 5 for unusable memory, 7 for persistent memory and 2 for any other, the pages of step 1 among them.
3. With maskable interrupts disabled, it enters `image.entry`: on x86_64 in 32-bit protected mode with paging off, `CR4` and `EFER` clear, flat 4 GiB code and data segments and the start information's address in `ebx`; on AArch64 at EL1 with the MMU and caches off, those pages and the segments cleaned from the data caches, the device tree's address in `x0`, zero without one, and the start information's in `x1`.

```nan
// file: chain/package.nan
//! A loader entering a bare kernel.

package chain {
    language 1
    targets x86_64-uefi
    allow trusted in chain
} chain

// file: chain/chain.nan
//! Enters a kernel its caller placed.

pub fn boot_kernel(take m: boot::Machine, take image: boot::Image) -> Never {
    trusted "the image's segments hold an x86_64-bare kernel entered at its PVH entry" { take m.enter(take image) }
} boot_kernel
```

### Start information

```nan-api
// module: boot

pub fn Kernel.modules(mut self) -> mem::List[Module]

pub fn Kernel.command_line(self, alloc: mem::Alloc) -> Untrusted[mem::Bytes]

pub fn Kernel.acpi_table(self, signature: Array[u8, 4], alloc: mem::Alloc) -> Option[Untrusted[mem::Bytes]]

pub fn Kernel.device_tree(self, alloc: mem::Alloc) -> Option[Untrusted[mem::Bytes]]

pub fn Kernel.memory_map(self, alloc: mem::Alloc) -> mem::List[MemoryRange]

pub fn Kernel.image_segments(self, alloc: mem::Alloc) -> mem::List[Segment]

pub fn Kernel.boot_area(self) -> Extent

pub fn Kernel.entry_tables(self) -> Extent

pub fn Kernel.clock_registers(self) -> Extent

pub fn Kernel.start_extents(self, alloc: mem::Alloc) -> mem::List[Extent]

pub open linear struct Module derives Send {
} Module

pub fn Module.name(self, alloc: mem::Alloc) -> Untrusted[mem::Bytes]

pub proj fn Module.contents(self) -> Untrusted[Slice[u8]]

pub fn Module.clear(mut self)

pub fn Module.into_region(take self) -> hw::Region

pub closed struct Segment derives Copy, Eq {
    pub base: u64
    pub byte_len: u64
    pub writable: bool
    pub executable: bool
} Segment

pub closed struct Extent derives Copy, Eq {
    pub base: u64
    pub byte_len: u64
} Extent
```

- A bare image's **start information** is a structure in the layout of the PVH boot protocol's naming its modules, command line, RSDP and memory map: on `x86_64-bare` the one the PVH protocol passes, and on `aarch64-bare` the one whose address `x1` holds when it is not zero ([descriptors](27-program-model.md#descriptors)). A UEFI image has none.
- The first call of `k.modules()` returns a module for each entry of the start information's module list, in its order, drawn through `k.alloc()`; later calls, and calls without a start information, return an empty list. A module owns its memory: `name` copies the NUL-terminated text its entry names, `contents` views its bytes, `clear` overwrites them with zeros, so that a secret its loader passed in it leaves memory, and `into_region` returns its memory as a region.
- `k.command_line(alloc)` copies the start information's command line, or on `aarch64-bare` without one the `bootargs` property of the device tree's `/chosen` node; it is empty when neither gives one.
- `k.acpi_table(signature, alloc)` copies the ACPI table with a signature as `Services.acpi_table` finds it, from the RSDP that the start information names, on `x86_64-bare` otherwise the one in the BIOS area, and on a UEFI target the one the configuration table lists; it is `None` when there is none. `k.device_tree(alloc)` copies the device tree the image entered with on `aarch64-bare`, and is `None` on the other targets.
- `k.memory_map(alloc)` lists the memory map of the start information, each entry's type as `kind` and `attributes` 0, on a bare target with one, and on a UEFI target the firmware's final memory map that `exit_services` read, `kind` being the UEFI memory type and `attributes` the descriptor's attributes; it is empty otherwise.
- `k.image_segments(alloc)` lists the image's loadable segments in address order, each with its extent and whether its memory is writable and executable; its code segment is first.
- `k.boot_area()` gives the extent of the [boot area](#physical-memory), and `k.entry_tables()` that of the tables the runtime added to the [entry root](#physical-memory), empty when it added none. `k.clock_registers()` gives the extent of the registers the [kernel clock](#kernel-time) reads through memory: the HPET's 1 KiB of registers where the kernel clock is the HPET, and empty otherwise.
- `k.start_extents(alloc)` lists the extents of the start information, its module list, memory map and command line with its NUL, then of each module and of its name with its NUL, in that order, followed on `aarch64-bare` by that of the device tree; it is empty without either.
- Each draw traps on exhaustion (`trap.exhausted`).

## Loading

A kernel of a bare target **exports its load ABI** when its final closure declares a [loaded registry](25-registries.md#loaded-registries) or a function of a package outside std calls `boot::Kernel.loader`. Its final build then also writes its [interface file](30-artefacts.md#interface-files), and a [bundle](30-artefacts.md#bundles) built against that file adds entries to its loaded registries, or holds the [job](14-authority.md#jobs) or the [component entries](14-authority.md#component-instances) of a nanos program, while it runs.

```nan-api
// module: boot

pub fn Kernel.loader(self) -> Option[sys::load::Loader]
```

```nan-api
// module: sys::load

pub open struct Loader {
} Loader

pub closed struct InterfaceHash derives Copy, Eq, Ord, Hash, Encode {
    pub bytes: Array[u8, 33]
} InterfaceHash

pub fn Loader.interface_hash(self) -> InterfaceHash

pub fn Loader.prepare(self, bundle: Slice[u8], keys: Slice[core::crypto::PublicKey], alloc: mem::Alloc) -> Prepared fails LoadError

pub fn Loader.prepare_unverified(self, bundle: Slice[u8], alloc: mem::Alloc) -> Prepared fails LoadError

pub fn Loader.reclaim(self) -> usize fails task::Cancelled uses wait

pub open linear struct Prepared derives Send {
} Prepared

pub fn Prepared.load(take self) -> Bundle fails LoadError

pub fn Prepared.entries[E: Any, T: Any](self, table: Table[E], body: fn(entries: Slice[E]) -> T) -> T

pub fn Prepared.retire(take self)

pub open linear struct Bundle derives Send {
} Bundle

pub fn Bundle.domain(self) -> mem::Shared[sys::Abandoner]

pub fn Bundle.replace(mut self, take next: Prepared) fails LoadError

pub fn Bundle.unload(take self)

pub fn Bundle.share(self) -> Load

pub open struct Load derives Send {
} Load

pub fn Load.share(self) -> Load

pub fn Load.job(self) -> Option[Job]

pub fn Load.component(self, name: Str) -> Option[Job]

pub fn Load.schema(self, name: Str, alloc: mem::Alloc) -> Option[sys::ProtocolSchema]

pub open struct Job derives Copy, Send {
} Job

pub fn Job.stack(self) -> usize

pub closed enum LoadError derives Copy, Eq, Render {
    Malformed
    Signature
    Interface
    DuplicateKey
    DuplicateUnique
    Unplaceable
} LoadError
```

- `k.loader()` returns `Some` of a loader when the image exports its load ABI, and `None` otherwise. `sys::load::Loader` is a primitive capability.
- A kernel exporting its load ABI has a **load window**, a range of 512 GiB of addresses outside the [entry root](#physical-memory)'s identity map, from `0xFFFF_8000_0000_0000` on x86_64, which the entry root's top-level entry 256 maps, and from `0xFFFF_0000_0000_0000` on AArch64, which `TTBR1_EL1` maps on each CPU with non-global pages.
- `loader.interface_hash()` gives the kernel's [interface hash](30-artefacts.md#interface-files), which part 1 of each bundle built against its interface file holds.
- `loader.prepare(bundle, keys, alloc)` places a bundle's image without publishing its entries. It fails with `Malformed` when `bundle` is not a bundle's encoding, with `Signature` when its sections hold no signature that one of `keys` verifies, and with `Interface` when it was built against another interface than the kernel's. It then copies the image into runtime memory, applies its relocations for the image's address in the load window, binds each import to the kernel's export, maps the image's pages into the window, its code readable and executable, its read-only data readable and its writable data readable and writable, never executable, makes the code visible to every CPU's instruction fetch and adds its line tables to those the trap routine reads; it traps (`trap.exhausted`) when runtime memory cannot hold the image. The prepared bundle's bookkeeping is drawn through `alloc`. A store through a mapped page of a bundle's code or read-only data raises a page fault ([interrupt functions](#interrupt-functions)).
- `loader.prepare_unverified(bundle, alloc)` is `prepare` without the signature check. It is a trusted primitive whose soundness condition is that `bundle` is a bundle the toolchain built against the kernel's interface file.
- `take prepared.load()` publishes the bundle's entries: for each loaded registry it contributes to, a new version holding the current version's entries and the bundle's, each of these inserted, in the bundle's order, before the first entry whose key is greater ([loaded registries](25-registries.md#loaded-registries)). It fails with `DuplicateKey` when two entries of a new version have equal keys and with `DuplicateUnique` when they have equal values of a unique field, publishing nothing and retiring the placement.
- `prepared.entries(table, body)` gives what `body` returns for copies of the entries the bundle adds to the loaded registry of `table`, in the bundle's order, none when it adds none, so that a kernel judges them, against `table.read` of the current version, before it loads the bundle or without loading it. Each function field of a copy holds a stale gate. It traps (`trap.exhausted`) when runtime memory cannot hold the copies.
- `take prepared.retire()` retires the placement without publishing anything, as a `load` that fails does.
- Each function field of an entry a bundle adds holds a **gate**: a function value of the kernel's calling the bundle's function while the gate is live and, once it is stale, trapping (`trap.stale-handle`) or, where the field's type states `notrap`, calling the field's [fallback](25-registries.md#loaded-registries). While it calls the function, the call **pins** the function's code, a pin its domain's [settlement](11-errors-domains.md#settlement) releases when the call never returns. A call through a gate whose type states `notrap` runs with maskable interrupts disabled. A call through a gate is the call of its function in every other respect; the gate itself uses at most 1 KiB, or 256 bytes where the type states `notrap`, of the stack ([stack limits](10-effects-digests.md#stack-limits)) that the `stack N` of the field's type bounds.
- `bundle.domain()` shares the bundle's **domain**, an abandoner ([domain run](11-errors-domains.md#domain-run)) that runs no domain when the bundle is loaded. A kernel contains the calls it makes into a bundle, and what they leave running or installed, by making them in a domain run of that abandoner.
- `bundle.replace(take next)` publishes in one change versions without the entries of `bundle` and with those of `next`, failing as `load` does and then changing nothing and retiring `next`'s placement. Each gate of `bundle` whose registry, key and field an entry of `next` shares then calls `next`'s function, and every other gate of `bundle` goes stale; `bundle` holds `next` from then on, with the same domain, and retires the placement it held.
- `take bundle.unload()` triggers the bundle's domain, then publishes versions without the bundle's entries; every gate of the bundle goes stale and its placement is retired.
- `bundle.share()` gives a **load**, a counted handle on the placement `bundle` holds, and `load.share()` another on the placement of `load`. A load is Send and never Copy. Each load counts on its placement until it is released or the domain owning it is settled, and a retired placement is never reclaimed while a load counts on it, so a load stays valid after its bundle is replaced or unloaded, and the jobs and instances running from it keep running the code they started with.
- `load.job()` gives the job entry of a nanos program's load, none for another, `load.component(name)` the entry of the [component entry](27-program-model.md#entry) `name` of a nanos program's load, none when it has no component entry of that name, `load.schema(name, alloc)` the `sys::ProtocolSchema` of the protocol that entry's component serves, drawn through `alloc`, as `sys::Wire[P].schema` gives it ([protocol schemas](26-components.md#protocol-schemas)), none when it has no component entry of that name, and `job.stack()` the stack the task of an entry needs: the `stack N` a job's entry function states, or, for another entry, the stack use of the entry up to its [grown calls](17-suspension-io.md#grown-stacks), at least 64 KiB; `nanos::run` runs a job ([jobs](14-authority.md#jobs)) and `nanos::hold` the instance task of a component ([component instances](14-authority.md#component-instances)), and `nanos::run_isolated` and `nanos::hold_isolated` run them in isolated spaces.
- `take prepared.load()`, `bundle.replace(take next)`, `take bundle.unload()` and `loader.reclaim()` take one lock of the kernel's, each publishing all its versions before the next starts.
- A bundle's code runs on the kernel's runtime: its tasks, cells, capabilities and domains are the kernel's.
- A bundle's code reaches the runtime it runs on only through the kernel's exports, so that an isolated space's runtime can serve it ([isolated spaces](#isolated-spaces)).
- **Retired** memory is reclaimed by `loader.reclaim()`: each version a publication replaced once no [read](25-registries.md#loaded-registries) holds it, and each retired placement once no older retired version is held, no call pins its code and no load counts on it. Reclaiming a placement unlinks its line tables, clears its window entries and the window tables they leave empty, invalidates every CPU's translations as `hw::Ring0.invalidate_everywhere(hw::TlbScope.All)` does ([cross-CPU operations](#cross-cpu-operations)), then frees its runtime memory. `reclaim` gives the number of retired placements it leaves, and fails at once, keeping what it had cleared for the next call, when cancelled as its invalidation starts. A gate's function value, the records a gate reads and the count a placement's loads keep, a few words per function field and load, are never reclaimed, so a value holding a gate stays valid after its bundle is reclaimed.
- No value returned from a gate's call refers to its bundle's memory, since the types crossing a gate are [boundary types](25-registries.md#loaded-registries); what a bundle's code leaves running or installed beyond a call belongs to the domain the call runs in.

### Isolated spaces

A kernel runs the jobs and component instances of nanos bundles in an **isolated space** when it runs them in user mode, under a root of its own, on the kernel's **user-mode runtime**: the support routines and runtime data a bundle imports, lowered for user mode, which the kernel's final build holds when a function of a package outside std calls `sys::load::Loader.isolate` or `sys::load::Loader.isolate_unverified` ([bundles](30-artefacts.md#bundles)).

```nan-api
// module: sys::load

pub fn Loader.isolate(self, bundle: Slice[u8], keys: Slice[core::crypto::PublicKey], alloc: mem::Alloc) -> Isolated fails LoadError

pub fn Loader.isolate_unverified(self, bundle: Slice[u8], alloc: mem::Alloc) -> Isolated fails LoadError

pub open struct Isolated derives Send {
} Isolated

pub fn Isolated.of_test(image: Slice[u8], alloc: mem::Alloc) -> Isolated fails LoadError

pub fn Isolated.share(self) -> Isolated

pub fn Isolated.job(self) -> Option[Job]

pub fn Isolated.component(self, name: Str) -> Option[Job]

pub fn Isolated.schema(self, name: Str, alloc: mem::Alloc) -> Option[sys::ProtocolSchema]

pub fn Isolated.space(self, cpu: hw::Ring0, data: u64, tenant: u64, mut frames: mem::List[hw::PhysFrame[4_096]], alloc: mem::Alloc) -> Space fails LoadError

pub fn Isolated.join(self, mut space: Space, mut frames: mem::List[hw::PhysFrame[4_096]], alloc: mem::Alloc) -> Isolated fails LoadError

pub fn Isolated.leave(self, mut space: Space, mut frames: mem::List[hw::PhysFrame[4_096]])

pub open linear struct Space derives Send {
} Space

pub fn Space.start(self) -> u64

pub fn Space.stack(self) -> u64

pub fn Space.data(self) -> u64

pub fn Space.boot_area(self) -> u64

pub fn Space.share(mut self, frame: hw::UserFrame) -> u64 fails LoadError

pub fn Space.unshare(mut self, address: u64)

pub fn Space.run(self, cpu: hw::Ring0, mut state: hw::UserState, mut extended: Option[hw::ExtendedState]) -> hw::UserExit

pub fn Space.read(self, address: u64, len: u64, alloc: mem::Alloc) -> Untrusted[mem::Bytes] fails hw::UserAddrError

pub fn Space.write(mut self, address: u64, bytes: Slice[u8]) fails hw::UserAddrError

pub fn Space.draw(mut self, address: u64, len: u64, mut frames: mem::List[hw::PhysFrame[4_096]]) -> u64 fails DrawError

pub fn Space.give_back(mut self, address: u64, len: u64, mut frames: mem::List[hw::PhysFrame[4_096]]) fails DrawError

pub fn Space.adopt(mut self, address: u64, take moved: mem::List[hw::PhysFrame[4_096]], mut frames: mem::List[hw::PhysFrame[4_096]]) fails DrawError

pub fn Space.hold(mut self, take function: hw::PciFunction, alloc: mem::Alloc) -> Option[u64]

pub fn Space.with_function[T: Any](mut self, device: u64, body: fn(mut function: hw::PciFunction) -> T) -> Option[T]

pub fn Space.map_window(mut self, device: u64, index: u8, offset: u64, bytes: u64, mut frames: mem::List[hw::PhysFrame[4_096]]) -> u64 fails hw::PciError

pub fn Space.unmap_window(mut self, device: u64, address: u64)

pub fn Space.expose(mut self, device: u64, address: u64, bytes: u64, alloc: mem::Alloc) -> Option[hw::BusAddr]

pub fn Space.conceal(mut self, device: u64, address: u64)

pub fn Space.add_doorbell(mut self, device: u64, name: u64, entry: u16, cpu: u32, take signal: mem::Shared[hw::Signal[u64]], value: u64) fails hw::MsiError

pub fn Space.remove_doorbell(mut self, device: u64, name: u64)

pub fn Space.take_ring(mut self) -> Option[u64]

pub fn Space.ringing(self) -> bool

pub fn Space.has_doorbells(self) -> bool

pub fn Space.let_go(mut self, device: u64)

pub fn Space.lend(mut self, take bytes: mem::Shared[Untrusted[mem::Bytes]], mut frames: mem::List[hw::PhysFrame[4_096]], alloc: mem::Alloc) -> Option[u64]

pub fn Space.take_back(mut self, address: u64, mut frames: mem::List[hw::PhysFrame[4_096]])

pub closed enum DrawError derives Copy, Eq, Render {
    Outside
    Exhausted
} DrawError

pub fn Space.release(take self, mut frames: mem::List[hw::PhysFrame[4_096]])
```

- `loader.isolate(bundle, keys, alloc)` verifies a bundle as `prepare` does, and fails with `Interface` too when the kernel holds no user-mode runtime. The isolated bundle keeps copies of the bundle and of the runtime, and its component entries, drawn through `alloc`, and `isolated.share()` gives another isolated bundle sharing those copies; `isolated.job()` gives its job, `isolated.component(name)` the entry of its component entry `name`, as they run where `join` places the first image of a space `isolated.space` makes with no data, and `isolated.schema(name, alloc)` its protocol schema as `load.schema` does, none when it has none of that name.
- `loader.isolate_unverified(bundle, alloc)` is `isolate` without the signature check. It is a trusted primitive whose soundness condition is that `bundle` is a bundle the toolchain built against the kernel's interface file.
- `sys::load::Isolated.of_test(image, alloc)` makes, from a copy of `image` drawn through `alloc`, the isolated bundle of a [test image](22-testing.md#emulator-runs) of a nanos target, which runs alone in its spaces in place of the user-mode runtime: a bundle whose part 1 is empty, which imports nothing, whose job entry is the start of its runtime and which states the bytes of its boot area. It fails with `Malformed` for any other bytes, and its spaces map no bundle after it; `isolated.job()` gives none.
- `isolated.space(cpu, data, tenant, mut frames, alloc)` makes a space whose threads run for `tenant` ([user mode](#user-mode)) of frames taken from the end of `frames`, each cleared: from `0x80_0000_0000`, the **user window**, it maps the runtime's image, relocated for its address there, its pages mapped as `prepare` maps them but for user mode; then the runtime's stack and `data` bytes the caller lays out, readable and writable, never executable; then 32 pages for the user frames it shares; then the boot area the runtime runs over, whose boot heap holds 768 MiB, of which it maps only the pages drawn; then the images of the bundles it joins. The window spans at most 1 GiB. Its root maps the window and the entry area `cpu.entry_area()` gives ([split tables](#split-tables)), each page of the entry area with the attributes the running root maps it with then, and nothing else. It fails with `Unplaceable` when `frames` holds too few frames or the entry area reaches the window.
- `isolated.join(mut space, mut frames, alloc)` maps the bundle's image into `space` at the first pages after its boot area that no image maps and that hold it, relocated for its address there, its imports bound to the runtime's exports and its pages mapped as `prepare` maps them but for user mode, each from a frame taken from the end of `frames` and cleared, as is each table of pages it needs, and links its line tables with theirs; it maps nothing when `space` maps the image of `isolated` or of a share of it already, and counts each join of the image. It gives the bundle as `space` places it, sharing its copies, whose `job()` and `component(name)` give its entries there. It fails, mapping nothing, with `Unplaceable` when `frames` holds too few frames or the window has no room left for the image, and with `Interface` when `space` runs another runtime than the bundle's, as a test image's spaces do, or the bundle imports what the runtime does not export. An import of the data of a kernel's interrupts and CPUs is bound to the address zero, which no space maps, as only the kernel's side of an operation reaches them.
- `isolated.leave(mut space, mut frames)` undoes a join of the image of `isolated`, or of a share of it, in `space`, and does nothing when `space` maps none: once every join of the image is undone, it unlinks the image's line tables and unmaps its pages, giving the frame of each back to `frames`, as it does each table of those pages that then maps none. A thread of the space translates none of those pages from its next run on.
- `space.start()` is the address at which a thread runs the runtime, with the address of a start record the caller lays out in its first argument register, which a test image reads and the user-mode runtime does not, and that of the boot area, `space.boot_area()`, in its second; its stack pointer starts at `space.stack()`, and the caller's data starts at `space.data()`.
- `space.share(frame)` maps `frame`, readable and writable, never executable, at the first of the pages for user frames that maps none, and gives its address there; it fails with `Unplaceable` once those pages all map one. The space does not own the frame, `read` and `write` do not reach it, and its mapping ends with `space.unshare(address)`, which unmaps the user frame the space shares at `address`, if any, or with the space.
- `space.run(cpu, mut state, mut extended)` runs a thread of the space through `run_user_split` under its root, for its tenant. Once `give_back`, `unshare`, `unmap_window` or `take_back` unmaps a page, and as `release` ends the space, every CPU stops holding a tag for its root, so no thread translates a page the space no longer maps.
- `space.read(address, len, alloc)` copies `len` bytes of the space from `address`, and `space.write(address, bytes)` copies `bytes` into pages of the space mapped writable, each failing with `hw::UserAddrError.Unmapped` for a range the space does not map so.
- `space.draw(address, len, mut frames)` maps, readable and writable and never executable, each page of the boot area that `len` bytes from `address` touch and the space does not map, each from a frame taken from the end of `frames` and cleared, as is each table of pages it needs for them that the space does not hold, and gives how many pages it mapped. It fails, mapping nothing, with `DrawError.Outside` when the range reaches outside the boot area and with `Exhausted` when `frames` holds fewer frames than it would take. `space.give_back(address, len, mut frames)` unmaps each page of the boot area those bytes touch that the space maps, giving its frame back to `frames`, and fails with `Outside` as `draw` does. A thread of the space translates none of those pages from its next run on.
- `space.adopt(address, take moved, mut frames)` maps the frames of `moved`, in order and as they are, at the pages of the boot area from `address`, readable and writable and never executable, giving back to `frames` the frame of each of those pages the space maps already and taking from the end of `frames`, cleared, each table of pages it needs. It fails, mapping nothing and giving `moved` to `frames`, with `DrawError.Outside` when `address` is not a page's or the pages reach outside the boot area, and with `Exhausted` when `frames` holds fewer frames than the tables it would take.
- `mut space.hold(take function, alloc)` holds a function attached to an I/O domain for the space and gives its number there, or `None`, releasing it, for one attached to none; `mut space.let_go(device)` cuts the function of that number off and releases it, ending its windows, doorbells and exposed pages, and `with_function` calls `body` with it. `map_window` maps the registers that a [window](#lent-functions) over `bytes` bytes from `offset` of BAR `index` reserves into the space's threads, readable, writable and uncached, in the 1 GiB past the user window, taking the tables of pages it needs from the end of `frames`, and gives the address of the first byte; `unmap_window` ends the window at `address`. `expose` maps the pages holding `bytes` bytes of the boot area from `address`, a page's, in the function's I/O domain and gives their bus address, `None` when the space does not map them all or `hw::IoSpace.expose` maps them not; `conceal` unmaps those exposed from `address`, as `give_back` and `adopt` do before a page exposed leaves the space.
- `mut space.add_doorbell(device, name, entry, cpu, take signal, value)` makes an interrupt of the function a doorbell of the number `name` posting `value` to `signal`, as `hw::PciFunction.doorbell` does, at most one per entry and name, and `remove_doorbell` ends it. `take_ring()` gives the name of a doorbell that rang since it last gave it, unmasking an interrupt masked for its rate, `ringing()` whether there is one, and `has_doorbells()` whether the space holds any.
- `mut space.lend(take bytes, mut frames, alloc)` maps the pages holding `bytes` into the space's threads, readable and never writable or executable, in the second 1 GiB past the user window, and gives the address of the first byte; for a first or last page the bytes do not fill, it maps a frame holding them and zeros instead. It takes that frame and the tables of pages it needs from the end of `frames`, and gives `None`, mapping nothing, when `frames` holds too few or that 1 GiB has no room left. The space shares `bytes` until `take_back(address, mut frames)` unmaps what it lent at `address`, giving those frames back to `frames`, or the space ends. `space.read` reaches what is lent.
- `take space.release(mut frames)` lets go of the functions and the memory lent to the space, then gives back to `frames` every frame the space took, those of the pages drawn and of the tables mapping registers and lent memory among them.
- The runtime runs the space's tasks on one executor thread over the boot area, switching between them in user mode; its tasks share the extended state the thread runs with, and their stacks, drawn from the boot area, [grow](17-suspension-io.md#grown-stacks) there as a kernel's tasks' do. Through system calls, made by `syscall` on x86_64 and `svc` on AArch64, the number in `rax` or `x8` and the arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8` and `r9` or `x0` to `x5`, the result in `rax` or `x0`, it draws each run of chunks of the boot area its heap hands out, those of cells and of stacks among them, releases each run returning to its heap, reads the kernel clock, naming as it switches to a task the executor deriving directly from its root executor that the task's executor is or derives from, none for a task of the root executor or of a stale one, waits for its first timer or until its kernel rings a doorbell or has orders for it, a wait giving the sum of 1 when a doorbell rang and 2 when its kernel has orders, names the routine in which its kernel resumes its thread at an exception, and tells how a job or instance it runs ended. The pages of the boot area's tables are drawn as the thread first touches them. When a doorbell rang, the runtime wakes the task waiting on it, one at a time, a later wait taking the doorbell from an earlier one, which wakes at its own deadline; when its kernel has orders, it wakes its first task, which takes them ([jobs](14-authority.md#jobs)).

## Floating point

A function, closure or const whose own operations or calls of std functions have the float use [digest fact](10-effects-digests.md#digests) is an error (`kernel.float-use`) wherever the environments of the machine targets judge reachable code ([environments](27-program-model.md#environments)), reported at each such operation or call. In code checked for a nanos target, an interrupt fn whose digest has the float use fact is that error, reported on its head.

Code lowered for a machine target uses none of the **extended state**: on x86_64 the x87 and SSE registers and the other state components `XCR0` enables, and on AArch64 the floating-point and Advanced SIMD registers with FPCR and FPSR. A thread **owns** extended state while it runs the body of `hw::ExtendedState.with` or a user thread through `hw::Ring0.run_user` given one ([user mode](#user-mode)), and owns none otherwise.

```nan-api
// module: hw

pub open linear struct ExtendedState {
} ExtendedState

pub fn ExtendedState.of(take frame: PhysFrame[4_096]) -> ExtendedState

pub fn ExtendedState.vector(self, index: u8) -> core::simd::U64x2
    requires index < 16

pub fn ExtendedState.set_vector(mut self, index: u8, value: core::simd::U64x2)
    requires index < 16

pub fn ExtendedState.with[T: Any, E](mut self, body: fn() -> T fails E uses wait) -> T fails E uses wait

pub fn ExtendedState.into_frame(take self) -> PhysFrame[4_096]
```

- `hw::ExtendedState.of(take frame)` makes the frame the save area of extended state in its initial state, every vector register zero, and returns it; `take state.into_frame()` returns the frame. On x86_64 the area holds the state in the form that the first of `xsaves`, `xsavec`, `xsaveopt` and `xsave` the CPU has writes where the anchor enabled XSAVE, and in that of `fxsave` otherwise.
- `state.vector(index)` gives the 128 bits of vector register `index` that `state` holds, `xmm` on x86_64 and `v` on AArch64, and `set_vector(index, value)` sets them, leaving the rest of the state unchanged.
- `state.with(body)` runs `body` with the running thread owning `state`, then returns what `body` returns or fails as it fails. The thread's registers start as `state` holds them, `state` holds them as `body` leaves them, and the thread owns again the extended state it owned before the call, as it held it then.
- Each CPU runs its kernel executor with the extended state disabled, `CR0.TS` set on x86_64 and `CPACR_EL1.FPEN` clear on AArch64, while it runs a thread owning none, so that an instruction using it raises an exception ([interrupt functions](#interrupt-functions)). The executor restores a thread's extended state into the CPU, enabling it, before the thread runs, and saves it once the thread switches away. Before a thread owning none runs on a CPU holding another thread's extended state, it puts that state in its initial state, then disables it. A thread owning none pays no save or restore, and no thread runs while its CPU holds another thread's extended state.
- No seam saves extended state: interrupt fns use none, and a preempted thread switches away as any other. The entry function starts with the extended state enabled ([anchor](#anchor)).
- Code of a nanos bundle owns extended state of its own wherever code of another target enters it, at its job entry, at its component entries, at the entry of each task it starts and at the code each function field of an entry it adds to a loaded registry calls, but for a field whose type states `notrap`, whose code uses no float or lanes ([bundles](30-artefacts.md#bundles)): the entry makes the thread own a save area in its own frame, in its initial state, for as long as it runs, so that its floats and lanes survive preemption and no other thread sees them. That area, 4,160 bytes, is part of the entry's stack use.
- A thread's saved state holds the state components the `XCR0` of the CPU that saved it enables, and `write_xcr0` disables none ([privileged intrinsics](23-low-level.md#privileged-intrinsics)). Restoring it on a CPU whose `XCR0` lacks one of them raises a general-protection exception in the executor ([interrupt functions](#interrupt-functions)).

```nan
// file: kernel/package.nan
//! Load scaling for a bare kernel.

package kernel {
    language 1
    targets x86_64-bare
} kernel

// file: kernel/kernel.nan
//! Scales a load figure.

pub fn doubled(level: f64) -> f64 {
    return level * 2.0 // error: kernel.float-use
} doubled
```

```nan
// file: kernel/package.nan
//! Load totals for a bare kernel.

package kernel {
    language 1
    targets x86_64-bare
} kernel

// file: kernel/kernel.nan
//! Totals load figures.

pub fn total(levels: core::simd::F32x4) -> f32 {
    return levels.sum() // error: kernel.float-use
} total
```

```nan
// file: link/package.nan
//! Call arguments a bare kernel encodes from construction text.

package link {
    language 1
    targets x86_64-bare
    allow validate in link
} link

// file: link/link.nan
//! Encodes the construction text of a pair through its schema.

pub closed struct Pair derives Encode {
    pub left: u32
    pub right: u32
} Pair

pub validator fn encoded(raw: Untrusted[Slice[u8]], alloc: mem::Alloc) -> mem::Bytes fails core::DecodeError {
    let schema = mem::wire::NamedSchema(tree: mem::wire::Codec[Pair].schema(alloc), names: mem::List.empty(alloc))
    return try text::construction::encode_as(schema, raw, alloc)
} encoded
```

```nan
// file: vectors/package.nan
//! Vector registers a bare kernel's task keeps across switches.

package vectors {
    language 1
    targets x86_64-bare
} vectors

// file: vectors/vectors.nan
//! Pauses while owning extended state whose first vector register holds a mark.

pub fn pause_owning(take frame: hw::PhysFrame[4_096], clock: sys::Clock) -> hw::PhysFrame[4_096] fails task::Cancelled uses wait {
    var state = hw::ExtendedState.of(take frame)
    mut state.set_vector(0, value: core::simd::U64x2.splat(7))
    discard attempt await mut state.with(fn() fails task::Cancelled uses wait {
        try await clock.sleep_ns(1_000)
    })
    return take state.into_frame()
} pause_owning
```

```nan
// file: sensor/package.nan
//! A sensor driver for NaN OS.

package sensor {
    language 1
    targets x86_64-nanos
} sensor

// file: sensor/sensor.nan
//! Scales a reading as its interrupt arrives.

pub interrupt fn on_reading(take irq: hw::IrqContext) -> hw::IrqExit limits stack 1_024 { // error: kernel.float-use
    discard scaled(3.0)
    take irq.complete()
    return hw::IrqExit.Resume
} on_reading

pub fn scaled(level: f64) -> f64 {
    return level * 2.0
} scaled
```

## Kernel halts

A **kernel halt** ends a kernel domain ([domains](11-errors-domains.md#domains)). The kernel halts on a trap in the kernel domain, and in these other cases, each named by its cause:

| Cause | Event | Located at |
| --- | --- | --- |
| `first-task-ended` | the first kernel task returns or fails | the `anchor` call |
| `lock-reacquired` | a CPU calls `with` on a spin lock or per-CPU value it is already inside, or reaches its run-queue lock or the cell state of a draw or return while it already holds it | that call, or the interrupted instruction |
| `unbound-vector` | a vector fires with no binding for its origin | the interrupted instruction |
| `abort-exception` | an interrupt fn for an abort vector returns | the interrupted instruction |
| `unabandonable` | an interrupt fn of an exception vector gives `hw::IrqExit.Abandon` for code that may not trap ([interrupt functions](#interrupt-functions)) | the interrupted instruction |

The first CPU to begin a halt performs these steps; a CPU beginning a halt after it stops as step 1 stops the others.

1. It sends every other running CPU an interrupt that disabled maskable interrupts do not hold back, a non-maskable interrupt on x86_64 and a fast interrupt request on AArch64, whose seam then stops that CPU with maskable interrupts disabled instead of calling an interrupt fn, and waits until each has stopped.
2. It programs the UART at the serial port the descriptor names to 8 data bits, no parity and 1 stop bit, at 115200 baud on x86_64 and keeping its baud rate on AArch64, where a PL011 without a divisor gets 115200 baud from a 24 MHz clock, then writes the report there, by polling and without allocating; an AArch64 machine without a UART gets no report. For a trap this is the [trap report](11-errors-domains.md#trap-reports) without a replay line. For another cause it has the same form, with `halt` and the cause in place of the trap kind, the location the table gives, and, for `unbound-vector`, the operand line `vector = ` and the vector number.
3. It writes the byte 70 to the [exit port](27-program-model.md#descriptors), then stops with maskable interrupts disabled. No deferred call or other user code runs.

When the first task started by the `anchor` call on line 24 of `kernel/kernel.nan` in [Anchor](#anchor) ends, the kernel halts with this report:

```text
halt first-task-ended at kernel/kernel.nan:24 in kernel::main
    take k.anchor(take state, run: fn[take wake](exec: task::Executor) fails task::Cancelled uses wait limits stack 16_384 {
```

## Kernel types

The types of this table are [base types](05-properties.md#structural-properties) with these properties. The primitive capabilities among them are `hw::Region`, `hw::PhysFrame[S]`, `hw::UserFrame`, `hw::IrqShared[T]`, `boot::Services` and `sys::load::Loader`.

| Type | linear | view | Copy | Send | Inert | AnyBits |
| --- | --- | --- | --- | --- | --- | --- |
| `hw::IrqContext` | yes | no | no | no | no | no |
| `hw::TrapFrame[V]` | no | no | no | no | no | no |
| `hw::Region`, `hw::PhysFrame[S]`, `hw::UserFrame`, `hw::IrqShared[T]`, `hw::ExtendedState` | yes | no | no | yes | no | no |
| `hw::Signal[T]`, `hw::SpinLock[T]`, `hw::PerCpu[T]`, `sys::load::Loader` | no | no | no | yes | no | no |
| `boot::Services` | no | yes | no | no | no | no |
| `hw::Anchor[S]` | no | no | no | no | no | no |

`hw::Anchor[S]` has no values. `hw::IrqsDisabled` is a [state token](05-properties.md#state-tokens), and the other types this chapter declares are structs and enums whose properties are computed.

## Diagnostics

| Code | Class | Rule |
| --- | --- | --- |
| `kernel.anchor-outside-entry` | error | [Anchor](#anchor) |
| `kernel.anchor-type` | error | [Anchor](#anchor) |
| `kernel.float-use` | error | [Floating point](#floating-point) |
| `kernel.irq-call` | error | [Interrupt functions](#interrupt-functions) |
| `kernel.irq-head` | error | [Interrupt functions](#interrupt-functions) |
| `kernel.irq-limit` | error | [Interrupt functions](#interrupt-functions) |
| `kernel.irq-wait` | error | [Interrupt functions](#interrupt-functions) |
