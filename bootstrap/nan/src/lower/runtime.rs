//! The support routines: the fixed routines of the implementation that lowered code, compiler
//! stubs and seams call, each named `_NS`, its routine's name, `_` and a suffix. Their state is
//! the writable data object `_NSstate` and the thread-local `_NSthread`, which addresses the
//! record of the executor thread running.
//!
//! `mem_op` copies, fills and compares; `cap_table` keeps the cells, chunks and capability
//! tables; `stack_switch` keeps tasks, their stacks and the segments grown calls run on, the
//! executors' run queues and the turns of serial executors; `trap` writes trap reports and abandons domains; `settle` settles abandoned
//! domains; `replay` runs the seeded scheduler of test images.

pub mod holdings;
pub mod locks;
pub mod memory;
pub mod regions;
pub mod report;
pub mod seeded;
pub mod segments;
pub mod serial;
pub mod settle;
pub mod space;
pub mod stops;
pub mod system;
pub mod tables;
pub mod tasks;
pub mod timers;

use cranelift_codegen::ir::{
    AbiParam, AtomicRmwOp, InstBuilder, MemFlagsData, Signature, Value, condcodes::IntCC, types,
};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};

use super::fx::{Fx, PTR};
use super::machine::Stub;
use super::{CALL_CONV, Lowering};

/// The symbol of the runtime state.
pub const STATE: &str = "_NSstate";

