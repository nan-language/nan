//! Tasks: their records and stacks, the run queue, the protocol by which a task parks and a
//! waker makes it ready, the scheduler each executor thread runs, the time each task runs, the
//! start and end of a task, and the waits of tasks on kernel operations.
//!
//! A task's state word moves from running to parking when it suspends, then to parked once its
//! executor thread has switched away from its stack; a waker turns new or parked into ready,
//! and running or parking into notified, which the task or its thread turns back into ready.
//! A task asked to stop, or trapping, becomes stopped once off its thread instead, and is never
//! resumed.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::{
    AbiParam, AtomicRmwOp, InstBuilder, MemFlagsData, Signature, TrapCode, Value, condcodes::IntCC,
    types,
};

use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};

use super::super::fx::{Fx, PTR};
use super::super::host;
use super::super::machine::schedule::HOOK_STACK;
use super::super::machine::{SEAM_FRAME, Stub};
use super::super::{CALL_CONV, Lowering, lines, load, stack};
use super::regions::origin;
use super::{Routine, fetch_add, segments, state, system, tables};
use crate::check::db::ItemId;
use crate::nir::Span;

/// The offsets of a task record's fields.
pub mod task {
    /// The saved stack pointer, frame pointer and resume address.
    pub const CONTEXT: u64 = 0;
    pub const STATE: u64 = 24;
    /// The stack's lowest address and its length, its guard region included.
    pub const STACK: u64 = 32;
    pub const STACK_SIZE: u64 = 40;
    pub const DOMAIN: u64 = 48;
    /// The innermost region holding the call the task runs.
    pub const REGION: u64 = 56;
    /// The glue running the task's entry, given the record, and the entry's code and
    /// environment.
    pub const GLUE: u64 = 64;
    pub const CODE: u64 = 72;
    pub const ENV: u64 = 80;
    /// Where the entry's result and failure go.
    pub const RESULT: u64 = 88;
    pub const FAILURE: u64 = 96;
    /// How the entry ended: zero while it runs, 1 returned, 2 failed, 3 dropped in place of running.
    pub const OUTCOME: u64 = 104;
    pub const NEXT: u64 = 112;
    /// The links of the list of live tasks.
    pub const ALL_NEXT: u64 = 120;
    pub const ALL_PREVIOUS: u64 = 128;
    /// What the task waits on at a cancellation point: an operation in flight, with `CLAIMED`
    /// set while a cancellation reads its record, the waiting marker, or zero.
    pub const IO: u64 = 136;
    /// The glue run on the task's stack once its entry has ended, given the record.
    pub const END: u64 = 144;
    /// The construct or domain whose task it is.
    pub const OWNER: u64 = 152;
    /// The lowest address of the stack's usable part, above its guard region.
    pub const GUARD: u64 = 160;
    /// The thread running it.
    pub const THREAD: u64 = 168;
    /// The task waiting in `join` for this one to end.
    pub const JOINER: u64 = 176;
    /// Whether its join handle has reaped it, and whether its scope has returned.
    pub const FLAGS: u64 = 184;
    /// The cowns of the `await when` body it runs.
    pub const HELD: u64 = 192;
    /// The cell its stack was drawn through, zero for a mapped stack.
    pub const STACK_CELL: u64 = 200;
    /// The routine its executor thread runs, given the record, once the task has ended and
    /// switched away for the last time.
    pub const DONE: u64 = 208;
    /// The release of its entry's result, zero when releasing one does nothing.
    pub const RESULT_RELEASE: u64 = 216;
    /// The argument its entry takes, when the entry has a parameter.
    pub const ARGUMENT: u64 = 224;
    /// Nonzero once the abandoning of its domain asks it to stop.
    pub const STOP: u64 = 240;
    /// The deadline of the innermost construct it runs that sets one, which links through its
    /// record to that of the next one out.
    pub const DEADLINES: u64 = 248;
    /// The record of its wait in a structure other domains reach, which settlement withdraws:
    /// the glue withdrawing it, given the record, then what that glue reads.
    pub const WAIT: u64 = 256;
    /// The next task of the abandoned domain being settled.
    pub const SETTLE: u64 = 264;
    /// On the seeded scheduler, the order in which it last became ready.
    pub const ORDER: u64 = 272;
    /// On a kernel, nonzero while an interrupt that preempted the task waits to return into it.
    pub const PREEMPTED: u64 = 280;
    /// The handle of the executor it was started on, and that executor's share, packed.
    pub const EXECUTOR: u64 = 288;
    pub const SHARE: u64 = 296;
    /// The handle of the serial executor whose turn it runs in, zero for none.
    pub const SERIAL: u64 = 304;
    /// The nanoseconds it has run.
    pub const RAN: u64 = 312;
    /// On a kernel, the key its placement gave, the index plus one of the CPU it last ran on and
    /// that of the CPU whose queue holds it, zero for none, plus `BOUND` when its placement binds
    /// it to that CPU.
    pub const KEY: u64 = 320;
    pub const CPU: u64 = 328;
    pub const QUEUE: u64 = 336;
    pub const BOUND: i64 = 1 << 32;
    /// On a machine target, the save area of the extended state it owns, zero for none.
    pub const EXTENDED: u64 = 344;
    /// The lowest address grown and nested calls leave free on the stack the
    /// task runs on and the top of that stack, and the newest segment it runs on, zero for its
    /// own stack.
    pub const LIMIT: u64 = 352;
    pub const TOP: u64 = 360;
    pub const SEGMENT: u64 = 368;
    /// Its header's block.
    pub const HEADER: u64 = 376;
    /// The handle of the outermost account's executor that the executor it was started on is or
    /// derives from, zero for none.
    pub const ACCOUNT: u64 = 416;
    pub const SIZE: u64 = 432;
}

/// The offsets of an executor thread record's fields: the scheduler's saved context, the task
/// it runs, its index and the locks it holds; on a host target also whether it waits idle, the
/// system's handle to it, which is its POSIX thread on Linux, and the top of the stack its stack
/// overflow reports run on, and on a Linux target its ring, the operations in flight on it and
/// whether another thread asked to cancel one; on a kernel the flags from before its outermost
/// held lock disabled interrupts and the time its CPU's timer was last programmed to need; and on
/// a machine target whether its CPU's extended state is enabled, holding the state of the last
/// task owning one that it ran.
pub mod thread {
    pub const CONTEXT: u64 = 0;
    pub const CURRENT: u64 = 24;
    pub const RING: u64 = 32;
    pub const INDEX: u64 = 40;
    pub const IDLE: u64 = 48;
    pub const OPERATIONS: u64 = 56;
    pub const REQUESTS: u64 = 64;
    /// The number of locks the thread holds, then up to `HELD_LOCKS` of them in the order it
    /// took them.
    pub const LOCKS: u64 = 72;
    pub const SYSTEM: u64 = 80;
    pub const TRAP_STACK: u64 = 88;
    pub const HELD: u64 = 96;
    pub const SAVED_IF: u64 = HELD + 8 * super::super::locks::HELD_LOCKS;
    pub const EXTENDED: u64 = SAVED_IF + 8;
    pub const TIMER_NEED: u64 = EXTENDED + 8;
    pub const SIZE: u64 = TIMER_NEED + 8;
}

/// The bits of a task record's flags.
pub mod flag {
    /// Its join handle has reaped it.
    pub const REAPED: i64 = 1;
    /// It has ended and its executor thread has switched away from it.
    pub const DONE: i64 = 2;
}

/// The states of a task.
pub mod run {
    pub const NEW: i64 = 0;
    pub const READY: i64 = 1;
    pub const RUNNING: i64 = 2;
    pub const PARKING: i64 = 3;
    pub const PARKED: i64 = 4;
    pub const NOTIFIED: i64 = 5;
    pub const ENDED: i64 = 6;
    /// A trapping task switching away for the last time.
    pub const STOPPING: i64 = 7;
    pub const STOPPED: i64 = 8;
    /// A preempted kernel task waiting to resume, and one woken since it was preempted.
    pub const PREEMPTED: i64 = 9;
    pub const PREEMPTED_NOTIFIED: i64 = 10;
}

