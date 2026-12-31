//! Shares: the handles of a record that several handles reach, a shared value's or a cown's,
//! counted so that settlement gives up those an abandoned domain owned.
//!
//! A handle is the address of its **group**, the handles of one owner: their count, the record,
//! and the holding by which settlement ends the group, zero for none. A record starts with a
//! group of its own, then holds how many of its groups have handles, and its reach. The
//! handles of a group without a holding belong to the record's reach when the group is the
//! record's own, and otherwise to no domain that settles. A handle moved to another owner joins
//! a group of its own unless it is alone in its group, which then changes owner; one moved with
//! the storage several handles reach takes its whole group along, as others may read it.

use cranelift_codegen::ir::{InstBuilder, MemFlagsData, Value, condcodes::IntCC};

use super::fx::{Fx, PTR};
use super::runtime::holdings::{self, holding};
use super::runtime::tasks;
use super::runtime::{Routine, fetch_add, report};
use super::supplied::tasks::record_signature;
use super::{Glue, Lowering, transfer};
use crate::check::ty::Ty;

mod group {
    pub const COUNT: u64 = 0;
    pub const RECORD: u64 = 8;
    pub const HOLDING: u64 = 16;
    pub const SIZE: u64 = 24;
}

/// The offset of a record's count of groups, after its own group.
const GROUPS: u64 = group::SIZE;

/// The offset of a record's reach.
pub const REACH: u64 = GROUPS + 8;

/// The bytes of a record before what its type holds.
pub const HEADER: u64 = REACH + 8;

/// Makes a record's memory one handle's, whose reach is the running task's domain.
pub fn begin(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let one = fx.ptr(1);
    let zero = fx.ptr(0);
    fx.store(one, record, group::COUNT);
    fx.store(record, record, group::RECORD);
    fx.store(zero, record, group::HOLDING);
    fx.store(one, record, GROUPS);
    let reach = tasks::current_domain(lo, fx);
    fx.store(reach, record, REACH);
}

/// The record a handle reaches.
pub fn record(fx: &mut Fx, handle: Value) -> Value {
    fx.load(PTR, handle, group::RECORD)
}

/// Counts one more handle of a handle's group, which the new one names as well.
pub fn share(fx: &mut Fx, handle: Value) {
    let one = fx.ptr(1);
    let count = fx.offset(handle, group::COUNT);
    fetch_add(fx, count, one);
}

/// Whether a handle is the only one of its record.
pub fn unique(fx: &mut Fx, handle: Value) -> Value {
    let count = load(fx, handle, group::COUNT);
    let record = record(fx, handle);
    let groups = load(fx, record, GROUPS);
    let alone = fx.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
    let only = fx.b.ins().icmp_imm_s(IntCC::Equal, groups, 1);
    fx.b.ins().band(alone, only)
}

/// Releases a handle: gives its record when no handle of it is left, which the caller then
/// releases, and zero otherwise.
pub fn release(lo: &mut Lowering, fx: &mut Fx, handle: Value) -> Value {
    let less = fx.int(PTR, -1);
    let count = fx.offset(handle, group::COUNT);
    let before = fetch_add(fx, count, less);
    let last = fx.b.ins().icmp_imm_s(IntCC::Equal, before, 1);
    fx.choose_in(
        lo,
        last,
        &[PTR],
        |lo, fx| lo.call_routine(fx, Routine::ShareEnd, &[handle]).to_vec(),
        |_, fx| vec![fx.ptr(0)],
    )[0]
}

/// The address of the glue by which settlement ends a group of handles of a type: a record left
/// without handles is released by `last`, unless its reach is a domain being settled, which
/// frees what it holds.
pub fn settling(
    lo: &mut Lowering,
    fx: &mut Fx,
    ty: &Ty,
    last: impl FnOnce(&mut Lowering, &mut Fx, Value),
) -> Value {
    let glue = lo.glue_function(Glue::Settled(ty.clone()), record_signature(), |lo, fx| {
        let group = fx.entry()[0];
        let zero = fx.ptr(0);
        fx.store(zero, group, group::HOLDING);
        let record = lo.call_routine(fx, Routine::ShareEnd, &[group])[0];
        let unused = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
        fx.when(unused, |fx| {
            let outlives = outlives(lo, fx, record, REACH);
            fx.when(outlives, |fx| last(lo, fx, record));
        });
        fx.b.ins().return_(&[]);
    });
    let reference = lo.func_ref(fx, glue);
    fx.b.ins().func_addr(PTR, reference)
}

