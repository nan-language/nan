//! Memory: byte copies, fills and comparisons; the cell table with each cell's limit, charge,
//! parent and state; chunks of 64 KiB drawn through a cell and charged to its chain; and the
//! allocations carved from the chunks a domain draws through one cell.
//!
//! A cell handle is the cell's index in its low 32 bits and its generation in its high 32. A
//! cell record is its limit, its charge, its parent's index plus one, its generation, whether it
//! is open, how many hold it, the pools carving for it and, for a chain whose root cell is over a
//! region, the supply of the region's chunks, which each cell of the chain copies from its parent
//! and draws from instead of the platform. Its owner, the cells split from it and the runs of
//! chunks charged to it hold a cell; once none does, its slot joins the list of free ones a new
//! cell takes, unless its generation is the last. Each drawn run of chunks has a record,
//! found from the address of its first chunk through the chunk map: its cell handle, its domain,
//! its live allocation count, the offset of its free bytes, its chunk count, its links in its
//! domain's list, its address, and for a chunk a pool carves, its granule marks and its pool. A
//! cell slot whose charge a task has waited on has an arm record, which it keeps: the band
//! of charges the waiting task waits for the charge to leave, which holds every charge while no
//! task waits, the task, and its link in the list of arms whose charge left their band, whose
//! tasks a routine changing charges wakes under the lock. A
//! run passes to an enclosing domain when a value it holds leaves the domain owning it, charged
//! from then on to that domain's cell when both cells' chains draw from one supply and the new
//! chain has room for it, and the runs a domain still owns are freed when it ends. A carved
//! allocation that only the moving value points to is copied into the enclosing domain instead
//! when other allocations share its chunk, carved for the cell the run would be charged to.
//!
//! A carved allocation starts at a granule and rounds up to a size class; the mark of its first
//! granule names its class, with the freed bit once it is freed. A freed allocation joins its
//! pool's free list of its class, through its first two words, and the pool's next allocation of
//! that class takes it, zeroed, before carving fresh bytes; a chunk leaving its pool, returned
//! or passed to another domain, takes its freed allocations out of the lists first. An allocation
//! passing to another domain while others share its chunk passes alone: its mark holds the passed
//! bit, the chunk records the domain as its heir, the outermost one its allocations passed to, and
//! passes to it with them when its own domain ends. A pool is in
//! the lists of its domain and of its cell until the cell closes, and ends with its last chunk.

use cranelift_codegen::ir::{InstBuilder, Value, condcodes::IntCC, types};

use super::super::Lowering;
use super::super::fx::{Fx, PTR};
use super::super::machine::Stub;
use super::super::machine::heap;
use super::super::transfer::COPY;
use super::{Routine, state, system, tasks};

pub const CHUNK: u64 = 65_536;

/// The most returned single chunks the runtime keeps mapped for the next draws.
const KEPT: u64 = 64;

/// The cell table's capacity.
pub const CELLS: u64 = 65_536;
pub const CELL_RECORD: u64 = 64;

/// The chunk map: a table of 2^16 pointers, indexed by bits 47 to 32 of a chunk's address, to
/// tables of 2^16 chunk records, indexed by bits 31 to 16.
pub const MAP_ROOTS: u64 = 65_536;
const MAP_LEAVES: u64 = 65_536;

pub mod cell {
    pub const LIMIT: u64 = 0;
    pub const CHARGE: u64 = 8;
    pub const PARENT: u64 = 16;
    pub const GENERATION: u64 = 20;
    pub const OPEN: u64 = 24;
    pub const HELD: u64 = 28;
    pub const SUPPLY: u64 = 32;
    pub const PEAK: u64 = 40;
    pub const ARM: u64 = 48;
    pub const POOLS: u64 = 56;
}

/// The offsets of an arm record: the lowest charge of its band and the band's span, the waiting
/// task, the next arm of the list of arms whose charge left their band, and whether it is in
/// that list.
pub mod arm {
    pub const LOW: u64 = 0;
    pub const SPAN: u64 = 8;
    pub const WAITER: u64 = 16;
    pub const NEXT: u64 = 24;
    pub const LISTED: u64 = 32;
    pub const SIZE: u64 = 40;
}

/// The offsets of a region's supply record: its first chunk's address, its chunk count, then its
/// map of a bit per chunk.
mod supply {
    pub const BASE: u64 = 0;
    pub const COUNT: u64 = 8;
    pub const MAP: u64 = 16;
}

pub mod chunk {
    pub const CELL: u64 = 0;
    pub const DOMAIN: u64 = 8;
    pub const LIVE: u64 = 16;
    pub const USED: u64 = 24;
    pub const COUNT: u64 = 32;
    pub const NEXT: u64 = 40;
    pub const PREVIOUS: u64 = 48;
    pub const BASE: u64 = 56;
    pub const MARKS: u64 = 64;
    pub const POOL: u64 = 72;
    pub const HEIR: u64 = 80;
    pub const SIZE: u64 = 88;
}

/// A domain's pool of the chunk it carves for one cell: its links in the domain's list and in the
/// cell's, the cell handle, the domain, zero once the cell is closed, the chunk's record, the
/// count of its chunks, and the head of the free list of each size class.
mod pool {
    pub const NEXT: u64 = 0;
    pub const PREVIOUS: u64 = 8;
    pub const CELL_NEXT: u64 = 16;
    pub const CELL_PREVIOUS: u64 = 24;
    pub const CELL: u64 = 32;
    pub const DOMAIN: u64 = 40;
    pub const CHUNK: u64 = 48;
    pub const COUNT: u64 = 56;
    pub const FREE: u64 = 64;
    pub const SIZE: u64 = FREE + 8 * super::CLASSES;
}

/// The bytes of a granule, and how many a chunk holds.
const GRANULE: u64 = 16;
const GRANULES: u64 = CHUNK / GRANULE;

/// The size classes: the multiples of a granule up to 128 bytes, then four per doubling up to a
/// chunk.
const CLASSES: u64 = 44;

/// The mark of a granule an allocation aligned beyond a granule starts at, which no other
/// allocation reuses, and the bits a mark holds once the allocation it names has passed to another
/// domain alone, and while it is freed.
const UNSHARED: i64 = 0x3F;
const PASSED_ALONE: i64 = 0x40;
const FREED: i64 = 0x80;

/// The byte routines of `mem_op`: the C library's on a Linux target; on a Windows or machine
/// target, which has no C library, the copy and fill compiler stubs and a comparison loop.
pub fn bytes(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    let params = fx.entry();
    if lo.machine() || lo.windows() {
        machine_bytes(lo, fx, routine, &params);
        return;
    }
    match routine {
        Routine::Copy => {
            lo.call_libc(fx, "memmove", &params, &[PTR]);
            fx.b.ins().return_(&[]);
        }
        Routine::Fill => {
            let byte = fx.b.ins().ireduce(types::I32, params[1]);
            lo.call_libc(fx, "memset", &[params[0], byte, params[2]], &[PTR]);
            fx.b.ins().return_(&[]);
        }
        _ => {
            let order = lo.call_libc(fx, "memcmp", &params, &[types::I32]);
            fx.b.ins().return_(&order);
        }
    }
}

/// The byte routines of a Windows or machine target.
fn machine_bytes(lo: &mut Lowering, fx: &mut Fx, routine: Routine, params: &[Value]) {
    let flags = super::super::fx::unaligned();
    let zero = fx.ptr(0);
    match routine {
        Routine::Copy => {
            lo.call_stub(fx, Stub::Copy, params);
            fx.b.ins().return_(&[]);
        }
        Routine::Fill => {
            lo.call_stub(fx, Stub::Fill, params);
            fx.b.ins().return_(&[]);
        }
        _ => {
            let (left, right, len) = (params[0], params[1], params[2]);
            let equal = fx.int(types::I32, 0);
            let order = fx.repeat(&[zero, equal], |fx, state| {
                let index = state[0];
                let inside = fx.b.ins().icmp(IntCC::UnsignedLessThan, index, len);
                let order = fx.choose(
                    inside,
                    &[types::I32],
                    |fx| {
                        let a = fx.b.ins().iadd(left, index);
                        let b = fx.b.ins().iadd(right, index);
                        let a = fx.b.ins().load(types::I8, flags, a, 0);
                        let b = fx.b.ins().load(types::I8, flags, b, 0);
                        let a = fx.b.ins().uextend(types::I32, a);
                        let b = fx.b.ins().uextend(types::I32, b);
                        vec![fx.b.ins().isub(a, b)]
                    },
                    |fx| vec![fx.int(types::I32, 0)],
                )[0];
                let same = fx.b.ins().icmp_imm_s(IntCC::Equal, order, 0);
                let more = fx.b.ins().band(inside, same);
                let next = fx.b.ins().iadd_imm_s(index, 1);
                (more, vec![next, order])
            });
            fx.b.ins().return_(&[order[1]]);
        }
    }
}