/// The offsets of a domain record's fields.
pub mod domain {
    pub const PARENT: u64 = 0;
    pub const POOLS: u64 = 8;
    pub const CHUNKS: u64 = 16;
    /// Zero while it runs; `CLOSED` is set once its first task's entry ends before any
    /// abandoning, and 1 once it is abandoned, whether or not it closed first.
    pub const ABANDONED: u64 = 24;
    /// The task waiting for the domain's tasks to end, and the lock of that wait.
    pub const WAITER: u64 = 32;
    pub const LOCK: u64 = 40;
    /// The record its trap report is written into: the trap kind's number, the report's
    /// length and its bytes.
    pub const TRAP: u64 = 48;
    /// The first of the domains nested in it, and the next domain nested in its parent.
    pub const CHILDREN: u64 = 56;
    pub const SIBLING: u64 = 64;
    /// The first of the holdings it owns.
    pub const HOLDINGS: u64 = 72;
    /// The handle of its cell, which the chunks passing to it are charged to.
    pub const CELL: u64 = 80;
    /// The count of its tasks that have not ended.
    pub const TASKS: u64 = 88;
    pub const SIZE: u64 = 96;
    pub const CLOSED: i64 = 2;
}

/// The offsets of an operation record's fields: what a task waits on at a cancellation point,
/// or a timer, which a completion, the virtual clock, a kernel's clock or a sim reaches.
pub mod operation {
    pub const TASK: u64 = 0;
    pub const RESULT: u64 = 8;
    /// Zero in flight, `COMPLETED` once its completion arrived, then `DELIVERED` once its waiter
    /// has been woken, after which the thread delivering it no longer reads the record.
    pub const DONE: u64 = 16;
    pub const THREAD: u64 = 24;
    /// Zero, `REQUESTED` once its cancellation is asked, `SUBMITTED` once submitted.
    pub const CANCEL: u64 = 32;
    pub const KIND: u64 = 40;
    /// Its links among its thread's operations in flight; on the seeded scheduler, on a
    /// kernel and on a Windows or macOS target, among the timers of its clock or in the queue of
    /// the sim it waits in.
    pub const NEXT: u64 = 48;
    pub const PREVIOUS: u64 = 56;
    /// For a deadline, the task to wake once it completes, and the next deadline its task
    /// armed; for a wait in a sim, the sim's record; for a wait on a doorbell of an isolated
    /// space, one; for a Windows request, its handle and the
    /// thread running it, zero for one through the completion port; for a wait on a macOS
    /// target's descriptor, its kqueue filter and the descriptor.
    pub const WAITER: u64 = 64;
    pub const LINK: u64 = 72;
    /// When a deadline is due, and on the seeded scheduler, on a kernel and on a Windows or macOS
    /// target when a timer is due and the order in which it was armed; for a wait in a sim, the
    /// glue withdrawing it from the sim, given the record.
    pub const DUE: u64 = 80;
    pub const ORDER: u64 = 88;
    pub const WITHDRAW: u64 = 96;
    /// On a kernel, the end of a timer's window: when it is due plus its slack.
    pub const WINDOW_END: u64 = 104;
    pub const SIZE: u64 = 112;
    pub const COMPLETED: i64 = 1;
    pub const DELIVERED: i64 = 2;
    pub const REQUESTED: i64 = 1;
    pub const SUBMITTED: i64 = 2;
}

/// The kinds of operations.
pub mod kind {
    /// A task waits on it.
    pub const WAIT: i64 = 0;
    /// It reads the next termination request.
    pub const SIGNAL: i64 = 1;
    /// A deadline, whose expiry cancels the region its `TASK` field names.
    pub const DEADLINE: i64 = 2;
    /// A component's delayed message, whose expiry lets the messages due into the intake of
    /// the runner its `TASK` field names.
    pub const AFTER: i64 = 3;
    /// A deadline no timer ends, which cancels nothing.
    pub const PACED: i64 = 4;
}

/// The error numbers of an expired timeout and of a cancelled operation, negated.
pub const EXPIRED: i64 = -62;
pub const CANCELED: i64 = -125;

/// The offsets of a trap record's fields.
pub mod trap_record {
    pub const KIND: u64 = 0;
    pub const LEN: u64 = 8;
    pub const BYTES: u64 = 16;
}

/// The default size of a task's stack, and of the entry task's stack on a host target.
pub const STACK: u64 = 65_536;
pub const ENTRY_STACK: u64 = 67_108_864;

/// The largest stack the address space of an `x86_64` process holds.
const MOST_STACK: i64 = 1 << 47;

/// The bytes a task's stack holds beyond its usable size for the support routines and C library
/// functions that its calls of support routines run, whose use past the stub call bound the
/// usable size does not count: a host target's, and a machine target's where the frames of its
/// support routines bound none.
const ROUTINE_RESERVE: u64 = 32_768;

/// The symbol of a machine image's routine reserve, which its final build computes once every
/// function is lowered: the bytes its task stacks hold beyond their usable size for what runs
/// there that the usable size does not count, then the most stack a call of one of its support
/// routines uses.
const RESERVE: &str = "_NSroutine_reserve";

/// The guard region a task's stack holds below the rest, on a host target alone.
fn guard(lo: &Lowering) -> u64 {
    match (lo.machine(), lo.windows()) {
        (true, _) => 0,
        (false, true) => host::windows::GUARD,
        (false, false) => host::posix::guard(lo),
    }
}

/// The bytes a task's stack, or a segment of it, holds below its usable part for its routines:
/// on a machine target the image's routine reserve, and while bundles are loaded, the most any
/// of their glues uses with a call of a support routine.
pub fn reserve(lo: &mut Lowering, fx: &mut Fx) -> Value {
    if !lo.machine() {
        return fx.ptr(ROUTINE_RESERVE);
    }
    let id = lo.routine_reserve();
    let address = lo.data_address(fx, id);
    let own = fx.load(PTR, address, 0);
    let call = fx.load(PTR, address, 8);
    let head = lo.line_head(fx);
    let zero = fx.ptr(0);
    let found = fx.repeat(&[head, zero], |fx, state| {
        let (tables, most) = (state[0], state[1]);
        let glues = fx.load(PTR, tables, lines::GLUES);
        let most = fx.b.ins().umax(most, glues);
        let next = fx.load(PTR, tables, lines::NEXT);
        let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
        (more, vec![next, most])
    });
    let bundles = found[1];
    let loaded = fx.b.ins().icmp_imm_s(IntCC::NotEqual, bundles, 0);
    let call = fx.b.ins().select(loaded, call, zero);
    let reserve = fx.b.ins().iadd(own, bundles);
    fx.b.ins().iadd(reserve, call)
}

/// The bytes of a header's block: whether it holds a header, then the header's 32 bytes.
pub const HEADER_BLOCK: u64 = 40;

/// Copies the running task's header block to a cleared block, which stays cleared outside a
/// task.
pub fn inherit_header(lo: &mut Lowering, fx: &mut Fx, block: Value) {
    let current = current_task(lo, fx);
    let inside = fx.b.ins().icmp_imm_s(IntCC::NotEqual, current, 0);
    fx.when(inside, |fx| {
        let own = fx.offset(current, task::HEADER);
        lo.copy(fx, block, own, HEADER_BLOCK, 8);
    });
}

/// The bit of a task's `IO` word set while a cancellation reads the record of the operation
/// the task waits on, which the task keeps until the bit clears.
pub const CLAIMED: i64 = 4;