/// A support routine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Routine {
    /// `(dst, src, len)`: copies bytes between ranges that may overlap.
    Copy,
    /// `(dst, byte, len)`: writes one byte value over a range.
    Fill,
    /// `(left, right, len) -> i32`: compares two ranges as unsigned bytes.
    Compare,
    /// `(cell, size, align) -> address`: an allocation through an allocator in the running
    /// task's domain, zero on exhaustion.
    Alloc,
    /// `(cell, size, align, domain) -> address`: an allocation in a domain's chunks.
    AllocIn,
    /// `(address)`: frees an allocation.
    Free,
    /// `(size) -> address`: a zeroed runtime record of `size` bytes, zero on exhaustion.
    RecordAlloc,
    /// `(address)`: frees a runtime record.
    RecordFree,
    /// `(address, size) -> address`: a runtime record moved to `size` bytes, keeping its
    /// leading bytes; zero on exhaustion, the record then unchanged.
    RecordResize,
    /// `(cell, limit) -> cell`: a budget's new cell under an allocator's.
    Split,
    /// `(cell)`: closes a cell.
    Close,
    /// `(cell) -> bytes`: a cell's charge.
    Charged,
    /// `(cell) -> bytes`: the highest charge a cell has held.
    Peak,
    /// `(cell) -> bytes`: a cell's limit.
    Limit,
    /// `(size) -> address`: a zeroed runtime record of `size` bytes that the running task's
    /// domain holds, freed when that domain is settled.
    HeldAlloc,
    /// `(address)`: frees a runtime record a domain holds.
    HeldFree,
    /// `(thunk, record, need)`: calls a grown call's thunk with its record, on a new segment of
    /// the running task's stack when the running one lacks `need` bytes above its limit.
    Grow,
    /// `(thunk, record, need)`: calls a grown call's thunk with its record on a new segment of
    /// the running task's stack, returned once the thunk returns.
    GrowSegment,
    /// `(record)`: the first code a segment runs: the thunk and record of the grown call that
    /// `Grow` keeps in its frame, then back to `Grow`.
    GrownStart,
    /// `(function, first, alloc, third, need) -> code`: calls a function of three arguments
    /// giving a code, on a new segment drawn through `alloc` when the running stack lacks `need`
    /// bytes above its limit; `OutOfMemory`'s code when the segment cannot be drawn.
    Nested,
    /// `(address, target) -> address`: moves an allocation to the domain a target names when a
    /// domain nested in it owns the chunks it lies in, or one it is nested in when the moving
    /// value alone points to it, giving its address once moved.
    Lift,
    /// `(domain)`: takes every run of chunks out of a domain that ends, which returns those that
    /// no allocation passed alone in and passes the others to their heirs; its pools end with
    /// them.
    FreeChunks,
    /// `(kind, payload) -> holding`: a new holding the running task's domain owns.
    Hold,
    /// `(holding)`: ends a holding released.
    Unhold,
    /// `(holding, domain)`: passes a holding to a domain, or to none for zero.
    Rehome,
    /// `(group) -> record`: ends a group without handles, giving its record when it was the last
    /// group having some, zero otherwise.
    ShareEnd,
    /// `(handle, owner, settling) -> handle`: moves a handle of a shared record to an owner of
    /// holdings, giving the handle once moved.
    ShareOwn,
    /// `(record, settling)`: gives the handles of a record's own group a holding of the domain
    /// the record's reach is, before the reach widens.
    ShareKeep,
    /// `(world)`: fills a root grant's capabilities and allocator.
    MintRoot,
    /// `(handle, word, floor, text, len) -> handle`: a new entry deriving from a capability's
    /// live entry, its state word at offset `word` raised to at least `floor` and its text
    /// extended or replaced by `text` when that is not zero; all ones for a stale handle.
    Derive,
    /// `(handle)`: revokes an entry and every entry deriving from it.
    Revoke,
    /// `(runner, key, keyed) -> handle`: a new outbox of a runner.
    OutboxMint,
    /// `(handle)`: makes an outbox stale.
    OutboxRetire,
    /// `(handle) -> runner`: the runner of a live outbox, taking a reference to its record;
    /// zero for a stale outbox.
    OutboxClaim,
    /// `(minter, low, high) -> handle`: a new entry of a capability kind belonging to a minter,
    /// recording the two words of a record.
    KindMint,
    /// `(handle, record) -> minter`: for a live entry of a capability kind, its minter, on whose
    /// state the call counts one holder more, its record's two words written at `record`; zero
    /// for a stale handle.
    KindPin,
    /// `(handle, low, high) -> handle`: a new entry deriving from a live entry of a capability
    /// kind and recording the two words of a record; all ones for a stale handle.
    KindDerive,
    /// `(handle, minter)`: revokes an entry belonging to a minter and every entry deriving from
    /// it.
    KindRevoke,
    /// `(minter)`: revokes every entry belonging to a minter.
    KindClose,
    /// `(kind, operands, count, caller) -> Never`: traps the running task.
    TrapRaise,
    /// `(kind, record)`: writes into a trap record the report of a kind, without operands,
    /// located at the call of the caller.
    TrapReport,
    /// `(location) -> Never`: halts the kernel for a lock its CPU acquires again.
    Reacquired,
    /// `(domain)`: settles an abandoned `sys::Domain` body.
    Settle,
    /// `(signal, info, context)`: the handler of the stop signal.
    Preempt,
    /// `(signal, info, context)`: the handler of a fault, which reports a stack overflow.
    Overflow,
    /// `(signal, info, context)`: the handler of an exceeded processor time limit, which ends a
    /// test run.
    CpuLimit,
    /// `() -> Never`: traps with `trap.stack-overflow`, run on a thread's trap stack.
    OverflowRaise,
    /// `(task) -> Never`: stops the running task, which a stop signal interrupted.
    Stop,
    /// `(report, bits, how)`: writes a scalar in a trap report as its writing says.
    ReportScalar,
    /// `(report, start, len, bytes)`: writes the bytes of a range in a trap report as a text
    /// literal, or as a byte-string literal when `bytes` is not 0.
    ReportText,
    /// `(text, len)`: writes bytes to standard error.
    WriteErr,
    /// `(glue, code, env, extra, stack, cell, domain, region) -> task`: a new task, not yet
    /// ready, its stack drawn through a cell; zero on exhaustion.
    Spawn,
    /// `(task)`: makes a task ready.
    Wake,
    /// `(task)`: makes a ready task run once its serial executor's turn admits it.
    Ready,
    /// `(task)`: puts a ready task in a run queue.
    Enqueue,
    /// `(task)`: passes on the turn of a task's serial executor when the task holds it.
    Turn,
    /// `()`: suspends the running task until a wake.
    Park,
    /// `(task)`: the first code a task runs on its own stack.
    TaskStart,
    /// `(entry) -> (cancelled, result)`: submits an io_uring entry and waits for its
    /// completion or its acknowledged cancellation.
    IoSubmit,
    /// `(kind, handle, a, b, c) -> (cancelled, result)`: runs a Windows request on a handle and
    /// waits for its completion or its acknowledged cancellation.
    Request,
    /// `(fd, filter) -> (cancelled, result)`: waits on a macOS target's kqueue until a
    /// descriptor is ready for a filter, or for its acknowledged cancellation.
    Watch,
    /// `() -> Never`: runs the executor's scheduler on the calling thread.
    Schedule,
    /// `(thread) -> Never`: the start routine of an executor thread.
    ThreadMain,
    /// `(operation) -> Never`: the start routine of the thread reading termination requests, given
    /// on a macOS target its kqueue.
    Terminations,
    /// `(size) -> region`: a cancelling construct's new record of `size` bytes, enclosed by
    /// the running task's region.
    RegionOpen,
    /// `(region)`: cancels a construct.
    Cancel,
    /// `() -> origin`: the origin a cancellation of the running call holds, zero when no
    /// construct holding it has cancelled.
    Origin,
    /// `(held)`: releases the cowns an `await when` holds.
    CownRelease,
    /// `(status) -> Never`: ends the process.
    Exit,
    /// `()`: sets up the runtime, nonzero when it cannot.
    Init,
    /// `(lock)`: takes a lock word.
    Lock,
    /// `(lock)`: releases a lock word.
    Unlock,
    /// `() -> thread`: the record of the executor thread running the caller, which a call
    /// reads anew after each suspension as a task may resume on another thread.
    Thread,
    /// `() -> task`: the record of the task running the caller, zero outside one.
    Current,
    /// `()`: a scheduling point of the running task on the seeded scheduler.
    Yield,
    /// `(seed, stream, index) -> value`: value `index` of a stream of a seed.
    Stream,
    /// `() -> nanoseconds`: a kernel's clock, or a Windows or macOS target's monotonic clock.
    ClockNow,
    /// `(op, ns)`: arms a timer of a kernel's clock, or of a Windows or macOS target's monotonic
    /// clock, expiring `ns` nanoseconds from now.
    TimerArm,
    /// `(choices, low, high, signed) -> value`: a draw of a property test's case.
    Draw,
    /// `()`: under the IOMMU's lock, invalidates everything it caches and waits until it has.
    IommuFlush,
    /// `(area) -> previous`: makes the running task own the extended state saved at an area,
    /// none for zero, saving the one it owned, and gives the area it owned.
    Extended,
    /// `(area) -> previous`: makes the running task own extended state in its initial state,
    /// saved at an area, and gives the area it owned.
    ExtendedOwn,
    /// `() -> flags`: disables maskable interrupts, giving the state to restore, and does nothing
    /// in an isolated space, whose tasks no interrupt fn shares.
    IrqSave,
    /// `(flags)`: restores what `IrqSave` gave.
    IrqRestore,
    /// `() -> frame`: the frame of the interrupt the running CPU serves, zero outside one.
    Serving,
    /// `() -> root`: the address of the entry root's top-level table, zero in an isolated space.
    EntryRoot,
}