pub fn define(lo: &mut Lowering, fx: &mut Fx, routine: Routine) {
    let params = fx.entry();
    match routine {
        Routine::Alloc | Routine::AllocIn => {
            let domain = match routine {
                Routine::Alloc => tasks::current_domain(lo, fx),
                _ => params[3],
            };
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let address = allocate(lo, fx, params[0], params[1], params[2], domain);
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            wake_left(lo, fx);
            fx.b.ins().return_(&[address]);
        }
        Routine::Free => {
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            release(lo, fx, params[0]);
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            wake_left(lo, fx);
            fx.b.ins().return_(&[]);
        }
        Routine::FreeChunks => {
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            fx.repeat(&[], |fx, _| {
                let head = fx.load(PTR, params[0], tasks::domain::CHUNKS);
                let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
                fx.when(present, |fx| leave_domain(lo, fx, head));
                (present, Vec::new())
            });
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            wake_left(lo, fx);
            fx.b.ins().return_(&[]);
        }
        Routine::Split => {
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let handle = new_cell(lo, fx, params[1], params[0]);
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            fx.b.ins().return_(&[handle]);
        }
        Routine::Close => {
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let record = live_cell(lo, fx, params[0]);
            let found = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
            fx.when(found, |fx| close(lo, fx, record));
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            fx.b.ins().return_(&[]);
        }
        Routine::Charged => {
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let bytes = charge_of(lo, fx, params[0]);
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            fx.b.ins().return_(&[bytes]);
        }
        Routine::Peak | Routine::Limit => {
            let record = cell_record(lo, fx, params[0]);
            let field = match routine {
                Routine::Peak => cell::PEAK,
                _ => cell::LIMIT,
            };
            let bytes = fx.load(PTR, record, field);
            fx.b.ins().return_(&[bytes]);
        }
        Routine::Lift => {
            let state_address = lo.state(fx);
            let lock = fx.offset(state_address, state::LOCK);
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let lifted = lift(lo, fx, params[0], params[1]);
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            wake_left(lo, fx);
            fx.b.ins().return_(&[lifted]);
        }
        _ => unreachable!("a memory routine"),
    }
}

/// The record of a cell by handle, whatever its generation.
pub fn cell_record(lo: &mut Lowering, fx: &mut Fx, handle: Value) -> Value {
    let index = fx.b.ins().band_imm_s(handle, 0xFFFF_FFFF);
    record_at(lo, fx, index)
}

fn record_at(lo: &mut Lowering, fx: &mut Fx, index: Value) -> Value {
    let state_address = lo.state(fx);
    let cells = fx.load(PTR, state_address, state::CELLS);
    let offset = fx.b.ins().imul_imm_s(index, CELL_RECORD as i64);
    fx.b.ins().iadd(cells, offset)
}

/// The record of a cell whose handle is live, zero for a stale one.
pub fn live_cell(lo: &mut Lowering, fx: &mut Fx, handle: Value) -> Value {
    let record = cell_record(lo, fx, handle);
    let generation = fx.load(types::I32, record, cell::GENERATION);
    let wanted = fx.b.ins().ushr_imm_s(handle, 32);
    let wanted = fx.b.ins().ireduce(types::I32, wanted);
    let live = fx.b.ins().icmp(IntCC::Equal, generation, wanted);
    let zero = fx.ptr(0);
    fx.b.ins().select(live, record, zero)
}

/// The charge of a cell by handle, zero once the cell is closed. The caller holds the lock.
pub fn charge_of(lo: &mut Lowering, fx: &mut Fx, handle: Value) -> Value {
    let record = live_cell(lo, fx, handle);
    let live = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
    fx.choose(
        live,
        &[PTR],
        |fx| vec![fx.load(PTR, record, cell::CHARGE)],
        |fx| vec![fx.ptr(0)],
    )[0]
}

/// Adds an open cell with a limit under a parent handle, or an open root cell when the parent is
/// the all-ones handle; gives its handle. Under a stale handle the cell has no parent and is not
/// open, so that no draw succeeds through it. The caller holds the lock.
pub fn new_cell(lo: &mut Lowering, fx: &mut Fx, limit: Value, parent: Value) -> Value {
    let index = cell_slot(lo, fx);
    let record = record_at(lo, fx, index);
    let root = fx.b.ins().icmp_imm_s(IntCC::Equal, parent, -1);
    let above = fx.choose_in(
        lo,
        root,
        &[PTR],
        |_, fx| vec![fx.ptr(0)],
        |lo, fx| vec![live_cell(lo, fx, parent)],
    )[0];
    let split = fx.b.ins().icmp_imm_s(IntCC::NotEqual, above, 0);
    let origin = fx.choose(
        split,
        &[types::I32, PTR],
        |fx| {
            hold(fx, above);
            let index = fx.b.ins().ireduce(types::I32, parent);
            let named = fx.b.ins().iadd_imm_s(index, 1);
            vec![named, fx.load(PTR, above, cell::SUPPLY)]
        },
        |fx| vec![fx.int(types::I32, 0), fx.ptr(0)],
    );
    let open = fx.b.ins().bor(root, split);
    let open = fx.b.ins().uextend(types::I32, open);
    let owned = fx.int(types::I32, 1);
    let zero = fx.ptr(0);
    fx.store(limit, record, cell::LIMIT);
    fx.store(zero, record, cell::CHARGE);
    fx.store(zero, record, cell::PEAK);
    fx.store(origin[0], record, cell::PARENT);
    fx.store(origin[1], record, cell::SUPPLY);
    fx.store(open, record, cell::OPEN);
    fx.store(owned, record, cell::HELD);
    let generation = fx.load(types::I32, record, cell::GENERATION);
    let generation = fx.b.ins().uextend(PTR, generation);
    let generation = fx.b.ins().ishl_imm_s(generation, 32);
    fx.b.ins().bor(index, generation)
}

/// The index of a slot for a new cell: the first free one, else the next never used.
fn cell_slot(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let state_address = lo.state(fx);
    let free = fx.load(PTR, state_address, state::FREE_CELL);
    let reuse = fx.b.ins().icmp_imm_s(IntCC::NotEqual, free, 0);
    fx.choose_in(
        lo,
        reuse,
        &[PTR],
        |lo, fx| {
            let index = fx.b.ins().iadd_imm_s(free, -1);
            let record = record_at(lo, fx, index);
            let next = fx.load(types::I32, record, cell::PARENT);
            let next = fx.b.ins().uextend(PTR, next);
            fx.store(next, state_address, state::FREE_CELL);
            vec![index]
        },
        |lo, fx| {
            let count = fx.load(PTR, state_address, state::CELL_COUNT);
            let full =
                fx.b.ins()
                    .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, count, CELLS as i64);
            fx.when(full, |fx| {
                super::report::raise_kind(lo, fx, "trap.exhausted")
            });
            let next = fx.b.ins().iadd_imm_s(count, 1);
            fx.store(next, state_address, state::CELL_COUNT);
            vec![count]
        },
    )[0]
}

/// Counts one more holder of a cell.
fn hold(fx: &mut Fx, record: Value) {
    let held = fx.load(types::I32, record, cell::HELD);
    let more = fx.b.ins().iadd_imm_s(held, 1);
    fx.store(more, record, cell::HELD);
}

/// Counts one holder of a cell less: a cell nothing holds gives up its slot, listed as free by
/// its index plus one in place of a parent unless its generation is the last, and its hold of
/// its parent. The caller holds the lock.
fn let_go(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let state_address = lo.state(fx);
    let cells = fx.load(PTR, state_address, state::CELLS);
    fx.repeat(&[record], |fx, state| {
        let record = state[0];
        let held = fx.load(types::I32, record, cell::HELD);
        let held = fx.b.ins().iadd_imm_s(held, -1);
        fx.store(held, record, cell::HELD);
        let ended = fx.b.ins().icmp_imm_s(IntCC::Equal, held, 0);
        let parent = fx.choose(
            ended,
            &[PTR],
            |fx| {
                let parent = parent_record(fx, cells, record);
                let generation = fx.load(types::I32, record, cell::GENERATION);
                let usable = fx.b.ins().icmp_imm_s(IntCC::NotEqual, generation, -1);
                fx.when(usable, |fx| {
                    let next = fx.load(PTR, state_address, state::FREE_CELL);
                    let next = fx.b.ins().ireduce(types::I32, next);
                    fx.store(next, record, cell::PARENT);
                    let offset = fx.b.ins().isub(record, cells);
                    let size = fx.ptr(CELL_RECORD);
                    let index = fx.b.ins().udiv(offset, size);
                    let listed = fx.b.ins().iadd_imm_s(index, 1);
                    fx.store(listed, state_address, state::FREE_CELL);
                });
                vec![parent]
            },
            |fx| vec![fx.ptr(0)],
        );
        let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, parent[0], 0);
        (more, parent)
    });
}

/// The record of a cell's parent, zero for a cell without one.
fn parent_record(fx: &mut Fx, cells: Value, record: Value) -> Value {
    let parent = fx.load(types::I32, record, cell::PARENT);
    let parent = fx.b.ins().uextend(PTR, parent);
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, parent, 0);
    let index = fx.b.ins().iadd_imm_s(parent, -1);
    let offset = fx.b.ins().imul_imm_s(index, CELL_RECORD as i64);
    let above = fx.b.ins().iadd(cells, offset);
    let zero = fx.ptr(0);
    fx.b.ins().select(present, above, zero)
}