pub fn define(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    match routine {
        Routine::Spawn => spawn(lo, fx),
        Routine::Wake => {
            let params = fx.entry();
            wake(lo, fx, params[0]);
            fx.b.ins().return_(&[]);
        }
        Routine::Park => {
            fx.entry();
            park(lo, fx);
            fx.b.ins().return_(&[]);
        }
        Routine::Ready => {
            let params = fx.entry();
            let admitted = super::serial::admit(lo, fx, params[0]);
            fx.when(admitted, |fx| {
                lo.call_routine(fx, Routine::Enqueue, &[params[0]]);
            });
            fx.b.ins().return_(&[]);
        }
        Routine::Enqueue => {
            let params = fx.entry();
            enqueue(lo, fx, params[0]);
            fx.b.ins().return_(&[]);
        }
        Routine::TaskStart => task_start(lo, fx),
        Routine::Schedule => schedule(lo, fx),
        Routine::ThreadMain => {
            let params = fx.entry();
            let refused = if lo.windows() {
                host::windows::thread_start(lo, fx, params[0])
            } else if lo.macos() {
                host::macos::thread_start(lo, fx, params[0])
            } else {
                let slot = lo.thread_slot(fx);
                fx.store(params[0], slot, 0);
                host::posix::thread_signals(lo, fx, params[0])
            };
            fx.when(refused, |fx| {
                let status = fx.ptr(70);
                lo.call_routine(fx, Routine::Exit, &[status]);
            });
            lo.call_routine(fx, Routine::Schedule, &[]);
            fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
        }
        Routine::Stop => {
            let params = fx.entry();
            stop_running(lo, fx, params[0]);
        }
        Routine::IoSubmit => io_submit(lo, fx),
        Routine::Thread => {
            fx.entry();
            let record = match (lo.machine(), lo.windows()) {
                (true, _) => lo.thread(fx),
                (false, true) => host::windows::current_thread(lo, fx),
                (false, false) if lo.macos() => host::macos::current_thread(lo, fx),
                (false, false) => {
                    let slot = lo.thread_slot(fx);
                    fx.load(PTR, slot, 0)
                }
            };
            fx.b.ins().return_(&[record]);
        }
        Routine::Current => {
            fx.entry();
            let record = current_task(lo, fx);
            fx.b.ins().return_(&[record]);
        }
        _ => unreachable!("a task routine"),
    }
}

/// Sets what the running task waits on at a cancellation point: `regions::WAITING` for a plain
/// wait, zero once it no longer waits.
pub fn waiting_on(lo: &mut Lowering, fx: &mut Fx, what: i64) {
    let current = current_task(lo, fx);
    let word = fx.offset(current, task::IO);
    let what = fx.ptr(what as u64);
    fx.atomic_store(what, word);
}

/// The task the running executor thread runs, zero outside a task. A kernel reads it with
/// maskable interrupts disabled, so that its task stays on the CPU whose record it reads; a
/// bundle reads it through `Current`.
pub fn current_task(lo: &mut Lowering, fx: &mut Fx) -> Value {
    if lo.portable() {
        return lo.call_routine(fx, Routine::Current, &[])[0];
    }
    let flags = lo
        .on_cpus()
        .then(|| lo.call_stub(fx, Stub::IrqSave, &[])[0]);
    let thread = lo.thread(fx);
    let inside = fx.b.ins().icmp_imm_s(IntCC::NotEqual, thread, 0);
    let record = fx.choose(
        inside,
        &[PTR],
        |fx| vec![fx.load(PTR, thread, thread::CURRENT)],
        |fx| vec![fx.ptr(0)],
    )[0];
    if let Some(flags) = flags {
        lo.call_stub(fx, Stub::IrqRestore, &[flags]);
    }
    record
}

/// Whether a task's record links a deadline, and the earliest nanosecond at which one of them
/// is due.
pub fn earliest_deadline(fx: &mut Fx, record: Value) -> [Value; 2] {
    let first = fx.load(PTR, record, task::DEADLINES);
    let latest = fx.int(PTR, -1);
    let none = fx.int(types::I8, 0);
    let found = fx.repeat(&[first, latest, none], |fx, state| {
        let (current, earliest, any) = (state[0], state[1], state[2]);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, current, 0);
        let next = fx.choose(
            present,
            &[PTR, PTR, types::I8],
            |fx| {
                let due = fx.load(PTR, current, operation::DUE);
                vec![
                    fx.load(PTR, current, operation::LINK),
                    fx.b.ins().umin(earliest, due),
                    fx.int(types::I8, 1),
                ]
            },
            |_| vec![current, earliest, any],
        );
        (present, next)
    });
    [found[2], found[1]]
}

/// Whether a domain is `outer` or nested in it.
pub fn within(fx: &mut Fx, inner: Value, outer: Value) -> Value {
    let found = fx.repeat(&[inner], |fx, state| {
        let current = state[0];
        let same = fx.b.ins().icmp(IntCC::Equal, current, outer);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, current, 0);
        let parent = fx.choose(
            present,
            &[PTR],
            |fx| vec![fx.load(PTR, current, domain::PARENT)],
            |fx| vec![fx.ptr(0)],
        )[0];
        let has_parent = fx.b.ins().icmp_imm_s(IntCC::NotEqual, parent, 0);
        let differ = fx.b.ins().bxor_imm_s(same, 1);
        let more = fx.b.ins().band(differ, has_parent);
        let next = fx.b.ins().select(same, current, parent);
        (more, vec![next])
    })[0];
    fx.b.ins().icmp(IntCC::Equal, found, outer)
}

/// Whether a domain, or zero for none, ends by settlement when it is abandoned: whether it is
/// nested in another.
pub fn settles(fx: &mut Fx, domain: Value) -> Value {
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, domain, 0);
    let parent = fx.choose(
        present,
        &[PTR],
        |fx| vec![fx.load(PTR, domain, domain::PARENT)],
        |fx| vec![fx.ptr(0)],
    )[0];
    fx.b.ins().icmp_imm_s(IntCC::NotEqual, parent, 0)
}

/// Whether a domain is nested in `outer`, `outer` itself excluded.
pub fn nested_in(fx: &mut Fx, inner: Value, outer: Value) -> Value {
    let differ = fx.b.ins().icmp(IntCC::NotEqual, inner, outer);
    let inside = within(fx, inner, outer);
    fx.b.ins().band(differ, inside)
}

/// The domain of the running task, the process domain outside a task.
pub fn current_domain(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let task = current_task(lo, fx);
    let state_address = lo.state(fx);
    let process = fx.load(PTR, state_address, state::PROCESS);
    let inside = fx.b.ins().icmp_imm_s(IntCC::NotEqual, task, 0);
    fx.choose(
        inside,
        &[PTR],
        |fx| vec![fx.load(PTR, task, task::DOMAIN)],
        |_| vec![process],
    )[0]
}

/// The symbol of the table of task entries whose own `limits stack N` passes the default task
/// stack: their count, then each entry's code address and N.
const ENTRY_STACKS: &str = "_NSentry_stacks";

impl Lowering<'_, '_> {
    /// Records the code of a task entry with its own `limits stack N`, and the stack the extended
    /// state its glue owns takes, when that passes the default task stack.
    pub fn entry_stack(&mut self, code: FuncId, own: Option<u64>) {
        let owned = self.owned_stack();
        if let Some(stack) = own
            .map(|stack| stack + owned)
            .filter(|stack| *stack > STACK)
            && !self.entry_stacks.contains(&(code, stack))
        {
            self.entry_stacks.push((code, stack));
        }
    }

    /// Records a task entry written at `span` of `item`, once, with the stack its task gets: its
    /// own `limits stack N`, or the default task stack.
    pub fn task(&mut self, function: FuncId, item: ItemId, span: Span, own: Option<u64>) {
        if !self.tasks.iter().any(|task| task.function == function) {
            self.tasks.push(stack::Task {
                function,
                at: stack::At { item, span },
                stack: own.unwrap_or(STACK),
            });
        }
    }
}

impl Lowering<'_, '_> {
    /// The data object of the image's routine reserve, declared once and defined when lowering
    /// finishes.
    fn routine_reserve(&mut self) -> DataId {
        if let Some(id) = self.routine_reserve {
            return id;
        }
        let id = self
            .module
            .declare_data(RESERVE, Linkage::Local, false, false)
            .expect("the routine reserve");
        self.routine_reserve = Some(id);
        id
    }

