//! Holdings: what a domain owns that settlement releases once the domain is abandoned, each a
//! record linked in its owner's list: a file or listener, whose descriptor closes; a
//! connection, which is abandoned; a file, listener or connection a kind serves, which the kind
//! releases or resets; a revoker, which revokes; a budget or an allocator's revoker,
//! whose cell closes; a channel's sender or receiver, which counts as released; a minter of a
//! capability kind, which revokes its entries and keeps its state; a device installed behind an
//! IRQ-safe lock, which is uninstalled and whose record is freed, the device left as it is; a
//! stepper, whose record is settled; a gate's pin of the code it calls or a load's pin of its
//! placement, which counts as released; on a machine target a DMA buffer's mapping in an
//! I/O domain, an I/O domain, a PCI function or a PCI port, which std's `hw` unmaps, closes,
//! cuts off or frees; a runtime record, which is freed; and what the glue of its type settles,
//! a group of the handles of a shared value or a cown, or a channel's receiver.
//!
//! A holding's record is its links, its owner, zero while no domain owns it, its kind, or the
//! address of a glue given what it holds, and what it holds: a descriptor, a kind's record of a
//! served resource, a capability or cell handle, a channel's record, a minter's state record, a
//! device's record, a stepper's record, the address of a pin count, zero while it pins nothing,
//! the record `hw` keeps, a group of handles, or nothing for a runtime record, which follows the
//! holding's. A domain that no settlement ends lists no holding. The lock of the cell and
//! capability tables guards the lists.

use cranelift_codegen::ir::{InstBuilder, Value, condcodes::IntCC, types};

use super::super::Lowering;
use super::super::body::Held;
use super::super::fx::{Fx, PTR};
use super::super::stack::{Family, Kind};
use super::super::supplied::hw::iommu;
use super::super::supplied::tasks::{channels, components, record_signature};
use super::super::supplied::{served, sims};
use super::super::transfer;
use super::{Routine, state, tasks};

pub mod holding {
    pub const NEXT: u64 = 0;
    pub const PREVIOUS: u64 = 8;
    pub const OWNER: u64 = 16;
    pub const KIND: u64 = 24;
    pub const PAYLOAD: u64 = 32;
    pub const SIZE: u64 = 40;
}

pub mod kind {
    pub const CLOSE: i64 = 0;
    pub const ABANDON: i64 = 1;
    pub const REVOKE: i64 = 2;
    pub const CLOSE_CELL: i64 = 3;
    pub const SENDER: i64 = 4;
    pub const RECEIVER: i64 = 5;
    pub const MINTER: i64 = 6;
    pub const UNINSTALL: i64 = 7;
    pub const STEPPER: i64 = 8;
    pub const UNMAP: i64 = 9;
    pub const DETACH: i64 = 10;
    pub const PIN: i64 = 11;
    pub const SERVED: i64 = 12;
    pub const RECORD: i64 = 13;
}

/// The bytes of a holding before the runtime record it holds, which keeps a record's alignment.
const BEFORE_RECORD: u64 = holding::SIZE.next_multiple_of(16);

pub fn define(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    let params = fx.entry();
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::LOCK);
    match routine {
        Routine::Hold => {
            let size = fx.ptr(holding::SIZE);
            let record = begin(lo, fx, lock, size, params[0]);
            fx.store(params[1], record, holding::PAYLOAD);
            fx.b.ins().return_(&[record]);
        }
        Routine::Unhold => {
            let owner = fx.load(PTR, params[0], holding::OWNER);
            let listed = tasks::settles(fx, owner);
            fx.when(listed, |fx| {
                lo.call_routine(fx, Routine::Lock, &[lock]);
                unlink(fx, params[0]);
                lo.call_routine(fx, Routine::Unlock, &[lock]);
            });
            lo.record_free(fx, params[0]);
            fx.b.ins().return_(&[]);
        }
        Routine::HeldAlloc => {
            let size = fx.b.ins().iadd_imm_s(params[0], BEFORE_RECORD as i64);
            let kind = fx.ptr(kind::RECORD as u64);
            let record = begin(lo, fx, lock, size, kind);
            let held = fx.offset(record, BEFORE_RECORD);
            fx.b.ins().return_(&[held]);
        }
        Routine::HeldFree => {
            let record = params[0];
            let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
            fx.when(present, |fx| {
                let holding = of_record(fx, record);
                lo.call_routine(fx, Routine::Unhold, &[holding]);
            });
            fx.b.ins().return_(&[]);
        }
        Routine::Rehome => {
            let (record, owner) = (params[0], params[1]);
            let raise = fx.b.ins().band_imm_s(owner, transfer::RAISE);
            let raise = fx.b.ins().icmp_imm_s(IntCC::NotEqual, raise, 0);
            let to = fx.b.ins().band_imm_s(owner, !transfer::RAISE);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let current = fx.load(PTR, record, holding::OWNER);
            let inside = tasks::nested_in(fx, current, to);
            let kept = fx.b.ins().bxor_imm_s(inside, 1);
            let kept = fx.b.ins().band(raise, kept);
            let moves = fx.b.ins().bxor_imm_s(kept, 1);
            fx.when(moves, |fx| {
                unlink(fx, record);
                link(fx, record, to);
            });
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            fx.b.ins().return_(&[]);
        }
        _ => unreachable!("a holding routine"),
    }
}

