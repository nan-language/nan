//! An isolated space's runtime: its one executor thread, which runs in user mode over a boot
//! area its kernel maps as it is used, the system calls through which it reads its kernel's
//! clock, names the account of each task it switches to, waits for its first timer, its doorbell
//! or its kernel's orders and ends its jobs, its
//! start, which runs `nanos::isolated` as its first task, and its fault routine, in which its kernel resumes its
//! thread at an exception. A test image running alone in a space runs on such a runtime too,
//! writing its standard streams and ending with its exit status through its kernel.

use cranelift_codegen::ir::{
    AbiParam, InstBuilder, Signature, TrapCode, Value, condcodes::IntCC, types,
};
use cranelift_module::{FuncId, Linkage, Module};

use super::super::call::Invoked;
use super::super::data::Reserved;
use super::super::fx::{Fx, PTR};
use super::super::machine::{BOOT_STACK, Stub};
use super::super::stack::{At, Demand, Judged, Report};
use super::super::trap::{OPERAND_RECORD, kind_number};
use super::super::{CALL_CONV, Instance, Lowering, lines};
use super::system::unavailable_unless;
use super::tasks::{self, EXPIRED, kind, operation, thread};
use super::{Routine, state, tables};
use crate::check::ty::no_args;
use crate::nir::{Role, Span};

/// The numbers of the system calls the runtime makes: waiting until a deadline of the kernel's
/// clock, drawing and releasing pages of the boot area, reading the clock, invoking a capability
/// its kernel serves, telling how a job ended, naming the fault routine, and reading the clock
/// as it names the account of the task it switches to.
pub const WAIT: u64 = 1;
pub const DRAW: u64 = 2;
pub const RELEASE: u64 = 3;
pub const NOW: u64 = 5;
pub const INVOKE: u64 = 6;
pub const END: u64 = 11;
pub const FAULT: u64 = 12;
pub const SWITCH: u64 = 13;

/// How an `END` call tells a trap.
const TRAPPED: u64 = 2;

/// The symbols of the start routine, which the kernel enters with the addresses of the start record
/// and of the boot area, of the glue of the first task, and of the fault routine.
pub const START: &str = "_NSuser_start";
const MAIN: &str = "_NSuser_main";
const FAULT_ROUTINE: &str = "_NSuser_fault";

/// The most stack below a faulting thread's stack pointer that its kernel leaves above the fault
/// routine's frame.
pub const FAULT_GAP: u64 = 32;

/// The operation of the task waiting for its kernel's orders, zero when none waits.
pub const ORDERS: Reserved = Reserved {
    name: "_NSspace_orders",
    size: 8,
    align: 8,
};

/// What a `WAIT` call gives: that the doorbell rang, and that the kernel has orders.
const RUNG: i64 = 1;
const ORDERED: i64 = 2;

/// A call's results from `FAILURES` up are failures, as a `NOW` call's once the kernel's clock is
/// stale.
const FAILURES: i64 = -4096;

/// The runtime's clock: the latest reading of the kernel's clock, nonzero once a reading has
/// failed, and the handle of the clock the first task's grants hold plus one, zero before it is
/// minted and once it is revoked.
pub const CLOCK: Reserved = Reserved {
    name: "_NSspace_clock",
    size: 24,
    align: 8,
};
pub mod clock {
    pub const READING: u64 = 0;
    pub const FAILED: u64 = 8;
    pub const ROOT: u64 = 16;
}

/// The stack the start routine and the scheduler run on, and the boot area: the boot heap, then
/// the runtime tables, to a whole page.
pub const START_STACK: u64 = BOOT_STACK;
pub const BOOT_AREA: u64 = (super::super::machine::heap::SPACE_HEAP + super::system::TABLE_BYTES)
    .next_multiple_of(super::super::machine::memory::TABLE);