    /// Defines the routine reserve once every function is lowered, when a routine reads it: the
    /// reserve its frames bound, or else the fixed routine reserve, with a call of a policy hook
    /// on a kernel. Gives for a bundle the most its glues use beside the usable part of a task's
    /// stack, each call of a support routine counted as a stub's, or else the fixed routine
    /// reserve; zero for another image.
    pub fn finish_reserve(&mut self) -> u64 {
        let families = self.families();
        if self.imports() {
            let glues: Vec<FuncId> = families.values().flatten().copied().collect();
            return stack::routine_use(&self.frames, &families, 0, &glues)
                .unwrap_or(ROUTINE_RESERVE);
        }
        let Some(id) = self.routine_reserve else {
            return 0;
        };
        let fixed = match self.kernel() {
            true => ROUTINE_RESERVE + HOOK_STACK,
            false => ROUTINE_RESERVE,
        };
        let (own, call) = self.bounded_reserve(&families).unwrap_or((fixed, fixed));
        let mut bytes = own.to_le_bytes().to_vec();
        bytes.extend_from_slice(&call.to_le_bytes());
        let mut description = DataDescription::new();
        description.define(bytes.into_boxed_slice());
        description.set_align(8);
        self.module
            .define_data(id, &description)
            .expect("the routine reserve");
        0
    }

    /// The routine reserve the frames of every function lowered bound, and the most a call of a
    /// support routine uses from code outside them or, in a kernel exporting them, from a
    /// bundle: the reserve holds the most the start of a task uses beside its usable part, each
    /// call of code the usable part holds using that call, and on a kernel taking interrupts, a
    /// seam frame and the most its preemption glue, or the trap an exception makes, uses, or in an
    /// isolated space the most its fault routine uses below where a thread faulted. None when a
    /// support routine reaches an unbounded call site.
    fn bounded_reserve(
        &self,
        families: &HashMap<stack::Family, Vec<FuncId>>,
    ) -> Option<(u64, u64)> {
        let defined: HashSet<FuncId> = self.routines.values().copied().collect();
        let mut roots: Vec<FuncId> = (self.frames.iter())
            .filter(|frame| !defined.contains(&frame.function))
            .flat_map(|frame| &frame.sites)
            .filter_map(|site| match &site.kind {
                stack::Kind::Routine(routine) | stack::Kind::Moves { routine, .. } => {
                    Some(*routine)
                }
                _ => None,
            })
            .collect();
        if self.exports() {
            roots.extend(
                load::ROUTINES
                    .iter()
                    .filter_map(|routine| self.routines.get(routine)),
            );
        }
        let call = stack::routine_use(&self.frames, families, 0, &roots)?;
        let start: Vec<FuncId> = self
            .routines
            .get(&Routine::TaskStart)
            .into_iter()
            .copied()
            .collect();
        let started = stack::routine_use(&self.frames, families, call, &start)?;
        let preempted = match (self.preemption, self.fault_routine) {
            (Some(glue), _) => {
                let mut preempting = vec![glue];
                preempting.extend(self.routines.get(&Routine::TrapRaise));
                SEAM_FRAME + stack::routine_use(&self.frames, families, 0, &preempting)?
            }
            (None, Some(fault)) => {
                super::space::FAULT_GAP + stack::routine_use(&self.frames, families, 0, &[fault])?
            }
            (None, None) => 0,
        };
        Some((call.max(started) + preempted, call))
    }
}

/// Defines the table of task entries' own stacks, which the image's line tables point at.
pub fn emit_entry_stacks(lo: &mut Lowering) -> DataId {
    let id = lo
        .module
        .declare_data(ENTRY_STACKS, Linkage::Local, false, false)
        .expect("the entry stacks table");
    let mut bytes = (lo.entry_stacks.len() as u64).to_le_bytes().to_vec();
    let mut description = DataDescription::new();
    let mut relocations = Vec::new();
    for (index, (code, stack)) in lo.entry_stacks.iter().enumerate() {
        relocations.push((8 + 16 * index as u32, *code));
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&stack.to_le_bytes());
    }
    description.define(bytes.into_boxed_slice());
    description.set_align(8);
    for (offset, code) in relocations {
        let reference = lo.module.declare_func_in_data(code, &mut description);
        description.write_function_addr(offset, reference);
    }
    lo.module
        .define_data(id, &description)
        .expect("the entry stacks table");
    id
}

/// The usable stack a task entry's own `limits stack N` needs, when its code is in the table of
/// such entries of the image, or a bundle's kernel, or of a bundle loaded after it, or `usable`.
fn own_stack(lo: &mut Lowering, fx: &mut Fx, code: Value, usable: Value) -> Value {
    let head = lo.line_head(fx);
    let found = fx.repeat(&[head, usable], |fx, state| {
        let (tables, size) = (state[0], state[1]);
        let table = fx.load(PTR, tables, lines::ENTRY_STACKS);
        let size = own_stack_in(fx, table, code, size);
        let next = fx.load(PTR, tables, lines::NEXT);
        let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
        (more, vec![next, size])
    });
    found[1]
}

/// The larger of `usable` and the stack a table of task entries' own stacks gives `code`.
fn own_stack_in(fx: &mut Fx, table: Value, code: Value, usable: Value) -> Value {
    let count = fx.load(PTR, table, 0);
    let any = fx.b.ins().icmp_imm_s(IntCC::NotEqual, count, 0);
    fx.choose(
        any,
        &[PTR],
        |fx| {
            let zero = fx.ptr(0);
            let found = fx.repeat(&[zero, usable], |fx, state| {
                let (index, size) = (state[0], state[1]);
                let offset = fx.b.ins().imul_imm_s(index, 16);
                let record = fx.b.ins().iadd(table, offset);
                let entry = fx.load(PTR, record, 8);
                let stack = fx.load(PTR, record, 16);
                let same = fx.b.ins().icmp(IntCC::Equal, entry, code);
                let larger = fx.b.ins().umax(size, stack);
                let size = fx.b.ins().select(same, larger, size);
                let next = fx.b.ins().iadd_imm_s(index, 1);
                let more = fx.b.ins().icmp(IntCC::UnsignedLessThan, next, count);
                (more, vec![next, size])
            });
            vec![found[1]]
        },
        |_| vec![usable],
    )[0]
}

/// `Spawn(glue, code, env, extra, stack, cell, domain, region)`: a new task record with
/// `extra` bytes after it for the entry's result and failure, and a stack of `stack` usable
/// bytes, or of the larger stack the entry's own `limits stack N` needs, with the routine
/// reserve and any guard region, drawn through a cell for a domain, or mapped for the zero
/// cell; zero when the record or the stack cannot be drawn. The task starts with the running task's header
/// and joins the list of live tasks.
fn spawn(lo: &mut Lowering, fx: &mut Fx) {
    let params = fx.entry();
    let refuse = |fx: &mut Fx| {
        let zero = fx.ptr(0);
        fx.b.ins().return_(&[zero]);
    };
    let (glue, code, env, extra) = (params[0], params[1], params[2], params[3]);
    let (cell, domain, region) = (params[5], params[6], params[7]);
    let huge =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThan, params[4], MOST_STACK);
    fx.when(huge, refuse);
    let usable = own_stack(lo, fx, code, params[4]);
    let size = fx.b.ins().iadd_imm_s(extra, task::SIZE as i64);
    let record = lo.record_alloc(fx, size);
    let failed = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
    fx.when(failed, refuse);
    let reserve = reserve(lo, fx);
    let length = fx.b.ins().iadd(usable, reserve);
    let length = fx.b.ins().iadd_imm_s(length, (guard(lo) + 15) as i64);
    let length = fx.b.ins().band_imm_s(length, -16);
    let stack = segments::draw(lo, fx, cell, domain, length, true);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, stack, 0);
    fx.when(missing, |fx| {
        lo.record_free(fx, record);
        refuse(fx);
    });
    fx.store(stack, record, task::STACK);
    fx.store(length, record, task::STACK_SIZE);
    fx.store(cell, record, task::STACK_CELL);
    let guard = fx.b.ins().iadd_imm_s(stack, guard(lo) as i64);
    fx.store(guard, record, task::GUARD);
    let limit = fx.b.ins().iadd(guard, reserve);
    fx.store(limit, record, task::LIMIT);
    let top = fx.b.ins().iadd(stack, length);
    fx.store(top, record, task::TOP);
    // The initial stack pointer of the task's first run, which its switch restores: aligned to
    // 16 bytes, which the start routine is entered with on AArch64, and on x86_64 eight below
    // that, over a zeroed return slot, so the start routine is entered as a call leaves the
    // stack.
    let zero = fx.ptr(0);
    let top = fx.b.ins().iadd(stack, length);
    let top = if lo.ck.db.target.arch() == Some(crate::workspace::Arch::Aarch64) {
        top
    } else {
        let top = fx.b.ins().iadd_imm_s(top, -8);
        fx.store(zero, top, 0);
        top
    };
    fx.store(top, record, task::CONTEXT);
    fx.store(zero, record, task::CONTEXT + 8);
    let start = lo.routine(Routine::TaskStart);
    let start = lo.func_ref(fx, start);
    let start = fx.b.ins().func_addr(PTR, start);
    fx.store(start, record, task::CONTEXT + 16);
    fx.store(glue, record, task::GLUE);
    fx.store(code, record, task::CODE);
    fx.store(env, record, task::ENV);
    let storage = fx.b.ins().iadd_imm_s(record, task::SIZE as i64);
    fx.store(storage, record, task::RESULT);
    fx.store(storage, record, task::FAILURE);
    fx.store(domain, record, task::DOMAIN);
    let tasks = fx.offset(domain, domain::TASKS);
    let one = fx.ptr(1);
    fetch_add(fx, tasks, one);
    fx.store(region, record, task::REGION);
    let header = fx.offset(record, task::HEADER);
    inherit_header(lo, fx, header);
    let new = fx.int(types::I32, run::NEW);
    fx.store(new, record, task::STATE);
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::TASKS_LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let head = fx.load(PTR, state_address, state::TASKS);
    fx.store(head, record, task::ALL_NEXT);
    let has_head = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
    fx.when(has_head, |fx| fx.store(record, head, task::ALL_PREVIOUS));
    fx.store(record, state_address, state::TASKS);
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    fx.b.ins().return_(&[record]);
}