/// Closes a cell for its owner: its handles become stale, its charge zero, its pools leave their
/// domains' lists, and the task waiting on its charge is woken. The caller holds the lock.
fn close(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let closed = fx.int(types::I32, 0);
    fx.store(closed, record, cell::OPEN);
    let generation = fx.load(types::I32, record, cell::GENERATION);
    let next = fx.b.ins().iadd_imm_s(generation, 1);
    fx.store(next, record, cell::GENERATION);
    let zero = fx.ptr(0);
    fx.store(zero, record, cell::CHARGE);
    fx.repeat(&[], |fx, _| {
        let pool = fx.load(PTR, record, cell::POOLS);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, pool, 0);
        fx.when(present, |fx| unlist_pool(fx, pool, record));
        (present, Vec::new())
    });
    let record_arm = fx.load(PTR, record, cell::ARM);
    let armed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record_arm, 0);
    fx.when(armed, |fx| {
        let waiter = fx.load(PTR, record_arm, arm::WAITER);
        let waits = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
        fx.when(waits, |fx| {
            fx.store(zero, record_arm, arm::WAITER);
            lo.call_routine(fx, Routine::Wake, &[waiter]);
        });
    });
    let_go(lo, fx, record);
}

/// Puts a record first in the doubly linked list whose head is at `head_at`, linked through its
/// words at the offsets `next` and `previous`. The head is stored atomically, so that a walk
/// without a lock finds the record written whole.
fn link_first(fx: &mut Fx, record: Value, head_at: Value, next: u64, previous: u64) {
    let head = fx.load(PTR, head_at, 0);
    fx.store(head, record, next);
    let zero = fx.ptr(0);
    fx.store(zero, record, previous);
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
    fx.when(present, |fx| fx.store(record, head, previous));
    fx.atomic_store(record, head_at);
}

/// Takes a record out of a list `link_first` put it in.
fn take_out(fx: &mut Fx, record: Value, head_at: Value, next: u64, previous: u64) {
    let after = fx.load(PTR, record, next);
    let before = fx.load(PTR, record, previous);
    let inner = fx.b.ins().icmp_imm_s(IntCC::NotEqual, before, 0);
    let linked = fx.offset(before, next);
    let from = fx.b.ins().select(inner, linked, head_at);
    fx.store(after, from, 0);
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, after, 0);
    fx.when(present, |fx| fx.store(before, after, previous));
}

/// Takes a pool out of the lists of its domain and of its cell, given the cell's record.
fn unlist_pool(fx: &mut Fx, pool: Value, record: Value) {
    let domain = fx.load(PTR, pool, pool::DOMAIN);
    let pools = fx.offset(domain, tasks::domain::POOLS);
    take_out(fx, pool, pools, pool::NEXT, pool::PREVIOUS);
    let pools = fx.offset(record, cell::POOLS);
    take_out(fx, pool, pools, pool::CELL_NEXT, pool::CELL_PREVIOUS);
    let zero = fx.ptr(0);
    fx.store(zero, pool, pool::DOMAIN);
}

/// Adds a root cell whose supply is the `count` chunks from `first` and whose limit is their
/// size; gives its handle. The caller holds the lock.
pub fn region_cell(lo: &mut Lowering, fx: &mut Fx, first: Value, count: Value) -> Value {
    let limit = fx.b.ins().imul_imm_s(count, CHUNK as i64);
    let root = fx.int(PTR, -1);
    let handle = new_cell(lo, fx, limit, root);
    let words = fx.b.ins().iadd_imm_s(count, 63);
    let words = fx.b.ins().ushr_imm_s(words, 6);
    let size = fx.b.ins().imul_imm_s(words, 8);
    let size = fx.b.ins().iadd_imm_s(size, supply::MAP as i64);
    let record = lo.record_alloc(fx, size);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
    fx.when(missing, |fx| {
        super::report::raise_kind(lo, fx, "trap.exhausted")
    });
    fx.store(first, record, supply::BASE);
    fx.store(count, record, supply::COUNT);
    let cell = cell_record(lo, fx, handle);
    fx.store(record, cell, cell::SUPPLY);
    handle
}

/// A region's supply by its record.
fn region_supply(fx: &mut Fx, record: Value) -> heap::ChunkSupply {
    heap::ChunkSupply {
        base: fx.load(PTR, record, supply::BASE),
        count: fx.load(PTR, record, supply::COUNT),
        map: fx.offset(record, supply::MAP),
    }
}

/// Draws `count` chunks through a cell as one run holding it: charges every cell of its chain
/// and maps them, or gives zero when a cell of the chain is closed or would pass its limit, or the supply runs out.
fn draw(lo: &mut Lowering, fx: &mut Fx, handle: Value, count: Value) -> Value {
    let first = live_cell(lo, fx, handle);
    let bytes = fx.b.ins().imul_imm_s(count, CHUNK as i64);
    let fits = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
    let fits = chain_fits(lo, fx, first, bytes, fits);
    let mapped = fx.choose(
        fits,
        &[PTR],
        |fx| {
            let region = fx.load(PTR, first, cell::SUPPLY);
            let platform = fx.b.ins().icmp_imm_s(IntCC::Equal, region, 0);
            fx.choose_in(
                lo,
                platform,
                &[PTR],
                |lo, fx| vec![platform_chunks(lo, fx, count)],
                |lo, fx| {
                    let supply = region_supply(fx, region);
                    let base = heap::take_chunks(fx, supply, count);
                    let taken = fx.b.ins().icmp_imm_s(IntCC::NotEqual, base, 0);
                    fx.when(taken, |fx| {
                        let len = fx.b.ins().imul_imm_s(count, CHUNK as i64);
                        heap::clear(lo, fx, base, len);
                    });
                    vec![base]
                },
            )
        },
        |fx| vec![fx.ptr(0)],
    )[0];
    let drawn = fx.b.ins().icmp_imm_s(IntCC::NotEqual, mapped, 0);
    fx.when(drawn, |fx| {
        walk_chain(lo, fx, first, |fx, state_address, record| {
            let charge = fx.load(PTR, record, cell::CHARGE);
            let charged = fx.b.ins().iadd(charge, bytes);
            set_charge(fx, state_address, record, charged);
        });
        hold(fx, first);
    });
    mapped
}

/// Whether every cell of the chain from a record is open and stays within its limit with
/// `bytes` more charged.
fn chain_fits(lo: &mut Lowering, fx: &mut Fx, first: Value, bytes: Value, start: Value) -> Value {
    let state_address = lo.state(fx);
    let cells = fx.load(PTR, state_address, state::CELLS);
    let result = fx.repeat(&[first, start], |fx, state| {
        let (record, fits) = (state[0], state[1]);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
        let checked = fx.choose(
            present,
            &[PTR, types::I8],
            |fx| {
                let open = fx.load(types::I32, record, cell::OPEN);
                let open = fx.b.ins().icmp_imm_s(IntCC::NotEqual, open, 0);
                let limit = fx.load(PTR, record, cell::LIMIT);
                let charge = fx.load(PTR, record, cell::CHARGE);
                let room = fx.b.ins().isub(limit, charge);
                let within = fx.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, bytes, room);
                let below =
                    fx.b.ins()
                        .icmp(IntCC::UnsignedLessThanOrEqual, charge, limit);
                let ok = fx.b.ins().band(open, within);
                let ok = fx.b.ins().band(ok, below);
                let fits = fx.b.ins().band(fits, ok);
                vec![parent_record(fx, cells, record), fits]
            },
            |fx| vec![fx.ptr(0), fits],
        );
        let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, checked[0], 0);
        (more, checked)
    });
    result[1]
}

/// Runs `visit` on every cell record of the chain from a record, given the runtime state's
/// address.
fn walk_chain(
    lo: &mut Lowering,
    fx: &mut Fx,
    first: Value,
    visit: impl FnOnce(&mut Fx, Value, Value),
) {
    let state_address = lo.state(fx);
    let cells = fx.load(PTR, state_address, state::CELLS);
    let mut visit = Some(visit);
    fx.repeat(&[first], |fx, state| {
        let record = state[0];
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
        let next = fx.choose(
            present,
            &[PTR],
            |fx| {
                if let Some(visit) = visit.take() {
                    visit(fx, state_address, record);
                }
                vec![parent_record(fx, cells, record)]
            },
            |fx| vec![fx.ptr(0)],
        );
        let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next[0], 0);
        (more, next)
    });
}

/// Adds a chunk's bytes to every open cell of the chain from a record.
fn charge_chain(lo: &mut Lowering, fx: &mut Fx, first: Value, bytes: Value) {
    walk_chain(lo, fx, first, |fx, state_address, record| {
        let open = fx.load(types::I32, record, cell::OPEN);
        let open = fx.b.ins().icmp_imm_s(IntCC::NotEqual, open, 0);
        let charge = fx.load(PTR, record, cell::CHARGE);
        let more = fx.b.ins().iadd(charge, bytes);
        let kept = fx.b.ins().select(open, more, charge);
        set_charge(fx, state_address, record, kept);
    });
}