impl Routine {
    pub fn name(self) -> &'static str {
        match self {
            Routine::Copy => "_NSmem_op_copy",
            Routine::Fill => "_NSmem_op_fill",
            Routine::Compare => "_NSmem_op_compare",
            Routine::Alloc => "_NScap_table_alloc",
            Routine::AllocIn => "_NScap_table_alloc_in",
            Routine::Free => "_NScap_table_free",
            Routine::RecordAlloc => "_NScap_table_record_alloc",
            Routine::RecordFree => "_NScap_table_record_free",
            Routine::RecordResize => "_NScap_table_record_resize",
            Routine::Split => "_NScap_table_split",
            Routine::Close => "_NScap_table_close",
            Routine::Charged => "_NScap_table_charged",
            Routine::Peak => "_NScap_table_peak",
            Routine::Limit => "_NScap_table_limit",
            Routine::HeldAlloc => "_NScap_table_held_alloc",
            Routine::HeldFree => "_NScap_table_held_free",
            Routine::Lift => "_NScap_table_lift",
            Routine::FreeChunks => "_NScap_table_free_chunks",
            Routine::Hold => "_NScap_table_hold",
            Routine::Unhold => "_NScap_table_unhold",
            Routine::Rehome => "_NScap_table_rehome",
            Routine::ShareEnd => "_NScap_table_share_end",
            Routine::ShareOwn => "_NScap_table_share_own",
            Routine::ShareKeep => "_NScap_table_share_keep",
            Routine::MintRoot => "_NScap_table_mint_root",
            Routine::Derive => "_NScap_table_derive",
            Routine::Revoke => "_NScap_table_revoke",
            Routine::OutboxMint => "_NScap_table_outbox_mint",
            Routine::OutboxRetire => "_NScap_table_outbox_retire",
            Routine::OutboxClaim => "_NScap_table_outbox_claim",
            Routine::KindMint => "_NScap_table_kind_mint",
            Routine::KindPin => "_NScap_table_kind_pin",
            Routine::KindDerive => "_NScap_table_kind_derive",
            Routine::KindRevoke => "_NScap_table_kind_revoke",
            Routine::KindClose => "_NScap_table_kind_close",
            Routine::TrapRaise => "_NStrap_raise",
            Routine::TrapReport => "_NStrap_report",
            Routine::Reacquired => "_NStrap_reacquired",
            Routine::ReportScalar => "_NStrap_scalar",
            Routine::Settle => "_NSsettle_domain",
            Routine::Preempt => "_NStrap_preempt",
            Routine::Overflow => "_NStrap_overflow",
            Routine::CpuLimit => "_NSreplay_cpu_limit",
            Routine::OverflowRaise => "_NStrap_overflow_raise",
            Routine::Stop => "_NSstack_switch_stop",
            Routine::ReportText => "_NStrap_text",
            Routine::WriteErr => "_NStrap_write_err",
            Routine::Spawn => "_NSstack_switch_spawn",
            Routine::Wake => "_NSstack_switch_wake",
            Routine::Ready => "_NSstack_switch_ready",
            Routine::Enqueue => "_NSstack_switch_enqueue",
            Routine::Turn => "_NSstack_switch_turn",
            Routine::Park => "_NSstack_switch_park",
            Routine::TaskStart => "_NSstack_switch_task_start",
            Routine::Grow => "_NSstack_switch_grow",
            Routine::GrowSegment => "_NSstack_switch_grow_segment",
            Routine::GrownStart => "_NSstack_switch_grown_start",
            Routine::Nested => "_NSstack_switch_nested",
            Routine::IoSubmit => "_NSstack_switch_io_submit",
            Routine::Request => "_NSstack_switch_request",
            Routine::Watch => "_NSstack_switch_watch",
            Routine::Schedule => "_NSstack_switch_schedule",
            Routine::ThreadMain => "_NSstack_switch_thread_main",
            Routine::Terminations => "_NSstack_switch_terminations",
            Routine::RegionOpen => "_NSstack_switch_region_open",
            Routine::Cancel => "_NSstack_switch_cancel",
            Routine::Origin => "_NSstack_switch_origin",
            Routine::CownRelease => "_NSstack_switch_cown_release",
            Routine::Exit => "_NSstack_switch_exit",
            Routine::Init => "_NSstack_switch_init",
            Routine::Lock => "_NSstack_switch_lock",
            Routine::Unlock => "_NSstack_switch_unlock",
            Routine::Thread => "_NSstack_switch_thread",
            Routine::Current => "_NSstack_switch_current",
            Routine::Yield => "_NSreplay_yield",
            Routine::Stream => "_NSreplay_stream",
            Routine::ClockNow => "_NSstack_switch_clock_now",
            Routine::TimerArm => "_NSstack_switch_timer_arm",
            Routine::Draw => "_NSreplay_draw",
            Routine::IommuFlush => "_NSiommu_flush",
            Routine::Extended => "_NSstack_switch_extended",
            Routine::ExtendedOwn => "_NSstack_switch_extended_own",
            Routine::IrqSave => "_NSirq_save",
            Routine::IrqRestore => "_NSirq_restore",
            Routine::Serving => "_NSirq_serving",
            Routine::EntryRoot => "_NSentry_root_address",
        }
    }

    /// The parameter and result types of the routine.
    fn types(
        self,
    ) -> (
        &'static [cranelift_codegen::ir::Type],
        &'static [cranelift_codegen::ir::Type],
    ) {
        const P: cranelift_codegen::ir::Type = types::I64;
        match self {
            Routine::Copy | Routine::Fill | Routine::Grow | Routine::GrowSegment => {
                (&[P, P, P], &[])
            }
            Routine::OutboxMint | Routine::KindDerive => (&[P, P, P], &[P]),
            Routine::Compare => (&[P, P, P], &[types::I32]),
            Routine::Alloc => (&[P, P, P], &[P]),
            Routine::AllocIn | Routine::KindMint => (&[P, P, P, P], &[P]),
            Routine::Split | Routine::Hold => (&[P, P], &[P]),
            Routine::Derive | Routine::Nested => (&[P, P, P, P, P], &[P]),
            Routine::Lift => (&[P, P], &[P]),
            Routine::ShareOwn => (&[P, P, P], &[P]),
            Routine::Rehome
            | Routine::ShareKeep
            | Routine::KindRevoke
            | Routine::TrapReport
            | Routine::TimerArm => (&[P, P], &[]),
            Routine::KindPin => (&[P, P], &[P]),
            Routine::Charged
            | Routine::Peak
            | Routine::Limit
            | Routine::HeldAlloc
            | Routine::ShareEnd
            | Routine::OutboxClaim
            | Routine::RegionOpen
            | Routine::RecordAlloc
            | Routine::Extended
            | Routine::ExtendedOwn => (&[P], &[P]),
            Routine::RecordResize => (&[P, P], &[P]),
            Routine::Free
            | Routine::RecordFree
            | Routine::Close
            | Routine::HeldFree
            | Routine::FreeChunks
            | Routine::Unhold
            | Routine::MintRoot
            | Routine::Revoke
            | Routine::KindClose
            | Routine::OutboxRetire
            | Routine::Wake
            | Routine::Ready
            | Routine::Enqueue
            | Routine::Turn
            | Routine::TaskStart
            | Routine::GrownStart
            | Routine::Cancel
            | Routine::CownRelease
            | Routine::Exit
            | Routine::ThreadMain
            | Routine::Terminations
            | Routine::Lock
            | Routine::Unlock
            | Routine::Settle
            | Routine::Reacquired
            | Routine::IrqRestore
            | Routine::Stop => (&[P], &[]),
            Routine::Preempt | Routine::Overflow | Routine::CpuLimit => (&[types::I32, P, P], &[]),
            Routine::OverflowRaise => (&[], &[]),
            Routine::TrapRaise | Routine::ReportText => (&[P, P, P, P], &[]),
            Routine::ReportScalar => (&[P, P, P], &[]),
            Routine::WriteErr => (&[P, P], &[]),
            Routine::Spawn => (&[P, P, P, P, P, P, P, P], &[P]),
            Routine::Park | Routine::Schedule | Routine::Yield | Routine::IommuFlush => (&[], &[]),
            Routine::Stream => (&[P, P, P], &[P]),
            Routine::Draw => (&[P, P, P, P], &[P]),
            Routine::Origin
            | Routine::Init
            | Routine::Thread
            | Routine::Current
            | Routine::ClockNow
            | Routine::IrqSave
            | Routine::Serving
            | Routine::EntryRoot => (&[], &[P]),
            Routine::IoSubmit => (&[P], &[types::I8, types::I32]),
            Routine::Request => (&[P, P, P, P, P], &[types::I8, types::I64]),
            Routine::Watch => (&[types::I32, types::I16], &[types::I8, types::I64]),
        }
    }

    pub fn signature(self) -> Signature {
        let (params, returns) = self.types();
        let mut signature = Signature::new(CALL_CONV);
        signature
            .params
            .extend(params.iter().map(|ty| AbiParam::new(*ty)));
        signature
            .returns
            .extend(returns.iter().map(|ty| AbiParam::new(*ty)));
        signature
    }
}