/// A new record of `size` bytes starting with a holding of a kind that the running task's domain
/// owns, trapping when none can be drawn.
fn begin(lo: &mut Lowering, fx: &mut Fx, lock: Value, size: Value, kind: Value) -> Value {
    let record = lo.record_alloc(fx, size);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
    fx.when(missing, |fx| {
        super::report::raise_kind(lo, fx, "trap.exhausted")
    });
    own(lo, fx, lock, record, kind);
    record
}

/// A new holding of a kind that the running task's domain owns, zero when none can be drawn.
pub fn draw(lo: &mut Lowering, fx: &mut Fx, kind: Value, payload: Value) -> Value {
    let size = fx.ptr(holding::SIZE);
    let record = lo.record_alloc(fx, size);
    let drawn = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
    fx.when(drawn, |fx| {
        let state_address = lo.state(fx);
        let lock = fx.offset(state_address, state::LOCK);
        own(lo, fx, lock, record, kind);
        fx.store(payload, record, holding::PAYLOAD);
    });
    record
}

/// Makes a new record start with a holding of a kind that the running task's domain owns.
fn own(lo: &mut Lowering, fx: &mut Fx, lock: Value, record: Value, kind: Value) {
    fx.store(kind, record, holding::KIND);
    let owner = tasks::current_domain(lo, fx);
    fx.store(owner, record, holding::OWNER);
    let listed = tasks::settles(fx, owner);
    fx.when(listed, |fx| {
        lo.call_routine(fx, Routine::Lock, &[lock]);
        link(fx, record, owner);
        lo.call_routine(fx, Routine::Unlock, &[lock]);
    });
}

/// The holding of a runtime record a domain holds.
pub fn of_record(fx: &mut Fx, address: Value) -> Value {
    fx.b.ins().iadd_imm_s(address, -(BEFORE_RECORD as i64))
}

/// What a holding holds, from the address of the word naming its record.
pub fn payload(fx: &mut Fx, address: Value) -> Value {
    let record = fx.load(PTR, address, 0);
    fx.load(PTR, record, holding::PAYLOAD)
}

/// Links a holding first in its owner's list, or in none for an owner no settlement ends or a
/// zero one. The caller holds the lock.
fn link(fx: &mut Fx, record: Value, owner: Value) {
    fx.store(owner, record, holding::OWNER);
    let zero = fx.ptr(0);
    fx.store(zero, record, holding::PREVIOUS);
    fx.store(zero, record, holding::NEXT);
    let listed = tasks::settles(fx, owner);
    fx.when(listed, |fx| {
        let head = fx.load(PTR, owner, tasks::domain::HOLDINGS);
        fx.store(head, record, holding::NEXT);
        let has_head = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
        fx.when(has_head, |fx| fx.store(record, head, holding::PREVIOUS));
        fx.store(record, owner, tasks::domain::HOLDINGS);
    });
}

/// Takes a holding out of its owner's list. The caller holds the lock.
fn unlink(fx: &mut Fx, record: Value) {
    let owner = fx.load(PTR, record, holding::OWNER);
    let listed = tasks::settles(fx, owner);
    fx.when(listed, |fx| {
        let next = fx.load(PTR, record, holding::NEXT);
        let previous = fx.load(PTR, record, holding::PREVIOUS);
        let has_previous = fx.b.ins().icmp_imm_s(IntCC::NotEqual, previous, 0);
        fx.choose(
            has_previous,
            &[],
            |fx| {
                fx.store(next, previous, holding::NEXT);
                Vec::new()
            },
            |fx| {
                fx.store(next, owner, tasks::domain::HOLDINGS);
                Vec::new()
            },
        );
        let has_next = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
        fx.when(has_next, |fx| fx.store(previous, next, holding::PREVIOUS));
    });
}

