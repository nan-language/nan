//! Guards: the lock of a value that tasks and interrupt fns of several domains reach, a spin
//! lock's, an installed device's, a CPU's slot of a per-CPU value's or a signal's. A lock word
//! holds the number of the CPU holding it plus one, each executor thread being a CPU on
//! `x86_64-linux`, so a CPU acquiring a lock it holds halts.
//!
//! A guard over a value that moves between domains holds two words more: its **reach**, the
//! innermost domain enclosing every domain that reaches it, and the domain its value is **within**,
//! whose own the value's memory and holdings are. A holder passes what it leaves in the value to
//! the reach. A walk widening the reach moves the value when it can take the lock; otherwise the
//! holder moves it before it lets the lock go for good, and any later one before it reads it.

use cranelift_codegen::ir::{InstBuilder, MemFlagsData, Value, condcodes::IntCC, types};

use super::super::super::fx::{Fx, PTR};
use super::super::super::machine::{Stub, cpu};
use super::super::super::runtime::tasks::{self, thread};
use super::super::super::runtime::{Routine, report};
use super::super::super::{Lowering, transfer};
use crate::check::ty::Ty;

/// The offsets of a guard's words from its lock word, and the bytes they take.
pub const REACH: u64 = 8;
pub const WITHIN: u64 = 16;
pub const SIZE: u64 = 24;

/// A guard: the address of its lock word, that of its value of a type, whose presence a byte at
/// `stored` gives for a value that may be absent, and whether the value moves between domains.
pub struct Guard {
    pub word: Value,
    pub value: Value,
    pub stored: Option<Value>,
    ty: Ty,
    moves: bool,
}

impl Guard {
    pub fn new(
        lo: &mut Lowering,
        ty: &Ty,
        word: Value,
        value: Value,
        stored: Option<Value>,
    ) -> Guard {
        Guard {
            word,
            value,
            stored,
            ty: ty.clone(),
            moves: lo.transfers(ty),
        }
    }

    /// Makes the guard's words those of a free lock that the running task's domain reaches.
    pub fn begin(&self, lo: &mut Lowering, fx: &mut Fx) {
        let free = fx.ptr(0);
        fx.store(free, self.word, 0);
        if self.moves {
            let domain = tasks::current_domain(lo, fx);
            fx.store(domain, self.word, REACH);
            fx.store(domain, self.word, WITHIN);
        }
    }

    /// Acquires the lock for the running CPU, spinning while another CPU holds it; when the
    /// running CPU holds it already the kernel halts, located at the operation's call when
    /// `located` holds.
    pub fn acquire(&self, lo: &mut Lowering, fx: &mut Fx, located: bool) {
        let holder = holder(lo, fx);
        fx.repeat(&[], |fx, _| {
            let seen = self.claim(fx, holder);
            let held = fx.b.ins().icmp_imm_s(IntCC::NotEqual, seen, 0);
            fx.when(held, |fx| {
                let again = fx.b.ins().icmp(IntCC::Equal, seen, holder);
                fx.when(again, |fx| {
                    let location = match located {
                        true => report::caller_location(lo, fx),
                        false => fx.ptr(0),
                    };
                    lo.call_routine(fx, Routine::Reacquired, &[location]);
                });
                lo.relax(fx);
            });
            (held, Vec::new())
        });
        if self.moves {
            self.catch_up(lo, fx);
        }
    }

    /// Passes to the reach what the running code may have left in the value, which no task of the
    /// reach's own domain leaves, while an interrupt fn runs in no domain of its own. The caller
    /// holds the lock.
    pub fn keep(&self, lo: &mut Lowering, fx: &mut Fx) {
        if !self.moves {
            return;
        }
        let reach = self.reach(fx);
        let domain = tasks::current_domain(lo, fx);
        let foreign = fx.b.ins().icmp(IntCC::NotEqual, domain, reach);
        let foreign = match serving(lo, fx) {
            Some(serving) => fx.b.ins().bor(foreign, serving),
            None => foreign,
        };
        fx.when(foreign, |fx| {
            let owner = transfer::raised(fx, reach);
            self.walk(lo, fx, reach, owner);
        });
    }

    /// Releases the lock, which the caller holds, taking it again to move the value when the reach
    /// widened meanwhile, unless another holder has it and does so.
    pub fn release(&self, lo: &mut Lowering, fx: &mut Fx) {
        let free = fx.ptr(0);
        if !self.moves {
            fx.release_store(free, self.word);
            return;
        }
        let holder = holder(lo, fx);
        fx.repeat(&[], |fx, _| {
            let reach = self.catch_up(lo, fx);
            fx.atomic_store(free, self.word);
            let now = self.reach(fx);
            let widened = fx.b.ins().icmp(IntCC::NotEqual, now, reach);
            let again = fx.choose(
                widened,
                &[types::I8],
                |fx| {
                    let seen = self.claim(fx, holder);
                    vec![fx.b.ins().icmp_imm_s(IntCC::Equal, seen, 0)]
                },
                |fx| vec![fx.int(types::I8, 0)],
            )[0];
            (again, Vec::new())
        });
    }