/// The offsets of the runtime state's fields.
pub mod state {
    /// The lock of the cell and capability tables and of chunks.
    pub const LOCK: u64 = 0;
    /// The lock of the run queue, and its first and last tasks.
    pub const QUEUE_LOCK: u64 = 8;
    pub const READY_HEAD: u64 = 16;
    pub const READY_TAIL: u64 = 24;
    /// The executor thread records and their count.
    pub const THREADS: u64 = 32;
    pub const THREAD_COUNT: u64 = 40;
    /// The cell table: its records and the count of slots used.
    pub const CELLS: u64 = 48;
    pub const CELL_COUNT: u64 = 56;
    /// The capability table: its records and the count of slots used.
    pub const ENTRIES: u64 = 64;
    pub const ENTRY_COUNT: u64 = 72;
    /// The process domain's record.
    pub const PROCESS: u64 = 80;
    /// The entry task.
    pub const ENTRY_TASK: u64 = 88;
    /// The status the first termination request ends the process with, zero before one.
    pub const TERMINATION: u64 = 96;
    /// The operation reading termination requests.
    pub const SIGNALS: u64 = 104;
    /// Every live task, linked through their records, and the lock of that list.
    pub const TASKS: u64 = 120;
    pub const TASKS_LOCK: u64 = 128;
    /// On a kernel and a Windows target, the lock of the timers.
    pub const TIMER_LOCK: u64 = 136;
    /// The last rank a cown took.
    pub const RANKS: u64 = 144;
    /// The chunk map's table of roots.
    pub const CHUNK_MAP: u64 = 152;
    /// The index plus one of the first free capability entry, zero when none is free.
    pub const FREE_ENTRY: u64 = 160;
    /// The last id a cancelling construct took.
    pub const REGIONS: u64 = 168;
    /// The construct that termination requests cancel, whose region is the entry task.
    pub const ROOT: u64 = 176;
    /// On the seeded scheduler: the run's seed, the index of the scheduling stream's next
    /// value and the virtual clock's nanoseconds; there, on a kernel and on a Windows target,
    /// the first timer and the last order a task or timer took; on the seeded scheduler, whether a scheduling point
    /// found two ready tasks, and the first and last of the completions not yet delivered.
    pub const SEED: u64 = 184;
    pub const PICKS: u64 = 192;
    pub const NOW: u64 = 200;
    pub const TIMERS: u64 = 208;
    pub const ORDER: u64 = 216;
    pub const CONTENDED: u64 = 224;
    pub const COMPLETIONS: u64 = 232;
    pub const COMPLETIONS_TAIL: u64 = 240;
    /// On a machine target: the two values the platform entered the image with, the
    /// start-information address on `x86_64-bare`, the device tree's address on `aarch64-bare`
    /// and the image handle and system table on a UEFI target; the installed anchor's address,
    /// zero before one; the location record of the `anchor` call that installed it; the number of
    /// CPUs that started their executor; nonzero once a kernel halt begins; the number of CPUs it
    /// has stopped; and on a UEFI target, once `exit_services` ends the firmware's boot services,
    /// the record of its final memory map, the map's size and the size of each of its
    /// descriptors.
    pub const PLATFORM: u64 = 248;
    pub const PLATFORM_TABLE: u64 = 256;
    pub const ANCHOR: u64 = 264;
    pub const ANCHOR_CALL: u64 = 272;
    pub const STARTED_CPUS: u64 = 280;
    pub const HALTING: u64 = 288;
    pub const STOPPED_CPUS: u64 = 296;
    pub const MEMORY_MAP: u64 = 304;
    pub const MAP_SIZE: u64 = 312;
    pub const MAP_STRIDE: u64 = 320;
    /// The single chunks returned to the platform's supply and kept mapped for the next draws,
    /// zeroed, linked through their first words, and their count.
    pub const KEPT_CHUNKS: u64 = 328;
    pub const KEPT_COUNT: u64 = 336;
    /// On a machine target, the address of the boot area, which holds the boot heap and then
    /// the tables `Init` sets up.
    pub const BOOT_AREA: u64 = 344;
    /// On a machine target, the first address and last address plus one of the tables extending
    /// the entry root over usable memory above 4 GiB.
    pub const ENTRY_TABLES: u64 = 352;
    pub const ENTRY_TABLES_END: u64 = 360;
    /// On a kernel, the clock's counter when the runtime started, the factor turning counter
    /// ticks into nanoseconds as a fixed-point number of 32 fractional bits, and the latest
    /// nanoseconds a CPU read.
    pub const CLOCK_BASE: u64 = 368;
    pub const CLOCK_SCALE: u64 = 376;
    pub const CLOCK_LAST: u64 = 384;
    /// On an x86_64 kernel, whether a CPU holds the shootdown lock, the scope its shootdown
    /// invalidates and the number of CPUs yet to serve it.
    pub const SHOOTDOWN_LOCK: u64 = 392;
    pub const SHOOTDOWN_SCOPE: u64 = 400;
    pub const SHOOTDOWN_LEFT: u64 = 408;
    /// On a kernel, the lock of the bindings of installed devices; on an x86_64 kernel, nonzero
    /// when the local APICs run in x2APIC mode.
    pub const IRQ_LOCK: u64 = 416;
    pub const X2APIC: u64 = 424;
    /// On an AArch64 kernel whose interrupt controller has an ITS: its command queue and the
    /// offset of the next command, zero without one; the LPI property table; and the number of
    /// device ids it accepts.
    pub const ITS_QUEUE: u64 = 432;
    pub const ITS_WRITE: u64 = 440;
    pub const ITS_PROPERTIES: u64 = 448;
    pub const ITS_DEVICES: u64 = 456;
    /// On a kernel, the record of the policy `boot::Kernel.policy` installed, zero for the
    /// default one, and the last key the default policy gave.
    pub const POLICY: u64 = 464;
    pub const TICKET: u64 = 472;
    /// On a kernel, the unit record of the IOMMU `boot::Kernel.iommu` enabled, zero before; on
    /// an x86_64 kernel, the lock of the PCI configuration ports.
    pub const IOMMU: u64 = 480;
    pub const PCI_LOCK: u64 = 488;
    /// On an x86_64 kernel, the clock's source: zero for the time-stamp counter, one for the
    /// HPET and two for the PM timer; the HPET's counter address or the PM timer's port; the mask
    /// of the bits that counter counts; and the latest count a CPU read from it, extended to 64
    /// bits.
    pub const CLOCK_SOURCE: u64 = 496;
    pub const CLOCK_COUNTER: u64 = 504;
    pub const CLOCK_MASK: u64 = 512;
    pub const CLOCK_TICKS: u64 = 520;
    /// On a kernel, the record of what std's `hw` found below the PCI host bridges, zero before
    /// `boot::Kernel` lists it, and the lock ordering the removal of PCI functions with their
    /// configuration.
    pub const PCI: u64 = 528;
    pub const PCI_REMOVAL_LOCK: u64 = 536;
    /// The first of the arms whose charge left their band, linked through the arms.
    pub const LEFT: u64 = 544;
    /// On a Windows target, the process's I/O completion port and the index of the thread-local
    /// slot holding the running executor thread's record; on a macOS target, the executors'
    /// kqueue and the key of the thread-specific value holding that record.
    pub const PORT: u64 = 552;
    pub const TLS_INDEX: u64 = 560;
    /// The lock of the turns and waiting tasks of serial executors, which a thread holding any
    /// other lock of the runtime may take, as it takes none while holding it.
    pub const SERIAL_LOCK: u64 = 568;
    /// On the seeded scheduler, how many calls of `hw::without_irqs` the running task is inside.
    pub const IRQS_OFF: u64 = 576;
    /// The index plus one of the first free slot of the cell table, zero when none is free.
    pub const FREE_CELL: u64 = 584;
    /// The first of the records of ended pools, linked through their first words.
    pub const FREE_POOLS: u64 = 592;
    pub const SIZE: u64 = 600;
}