/// Makes a system call with up to six arguments, giving its result.
pub fn call(lo: &mut Lowering, fx: &mut Fx, number: u64, args: &[Value]) -> Value {
    let mut words: Vec<Value> = args.to_vec();
    while words.len() < 6 {
        words.push(fx.ptr(0));
    }
    words.push(fx.ptr(number));
    lo.call_stub(fx, Stub::Syscall, &words)[0]
}

/// The record of the runtime's one executor thread.
pub fn thread(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let state_address = lo.state(fx);
    let threads = fx.load(PTR, state_address, state::THREADS);
    fx.load(PTR, threads, 0)
}

/// The executor of `Init`: one thread, whose record it draws.
pub fn init(lo: &mut Lowering, fx: &mut Fx) {
    let state_address = lo.state(fx);
    let one = fx.ptr(1);
    fx.store(one, state_address, state::THREAD_COUNT);
    let word = fx.ptr(8);
    let threads = lo.record_alloc(fx, word);
    unavailable_unless(fx, threads);
    fx.store(threads, state_address, state::THREADS);
    let size = fx.ptr(thread::SIZE);
    let record = lo.record_alloc(fx, size);
    unavailable_unless(fx, record);
    fx.store(record, threads, 0);
}

/// `ClockNow` reads the kernel's clock, giving the latest reading once a reading fails; `Extended`
/// and `ExtendedOwn` give zero, the space's tasks sharing the extended state its kernel saves for
/// its thread; `IrqSave` and `Serving` give zero and `IrqRestore` nothing, no interrupt fn running
/// in the space; `EntryRoot` gives zero, the space mapping none.
pub fn define(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    fx.entry();
    if routine == Routine::IrqRestore {
        fx.b.ins().return_(&[]);
        return;
    }
    let result = match routine {
        Routine::ClockNow => {
            let reading = call(lo, fx, NOW, &[]);
            latest(lo, fx, reading)
        }
        _ => fx.ptr(0),
    };
    fx.b.ins().return_(&[result]);
}

/// A reading of the kernel's clock as the runtime switches to the task at `record`, through a
/// `SWITCH` call naming its account: the handle of the executor deriving directly from a root
/// executor that the task's executor is or derives from, zero for a task of a root executor or of
/// a stale one. Gives the latest reading once a reading fails.
pub fn switched(lo: &mut Lowering, fx: &mut Fx, record: Value) -> Value {
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let handle = fx.load(PTR, record, tasks::task::EXECUTOR);
    let entry = tables::live_entry(lo, fx, handle);
    let none = fx.ptr(0);
    let found = fx.repeat(&[handle, entry, none], |fx, state| {
        let [handle, entry] = [state[0], state[1]];
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, entry, 0);
        let next = fx.choose_in(
            lo,
            present,
            &[types::I8, PTR, PTR, PTR],
            |lo, fx| {
                let source = fx.load(types::I32, entry, tables::entry::SOURCE);
                let source = fx.b.ins().uextend(PTR, source);
                let derived = fx.b.ins().icmp_imm_s(IntCC::NotEqual, source, 0);
                fx.choose_in(
                    lo,
                    derived,
                    &[types::I8, PTR, PTR, PTR],
                    |lo, fx| {
                        let index = fx.b.ins().iadd_imm_s(source, -1);
                        let parent = tables::entry_at(lo, fx, index);
                        let above = fx.load(types::I32, parent, tables::entry::SOURCE);
                        let deeper = fx.b.ins().icmp_imm_s(IntCC::NotEqual, above, 0);
                        let generation = fx.load(types::I32, parent, tables::entry::GENERATION);
                        let generation = fx.b.ins().uextend(PTR, generation);
                        let generation = fx.b.ins().ishl_imm_s(generation, 32);
                        let parent_handle = fx.b.ins().bor(generation, index);
                        let next_handle = fx.b.ins().select(deeper, parent_handle, handle);
                        let next_entry = fx.b.ins().select(deeper, parent, entry);
                        let zero = fx.ptr(0);
                        let found = fx.b.ins().select(deeper, zero, handle);
                        vec![deeper, next_handle, next_entry, found]
                    },
                    |_, fx| vec![fx.int(types::I8, 0), handle, entry, fx.ptr(0)],
                )
            },
            |_, fx| vec![fx.int(types::I8, 0), handle, entry, fx.ptr(0)],
        );
        (next[0], next[1..].to_vec())
    })[2];
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    let reading = call(lo, fx, SWITCH, &[found]);
    latest(lo, fx, reading)
}