/// Takes every holding out of a domain's list, giving the first of them, still linked to the
/// next.
fn take_all(lo: &mut Lowering, fx: &mut Fx, domain: Value) -> Value {
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let head = fx.load(PTR, domain, tasks::domain::HOLDINGS);
    let zero = fx.ptr(0);
    fx.store(zero, domain, tasks::domain::HOLDINGS);
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    head
}

/// Runs `visit` on each holding of a chain from `first`, reading each one's link first.
fn each(fx: &mut Fx, first: Value, visit: &mut dyn FnMut(&mut Fx, Value)) {
    let any = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
    fx.when(any, |fx| {
        fx.repeat(&[first], |fx, state| {
            let record = state[0];
            let next = fx.load(PTR, record, holding::NEXT);
            visit(fx, record);
            let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
            (more, vec![next])
        });
    });
}

/// Releases every holding of an abandoned domain without waiting, as settlement does: first
/// those with a glue, whose code a pin among the others may keep loaded.
pub fn release_all(lo: &mut Lowering, fx: &mut Fx, domain: Value) {
    let first = take_all(lo, fx, domain);
    each(fx, first, &mut |fx, record| {
        let kind = fx.load(PTR, record, holding::KIND);
        let glue =
            fx.b.ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThan, kind, kind::RECORD);
        fx.when(glue, |fx| {
            let payload = fx.load(PTR, record, holding::PAYLOAD);
            let signature = fx.b.import_signature(record_signature());
            let call = fx.b.ins().call_indirect(signature, kind, &[payload]);
            fx.classify(call, Kind::Glues(Family::Release));
        });
    });
    each(fx, first, &mut |fx, record| {
        let kind = fx.load(PTR, record, holding::KIND);
        let payload = fx.load(PTR, record, holding::PAYLOAD);
        let is = |fx: &mut Fx, wanted: i64| fx.b.ins().icmp_imm_s(IntCC::Equal, kind, wanted);
        // A kernel's domains hold no descriptors.
        let descriptors = match lo.kernel() {
            true => &[][..],
            false => &[(kind::CLOSE, "release"), (kind::ABANDON, "conn_abandon")][..],
        };
        for &(wanted, platform) in descriptors {
            let this = is(fx, wanted);
            fx.when(this, |fx| {
                if lo.seeded() {
                    match wanted {
                        kind::CLOSE => sims::release(lo, fx, payload),
                        _ => sims::abandon(lo, fx, payload),
                    }
                    return;
                }
                let descriptor = fx.b.ins().ireduce(types::I32, payload);
                lo.platform_call(fx, platform, &[Held::Scalar(descriptor)]);
            });
        }
        let served = is(fx, kind::SERVED);
        fx.when(served, |fx| served::release(lo, fx, payload));
        for (wanted, routine) in [
            (kind::REVOKE, Routine::Revoke),
            (kind::CLOSE_CELL, Routine::Close),
            (kind::MINTER, Routine::KindClose),
        ] {
            let this = is(fx, wanted);
            fx.when(this, |fx| {
                lo.call_routine(fx, routine, &[payload]);
            });
        }
        for (wanted, sender) in [(kind::SENDER, true), (kind::RECEIVER, false)] {
            let this = is(fx, wanted);
            fx.when(this, |fx| channels::settle_end(lo, fx, payload, sender));
        }
        let uninstall = is(fx, kind::UNINSTALL);
        fx.when(uninstall, |fx| {
            if lo.machine() {
                lo.uninstall_device(fx, payload);
            }
            lo.record_free(fx, payload);
        });
        let stepper = is(fx, kind::STEPPER);
        fx.when(stepper, |fx| components::withdraw(lo, fx, payload));
        let pin = is(fx, kind::PIN);
        let pinned = fx.b.ins().icmp_imm_s(IntCC::NotEqual, payload, 0);
        let unpin = fx.b.ins().band(pin, pinned);
        fx.when(unpin, |fx| {
            let less = fx.int(PTR, -1);
            super::fetch_add(fx, payload, less);
        });
        if lo.machine() {
            let unmap = is(fx, kind::UNMAP);
            let detach = is(fx, kind::DETACH);
            let cut = fx.b.ins().bor(unmap, detach);
            fx.when(cut, |fx| {
                let args = [Held::Scalar(kind), Held::Scalar(payload)];
                iommu::call_hw(lo, fx, "settled", &args);
            });
        }
        lo.record_free(fx, record);
    });
}

/// Passes every holding of a domain that has ended to another.
pub fn pass_all(lo: &mut Lowering, fx: &mut Fx, from: Value, to: Value) {
    let first = take_all(lo, fx, from);
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    each(fx, first, &mut |fx, record| link(fx, record, to));
    lo.call_routine(fx, Routine::Unlock, &[lock]);
}