impl Lowering<'_, '_> {
    /// The function of a routine, declared now and defined once lowering reaches the end of
    /// its queue.
    pub fn routine(&mut self, routine: Routine) -> FuncId {
        if let Some(id) = self.routines.get(&routine) {
            return *id;
        }
        let linkage = match self.imports() {
            true => Linkage::Import,
            false => Linkage::Local,
        };
        let id = self
            .module
            .declare_function(routine.name(), linkage, &routine.signature())
            .expect("a support routine");
        self.routines.insert(routine, id);
        if matches!(routine, Routine::Copy | Routine::Fill | Routine::Compare) {
            self.keeping_none.insert(id);
        }
        if linkage == Linkage::Local {
            self.queue.push(super::Pending::Routine(routine, id));
        }
        id
    }

    /// Calls a routine, giving its results.
    pub fn call_routine(&mut self, fx: &mut Fx, routine: Routine, args: &[Value]) -> Vec<Value> {
        let id = self.routine(routine);
        let reference = self.func_ref(fx, id);
        let call = fx.b.ins().call(reference, args);
        fx.b.inst_results(call).to_vec()
    }

    /// The address of the runtime state.
    pub fn state(&mut self, fx: &mut Fx) -> Value {
        let id = self.state_data();
        let global = self.data_ref(fx, id);
        fx.b.ins().symbol_value(PTR, global)
    }