/// `reading`, a call's reading of the kernel's clock, kept as the latest; the latest reading once
/// a reading fails, as every reading of a stale clock does.
fn latest(lo: &mut Lowering, fx: &mut Fx, reading: Value) -> Value {
    let held = lo.reserved(fx, CLOCK);
    let failed =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, reading, FAILURES);
    fx.choose(
        failed,
        &[PTR],
        |fx| {
            let one = fx.ptr(1);
            fx.store(one, held, clock::FAILED);
            vec![fx.load(PTR, held, clock::READING)]
        },
        |fx| {
            fx.store(reading, held, clock::READING);
            vec![reading]
        },
    )[0]
}

/// Once a reading of the kernel's clock has failed, revokes the clock of the first task's grants,
/// and with it every clock deriving from it, and expires every timer armed: its time stands still
/// from then on.
pub fn settle(lo: &mut Lowering, fx: &mut Fx) {
    let held = lo.reserved(fx, CLOCK);
    let failed = fx.load(PTR, held, clock::FAILED);
    let failed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, failed, 0);
    let root = fx.load(PTR, held, clock::ROOT);
    let minted = fx.b.ins().icmp_imm_s(IntCC::NotEqual, root, 0);
    let settling = fx.b.ins().band(failed, minted);
    fx.when(settling, |fx| {
        let zero = fx.ptr(0);
        fx.store(zero, held, clock::ROOT);
        let handle = fx.b.ins().iadd_imm_s(root, -1);
        lo.call_routine(fx, Routine::Revoke, &[handle]);
        let end = fx.int(PTR, -1);
        lo.expire_timers_by(fx, end);
    });
}

/// Waits until the first timer is due, or for good without one, or until the kernel rings a
/// doorbell, which wakes every task waiting on one, or has orders, which wakes the task waiting
/// for them; then expires the timers due.
pub fn idle(lo: &mut Lowering, fx: &mut Fx) {
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::TIMER_LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let first = fx.load(PTR, state_address, state::TIMERS);
    let armed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
    let deadline = fx.choose(
        armed,
        &[PTR],
        |fx| {
            let due = fx.load(PTR, first, operation::DUE);
            let one = fx.ptr(1);
            vec![fx.b.ins().umax(due, one)]
        },
        |fx| vec![fx.ptr(0)],
    )[0];
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    let woke = call(lo, fx, WAIT, &[deadline]);
    let ordered = fx.b.ins().band_imm_s(woke, ORDERED);
    let ordered = fx.b.ins().icmp_imm_s(IntCC::NotEqual, ordered, 0);
    fx.when(ordered, |fx| {
        let slot = lo.reserved(fx, ORDERS);
        let op = fx.load(PTR, slot, 0);
        let waiting = fx.b.ins().icmp_imm_s(IntCC::NotEqual, op, 0);
        fx.when(waiting, |fx| {
            let zero = fx.ptr(0);
            fx.store(zero, slot, 0);
            let done = fx.int(types::I32, 0);
            tasks::deliver(lo, fx, op, done);
        });
    });
    let rung = fx.b.ins().band_imm_s(woke, RUNG);
    let rung = fx.b.ins().icmp_imm_s(IntCC::NotEqual, rung, 0);
    fx.when(rung, |fx| wake_rung(lo, fx));
    lo.expire_timers(fx);
}