/// Sets a cell's charge to a value no less than it held, raising its peak to that value.
fn set_charge(fx: &mut Fx, state_address: Value, record: Value, charge: Value) {
    fx.store(charge, record, cell::CHARGE);
    let peak = fx.load(PTR, record, cell::PEAK);
    let peak = fx.b.ins().umax(peak, charge);
    fx.store(peak, record, cell::PEAK);
    left_band(fx, state_address, record, charge);
}

/// Subtracts a chunk's bytes from every open cell of the chain from a record.
fn uncharge(lo: &mut Lowering, fx: &mut Fx, first: Value, bytes: Value) {
    walk_chain(lo, fx, first, |fx, state_address, record| {
        let open = fx.load(types::I32, record, cell::OPEN);
        let open = fx.b.ins().icmp_imm_s(IntCC::NotEqual, open, 0);
        let charge = fx.load(PTR, record, cell::CHARGE);
        let less = fx.b.ins().isub(charge, bytes);
        let kept = fx.b.ins().select(open, less, charge);
        fx.store(kept, record, cell::CHARGE);
        left_band(fx, state_address, record, kept);
    });
}

/// When a cell's new charge lies outside its arm's band, widens the band to every charge and
/// lists the arm for a wake while a task waits on it and it is not listed. The caller holds the
/// lock.
fn left_band(fx: &mut Fx, state_address: Value, record: Value, charge: Value) {
    let record_arm = fx.load(PTR, record, cell::ARM);
    let armed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record_arm, 0);
    fx.when(armed, |fx| {
        let low = fx.load(PTR, record_arm, arm::LOW);
        let span = fx.load(PTR, record_arm, arm::SPAN);
        let left = outside(fx, charge, low, span);
        fx.when(left, |fx| {
            let zero = fx.ptr(0);
            fx.store(zero, record_arm, arm::LOW);
            let every = fx.int(PTR, -1);
            fx.store(every, record_arm, arm::SPAN);
            let waiter = fx.load(PTR, record_arm, arm::WAITER);
            let waits = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
            let listed = fx.load(PTR, record_arm, arm::LISTED);
            let unlisted = fx.b.ins().icmp_imm_s(IntCC::Equal, listed, 0);
            let lists = fx.b.ins().band(waits, unlisted);
            fx.when(lists, |fx| {
                let head = fx.load(PTR, state_address, state::LEFT);
                fx.store(head, record_arm, arm::NEXT);
                let one = fx.ptr(1);
                fx.store(one, record_arm, arm::LISTED);
                fx.store(record_arm, state_address, state::LEFT);
            });
        });
    });
}

/// Whether a charge lies outside the band of `span` charges from `low`.
pub fn outside(fx: &mut Fx, charge: Value, low: Value, span: Value) -> Value {
    let above = fx.b.ins().isub(charge, low);
    fx.b.ins()
        .icmp(IntCC::UnsignedGreaterThanOrEqual, above, span)
}

/// Wakes the task of each arm listed as having left its band, taking each arm out of the list
/// and its task out of the arm and waking the task under the lock, so that the task finds itself
/// woken once it retakes the lock to leave its wait.
pub fn wake_left(lo: &mut Lowering, fx: &mut Fx) {
    let state_address = lo.state(fx);
    let head = fx.load(PTR, state_address, state::LEFT);
    let pending = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
    fx.when(pending, |fx| {
        let lock = fx.offset(state_address, state::LOCK);
        fx.repeat(&[], |fx, _| {
            lo.call_routine(fx, Routine::Lock, &[lock]);
            let record_arm = fx.load(PTR, state_address, state::LEFT);
            let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record_arm, 0);
            let waiter = fx.choose(
                present,
                &[PTR],
                |fx| {
                    let next = fx.load(PTR, record_arm, arm::NEXT);
                    fx.store(next, state_address, state::LEFT);
                    let zero = fx.ptr(0);
                    fx.store(zero, record_arm, arm::LISTED);
                    let waiter = fx.load(PTR, record_arm, arm::WAITER);
                    fx.store(zero, record_arm, arm::WAITER);
                    vec![waiter]
                },
                |fx| vec![fx.ptr(0)],
            )[0];
            let waits = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
            fx.when(waits, |fx| {
                lo.call_routine(fx, Routine::Wake, &[waiter]);
            });
            lo.call_routine(fx, Routine::Unlock, &[lock]);
            (present, Vec::new())
        });
    });
}

/// An allocation of `size` bytes aligned to `align` through a cell, in a chunk of a domain;
/// zero on exhaustion. The caller holds the lock.
fn allocate(
    lo: &mut Lowering,
    fx: &mut Fx,
    handle: Value,
    size: Value,
    align: Value,
    domain: Value,
) -> Value {
    let large =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThan, size, CHUNK as i64);
    fx.choose_in(
        lo,
        large,
        &[PTR],
        |lo, fx| {
            let total = fx.b.ins().iadd_imm_s(size, CHUNK as i64 - 1);
            let count = fx.b.ins().ushr_imm_s(total, 16);
            let record = new_chunk(lo, fx, handle, count, domain);
            let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
            fx.choose(
                present,
                &[PTR],
                |fx| {
                    let one = fx.ptr(1);
                    fx.store(one, record, chunk::LIVE);
                    fx.store(size, record, chunk::USED);
                    vec![fx.load(PTR, record, chunk::BASE)]
                },
                |fx| vec![fx.ptr(0)],
            )
        },
        |lo, fx| vec![carve(lo, fx, handle, size, align, domain)],
    )[0]
}

/// Draws a run of chunks through a cell for a domain, with its record written, mapped and
/// linked; zero on exhaustion.
fn new_chunk(lo: &mut Lowering, fx: &mut Fx, handle: Value, count: Value, domain: Value) -> Value {
    let base = draw(lo, fx, handle, count);
    let drawn = fx.b.ins().icmp_imm_s(IntCC::NotEqual, base, 0);
    fx.choose(
        drawn,
        &[PTR],
        |fx| {
            let size = fx.ptr(chunk::SIZE);
            let record = lo.record_alloc(fx, size);
            let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
            fx.when(missing, |fx| {
                super::report::raise_kind(lo, fx, "trap.exhausted")
            });
            fx.store(handle, record, chunk::CELL);
            fx.store(domain, record, chunk::DOMAIN);
            fx.store(count, record, chunk::COUNT);
            fx.store(base, record, chunk::BASE);
            let chunks = fx.offset(domain, tasks::domain::CHUNKS);
            link_first(fx, record, chunks, chunk::NEXT, chunk::PREVIOUS);
            let leaf = map_leaf(lo, fx, base);
            fx.store(record, leaf, 0);
            vec![record]
        },
        |fx| vec![fx.ptr(0)],
    )[0]
}

/// The address of the chunk map's slot for the chunk at an address, its table made when
/// missing.
fn map_leaf(lo: &mut Lowering, fx: &mut Fx, base: Value) -> Value {
    let state_address = lo.state(fx);
    let roots = fx.load(PTR, state_address, state::CHUNK_MAP);
    let root = fx.b.ins().ushr_imm_s(base, 32);
    let root = fx.b.ins().imul_imm_s(root, 8);
    let root = fx.b.ins().iadd(roots, root);
    let table = fx.load(PTR, root, 0);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, table, 0);
    let table = fx.choose(
        missing,
        &[PTR],
        |fx| {
            let size = fx.ptr(MAP_LEAVES * 8);
            let table = lo.record_alloc(fx, size);
            let failed = fx.b.ins().icmp_imm_s(IntCC::Equal, table, 0);
            fx.when(failed, |fx| {
                super::report::raise_kind(lo, fx, "trap.exhausted")
            });
            fx.store(table, root, 0);
            vec![table]
        },
        |_| vec![table],
    )[0];
    let leaf = fx.b.ins().ushr_imm_s(base, 16);
    let leaf = fx.b.ins().band_imm_s(leaf, MAP_LEAVES as i64 - 1);
    let leaf = fx.b.ins().imul_imm_s(leaf, 8);
    fx.b.ins().iadd(table, leaf)
}

/// The least alignment of an allocation carved from a chunk on a machine target, which suits
/// devices reaching a DMA buffer of any type.
pub const MIN_ALIGN: u64 = 16;