    /// The runtime state's data object, which a bundle imports from its kernel.
    pub fn state_data(&mut self) -> DataId {
        if let Some(id) = self.state_id {
            return id;
        }
        let linkage = match self.imports() {
            true => Linkage::Import,
            false => Linkage::Local,
        };
        let id = self
            .module
            .declare_data(STATE, linkage, true, false)
            .expect("the runtime state");
        if linkage == Linkage::Local {
            let mut description = DataDescription::new();
            description.define_zeroinit(state::SIZE as usize);
            description.set_align(64);
            self.module
                .define_data(id, &description)
                .expect("the runtime state");
        }
        self.state_id = Some(id);
        id
    }

    /// The address of the thread-local word holding the running executor thread's record, on a
    /// host target.
    pub fn thread_slot(&mut self, fx: &mut Fx) -> Value {
        let id = match self.thread_id {
            Some(id) => id,
            None => {
                let id = self
                    .module
                    .declare_data("_NSthread", Linkage::Local, true, true)
                    .expect("the thread record word");
                let mut description = DataDescription::new();
                description.define_zeroinit(8);
                description.set_align(8);
                self.module
                    .define_data(id, &description)
                    .expect("the thread record word");
                self.thread_id = Some(id);
                id
            }
        };
        let global = self.data_ref(fx, id);
        fx.b.ins().tls_value(PTR, global)
    }