/// The first code a task runs, on its own stack, with maskable interrupts enabled on a kernel:
/// its glue, then its end, then it leaves the list of live tasks and switches away for the last
/// time.
fn task_start(lo: &mut Lowering, fx: &mut Fx) {
    let params = fx.entry();
    let record = params[0];
    if lo.on_cpus() {
        lo.call_stub(fx, Stub::Sti, &[]);
    }
    if lo.windows() {
        host::windows::enter_task_stack(lo, fx, record);
    }
    let mut signature = Signature::new(CALL_CONV);
    signature.params.push(AbiParam::new(PTR));
    let signature = fx.b.import_signature(signature);
    let glue = fx.load(PTR, record, task::GLUE);
    let call = fx.b.ins().call_indirect(signature, glue, &[record]);
    fx.classify(call, stack::Kind::Glues(stack::Family::Task));
    let end = fx.load(PTR, record, task::END);
    let has_end = fx.b.ins().icmp_imm_s(IntCC::NotEqual, end, 0);
    fx.when(has_end, |fx| {
        let call = fx.b.ins().call_indirect(signature, end, &[record]);
        fx.classify(call, stack::Kind::Glues(stack::Family::End));
    });
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::TASKS_LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let next = fx.load(PTR, record, task::ALL_NEXT);
    let previous = fx.load(PTR, record, task::ALL_PREVIOUS);
    let has_previous = fx.b.ins().icmp_imm_s(IntCC::NotEqual, previous, 0);
    fx.choose(
        has_previous,
        &[],
        |fx| {
            fx.store(next, previous, task::ALL_NEXT);
            Vec::new()
        },
        |fx| {
            fx.store(next, state_address, state::TASKS);
            Vec::new()
        },
    );
    let has_next = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
    fx.when(has_next, |fx| fx.store(previous, next, task::ALL_PREVIOUS));
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    let ended = fx.int(types::I32, run::ENDED);
    let word = fx.offset(record, task::STATE);
    fx.atomic_store(ended, word);
    switch_out(lo, fx, record);
    fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
}

/// Switches from the running task to its thread's scheduler; on a kernel, with maskable
/// interrupts disabled, so that its task stays on the CPU whose scheduler it switches to.
fn switch_out(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    if lo.on_cpus() {
        lo.call_stub(fx, Stub::Cli, &[]);
    }
    let thread = lo.thread(fx);
    let scheduler = fx.offset(thread, thread::CONTEXT);
    let context = fx.offset(record, task::CONTEXT);
    lo.switch_stacks(fx, context, scheduler, record);
}

/// Switches the running kernel task, which an interrupt preempted, away from its CPU: it becomes
/// ready again once its registers are saved, keeping a wake it was notified of, and resumes
/// through the seam that preempted it. A task interrupted while it switches away for another
/// reason, parking or ending, stays as it is.
pub fn yield_preempted(lo: &mut Lowering, fx: &mut Fx) {
    let record = current_task(lo, fx);
    let word = fx.offset(record, task::STATE);
    let seen =
        fx.b.ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), word);
    let was_running = fx.b.ins().icmp_imm_s(IntCC::Equal, seen, run::RUNNING);
    let was_notified = fx.b.ins().icmp_imm_s(IntCC::Equal, seen, run::NOTIFIED);
    let yields = fx.b.ins().bor(was_running, was_notified);
    fx.when(yields, |fx| {
        let one = fx.ptr(1);
        fx.store(one, record, task::PREEMPTED);
        switch_out(lo, fx, record);
    });
}

/// Suspends the running task until a wake, unless one came since it last ran; a kernel task
/// resumes with maskable interrupts enabled.
fn park(lo: &mut Lowering, fx: &mut Fx) {
    let record = current_task(lo, fx);
    let word = fx.offset(record, task::STATE);
    let running = fx.int(types::I32, run::RUNNING);
    let parking = fx.int(types::I32, run::PARKING);
    let previous =
        fx.b.ins()
            .atomic_cas(MemFlagsData::trusted(), word, running, parking);
    let parked = fx.b.ins().icmp(IntCC::Equal, previous, running);
    fx.choose_in(
        lo,
        parked,
        &[],
        |lo, fx| {
            switch_out(lo, fx, record);
            if lo.on_cpus() {
                lo.call_stub(fx, Stub::Sti, &[]);
            }
            Vec::new()
        },
        |_, fx| {
            fx.atomic_store(running, word);
            Vec::new()
        },
    );
}

/// Makes a task ready: a new or parked one joins the run queue, a running or parking one is
/// notified, and so is a preempted kernel task.
pub fn wake(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let readied = wake_state(lo, fx, record);
    fx.when(readied, |fx| push_ready(lo, fx, record));
}

/// Gives a task the state a wake leaves it in: ready for a new or parked one, notified for a
/// running or parking one and for a preempted kernel task; gives whether it made the task ready,
/// which then runs only once `push_ready` admits it.
fn wake_state(lo: &Lowering, fx: &mut Fx, record: Value) -> Value {
    let word = fx.offset(record, task::STATE);
    let notified = fx.int(types::I32, run::NOTIFIED);
    let ready = fx.int(types::I32, run::READY);
    let none = fx.int(types::I8, 0);
    fx.repeat(&[none], |fx, _| {
        let current =
            fx.b.ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), word);
        let is_new = fx.b.ins().icmp_imm_s(IntCC::Equal, current, run::NEW);
        let is_parked = fx.b.ins().icmp_imm_s(IntCC::Equal, current, run::PARKED);
        let is_parked = fx.b.ins().bor(is_new, is_parked);
        let is_awake = fx.b.ins().icmp_imm_s(IntCC::Equal, current, run::RUNNING);
        let is_parking = fx.b.ins().icmp_imm_s(IntCC::Equal, current, run::PARKING);
        let mut notify = fx.b.ins().bor(is_awake, is_parking);
        let mut target = fx.b.ins().select(is_parked, ready, notified);
        if lo.on_cpus() {
            let is_preempted = fx.b.ins().icmp_imm_s(IntCC::Equal, current, run::PREEMPTED);
            notify = fx.b.ins().bor(notify, is_preempted);
            let kept = fx.int(types::I32, run::PREEMPTED_NOTIFIED);
            target = fx.b.ins().select(is_preempted, kept, target);
        }
        let acting = fx.b.ins().bor(is_parked, notify);
        let outcome = fx.choose(
            acting,
            &[types::I8, types::I8],
            |fx| {
                let seen =
                    fx.b.ins()
                        .atomic_cas(MemFlagsData::trusted(), word, current, target);
                let done = fx.b.ins().icmp(IntCC::Equal, seen, current);
                let readied = fx.b.ins().band(done, is_parked);
                let retry = fx.b.ins().bxor_imm_s(done, 1);
                vec![retry, readied]
            },
            |fx| {
                let settled = fx.int(types::I8, 0);
                vec![settled, settled]
            },
        );
        (outcome[0], vec![outcome[1]])
    })[0]
}