/// The size class of a carved allocation of `size` bytes: its index and its bytes.
fn class_of(fx: &mut Fx, size: Value) -> (Value, Value) {
    let least = fx.ptr(GRANULE);
    let size = fx.b.ins().umax(size, least);
    let small =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, size, 128);
    let class = fx.choose(
        small,
        &[PTR, PTR],
        |fx| {
            let bytes = fx.b.ins().iadd_imm_s(size, GRANULE as i64 - 1);
            let bytes = fx.b.ins().band_imm_s(bytes, -(GRANULE as i64));
            let index = fx.b.ins().ushr_imm_s(bytes, 4);
            vec![fx.b.ins().iadd_imm_s(index, -1), bytes]
        },
        |fx| {
            let below = fx.b.ins().iadd_imm_s(size, -1);
            let zeros = fx.b.ins().clz(below);
            let top = fx.ptr(63);
            let exponent = fx.b.ins().isub(top, zeros);
            let shift = fx.b.ins().iadd_imm_s(exponent, -2);
            let one = fx.ptr(1);
            let step = fx.b.ins().ishl(one, shift);
            let mask = fx.b.ins().iadd_imm_s(step, -1);
            let bytes = fx.b.ins().iadd(size, mask);
            let inverse = fx.b.ins().bnot(mask);
            let bytes = fx.b.ins().band(bytes, inverse);
            let quarters = fx.b.ins().ushr(bytes, shift);
            let doublings = fx.b.ins().iadd_imm_s(exponent, -7);
            let doublings = fx.b.ins().ishl_imm_s(doublings, 2);
            let index = fx.b.ins().iadd(doublings, quarters);
            vec![fx.b.ins().iadd_imm_s(index, 3), bytes]
        },
    );
    (class[0], class[1])
}

/// The address of the head of a pool's free list of a size class.
fn free_head(fx: &mut Fx, pool: Value, index: Value) -> Value {
    let offset = fx.b.ins().ishl_imm_s(index, 3);
    let head = fx.b.ins().iadd(pool, offset);
    fx.offset(head, pool::FREE)
}

/// The address of the mark of the granule an address lies in, in a chunk's marks.
fn mark_at(fx: &mut Fx, record: Value, address: Value) -> Value {
    let base = fx.load(PTR, record, chunk::BASE);
    let offset = fx.b.ins().isub(address, base);
    let granule = fx.b.ins().ushr_imm_s(offset, 4);
    let marks = fx.load(PTR, record, chunk::MARKS);
    fx.b.ins().iadd(marks, granule)
}

/// Carves a small allocation in a domain for a cell, from the domain's pool for it; zero on
/// exhaustion.
fn carve(
    lo: &mut Lowering,
    fx: &mut Fx,
    handle: Value,
    size: Value,
    align: Value,
    domain: Value,
) -> Value {
    let pool = domain_pool(lo, fx, domain, handle);
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, pool, 0);
    fx.choose_in(
        lo,
        present,
        &[PTR],
        |lo, fx| vec![carve_from(lo, fx, pool, handle, size, align, domain)],
        |_, fx| vec![fx.ptr(0)],
    )[0]
}

/// Carves a small allocation from the chunk a domain's pool for a cell holds, on a machine
/// target at least `MIN_ALIGN`-aligned: a freed allocation of its size class when the pool holds
/// one, otherwise fresh bytes, a new chunk drawn when the chunk lacks room.
fn carve_from(
    lo: &mut Lowering,
    fx: &mut Fx,
    pool: Value,
    handle: Value,
    size: Value,
    align: Value,
    domain: Value,
) -> Value {
    let align = match lo.machine() {
        true => {
            let least = fx.ptr(MIN_ALIGN);
            fx.b.ins().umax(align, least)
        }
        false => align,
    };
    let shared =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, align, GRANULE as i64);
    let (index, bytes) = class_of(fx, size);
    let head_at = free_head(fx, pool, index);
    let head = fx.choose(
        shared,
        &[PTR],
        |fx| vec![fx.load(PTR, head_at, 0)],
        |fx| vec![fx.ptr(0)],
    )[0];
    let reused = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
    fx.choose_in(
        lo,
        reused,
        &[PTR],
        |lo, fx| {
            let next = fx.load(PTR, head, 0);
            fx.store(next, head_at, 0);
            let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
            fx.when(more, |fx| {
                let zero = fx.ptr(0);
                fx.store(zero, next, 8);
            });
            let base = fx.b.ins().band_imm_s(head, !(CHUNK as i64 - 1));
            let leaf = map_leaf(lo, fx, base);
            let record = fx.load(PTR, leaf, 0);
            let live = fx.load(PTR, record, chunk::LIVE);
            let live = fx.b.ins().iadd_imm_s(live, 1);
            fx.store(live, record, chunk::LIVE);
            let mark = mark_at(fx, record, head);
            let named = fx.b.ins().iadd_imm_s(index, 1);
            let named = fx.b.ins().ireduce(types::I8, named);
            fx.store(named, mark, 0);
            let zero = fx.ptr(0);
            lo.call_routine(fx, Routine::Fill, &[head, zero, bytes]);
            vec![head]
        },
        |lo, fx| {
            let rounded = fx.b.ins().iadd_imm_s(size, GRANULE as i64 - 1);
            let rounded = fx.b.ins().band_imm_s(rounded, -(GRANULE as i64));
            let taken = fx.b.ins().select(shared, bytes, rounded);
            let least = fx.ptr(GRANULE);
            let aligned = fx.b.ins().umax(align, least);
            let named = fx.b.ins().iadd_imm_s(index, 1);
            let unshared = fx.ptr(UNSHARED as u64);
            let named = fx.b.ins().select(shared, named, unshared);
            let named = fx.b.ins().ireduce(types::I8, named);
            vec![fresh(lo, fx, pool, handle, taken, aligned, named, domain)]
        },
    )[0]
}

/// Carves `size` fresh bytes aligned to `align`, marked `named`, from the chunk a pool holds, or
/// from a new chunk when it lacks room; zero on exhaustion. The pool then holds the one of both
/// with the most room left.
#[allow(clippy::too_many_arguments)]
fn fresh(
    lo: &mut Lowering,
    fx: &mut Fx,
    pool: Value,
    handle: Value,
    size: Value,
    align: Value,
    named: Value,
    domain: Value,
) -> Value {
    let current = fx.load(PTR, pool, pool::CHUNK);
    let start = |fx: &mut Fx, record: Value| {
        let used = fx.load(PTR, record, chunk::USED);
        let mask = fx.b.ins().iadd_imm_s(align, -1);
        let bumped = fx.b.ins().iadd(used, mask);
        let inverse = fx.b.ins().bnot(mask);
        fx.b.ins().band(bumped, inverse)
    };
    let has_chunk = fx.b.ins().icmp_imm_s(IntCC::NotEqual, current, 0);
    let fits = fx.choose(
        has_chunk,
        &[types::I8],
        |fx| {
            let offset = start(fx, current);
            let end = fx.b.ins().iadd(offset, size);
            vec![
                fx.b.ins()
                    .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, end, CHUNK as i64),
            ]
        },
        |fx| vec![fx.int(types::I8, 0)],
    )[0];
    let record = fx.choose(
        fits,
        &[PTR],
        |_| vec![current],
        |fx| {
            let one = fx.ptr(1);
            let record = new_chunk(lo, fx, handle, one, domain);
            let drawn = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
            fx.when(drawn, |fx| join_pool(lo, fx, record, pool));
            vec![record]
        },
    )[0];
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
    fx.choose(
        present,
        &[PTR],
        |fx| {
            let offset = start(fx, record);
            let end = fx.b.ins().iadd(offset, size);
            fx.store(end, record, chunk::USED);
            let live = fx.load(PTR, record, chunk::LIVE);
            let live = fx.b.ins().iadd_imm_s(live, 1);
            fx.store(live, record, chunk::LIVE);
            let drawn = fx.b.ins().bxor_imm_s(fits, 1);
            fx.when(drawn, |fx| {
                let roomier = fx.choose(
                    has_chunk,
                    &[types::I8],
                    |fx| {
                        let used = fx.load(PTR, current, chunk::USED);
                        vec![fx.b.ins().icmp(IntCC::UnsignedLessThan, end, used)]
                    },
                    |fx| vec![fx.int(types::I8, 1)],
                )[0];
                fx.when(roomier, |fx| fx.store(record, pool, pool::CHUNK));
            });
            let base = fx.load(PTR, record, chunk::BASE);
            let address = fx.b.ins().iadd(base, offset);
            let mark = mark_at(fx, record, address);
            fx.store(named, mark, 0);
            vec![address]
        },
        |fx| vec![fx.ptr(0)],
    )[0]
}

/// Gives a pool a chunk just drawn, with its marks.
fn join_pool(lo: &mut Lowering, fx: &mut Fx, record: Value, pool: Value) {
    let size = fx.ptr(GRANULES);
    let marks = lo.record_alloc(fx, size);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, marks, 0);
    fx.when(missing, |fx| {
        super::report::raise_kind(lo, fx, "trap.exhausted")
    });
    fx.store(marks, record, chunk::MARKS);
    fx.store(pool, record, chunk::POOL);
    let count = fx.load(PTR, pool, pool::COUNT);
    let count = fx.b.ins().iadd_imm_s(count, 1);
    fx.store(count, pool, pool::COUNT);
}