    /// A zeroed runtime record of `size` bytes, zero on exhaustion.
    pub fn record_alloc(&mut self, fx: &mut Fx, size: Value) -> Value {
        self.call_routine(fx, Routine::RecordAlloc, &[size])[0]
    }

    /// Frees a runtime record.
    pub fn record_free(&mut self, fx: &mut Fx, address: Value) {
        self.call_routine(fx, Routine::RecordFree, &[address]);
    }

    /// A runtime record moved to `size` bytes, zero on exhaustion.
    pub fn record_resize(&mut self, fx: &mut Fx, address: Value, size: Value) -> Value {
        self.call_routine(fx, Routine::RecordResize, &[address, size])[0]
    }

    /// The record of the running executor thread, zero outside one: on a machine target the
    /// running CPU's, which its record holds, in an isolated space's runtime its one thread's,
    /// and through `Thread` in code reaching its executor only through routines.
    pub fn thread(&mut self, fx: &mut Fx) -> Value {
        if self.user() {
            return space::thread(self, fx);
        }
        match self.machine() && !self.portable() {
            true => self.call_stub(fx, Stub::Thread, &[])[0],
            false => self.call_routine(fx, Routine::Thread, &[])[0],
        }
    }

    /// A C library function, by name, which only a host image links.
    pub fn libc(
        &mut self,
        name: &str,
        params: &[cranelift_codegen::ir::Type],
        returns: &[cranelift_codegen::ir::Type],
    ) -> FuncId {
        assert!(
            !self.machine(),
            "the C library function {name} in a machine image"
        );
        let mut signature = Signature::new(self.system_convention());
        signature
            .params
            .extend(params.iter().map(|ty| AbiParam::new(*ty)));
        signature
            .returns
            .extend(returns.iter().map(|ty| AbiParam::new(*ty)));
        self.module
            .declare_function(name, Linkage::Import, &signature)
            .unwrap_or_else(|error| panic!("the C library function {name}: {error}"))
    }

    /// Calls a C library function, giving its results.
    pub fn call_libc(
        &mut self,
        fx: &mut Fx,
        name: &str,
        args: &[Value],
        returns: &[cranelift_codegen::ir::Type],
    ) -> Vec<Value> {
        let params: Vec<cranelift_codegen::ir::Type> = args
            .iter()
            .map(|arg| fx.b.func.dfg.value_type(*arg))
            .collect();
        let id = self.libc(name, &params, returns);
        let reference = self.func_ref(fx, id);
        let call = fx.b.ins().call(reference, args);
        fx.b.inst_results(call).to_vec()
    }

    /// Relaxes the processor in a spin loop: on a host target it yields the processor to the
    /// system, on a machine target it hints the spin with `pause` on x86_64 and `yield` on
    /// AArch64.
    pub fn relax(&mut self, fx: &mut Fx) {
        if self.machine() {
            self.call_stub(fx, Stub::Pause, &[]);
        } else if self.windows() {
            self.call_system(fx, "SwitchToThread", &[], &[types::I32]);
        } else {
            self.call_libc(fx, "sched_yield", &[], &[types::I32]);
        }
    }

    /// Copies `size` bytes, inline when small.
    pub fn copy(&mut self, fx: &mut Fx, dst: Value, src: Value, size: u64, align: u64) {
        if size <= 128 {
            fx.copy_small(dst, src, size, align);
            return;
        }
        let len = fx.ptr(size);
        self.call_routine(fx, Routine::Copy, &[dst, src, len]);
    }

    /// Whether two views of bytes hold the same bytes.
    pub fn views_equal(
        &mut self,
        fx: &mut Fx,
        left: super::body::Held,
        right: super::body::Held,
    ) -> Value {
        let (left, right) = (left.address(), right.address());
        let left_len = fx.load(PTR, left, 8);
        let right_len = fx.load(PTR, right, 8);
        let same_len = fx.b.ins().icmp(IntCC::Equal, left_len, right_len);
        let result = fx.choose(
            same_len,
            &[types::I8],
            |fx| {
                let a = fx.load(PTR, left, 0);
                let b = fx.load(PTR, right, 0);
                let order = self.call_routine(fx, Routine::Compare, &[a, b, left_len]);
                vec![fx.b.ins().icmp_imm_s(IntCC::Equal, order[0], 0)]
            },
            |fx| vec![fx.int(types::I8, 0)],
        );
        result[0]
    }
}