    /// Moves the guard and its value into another domain's reach, as the walk of the value does,
    /// its allocations passing without a copy unless `copies` holds.
    pub fn transfer(
        &self,
        lo: &mut Lowering,
        fx: &mut Fx,
        lift: Value,
        owner: Value,
        copies: bool,
    ) {
        let target = transfer::whole(fx, lift);
        let lifting = fx.b.ins().icmp_imm_s(IntCC::NotEqual, target, 0);
        let word = fx.offset(self.word, REACH);
        fx.when(lifting, |fx| {
            let alone = fx.b.ins().icmp(IntCC::NotEqual, target, lift);
            fx.choose(
                alone,
                &[],
                |fx| {
                    fx.atomic_store(target, word);
                    Vec::new()
                },
                |fx| {
                    transfer::widen(fx, word, target);
                    Vec::new()
                },
            );
        });
        let flags = irq_save(lo, fx);
        let holder = holder(lo, fx);
        let seen = self.claim(fx, holder);
        let taken = fx.b.ins().icmp_imm_s(IntCC::Equal, seen, 0);
        fx.when(taken, |fx| {
            let walked = if copies { lift } else { target };
            self.walk(lo, fx, walked, owner);
            fx.when(lifting, |fx| fx.store(target, self.word, WITHIN));
            self.release(lo, fx);
        });
        irq_restore(lo, fx, flags);
    }

    /// Moves the value into the reach when it widened past the domain the value is within; gives
    /// the reach. The caller holds the lock.
    fn catch_up(&self, lo: &mut Lowering, fx: &mut Fx) -> Value {
        let reach = self.reach(fx);
        let within = fx.load(PTR, self.word, WITHIN);
        let behind = fx.b.ins().icmp(IntCC::NotEqual, within, reach);
        fx.when(behind, |fx| {
            let owner = transfer::raised(fx, reach);
            self.walk(lo, fx, reach, owner);
            fx.store(reach, self.word, WITHIN);
        });
        reach
    }

    /// Moves the value, when it is present, as a walk given a target and an owner does.
    fn walk(&self, lo: &mut Lowering, fx: &mut Fx, lift: Value, owner: Value) {
        match self.stored {
            Some(stored) => {
                let stored = fx.load(types::I8, stored, 0);
                let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, stored, 0);
                fx.when(present, |fx| {
                    lo.transfer(fx, &self.ty, self.value, lift, owner)
                });
            }
            None => lo.transfer(fx, &self.ty, self.value, lift, owner),
        }
    }

    fn reach(&self, fx: &mut Fx) -> Value {
        let word = fx.offset(self.word, REACH);
        fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), word)
    }

    /// Takes the lock for a holder when it is free; gives what the lock word held.
    fn claim(&self, fx: &mut Fx, holder: Value) -> Value {
        let free = fx.ptr(0);
        fx.b.ins()
            .atomic_cas(MemFlagsData::trusted(), self.word, free, holder)
    }
}

/// Disables maskable interrupts on a machine target outside the runtime of its isolated spaces,
/// which runs in user mode, giving the flags to restore; a bundle does so through `IrqSave`.
pub fn irq_save(lo: &mut Lowering, fx: &mut Fx) -> Option<Value> {
    if lo.portable() {
        return Some(lo.call_routine(fx, Routine::IrqSave, &[])[0]);
    }
    (lo.machine() && !lo.user()).then(|| lo.call_stub(fx, Stub::IrqSave, &[])[0])
}

pub fn irq_restore(lo: &mut Lowering, fx: &mut Fx, flags: Option<Value>) {
    let Some(flags) = flags else {
        return;
    };
    match lo.portable() {
        true => lo.call_routine(fx, Routine::IrqRestore, &[flags]),
        false => lo.call_stub(fx, Stub::IrqRestore, &[flags]),
    };
}

/// Defines the routines through which a bundle disables maskable interrupts and learns whether
/// its CPU serves one.
pub fn define_irq(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    let params = fx.entry();
    match routine {
        Routine::IrqSave => {
            let flags = lo.call_stub(fx, Stub::IrqSave, &[])[0];
            fx.b.ins().return_(&[flags]);
        }
        Routine::IrqRestore => {
            lo.call_stub(fx, Stub::IrqRestore, &[params[0]]);
            fx.b.ins().return_(&[]);
        }
        _ => {
            let record = lo.running_cpu(fx);
            let frame = fx.load(PTR, record, cpu::FRAME);
            fx.b.ins().return_(&[frame]);
        }
    }
}

/// The number of the CPU, or executor thread, running the caller.
pub fn running_index(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let record = lo.thread(fx);
    fx.load(PTR, record, thread::INDEX)
}

/// What the lock word holds while the running CPU holds the lock.
fn holder(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let index = running_index(lo, fx);
    fx.b.ins().iadd_imm_s(index, 1)
}

/// Whether the running CPU serves an interrupt, none where the caller never does.
fn serving(lo: &mut Lowering, fx: &mut Fx) -> Option<Value> {
    if !lo.machine() || lo.user() {
        return None;
    }
    let frame = match lo.portable() {
        true => lo.call_routine(fx, Routine::Serving, &[])[0],
        false => {
            let record = lo.running_cpu(fx);
            fx.load(PTR, record, cpu::FRAME)
        }
    };
    Some(fx.b.ins().icmp_imm_s(IntCC::NotEqual, frame, 0))
}