/// The pool of a domain for a cell handle, added with a first chunk when missing; zero when that
/// chunk cannot be drawn.
fn domain_pool(lo: &mut Lowering, fx: &mut Fx, domain: Value, handle: Value) -> Value {
    let head = fx.load(PTR, domain, tasks::domain::POOLS);
    let found = fx.repeat(&[head], |fx, state| {
        let pool = state[0];
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, pool, 0);
        let next = fx.choose(
            present,
            &[PTR, types::I8],
            |fx| {
                let cell = fx.load(PTR, pool, pool::CELL);
                let same = fx.b.ins().icmp(IntCC::Equal, cell, handle);
                let next = fx.load(PTR, pool, pool::NEXT);
                let next = fx.b.ins().select(same, pool, next);
                let again = fx.b.ins().bxor_imm_s(same, 1);
                vec![next, again]
            },
            |fx| vec![fx.ptr(0), fx.int(types::I8, 0)],
        );
        (next[1], vec![next[0]])
    })[0];
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, found, 0);
    fx.choose_in(
        lo,
        missing,
        &[PTR],
        |lo, fx| vec![add_pool(lo, fx, domain, handle)],
        |_, _| vec![found],
    )[0]
}

/// Adds a pool to a domain for a cell handle with a first chunk, zero when none can be drawn.
fn add_pool(lo: &mut Lowering, fx: &mut Fx, domain: Value, handle: Value) -> Value {
    let one = fx.ptr(1);
    let record = new_chunk(lo, fx, handle, one, domain);
    let drawn = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
    fx.choose_in(
        lo,
        drawn,
        &[PTR],
        |lo, fx| {
            let pool = pool_record(lo, fx);
            join_pool(lo, fx, record, pool);
            fx.store(record, pool, pool::CHUNK);
            fx.store(handle, pool, pool::CELL);
            fx.store(domain, pool, pool::DOMAIN);
            let cell = cell_record(lo, fx, handle);
            let pools = fx.offset(cell, cell::POOLS);
            link_first(fx, pool, pools, pool::CELL_NEXT, pool::CELL_PREVIOUS);
            let pools = fx.offset(domain, tasks::domain::POOLS);
            link_first(fx, pool, pools, pool::NEXT, pool::PREVIOUS);
            vec![pool]
        },
        |_, fx| vec![fx.ptr(0)],
    )[0]
}

/// The record of a pool that holds nothing: that of an ended pool when one is kept, else a new
/// one.
fn pool_record(lo: &mut Lowering, fx: &mut Fx) -> Value {
    let state_address = lo.state(fx);
    let kept = fx.load(PTR, state_address, state::FREE_POOLS);
    let reuse = fx.b.ins().icmp_imm_s(IntCC::NotEqual, kept, 0);
    fx.choose_in(
        lo,
        reuse,
        &[PTR],
        |_, fx| {
            let next = fx.load(PTR, kept, pool::NEXT);
            fx.store(next, state_address, state::FREE_POOLS);
            vec![kept]
        },
        |lo, fx| {
            let size = fx.ptr(pool::SIZE);
            let made = lo.record_alloc(fx, size);
            let failed = fx.b.ins().icmp_imm_s(IntCC::Equal, made, 0);
            fx.when(failed, |fx| {
                super::report::raise_kind(lo, fx, "trap.exhausted")
            });
            vec![made]
        },
    )[0]
}

/// The index of the size class a mark names, passed or not, at least `CLASSES` when it names none.
fn class_named(fx: &mut Fx, mark: Value) -> Value {
    let named = fx.load(types::I8, mark, 0);
    let named = fx.b.ins().uextend(PTR, named);
    let named = fx.b.ins().band_imm_s(named, PASSED_ALONE - 1);
    fx.b.ins().iadd_imm_s(named, -1)
}

/// Frees an allocation: its chunk returns once none of its allocations is live, and until then a
/// carved allocation of a size class joins the free list of the pool carving its chunk, and any
/// other loses its mark. The caller holds the lock.
fn release(lo: &mut Lowering, fx: &mut Fx, address: Value) {
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, address, 0);
    fx.when(present, |fx| {
        let base = fx.b.ins().band_imm_s(address, !(CHUNK as i64 - 1));
        let leaf = map_leaf(lo, fx, base);
        let record = fx.load(PTR, leaf, 0);
        let live = fx.load(PTR, record, chunk::LIVE);
        let live = fx.b.ins().iadd_imm_s(live, -1);
        fx.store(live, record, chunk::LIVE);
        let empty = fx.b.ins().icmp_imm_s(IntCC::Equal, live, 0);
        fx.choose_in(
            lo,
            empty,
            &[],
            |lo, fx| {
                return_chunk(lo, fx, record);
                Vec::new()
            },
            |_, fx| {
                let pool = fx.load(PTR, record, chunk::POOL);
                let pooled = fx.b.ins().icmp_imm_s(IntCC::NotEqual, pool, 0);
                let mark = mark_at(fx, record, address);
                let index = class_named(fx, mark);
                let classed =
                    fx.b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThan, index, CLASSES as i64);
                let listed = fx.b.ins().band(pooled, classed);
                fx.choose(
                    listed,
                    &[],
                    |fx| {
                        let head_at = free_head(fx, pool, index);
                        let head = fx.load(PTR, head_at, 0);
                        fx.store(head, address, 0);
                        let zero = fx.ptr(0);
                        fx.store(zero, address, 8);
                        let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, head, 0);
                        fx.when(more, |fx| fx.store(address, head, 8));
                        fx.store(address, head_at, 0);
                        let named = fx.b.ins().iadd_imm_s(index, 1);
                        let freed = fx.b.ins().bor_imm_s(named, FREED);
                        let freed = fx.b.ins().ireduce(types::I8, freed);
                        fx.store(freed, mark, 0);
                        Vec::new()
                    },
                    |fx| {
                        let none = fx.int(types::I8, 0);
                        fx.store(none, mark, 0);
                        Vec::new()
                    },
                );
                Vec::new()
            },
        );
    });
}

/// Returns a run of chunks by its record: takes it out of its domain, uncharges its chain,
/// returns it to its chain's supply, lets its cell go and drops its record. The caller holds the
/// lock.
pub fn return_chunk(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    detach(lo, fx, record);
    let handle = fx.load(PTR, record, chunk::CELL);
    let cell = cell_record(lo, fx, handle);
    let count = fx.load(PTR, record, chunk::COUNT);
    let bytes = fx.b.ins().imul_imm_s(count, CHUNK as i64);
    uncharge(lo, fx, cell, bytes);
    let base = fx.load(PTR, record, chunk::BASE);
    let leaf = map_leaf(lo, fx, base);
    let zero = fx.ptr(0);
    fx.store(zero, leaf, 0);
    let marks = fx.load(PTR, record, chunk::MARKS);
    let marked = fx.b.ins().icmp_imm_s(IntCC::NotEqual, marks, 0);
    fx.when(marked, |fx| lo.record_free(fx, marks));
    let region = fx.load(PTR, cell, cell::SUPPLY);
    let platform = fx.b.ins().icmp_imm_s(IntCC::Equal, region, 0);
    fx.choose_in(
        lo,
        platform,
        &[],
        |lo, fx| {
            let used = fx.load(PTR, record, chunk::USED);
            give_platform_chunks(lo, fx, base, count, used);
            Vec::new()
        },
        |_, fx| {
            let supply = region_supply(fx, region);
            heap::give_chunks(fx, supply, base, count);
            Vec::new()
        },
    );
    let_go(lo, fx, cell);
    lo.record_free(fx, record);
}

/// Draws `count` zeroed chunks from the platform: a kept single chunk when one is wanted and
/// kept, otherwise newly mapped ones; zero when the system refuses. The caller holds the lock.
fn platform_chunks(lo: &mut Lowering, fx: &mut Fx, count: Value) -> Value {
    let state = lo.state(fx);
    let kept = fx.load(PTR, state, state::KEPT_CHUNKS);
    let single = fx.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
    let held = fx.b.ins().icmp_imm_s(IntCC::NotEqual, kept, 0);
    let reuse = fx.b.ins().band(single, held);
    fx.choose_in(
        lo,
        reuse,
        &[PTR],
        |_, fx| {
            let next = fx.load(PTR, kept, 0);
            fx.store(next, state, state::KEPT_CHUNKS);
            let left = fx.load(PTR, state, state::KEPT_COUNT);
            let left = fx.b.ins().iadd_imm_s(left, -1);
            fx.store(left, state, state::KEPT_COUNT);
            let zero = fx.ptr(0);
            fx.store(zero, kept, 0);
            vec![kept]
        },
        |lo, fx| vec![system::map_chunks(lo, fx, count)],
    )[0]
}