/// Wakes each task waiting on a doorbell, whose operation is a timer a wait armed with a waiter.
fn wake_rung(lo: &mut Lowering, fx: &mut Fx) {
    let state_address = lo.state(fx);
    let first = fx.load(PTR, state_address, state::TIMERS);
    let armed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
    fx.when(armed, |fx| {
        fx.repeat(&[first], |fx, state| {
            let op = state[0];
            let next = fx.load(PTR, op, operation::NEXT);
            let op_kind = fx.load(PTR, op, operation::KIND);
            let wait = fx.b.ins().icmp_imm_s(IntCC::Equal, op_kind, kind::WAIT);
            let waiter = fx.load(PTR, op, operation::WAITER);
            let bell = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
            let ringing = fx.b.ins().band(wait, bell);
            fx.when(ringing, |fx| {
                let claimed = super::timers::claim_armed(lo, fx, op);
                fx.when(claimed, |fx| {
                    let expired = fx.int(types::I32, EXPIRED);
                    tasks::deliver(lo, fx, op, expired);
                });
            });
            let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
            (more, vec![next])
        });
    });
}

/// Expires the timers due, when any is armed.
pub fn reap(lo: &mut Lowering, fx: &mut Fx) {
    let state_address = lo.state(fx);
    let first = fx.load(PTR, state_address, state::TIMERS);
    let armed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
    fx.when(armed, |fx| lo.expire_timers(fx));
}

/// `Exit`: ends a test image's space with its status, and another space as a trap abandoning it.
pub fn exit(lo: &mut Lowering, fx: &mut Fx, status: Value) {
    if !lo.seeded() {
        return abandon(lo, fx);
    }
    call(lo, fx, END, &[status]);
    fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
}

/// Ends the space as a trap abandoning it.
fn abandon(lo: &mut Lowering, fx: &mut Fx) {
    let kind = fx.ptr(kind_number("trap.abandoned") as u64);
    let none = fx.ptr(0);
    end_trapped(lo, fx, kind, none, none);
}

/// Ends the space as a trap of a kind, with the report of `len` bytes at `report`.
pub fn end_trapped(lo: &mut Lowering, fx: &mut Fx, kind: Value, report: Value, len: Value) {
    let how = fx.ptr(TRAPPED);
    call(lo, fx, END, &[how, kind, report, len]);
    fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
}

/// Names the fault routine to the kernel.
fn arm(lo: &mut Lowering, fx: &mut Fx, fault: FuncId) {
    let routine = lo.func_ref(fx, fault);
    let address = fx.b.ins().func_addr(PTR, routine);
    call(lo, fx, FAULT, &[address]);
}

/// Writes a byte range to a test image's standard stream `fd`, 1 or 2, through its kernel.
pub fn write_stream(lo: &mut Lowering, fx: &mut Fx, fd: i64, text: Value, len: Value) {
    let handle = fx.ptr(0);
    let operation = fx.ptr(fd as u64);
    let none = fx.ptr(0);
    call(lo, fx, INVOKE, &[handle, operation, text, len, none, none]);
}