/// Makes a task just spawned ready; the spawn is a scheduling point of the running task.
pub fn spawned(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    lo.call_routine(fx, Routine::Wake, &[record]);
    super::seeded::scheduling_point(lo, fx);
}

/// Makes a ready task run once its serial executor's turn admits it.
pub fn push_ready(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    lo.call_routine(fx, Routine::Ready, &[record]);
}

/// Appends a ready task to the run queue, waking an idle executor thread; on a kernel, places it
/// on a CPU's queue.
fn enqueue(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    if lo.seeded() {
        super::seeded::push_ready(lo, fx, record);
        return;
    }
    if lo.on_cpus() {
        lo.kernel_enqueue(fx, record);
        return;
    }
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::QUEUE_LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let zero = fx.ptr(0);
    fx.store(zero, record, task::NEXT);
    let tail = fx.load(PTR, state_address, state::READY_TAIL);
    let has_tail = fx.b.ins().icmp_imm_s(IntCC::NotEqual, tail, 0);
    fx.choose(
        has_tail,
        &[],
        |fx| {
            fx.store(record, tail, task::NEXT);
            Vec::new()
        },
        |fx| {
            fx.store(record, state_address, state::READY_HEAD);
            Vec::new()
        },
    );
    fx.store(record, state_address, state::READY_TAIL);
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    system::wake_idle(lo, fx);
}

/// Takes the first ready task, zero when none, waking an idle executor thread when another task
/// remains ready: where the executor threads share the system queue wakes arrive on, the running
/// thread may have taken the wake meant for an idle one.
pub fn pop_ready(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::QUEUE_LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let head = fx.load(PTR, state_address, state::READY_HEAD);
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
    fx.when(present, |fx| {
        let next = fx.load(PTR, head, task::NEXT);
        fx.store(next, state_address, state::READY_HEAD);
        let last = fx.b.ins().icmp_imm_s(IntCC::Equal, next, 0);
        fx.when(last, |fx| {
            let zero = fx.ptr(0);
            fx.store(zero, state_address, state::READY_TAIL);
        });
    });
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    let rest = fx.offset(state_address, state::READY_HEAD);
    let rest = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), rest);
    let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, rest, 0);
    let more = fx.b.ins().band(present, more);
    fx.when(more, |fx| system::wake_idle(lo, fx));
    head
}

/// The scheduler of an executor thread: runs ready tasks, handling the completions on its ring
/// between them, and waits for a completion when no task is ready; the seeded scheduler
/// chooses each task it runs and advances its virtual clock instead of waiting, a kernel's CPU
/// takes its tasks from its own queue or steals them, idling as its policy says, and an isolated
/// space's thread first settles its clock. Never returns.
fn schedule(lo: &mut Lowering, fx: &mut Fx) {
    fx.entry();
    let header = fx.block();
    fx.b.ins().jump(header, &[]);
    fx.b.switch_to_block(header);
    if lo.on_cpus() {
        lo.call_stub(fx, Stub::Cli, &[]);
    }
    if lo.user() && !lo.seeded() {
        super::space::settle(lo, fx);
    }
    let record = match (lo.seeded(), lo.on_cpus()) {
        (true, _) => super::seeded::pick(lo, fx),
        (false, true) => lo.kernel_pick(fx),
        (false, false) => pop_ready(lo, fx),
    };
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
    fx.choose_in(
        lo,
        present,
        &[],
        |lo, fx| {
            run_task(lo, fx, record);
            lo.reap(fx);
            Vec::new()
        },
        |lo, fx| {
            match (lo.seeded(), lo.on_cpus()) {
                (true, _) => super::seeded::idle(lo, fx),
                (false, true) => lo.kernel_idle(fx),
                (false, false) => system::idle(lo, fx),
            }
            Vec::new()
        },
    );
    fx.b.ins().jump(header, &[]);
    let after = fx.block();
    fx.b.switch_to_block(after);
    fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
}

/// Switches to a ready task until it parks or ends, then settles its state; an ended task's
/// stack returns. A task asked to stop is not switched to, and one that parks or is notified
/// while asked to stop, or that traps, becomes stopped. A task that parks, ends or stops passes
/// on its serial executor's turn.
fn run_task(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let word = fx.offset(record, task::STATE);
    let asked = stop_asked(fx, record);
    fx.choose_in(
        lo,
        asked,
        &[],
        |lo, fx| {
            lo.call_routine(fx, Routine::Turn, &[record]);
            let domain = fx.load(PTR, record, task::DOMAIN);
            count_out(lo, fx, domain);
            let stopped = fx.int(types::I32, run::STOPPED);
            fx.atomic_store(stopped, word);
            Vec::new()
        },
        |lo, fx| {
            switch_in(lo, fx, record);
            Vec::new()
        },
    );
}

/// Runs a task on the executor thread until it switches away, on a machine target other than an
/// isolated space, whose tasks share its thread's, with the extended state it owns, charging the
/// time it ran, then settles its state; an isolated space names the task's account to its kernel
/// as it reads the clock the task starts at.
fn switch_in(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let word = fx.offset(record, task::STATE);
    let thread = lo.thread(fx);
    let running = fx.int(types::I32, run::RUNNING);
    if lo.on_cpus() {
        // A task woken since it was preempted resumes notified, so that its next park returns.
        let before = fx.b.ins().atomic_rmw(
            types::I32,
            MemFlagsData::trusted(),
            AtomicRmwOp::Xchg,
            word,
            running,
        );
        let kept =
            fx.b.ins()
                .icmp_imm_s(IntCC::Equal, before, run::PREEMPTED_NOTIFIED);
        fx.when(kept, |fx| {
            let notified = fx.int(types::I32, run::NOTIFIED);
            fx.atomic_store(notified, word);
        });
    } else {
        fx.atomic_store(running, word);
    }
    fx.store(record, thread, thread::CURRENT);
    fx.store(thread, record, task::THREAD);
    let started = match (lo.seeded(), lo.user()) {
        (true, _) => None,
        (false, true) => Some(super::space::switched(lo, fx, record)),
        (false, false) => Some(lo.now_ns(fx)),
    };
    if lo.on_cpus() {
        lo.kernel_switch_in(fx, record, started.expect("the time a kernel task starts"));
    }
    let owners = lo.machine() && !lo.user();
    if owners {
        lo.extended_in(fx, record);
    }
    let scheduler = fx.offset(thread, thread::CONTEXT);
    let context = fx.offset(record, task::CONTEXT);
    if lo.on_cpus() {
        let zero = fx.ptr(0);
        fx.store(zero, record, task::PREEMPTED);
    }
    lo.switch_stacks(fx, scheduler, context, record);
    if owners {
        lo.extended_out(fx, record);
    }
    if lo.on_cpus() {
        lo.kernel_switch_out(fx);
    }
    if let Some(started) = started {
        let ended = lo.now_ns(fx);
        let ran = fx.b.ins().isub(ended, started);
        charge(lo, fx, record, ran);
    }
    let thread = lo.thread(fx);
    let zero = fx.ptr(0);
    fx.store(zero, thread, thread::CURRENT);
    let state_now =
        fx.b.ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), word);
    let ended = fx.b.ins().icmp_imm_s(IntCC::Equal, state_now, run::ENDED);
    let trapped =
        fx.b.ins()
            .icmp_imm_s(IntCC::Equal, state_now, run::STOPPING);
    let asked = stop_asked(fx, record);
    let not_ended = fx.b.ins().bxor_imm_s(ended, 1);
    let asked = fx.b.ins().band(asked, not_ended);
    let stops = fx.b.ins().bor(trapped, asked);
    fx.choose_in(
        lo,
        stops,
        &[],
        |lo, fx| {
            lo.call_routine(fx, Routine::Turn, &[record]);
            let domain = fx.load(PTR, record, task::DOMAIN);
            count_out(lo, fx, domain);
            let stopped = fx.int(types::I32, run::STOPPED);
            fx.atomic_store(stopped, word);
            Vec::new()
        },
        |lo, fx| {
            if !lo.on_cpus() {
                settle_away(lo, fx, record, word, state_now, ended);
                return Vec::new();
            }
            let preempted = fx.load(PTR, record, task::PREEMPTED);
            let preempted = fx.b.ins().icmp_imm_s(IntCC::NotEqual, preempted, 0);
            fx.choose_in(
                lo,
                preempted,
                &[],
                |lo, fx| {
                    requeue_preempted(lo, fx, record, word);
                    Vec::new()
                },
                |lo, fx| {
                    settle_away(lo, fx, record, word, state_now, ended);
                    Vec::new()
                },
            );
            Vec::new()
        },
    );
}