/// Returns `count` chunks from `base`, of which the first `used` bytes were written, to the
/// platform: a single chunk is zeroed and kept for the next draws while fewer than `KEPT` are,
/// any other run unmapped. The caller holds the lock.
fn give_platform_chunks(lo: &mut Lowering, fx: &mut Fx, base: Value, count: Value, used: Value) {
    let state = lo.state(fx);
    let kept = fx.load(PTR, state, state::KEPT_COUNT);
    let single = fx.b.ins().icmp_imm_s(IntCC::Equal, count, 1);
    let room =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedLessThan, kept, KEPT as i64);
    let keep = fx.b.ins().band(single, room);
    fx.choose_in(
        lo,
        keep,
        &[],
        |lo, fx| {
            let zero = fx.ptr(0);
            lo.call_routine(fx, Routine::Fill, &[base, zero, used]);
            let head = fx.load(PTR, state, state::KEPT_CHUNKS);
            fx.store(head, base, 0);
            fx.store(base, state, state::KEPT_CHUNKS);
            let more = fx.b.ins().iadd_imm_s(kept, 1);
            fx.store(more, state, state::KEPT_COUNT);
            Vec::new()
        },
        |lo, fx| {
            system::unmap_chunks(lo, fx, base, count);
            Vec::new()
        },
    );
}

/// Takes a run of chunks out of its domain's list and out of the pool carving it, with its freed
/// allocations out of the pool's free lists; the pool ends with its last chunk.
fn detach(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let domain = fx.load(PTR, record, chunk::DOMAIN);
    let chunks = fx.offset(domain, tasks::domain::CHUNKS);
    take_out(fx, record, chunks, chunk::NEXT, chunk::PREVIOUS);
    let pool = fx.load(PTR, record, chunk::POOL);
    let pooled = fx.b.ins().icmp_imm_s(IntCC::NotEqual, pool, 0);
    fx.when(pooled, |fx| {
        let held = fx.load(PTR, pool, pool::CHUNK);
        let same = fx.b.ins().icmp(IntCC::Equal, held, record);
        fx.when(same, |fx| {
            let zero = fx.ptr(0);
            fx.store(zero, pool, pool::CHUNK);
        });
        let marks = fx.load(PTR, record, chunk::MARKS);
        let base = fx.load(PTR, record, chunk::BASE);
        let zero = fx.ptr(0);
        let granules = fx.ptr(GRANULES);
        fx.each(zero, granules, |fx, granule| {
            let mark = fx.b.ins().iadd(marks, granule);
            let named = fx.load(types::I8, mark, 0);
            let named = fx.b.ins().uextend(PTR, named);
            let freed = fx.b.ins().band_imm_s(named, FREED);
            let freed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, freed, 0);
            fx.when(freed, |fx| {
                let index = fx.b.ins().band_imm_s(named, FREED - 1);
                let index = fx.b.ins().iadd_imm_s(index, -1);
                let offset = fx.b.ins().ishl_imm_s(granule, 4);
                let block = fx.b.ins().iadd(base, offset);
                unlink(fx, pool, index, block);
            });
        });
        fx.store(zero, record, chunk::POOL);
        let count = fx.load(PTR, pool, pool::COUNT);
        let count = fx.b.ins().iadd_imm_s(count, -1);
        fx.store(count, pool, pool::COUNT);
        let empty = fx.b.ins().icmp_imm_s(IntCC::Equal, count, 0);
        fx.when(empty, |fx| end_pool(lo, fx, pool));
    });
}

/// Ends a pool without chunks, taking it out of its lists while its cell is open, and keeps its
/// record for the next pool. The caller holds the lock.
fn end_pool(lo: &mut Lowering, fx: &mut Fx, pool: Value) {
    let domain = fx.load(PTR, pool, pool::DOMAIN);
    let listed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, domain, 0);
    fx.when(listed, |fx| {
        let handle = fx.load(PTR, pool, pool::CELL);
        let cell = cell_record(lo, fx, handle);
        unlist_pool(fx, pool, cell);
    });
    let state_address = lo.state(fx);
    let free = fx.load(PTR, state_address, state::FREE_POOLS);
    fx.store(free, pool, pool::NEXT);
    fx.store(pool, state_address, state::FREE_POOLS);
}

/// Takes a freed allocation out of its pool's free list of a size class.
fn unlink(fx: &mut Fx, pool: Value, index: Value, block: Value) {
    let next = fx.load(PTR, block, 0);
    let previous = fx.load(PTR, block, 8);
    let first = fx.b.ins().icmp_imm_s(IntCC::Equal, previous, 0);
    fx.choose(
        first,
        &[],
        |fx| {
            let head_at = free_head(fx, pool, index);
            fx.store(next, head_at, 0);
            Vec::new()
        },
        |fx| {
            fx.store(next, previous, 0);
            Vec::new()
        },
    );
    let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
    fx.when(more, |fx| fx.store(previous, next, 8));
}

/// The record of the run of chunks an allocation lies at the start of, zero for an address no
/// chunk holds.
fn chunk_of(lo: &mut Lowering, fx: &mut Fx, address: Value) -> Value {
    let root = fx.b.ins().ushr_imm_s(address, 32);
    let mapped =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedLessThan, root, MAP_ROOTS as i64);
    fx.choose_in(
        lo,
        mapped,
        &[PTR],
        |lo, fx| {
            let state_address = lo.state(fx);
            let roots = fx.load(PTR, state_address, state::CHUNK_MAP);
            let slot = fx.b.ins().imul_imm_s(root, 8);
            let slot = fx.b.ins().iadd(roots, slot);
            let table = fx.load(PTR, slot, 0);
            let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, table, 0);
            fx.choose(
                present,
                &[PTR],
                |fx| {
                    let leaf = fx.b.ins().ushr_imm_s(address, 16);
                    let leaf = fx.b.ins().band_imm_s(leaf, MAP_LEAVES as i64 - 1);
                    let leaf = fx.b.ins().imul_imm_s(leaf, 8);
                    let leaf = fx.b.ins().iadd(table, leaf);
                    vec![fx.load(PTR, leaf, 0)]
                },
                |fx| vec![fx.ptr(0)],
            )
        },
        |_, fx| vec![fx.ptr(0)],
    )[0]
}

/// The cell handle an allocation was drawn through.
pub fn cell_of(lo: &mut Lowering, fx: &mut Fx, address: Value) -> Value {
    let state_address = lo.state(fx);
    let lock = fx.offset(state_address, state::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let record = chunk_of(lo, fx, address);
    let cell = fx.load(PTR, record, chunk::CELL);
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    cell
}

/// `Lift(address, target) -> address`: moves an allocation to the domain a target names when a
/// domain nested in it owns the run of chunks it lies in, or with `COPY` set in the target, a
/// domain it is nested in. `COPY` has a copy replace a carved allocation that shares its chunk;
/// otherwise, or when no copy is carved, the allocation passes to a domain enclosing its owner
/// alone or with the run, and to a nested one only with the run.
fn lift(lo: &mut Lowering, fx: &mut Fx, address: Value, target: Value) -> Value {
    let to = fx.b.ins().band_imm_s(target, !COPY);
    let record = chunk_of(lo, fx, address);
    let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, record, 0);
    fx.choose_in(
        lo,
        present,
        &[PTR],
        |lo, fx| {
            let owner = fx.load(PTR, record, chunk::DOMAIN);
            let inside = tasks::nested_in(fx, owner, to);
            let enters = tasks::nested_in(fx, to, owner);
            let copying = fx.b.ins().icmp(IntCC::NotEqual, target, to);
            let enters = fx.b.ins().band(enters, copying);
            let moves = fx.b.ins().bor(inside, enters);
            fx.choose_in(
                lo,
                moves,
                &[PTR],
                |lo, fx| {
                    let copy = copy_out(lo, fx, record, address, target, to);
                    let kept = fx.b.ins().icmp_imm_s(IntCC::Equal, copy, 0);
                    let live = fx.load(PTR, record, chunk::LIVE);
                    let shared = fx.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, live, 1);
                    let stays = fx.b.ins().band(enters, shared);
                    let passes = fx.b.ins().bxor_imm_s(stays, 1);
                    let passes = fx.b.ins().band(kept, passes);
                    fx.when(passes, |fx| pass(lo, fx, record, address, to));
                    vec![fx.b.ins().select(kept, address, copy)]
                },
                |_, _| vec![address],
            )
        },
        |_, _| vec![address],
    )[0]
}