/// Whether the reach that a record holds at an offset outlives the settlement the running task
/// carries out: whether it encloses the task's domain.
pub fn outlives(lo: &mut Lowering, fx: &mut Fx, record: Value, reach: u64) -> Value {
    let reach = load(fx, record, reach);
    let settling = tasks::current_domain(lo, fx);
    tasks::within(fx, settling, reach)
}

/// Moves the handle at an address to the owner of holdings a walk gives, `settling` being the
/// glue of its type.
pub fn own(lo: &mut Lowering, fx: &mut Fx, address: Value, owner: Value, settling: Value) {
    let moves =
        fx.b.ins()
            .icmp_imm_s(IntCC::NotEqual, owner, transfer::KEEP);
    fx.when(moves, |fx| {
        let handle = fx.load(PTR, address, 0);
        let owned = lo.call_routine(fx, Routine::ShareOwn, &[handle, owner, settling])[0];
        let changed = fx.b.ins().icmp(IntCC::NotEqual, owned, handle);
        fx.when(changed, |fx| fx.store(owned, address, 0));
    });
}

/// Whether a domain, not zero, is one the reach of a handle's record must widen to. The handles
/// of the record's own group then get a holding for the domain they belong to, unless the handle
/// is one of them, whose owner the new reach becomes.
pub fn widens(lo: &mut Lowering, fx: &mut Fx, handle: Value, to: Value, settling: Value) -> Value {
    let record = record(fx, handle);
    let reach = load(fx, record, REACH);
    let widens = tasks::nested_in(fx, reach, to);
    let other = fx.b.ins().icmp(IntCC::NotEqual, handle, record);
    let keeps = fx.b.ins().band(widens, other);
    fx.when(keeps, |fx| {
        lo.call_routine(fx, Routine::ShareKeep, &[record, settling]);
    });
    widens
}

pub fn define(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    let params = fx.entry();
    match routine {
        Routine::ShareEnd => {
            let record = end(lo, fx, params[0]);
            fx.b.ins().return_(&[record]);
        }
        Routine::ShareOwn => {
            let handle = owned(lo, fx, params[0], params[1], params[2]);
            fx.b.ins().return_(&[handle]);
        }
        Routine::ShareKeep => {
            keep(lo, fx, params[0], params[1]);
            fx.b.ins().return_(&[]);
        }
        _ => unreachable!("a routine of shares"),
    }
}

/// `ShareEnd(group) -> record`: ends a group without handles, giving its record when it was the
/// last group having some, zero otherwise.
fn end(lo: &mut Lowering, fx: &mut Fx, group: Value) -> Value {
    let holding = fx.load(PTR, group, group::HOLDING);
    let held = fx.b.ins().icmp_imm_s(IntCC::NotEqual, holding, 0);
    fx.when(held, |fx| {
        lo.call_routine(fx, Routine::Unhold, &[holding]);
    });
    let record = record(fx, group);
    let other = fx.b.ins().icmp(IntCC::NotEqual, group, record);
    fx.when(other, |fx| lo.record_free(fx, group));
    let groups = fx.offset(record, GROUPS);
    let less = fx.int(PTR, -1);
    let before = fetch_add(fx, groups, less);
    let last = fx.b.ins().icmp_imm_s(IntCC::Equal, before, 1);
    let zero = fx.ptr(0);
    fx.b.ins().select(last, record, zero)
}