/// Settles the state of a task that switched away without being preempted: one notified was
/// woken after it parked, and keeps its serial executor's turn, while one parking passes it on
/// before it is parked, so a wake once parked finds the turn passed; one ended returns its stack
/// and runs its done glue before it is counted out.
fn settle_away(
    lo: &mut Lowering,
    fx: &mut Fx,
    record: Value,
    word: Value,
    state_now: Value,
    ended: Value,
) {
    let parking = fx.b.ins().icmp_imm_s(IntCC::Equal, state_now, run::PARKING);
    let ending = fx.b.ins().bor(parking, ended);
    fx.when(ending, |fx| {
        lo.call_routine(fx, Routine::Turn, &[record]);
    });
    let notified =
        fx.b.ins()
            .icmp_imm_s(IntCC::Equal, state_now, run::NOTIFIED);
    let parking = fx.b.ins().bor(parking, notified);
    fx.when(parking, |fx| {
        let parking = fx.int(types::I32, run::PARKING);
        let parked = fx.int(types::I32, run::PARKED);
        let seen =
            fx.b.ins()
                .atomic_cas(MemFlagsData::trusted(), word, parking, parked);
        let notified = fx.b.ins().icmp(IntCC::NotEqual, seen, parking);
        fx.when(notified, |fx| {
            let ready = fx.int(types::I32, run::READY);
            fx.atomic_store(ready, word);
            push_ready(lo, fx, record);
        });
    });
    fx.when(ended, |fx| {
        release_stack(lo, fx, record);
        let domain = fx.load(PTR, record, task::DOMAIN);
        let done = fx.load(PTR, record, task::DONE);
        let has_done = fx.b.ins().icmp_imm_s(IntCC::NotEqual, done, 0);
        fx.when(has_done, |fx| {
            let mut signature = Signature::new(CALL_CONV);
            signature.params.push(AbiParam::new(PTR));
            let signature = fx.b.import_signature(signature);
            let call = fx.b.ins().call_indirect(signature, done, &[record]);
            fx.classify(call, stack::Kind::Glues(stack::Family::Done));
        });
        count_out(lo, fx, domain);
    });
}

/// Requeues a preempted kernel task, which keeps its serial executor's turn, as notified when a
/// wake reached it since it last ran.
fn requeue_preempted(lo: &mut Lowering, fx: &mut Fx, record: Value, word: Value) {
    let running = fx.int(types::I32, run::RUNNING);
    let preempted = fx.int(types::I32, run::PREEMPTED);
    let seen =
        fx.b.ins()
            .atomic_cas(MemFlagsData::trusted(), word, running, preempted);
    let notified = fx.b.ins().icmp(IntCC::NotEqual, seen, running);
    fx.when(notified, |fx| {
        let kept = fx.int(types::I32, run::PREEMPTED_NOTIFIED);
        fx.atomic_store(kept, word);
    });
    push_ready(lo, fx, record);
}

/// Counts a task that ended or stopped out of its domain's tasks, the last its thread does for
/// it, waking the task waiting for the domain to end once none remains.
fn count_out(lo: &mut Lowering, fx: &mut Fx, domain: Value) {
    let lock = fx.offset(domain, domain::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let tasks = fx.offset(domain, domain::TASKS);
    let less = fx.int(PTR, -1);
    let before = fetch_add(fx, tasks, less);
    let last = fx.b.ins().icmp_imm_s(IntCC::Equal, before, 1);
    let waiter = fx.load(PTR, domain, domain::WAITER);
    let waits = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
    let wakes = fx.b.ins().band(last, waits);
    fx.when(wakes, |fx| {
        lo.call_routine(fx, Routine::Wake, &[waiter]);
    });
    lo.call_routine(fx, Routine::Unlock, &[lock]);
}

/// Adds `ns` to the time a task ran and to the time its executor's entry and each entry that
/// entry derives from account, while the executor's handle is live; a task started outside any
/// executor records the zero handle.
fn charge(lo: &mut Lowering, fx: &mut Fx, record: Value, ns: Value) {
    let ran = fx.load(PTR, record, task::RAN);
    let ran = fx.b.ins().iadd(ran, ns);
    fx.store(ran, record, task::RAN);
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let handle = fx.load(PTR, record, task::EXECUTOR);
    let live = tables::live_entry(lo, fx, handle);
    let started = fx.b.ins().icmp_imm_s(IntCC::NotEqual, handle, 0);
    let zero = fx.ptr(0);
    let first = fx.b.ins().select(started, live, zero);
    fx.repeat(&[first], |fx, state| {
        let entry = state[0];
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, entry, 0);
        let next = fx.choose_in(
            lo,
            present,
            &[PTR],
            |lo, fx| {
                let used = fx.load(PTR, entry, tables::entry::USED);
                let used = fx.b.ins().iadd(used, ns);
                fx.store(used, entry, tables::entry::USED);
                let source = fx.load(types::I32, entry, tables::entry::SOURCE);
                let source = fx.b.ins().uextend(PTR, source);
                let derived = fx.b.ins().icmp_imm_s(IntCC::NotEqual, source, 0);
                let index = fx.b.ins().iadd_imm_s(source, -1);
                let parent = tables::entry_at(lo, fx, index);
                let zero = fx.ptr(0);
                vec![fx.b.ins().select(derived, parent, zero)]
            },
            |_, fx| vec![fx.ptr(0)],
        )[0];
        (present, vec![next])
    });
    lo.call_routine(fx, Routine::Unlock, &[lock]);
}

/// Whether the abandoning of a task's domain asks it to stop.
pub fn stop_asked(fx: &mut Fx, record: Value) -> Value {
    let word = fx.offset(record, task::STOP);
    let asked =
        fx.b.ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), word);
    fx.b.ins().icmp_imm_s(IntCC::NotEqual, asked, 0)
}

/// Switches the running task away for the last time, as stopped: its thread never resumes it.
pub fn stop_running(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let stopping = fx.int(types::I32, run::STOPPING);
    let word = fx.offset(record, task::STATE);
    fx.atomic_store(stopping, word);
    switch_out(lo, fx, record);
    fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
}

/// Returns an ended task's stack and the segments a trap left it on: unmapped, or freed through
/// its cell.
pub fn release_stack(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let stack = fx.load(PTR, record, task::STACK);
    let cell = fx.load(PTR, record, task::STACK_CELL);
    let length = fx.load(PTR, record, task::STACK_SIZE);
    segments::give_back(lo, fx, cell, stack, length, true);
    segments::release(lo, fx, record);
}