impl Lowering<'_, '_> {
    /// Defines the start routine, which the kernel enters with the boot area's address in its
    /// second argument: it sets up the runtime over the boot area, names the fault routine to the
    /// kernel, starts `nanos::isolated` as the first task, with the stack its own `limits stack N`
    /// demands, and runs the scheduler.
    pub fn space_start(&mut self) {
        let isolated = self
            .ck
            .db
            .std_item("nanos", "isolated")
            .expect("the isolated space's entry");
        let stack = self
            .ck
            .fn_sig(isolated)
            .and_then(|sig| sig.limits.stack)
            .expect("the isolated space's entry stack");
        let main = self.space_main(isolated, stack);
        let fault = self.space_fault();
        let mut signature = Signature::new(CALL_CONV);
        signature.params.extend([AbiParam::new(PTR); 2]);
        let id = self
            .module
            .declare_function(START, Linkage::Local, &signature)
            .expect("the start routine");
        self.define(id, signature, lines::HIDDEN, |lo, fx| {
            let area = fx.entry()[1];
            let state_address = lo.state(fx);
            fx.store(area, state_address, state::BOOT_AREA);
            super::system::start(lo, fx);
            arm(lo, fx, fault);
            let process = fx.load(PTR, state_address, state::PROCESS);
            let root = fx.load(PTR, state_address, state::ROOT);
            let glue = lo.func_ref(fx, main);
            let glue = fx.b.ins().func_addr(PTR, glue);
            let zero = fx.ptr(0);
            let usable = fx.ptr(stack);
            let record = lo.call_routine(
                fx,
                Routine::Spawn,
                &[glue, zero, zero, zero, usable, zero, process, root],
            )[0];
            let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
            fx.when(missing, |fx| abandon(lo, fx));
            fx.store(record, state_address, state::ENTRY_TASK);
            lo.call_routine(fx, Routine::Wake, &[record]);
            lo.call_routine(fx, Routine::Schedule, &[]);
            fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
        });
    }

    /// Defines the fault routine, in which the kernel resumes the thread at an exception below the
    /// stack pointer it faulted at, with the exception's vector, error code or syndrome and
    /// faulting address and the address of the faulting instruction: it makes its frame return to
    /// that instruction, names itself to the kernel again, and traps with `trap.exception` there.
    fn space_fault(&mut self) -> FuncId {
        let mut signature = Signature::new(CALL_CONV);
        signature.params.extend([AbiParam::new(PTR); 4]);
        let id = self
            .module
            .declare_function(FAULT_ROUTINE, Linkage::Local, &signature)
            .expect("the fault routine");
        self.define(id, signature, lines::HIDDEN, |lo, fx| {
            let params = fx.entry();
            let frame = fx.b.ins().get_frame_pointer(PTR);
            let returned = fx.b.ins().iadd_imm_s(params[3], 1);
            fx.store(returned, frame, 8);
            let operands = fx.slot(3 * OPERAND_RECORD, 8);
            let page_fault = lo.page_fault(fx, params[0]);
            let fields = [params[0], params[1], params[2]];
            let count = lo.exception_operands(fx, operands, fields, page_fault);
            arm(lo, fx, id);
            let kind = fx.ptr(kind_number("trap.exception") as u64);
            let caller = fx.ptr(0);
            lo.call_routine(fx, Routine::TrapRaise, &[kind, operands, count, caller]);
            fx.b.ins().trap(TrapCode::user(1).expect("a trap code"));
        });
        self.fault_routine = Some(id);
        id
    }

    /// The glue of the first task, which calls `nanos::isolated`, its stack demanded at the
    /// function's head.
    fn space_main(&mut self, isolated: crate::check::db::ItemId, stack: u64) -> FuncId {
        let instance = Instance::Nir {
            item: isolated,
            role: Role::Body,
            index: 0,
            args: no_args(),
        };
        let mut signature = Signature::new(CALL_CONV);
        signature.params.push(AbiParam::new(PTR));
        let id = self
            .module
            .declare_function(MAIN, Linkage::Local, &signature)
            .expect("the first task's glue");
        self.define(id, signature, lines::HIDDEN, |lo, fx| {
            fx.entry();
            let abi = lo.abi(&instance);
            let callee = lo.instance(instance.clone());
            lo.invoke(fx, Invoked::Direct(callee), &abi, &[]);
            fx.b.ins().return_(&[]);
        });
        let head = At {
            item: isolated,
            span: Span::at(self.ck.db.item(isolated).ast.token),
        };
        self.demands.push(Demand {
            judged: Judged::Function(id),
            stack,
            report: Report::Own { head },
        });
        id
    }
}