/// `ShareOwn(handle, owner, settling) -> handle`: moves a handle to an owner of holdings, giving
/// the handle once moved.
fn owned(lo: &mut Lowering, fx: &mut Fx, handle: Value, owner: Value, settling: Value) -> Value {
    let record = record(fx, handle);
    let own = fx.b.ins().icmp(IntCC::Equal, handle, record);
    // The reach is read first, as it widens only once a group it owned has its holding.
    let reach = load(fx, record, REACH);
    let holding = load(fx, handle, group::HOLDING);
    let held = fx.b.ins().icmp_imm_s(IntCC::NotEqual, holding, 0);
    let raise = fx.b.ins().band_imm_s(owner, transfer::RAISE);
    let raise = fx.b.ins().icmp_imm_s(IntCC::NotEqual, raise, 0);
    fx.when(raise, |fx| {
        fx.when(held, |fx| {
            lo.call_routine(fx, Routine::Rehome, &[holding, owner]);
        });
        fx.b.ins().return_(&[handle]);
    });
    let current = fx.choose(
        held,
        &[PTR],
        |fx| vec![fx.load(PTR, holding, holding::OWNER)],
        |fx| {
            let none = fx.ptr(0);
            vec![fx.b.ins().select(own, reach, none)]
        },
    )[0];
    let same = fx.b.ins().icmp(IntCC::Equal, current, owner);
    let settles = tasks::settles(fx, owner);
    let settled = tasks::settles(fx, current);
    let either = fx.b.ins().bor(settles, settled);
    let neither = fx.b.ins().bxor_imm_s(either, 1);
    let stays = fx.b.ins().bor(same, neither);
    fx.when(stays, |fx| {
        fx.b.ins().return_(&[handle]);
    });
    let count = load(fx, handle, group::COUNT);
    let alone = fx.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
    fx.when(alone, |fx| {
        let within = fx.b.ins().icmp(IntCC::Equal, owner, reach);
        let within = fx.b.ins().band(own, within);
        let beyond = fx.b.ins().bxor_imm_s(within, 1);
        let holds = fx.b.ins().band(settles, beyond);
        let passes = fx.b.ins().band(held, holds);
        fx.when(passes, |fx| {
            lo.call_routine(fx, Routine::Rehome, &[holding, owner]);
            fx.b.ins().return_(&[handle]);
        });
        fx.when(held, |fx| {
            lo.call_routine(fx, Routine::Unhold, &[holding]);
        });
        let holding = fx.choose_in(
            lo,
            holds,
            &[PTR],
            |lo, fx| vec![hold(lo, fx, handle, owner, settling)],
            |_, fx| vec![fx.ptr(0)],
        )[0];
        fx.store(holding, handle, group::HOLDING);
        fx.b.ins().return_(&[handle]);
    });
    let size = fx.ptr(group::SIZE);
    let group = lo.record_alloc(fx, size);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, group, 0);
    fx.when(missing, |fx| report::raise_kind(lo, fx, "trap.exhausted"));
    let one = fx.ptr(1);
    fx.store(one, group, group::COUNT);
    fx.store(record, group, group::RECORD);
    let groups = fx.offset(record, GROUPS);
    fetch_add(fx, groups, one);
    fx.when(settles, |fx| {
        let holding = hold(lo, fx, group, owner, settling);
        fx.store(holding, group, group::HOLDING);
    });
    release(lo, fx, handle);
    group
}

/// A holding of a group that a domain owns.
fn hold(lo: &mut Lowering, fx: &mut Fx, group: Value, owner: Value, settling: Value) -> Value {
    let holding = lo.call_routine(fx, Routine::Hold, &[settling, group])[0];
    lo.call_routine(fx, Routine::Rehome, &[holding, owner]);
    holding
}

/// `ShareKeep(record, settling)`: gives the handles of a record's own group, when it has some, a
/// holding of the domain the record's reach is, before the reach widens, or leaves them without
/// one when none can be drawn, their owner then the new reach. The caller has a handle of
/// another group.
fn keep(lo: &mut Lowering, fx: &mut Fx, record: Value, settling: Value) {
    let flags = MemFlagsData::trusted();
    let holding = load(fx, record, group::HOLDING);
    let held = fx.b.ins().icmp_imm_s(IntCC::NotEqual, holding, 0);
    fx.when(held, |fx| {
        fx.b.ins().return_(&[]);
    });
    // One more handle keeps the group from ending meanwhile.
    fx.repeat(&[], |fx, _| {
        let count = load(fx, record, group::COUNT);
        let empty = fx.b.ins().icmp_imm_s(IntCC::Equal, count, 0);
        fx.when(empty, |fx| {
            fx.b.ins().return_(&[]);
        });
        let more = fx.b.ins().iadd_imm_s(count, 1);
        let seen = fx.b.ins().atomic_cas(flags, record, count, more);
        let again = fx.b.ins().icmp(IntCC::NotEqual, seen, count);
        (again, Vec::new())
    });
    let reach = load(fx, record, REACH);
    let made = holdings::draw(lo, fx, settling, record);
    let undrawn = fx.b.ins().icmp_imm_s(IntCC::Equal, made, 0);
    fx.when(undrawn, |fx| {
        release(lo, fx, record);
        fx.b.ins().return_(&[]);
    });
    lo.call_routine(fx, Routine::Rehome, &[made, reach]);
    let word = fx.offset(record, group::HOLDING);
    let none = fx.ptr(0);
    let seen = fx.b.ins().atomic_cas(flags, word, none, made);
    let late = fx.b.ins().icmp_imm_s(IntCC::NotEqual, seen, 0);
    fx.when(late, |fx| {
        lo.call_routine(fx, Routine::Unhold, &[made]);
    });
    release(lo, fx, record);
}

/// A word other tasks may change, read atomically.
fn load(fx: &mut Fx, address: Value, offset: u64) -> Value {
    let word = fx.offset(address, offset);
    fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), word)
}