/// Defines a routine's body.
pub fn define(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    match routine {
        Routine::ClockNow
        | Routine::Extended
        | Routine::ExtendedOwn
        | Routine::IrqSave
        | Routine::IrqRestore
        | Routine::Serving
        | Routine::EntryRoot
            if lo.user() =>
        {
            space::define(lo, fx, routine)
        }
        Routine::Copy | Routine::Fill | Routine::Compare => memory::bytes(lo, fx, routine),
        Routine::Alloc
        | Routine::AllocIn
        | Routine::Free
        | Routine::Split
        | Routine::Close
        | Routine::Charged
        | Routine::Peak
        | Routine::Limit
        | Routine::Lift
        | Routine::FreeChunks => memory::define(lo, fx, routine),
        Routine::Hold
        | Routine::Unhold
        | Routine::Rehome
        | Routine::HeldAlloc
        | Routine::HeldFree => holdings::define(lo, fx, routine),
        Routine::ShareEnd | Routine::ShareOwn | Routine::ShareKeep => {
            super::shares::define(lo, fx, routine)
        }
        Routine::MintRoot
        | Routine::Derive
        | Routine::Revoke
        | Routine::OutboxMint
        | Routine::OutboxRetire
        | Routine::OutboxClaim
        | Routine::KindMint
        | Routine::KindPin
        | Routine::KindDerive
        | Routine::KindRevoke
        | Routine::KindClose => tables::define(lo, fx, routine),
        Routine::TrapRaise
        | Routine::TrapReport
        | Routine::Reacquired
        | Routine::ReportScalar
        | Routine::ReportText
        | Routine::WriteErr
        | Routine::OverflowRaise => report::define(lo, fx, routine),
        Routine::Settle => settle::define(lo, fx, routine),
        Routine::Spawn
        | Routine::Wake
        | Routine::Ready
        | Routine::Enqueue
        | Routine::Park
        | Routine::TaskStart
        | Routine::IoSubmit
        | Routine::Schedule
        | Routine::ThreadMain
        | Routine::Thread
        | Routine::Current
        | Routine::Stop => tasks::define(lo, fx, routine),
        Routine::RegionOpen | Routine::Cancel | Routine::Origin => regions::define(lo, fx, routine),
        Routine::CownRelease => super::supplied::tasks::cowns::release_routine(lo, fx),
        Routine::Yield | Routine::Stream => seeded::define(lo, fx, routine),
        Routine::Grow => segments::grow(lo, fx),
        Routine::GrowSegment => segments::grow_segment(lo, fx),
        Routine::GrownStart => segments::grown_start(lo, fx),
        Routine::Nested => segments::nested(lo, fx),
        Routine::Turn => serial::define_turn(lo, fx),
        Routine::ClockNow if lo.windows() => super::host::windows::define_clock_now(lo, fx),
        Routine::ClockNow if lo.macos() => super::host::macos::define_clock_now(lo, fx),
        Routine::ClockNow => lo.define_clock_now(fx),
        Routine::TimerArm => {
            let params = fx.entry();
            if lo.windows() {
                super::host::windows::arm_timer(lo, fx, params[0], params[1]);
            } else if lo.macos() {
                super::host::macos::arm_timer(lo, fx, params[0], params[1]);
            } else {
                lo.arm_clock(fx, params[0], params[1]);
            }
            fx.b.ins().return_(&[]);
        }
        Routine::Draw => super::supplied::generate::define_draw(lo, fx),
        Routine::Lock | Routine::Unlock => locks::define(lo, fx, routine),
        Routine::IommuFlush => lo.define_iommu_flush(fx),
        Routine::Extended => lo.define_extended(fx),
        Routine::ExtendedOwn => lo.define_extended_own(fx),
        Routine::IrqSave | Routine::IrqRestore | Routine::Serving => {
            super::supplied::hw::define_irq(lo, fx, routine)
        }
        Routine::EntryRoot => {
            fx.entry();
            let root = lo.entry_root();
            let address = lo.data_address(fx, root);
            fx.b.ins().return_(&[address]);
        }
        Routine::Init
        | Routine::Exit
        | Routine::RecordAlloc
        | Routine::RecordFree
        | Routine::RecordResize => system::define(lo, fx, routine),
        Routine::Preempt | Routine::Overflow | Routine::CpuLimit | Routine::Terminations => {
            super::host::posix::define(lo, fx, routine)
        }
        Routine::Request => super::host::windows::define_request(lo, fx),
        Routine::Watch => super::host::macos::define_watch(lo, fx),
    }
}

/// Atomically adds to a word, giving its previous value.
pub fn fetch_add(fx: &mut Fx, address: Value, amount: Value) -> Value {
    fx.b.ins().atomic_rmw(
        PTR,
        MemFlagsData::trusted(),
        AtomicRmwOp::Add,
        address,
        amount,
    )
}