/// The copy of a carved allocation of a run that `COPY` in the target asks for and that other
/// allocations share, carved in the domain for the cell the run would be charged to, else for
/// the run's own; the original is freed. Zero when none is carved.
fn copy_out(
    lo: &mut Lowering,
    fx: &mut Fx,
    record: Value,
    address: Value,
    target: Value,
    to: Value,
) -> Value {
    let copying = fx.b.ins().band_imm_s(target, COPY);
    let copying = fx.b.ins().icmp_imm_s(IntCC::NotEqual, copying, 0);
    let marks = fx.load(PTR, record, chunk::MARKS);
    let marked = fx.b.ins().icmp_imm_s(IntCC::NotEqual, marks, 0);
    let live = fx.load(PTR, record, chunk::LIVE);
    let shared = fx.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, live, 1);
    let wanted = fx.b.ins().band(copying, marked);
    let wanted = fx.b.ins().band(wanted, shared);
    fx.choose_in(
        lo,
        wanted,
        &[PTR],
        |lo, fx| {
            let mark = mark_at(fx, record, address);
            let index = class_named(fx, mark);
            let classed =
                fx.b.ins()
                    .icmp_imm_s(IntCC::UnsignedLessThan, index, CLASSES as i64);
            fx.choose_in(
                lo,
                classed,
                &[PTR],
                |lo, fx| {
                    let bytes = class_bytes(fx, index);
                    let old = fx.load(PTR, record, chunk::CELL);
                    let new = fx.load(PTR, to, tasks::domain::CELL);
                    let into = joining(lo, fx, old, new);
                    let joins = fx.b.ins().icmp_imm_s(IntCC::NotEqual, into, 0);
                    let first = fx.b.ins().select(joins, new, old);
                    let align = fx.ptr(GRANULE);
                    let copy = carve(lo, fx, first, bytes, align, to);
                    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, copy, 0);
                    let other = fx.b.ins().icmp(IntCC::NotEqual, first, old);
                    let retry = fx.b.ins().band(missing, other);
                    let copy = fx.choose_in(
                        lo,
                        retry,
                        &[PTR],
                        |lo, fx| vec![carve(lo, fx, old, bytes, align, to)],
                        |_, _| vec![copy],
                    )[0];
                    let carved = fx.b.ins().icmp_imm_s(IntCC::NotEqual, copy, 0);
                    fx.when(carved, |fx| {
                        lo.call_routine(fx, Routine::Copy, &[copy, address, bytes]);
                        release(lo, fx, address);
                    });
                    vec![copy]
                },
                |_, fx| vec![fx.ptr(0)],
            )
        },
        |_, fx| vec![fx.ptr(0)],
    )[0]
}

/// The bytes of a size class by index, as `class_of` gives them.
fn class_bytes(fx: &mut Fx, index: Value) -> Value {
    let small = fx.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, index, 8);
    fx.choose(
        small,
        &[PTR],
        |fx| {
            let granules = fx.b.ins().iadd_imm_s(index, 1);
            vec![fx.b.ins().ishl_imm_s(granules, 4)]
        },
        |fx| {
            let above = fx.b.ins().iadd_imm_s(index, -8);
            let quarter = fx.b.ins().band_imm_s(above, 3);
            let quarters = fx.b.ins().iadd_imm_s(quarter, 5);
            let doublings = fx.b.ins().ushr_imm_s(above, 2);
            let shift = fx.b.ins().iadd_imm_s(doublings, 5);
            vec![fx.b.ins().ishl(quarters, shift)]
        },
    )[0]
}

/// Passes an allocation of a run of chunks to a domain enclosing the run's: alone, its mark
/// saying so and the domain an heir of the run, when it shares its chunk with others, and
/// otherwise with the run.
fn pass(lo: &mut Lowering, fx: &mut Fx, record: Value, address: Value, to: Value) {
    let live = fx.load(PTR, record, chunk::LIVE);
    let shared = fx.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, live, 1);
    fx.choose_in(
        lo,
        shared,
        &[],
        |_, fx| {
            let mark = mark_at(fx, record, address);
            let named = fx.load(types::I8, mark, 0);
            let passed = fx.b.ins().bor_imm_s(named, PASSED_ALONE);
            fx.store(passed, mark, 0);
            let heir = fx.load(PTR, record, chunk::HEIR);
            let none = fx.b.ins().icmp_imm_s(IntCC::Equal, heir, 0);
            let widens = fx.choose(
                none,
                &[types::I8],
                |fx| vec![fx.int(types::I8, 1)],
                |fx| vec![tasks::nested_in(fx, heir, to)],
            )[0];
            fx.when(widens, |fx| fx.store(to, record, chunk::HEIR));
            Vec::new()
        },
        |lo, fx| {
            pass_run(lo, fx, record, to);
            Vec::new()
        },
    );
}

/// Takes a run of chunks out of its domain, which ends: it passes to its heir with the
/// allocations that passed alone, the others dropped, and returns when none is left. The caller
/// holds the lock.
fn leave_domain(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let heir = fx.load(PTR, record, chunk::HEIR);
    let inherited = fx.b.ins().icmp_imm_s(IntCC::NotEqual, heir, 0);
    let live = fx.choose(
        inherited,
        &[PTR],
        |fx| vec![keep_passed(fx, record)],
        |fx| vec![fx.ptr(0)],
    )[0];
    let left = fx.b.ins().icmp_imm_s(IntCC::NotEqual, live, 0);
    fx.choose_in(
        lo,
        left,
        &[],
        |lo, fx| {
            fx.store(live, record, chunk::LIVE);
            pass_run(lo, fx, record, heir);
            Vec::new()
        },
        |lo, fx| {
            return_chunk(lo, fx, record);
            Vec::new()
        },
    );
}

/// Drops the live allocations of a carved chunk that did not pass alone, their marks with them,
/// and takes the passed bit out of the marks of the others; gives how many those are.
fn keep_passed(fx: &mut Fx, record: Value) -> Value {
    let marks = fx.load(PTR, record, chunk::MARKS);
    let zero = fx.ptr(0);
    let kept = fx.repeat(&[zero, zero], |fx, state| {
        let mark = fx.b.ins().iadd(marks, state[0]);
        let named = fx.load(types::I8, mark, 0);
        let named = fx.b.ins().uextend(PTR, named);
        let freed = fx.b.ins().band_imm_s(named, FREED);
        let passed = fx.b.ins().band_imm_s(named, PASSED_ALONE);
        let passed = fx.b.ins().icmp_imm_s(IntCC::NotEqual, passed, 0);
        let class = fx.b.ins().band_imm_s(named, PASSED_ALONE - 1);
        let none = fx.ptr(0);
        let class = fx.b.ins().select(passed, class, none);
        let held = fx.b.ins().icmp_imm_s(IntCC::NotEqual, freed, 0);
        let named = fx.b.ins().select(held, named, class);
        let named = fx.b.ins().ireduce(types::I8, named);
        fx.store(named, mark, 0);
        let one = fx.b.ins().uextend(PTR, passed);
        let count = fx.b.ins().iadd(state[1], one);
        let next = fx.b.ins().iadd_imm_s(state[0], 1);
        let more =
            fx.b.ins()
                .icmp_imm_s(IntCC::UnsignedLessThan, next, GRANULES as i64);
        (more, vec![next, count])
    });
    kept[1]
}

/// Passes a run of chunks to a domain, out of its pool, charged as `recharge` charges it.
fn pass_run(lo: &mut Lowering, fx: &mut Fx, record: Value, to: Value) {
    detach(lo, fx, record);
    fx.store(to, record, chunk::DOMAIN);
    let none = fx.ptr(0);
    fx.store(none, record, chunk::HEIR);
    let chunks = fx.offset(to, tasks::domain::CHUNKS);
    link_first(fx, record, chunks, chunk::NEXT, chunk::PREVIOUS);
    recharge(lo, fx, record, to);
}

/// Charges a run of chunks passed to a domain to the domain's cell instead of the cell it is
/// charged to, when that cell is open, the chains of both draw from one supply and, once its bytes leave the old
/// chain, every cell of the new one is open and has room for them; otherwise they return to the
/// old chain.
fn recharge(lo: &mut Lowering, fx: &mut Fx, record: Value, to: Value) {
    let old = fx.load(PTR, record, chunk::CELL);
    let new = fx.load(PTR, to, tasks::domain::CELL);
    let into = joining(lo, fx, old, new);
    let joins = fx.b.ins().icmp_imm_s(IntCC::NotEqual, into, 0);
    let differ = fx.b.ins().icmp(IntCC::NotEqual, old, new);
    let moves = fx.b.ins().band(joins, differ);
    fx.when(moves, |fx| {
        let from = cell_record(lo, fx, old);
        let count = fx.load(PTR, record, chunk::COUNT);
        let bytes = fx.b.ins().imul_imm_s(count, CHUNK as i64);
        uncharge(lo, fx, from, bytes);
        let open = fx.int(types::I8, 1);
        let fits = chain_fits(lo, fx, into, bytes, open);
        let chain = fx.b.ins().select(fits, into, from);
        charge_chain(lo, fx, chain, bytes);
        fx.when(fits, |fx| {
            fx.store(new, record, chunk::CELL);
            hold(fx, into);
            let_go(lo, fx, from);
        });
    });
}

/// The record of the cell `new` names when a run of chunks charged to the cell `old` names can be
/// charged to it: when it is not closed and draws from the same supply; zero otherwise.
fn joining(lo: &mut Lowering, fx: &mut Fx, old: Value, new: Value) -> Value {
    let from = cell_record(lo, fx, old);
    let into = live_cell(lo, fx, new);
    let live = fx.b.ins().icmp_imm_s(IntCC::NotEqual, into, 0);
    fx.choose(
        live,
        &[PTR],
        |fx| {
            let supply = fx.load(PTR, from, cell::SUPPLY);
            let wanted = fx.load(PTR, into, cell::SUPPLY);
            let shared = fx.b.ins().icmp(IntCC::Equal, supply, wanted);
            let zero = fx.ptr(0);
            vec![fx.b.ins().select(shared, into, zero)]
        },
        |fx| vec![fx.ptr(0)],
    )[0]
}