/// `IoSubmit(entry)`: submits an io_uring entry from the running task and parks until its
/// completion. A call cancelled when it starts submits nothing; one cancelled while the
/// operation is in flight cancels it and waits for the acknowledgement. Gives whether the call
/// failed with cancellation, and the completion's result.
fn io_submit(lo: &mut Lowering, fx: &mut Fx) {
    let params = fx.entry();
    let entry = params[0];
    let record = current_task(lo, fx);
    let region = fx.load(PTR, record, task::REGION);
    let cancelled = origin(fx, region);
    let cancelled = fx.b.ins().icmp_imm_s(IntCC::NotEqual, cancelled, 0);
    fx.when(cancelled, |fx| {
        let yes = fx.int(types::I8, 1);
        let zero = fx.int(types::I32, 0);
        fx.b.ins().return_(&[yes, zero]);
    });
    let op = fx.slot(operation::SIZE, 8);
    let zero = fx.ptr(0);
    let size = fx.ptr(operation::SIZE);
    lo.call_routine(fx, Routine::Fill, &[op, zero, size]);
    fx.store(record, op, operation::TASK);
    host::linux::submit(lo, fx, entry, Some(op));
    let word = fx.offset(record, task::IO);
    fx.atomic_store(op, word);
    let cancelled = origin(fx, region);
    let cancelled = fx.b.ins().icmp_imm_s(IntCC::NotEqual, cancelled, 0);
    fx.when(cancelled, |fx| host::linux::cancel_operation(lo, fx, op));
    wait_delivered(lo, fx, op);
    release_io(lo, fx, word, op);
    let result = fx.load(types::I32, op, operation::RESULT);
    let refused = fx.b.ins().icmp_imm_s(IntCC::Equal, result, CANCELED);
    let cancelled = origin(fx, region);
    let cancelled = fx.b.ins().icmp_imm_s(IntCC::NotEqual, cancelled, 0);
    let failed = fx.b.ins().band(refused, cancelled);
    fx.b.ins().return_(&[failed, result]);
}

/// Clears the operation the running task waits on from the `IO` word of its record, once no
/// cancellation holds it claimed.
pub fn release_io(lo: &mut Lowering, fx: &mut Fx, word: Value, op: Value) {
    let zero = fx.ptr(0);
    fx.repeat(&[], |fx, _| {
        let seen =
            fx.b.ins()
                .atomic_cas(MemFlagsData::trusted(), word, op, zero);
        let claimed = fx.b.ins().icmp(IntCC::NotEqual, seen, op);
        fx.when(claimed, |fx| {
            lo.relax(fx);
        });
        (claimed, Vec::new())
    });
}

/// Delivers an operation's completion with its result, by its kind: a waiting task wakes, a
/// deadline that expired cancels its region and wakes the task disarming it, and a component's
/// delayed messages that are due enter its intake.
pub fn deliver(lo: &mut Lowering, fx: &mut Fx, op: Value, result: Value) {
    deliver_as(lo, fx, op, result, true);
}

/// Delivers an operation's cancelled completion, which expires no deadline.
pub fn deliver_cancelled(lo: &mut Lowering, fx: &mut Fx, op: Value) {
    let cancelled = fx.int(types::I32, CANCELED);
    deliver_as(lo, fx, op, cancelled, false);
}

/// Delivers an operation's completion with its result, an expired deadline's only when
/// `expires`.
fn deliver_as(lo: &mut Lowering, fx: &mut Fx, op: Value, result: Value, expires: bool) {
    let kind = fx.load(PTR, op, operation::KIND);
    let wait = fx.b.ins().icmp_imm_s(IntCC::Equal, kind, kind::WAIT);
    fx.when(wait, |fx| {
        fx.store(result, op, operation::RESULT);
        let waiting = fx.load(PTR, op, operation::TASK);
        set_done(fx, op, operation::COMPLETED);
        wake(lo, fx, waiting);
        set_done(fx, op, operation::DELIVERED);
    });
    let deadline = fx.b.ins().icmp_imm_s(IntCC::Equal, kind, kind::DEADLINE);
    fx.when(deadline, |fx| {
        set_done(fx, op, operation::COMPLETED);
        if expires {
            let expired = fx.b.ins().icmp_imm_s(IntCC::Equal, result, EXPIRED);
            fx.when(expired, |fx| {
                let region_record = fx.load(PTR, op, operation::TASK);
                lo.call_routine(fx, Routine::Cancel, &[region_record]);
            });
        }
        let waiter = fx.offset(op, operation::WAITER);
        let waiter = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), waiter);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
        fx.when(present, |fx| wake(lo, fx, waiter));
        set_done(fx, op, operation::DELIVERED);
    });
    let after = fx.b.ins().icmp_imm_s(IntCC::Equal, kind, kind::AFTER);
    fx.when(after, |fx| {
        super::super::supplied::tasks::components::timer_completed(lo, fx, op);
    });
}

/// Stores how far an operation's completion has been delivered.
fn set_done(fx: &mut Fx, op: Value, done: i64) {
    let word = fx.offset(op, operation::DONE);
    let done = fx.ptr(done as u64);
    fx.atomic_store(done, word);
}

/// Waits until an operation's completion has been delivered, the running task parking while it
/// has not arrived; on the seeded scheduler a completion queued is delivered at once.
pub fn wait_delivered(lo: &mut Lowering, fx: &mut Fx, op: Value) {
    let word = fx.offset(op, operation::DONE);
    fx.repeat(&[], |fx, _| {
        let done = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), word);
        let pending = fx.b.ins().icmp_imm_s(IntCC::Equal, done, 0);
        fx.when(pending, |fx| {
            lo.call_routine(fx, Routine::Park, &[]);
        });
        if lo.seeded() {
            let queued =
                fx.b.ins()
                    .icmp_imm_s(IntCC::Equal, done, operation::COMPLETED);
            fx.when(queued, |fx| super::seeded::reap(lo, fx));
        }
        let delivered =
            fx.b.ins()
                .icmp_imm_s(IntCC::Equal, done, operation::DELIVERED);
        (fx.b.ins().bxor_imm_s(delivered, 1), Vec::new())
    });
}

impl Lowering<'_, '_> {
    /// Arms a timer that expires `ns` nanoseconds from now: a timeout of the relative time it
    /// writes at `spec` on the running thread's ring, or a timer of the virtual clock on the
    /// seeded scheduler, of the kernel's clock on a kernel and of the monotonic clock the runtime
    /// keeps on a Windows or macOS target.
    pub fn arm_timer(&mut self, fx: &mut Fx, op: Value, ns: Value, spec: Value) {
        if self.seeded() {
            super::seeded::arm(self, fx, op, ns);
            return;
        }
        if self.kernel() {
            self.kernel_arm(fx, op, ns);
            return;
        }
        if self.keeps_timers() {
            self.call_routine(fx, Routine::TimerArm, &[op, ns]);
            return;
        }
        let billion = fx.ptr(1_000_000_000);
        let seconds = fx.b.ins().udiv(ns, billion);
        let nanoseconds = fx.b.ins().urem(ns, billion);
        fx.store(seconds, spec, 0);
        fx.store(nanoseconds, spec, 8);
        host::linux::submit_timeout(self, fx, op, spec);
    }

    /// Asks once for the cancellation of an operation whose record stays valid during the
    /// call; on the seeded scheduler and on a kernel, where every operation is a wait for a
    /// timer, one in flight completes cancelled at once.
    pub fn cancel_operation(&mut self, fx: &mut Fx, op: Value) {
        if self.seeded() {
            super::seeded::cancel(self, fx, op);
        } else if self.kernel() {
            self.kernel_cancel(fx, op);
        } else if self.windows() {
            host::windows::cancel_operation(self, fx, op);
        } else if self.macos() {
            host::macos::cancel_operation(self, fx, op);
        } else {
            host::linux::cancel_operation(self, fx, op);
        }
    }

    /// Delivers the completions that have arrived: those on the running thread's ring, on the
    /// completion port or on the kqueue, those the seeded scheduler queued, or the expiries of an
    /// isolated space's timers that are due; a kernel's waits end by wakes alone.
    pub fn reap(&mut self, fx: &mut Fx) {
        if self.seeded() {
            super::seeded::reap(self, fx);
        } else if self.user() {
            super::space::reap(self, fx);
        } else if self.windows() {
            host::windows::take_packets(self, fx, None);
        } else if self.macos() {
            host::macos::take_events(self, fx, None);
        } else if !self.kernel() {
            host::linux::reap(self, fx, None);
        }
    }

    /// The nanoseconds of the clock that delays count: the monotonic clock, the virtual clock
    /// on the seeded scheduler, or the kernel's clock; a kernel's and a Windows or macOS
    /// target's through `ClockNow`.
    pub fn now_ns(&mut self, fx: &mut Fx) -> Value {
        if self.seeded() {
            return super::seeded::now(self, fx);
        }
        match self.kernel() || self.keeps_timers() {
            true => self.call_routine(fx, Routine::ClockNow, &[])[0],
            false => self.platform_call(fx, "now_ns", &[]).result.scalar(),
        }
    }
}
