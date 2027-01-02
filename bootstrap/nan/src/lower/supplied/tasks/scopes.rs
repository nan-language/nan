//! Task scopes, their children and join handles, and races.
//!
//! A scope's record is its region, its lock, the state of its kept failure (none, being
//! recorded, a value of its failure type, or a cancellation's origin), that origin, its
//! executor's cell, the count of what references it, whether its call has returned, and its
//! kept failure. A child's record keeps its scope as owner; a join handle is the child's
//! record. A race's record is its region, its lock and the task that decided it.

use cranelift_codegen::ir::{InstBuilder, MemFlagsData, Value, condcodes::IntCC, types};
use cranelift_module::FuncId;

use super::super::super::body::{Body, Held};
use super::super::super::call::adapt_value;
use super::super::super::fx::{Fx, PTR};
use super::super::super::runtime::regions::{self, region};
use super::super::super::runtime::tasks::{self, flag, task};
use super::super::super::runtime::{Routine, report, tables};
use super::super::super::stack::{Family, Kind};
use super::super::super::{Glue, Lowering, transfer};
use super::super::Supply;
use super::super::mem::lists::fn_param;
use crate::check::ty::{FnTy, Ty};
use crate::nir::{Callable, FnRef, NTy, Op, Operand, Role, Value as NirValue};

mod scope {
    pub const LOCK: u64 = 40;
    pub const FAILED: u64 = 48;
    pub const ORIGIN: u64 = 56;
    /// The cell its children's stacks and records are drawn through, and its executor's handle.
    pub const EXECUTOR: u64 = 64;
    pub const HANDLE: u64 = 72;
    pub const REFS: u64 = 80;
    pub const RETURNED: u64 = 88;
    pub const FAILURE: u64 = 96;
}

/// The states of a scope's kept failure.
mod kept {
    pub const RECORDING: i64 = 1;
    pub const VALUE: i64 = 2;
    pub const CANCELLATION: i64 = 3;
}

mod race {
    pub const LOCK: u64 = 40;
    pub const DECIDED: u64 = 48;
    pub const SIZE: u64 = 56;
}

pub fn lower(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    match supply.path.as_str() {
        "task::scope" => scope_call(lo, fx, supply, None),
        "task::scope_on" => {
            let cell = fx.load(PTR, supply.param(1).address(), 0);
            scope_call(lo, fx, supply, Some(cell));
        }
        "task::race" => race_call(lo, fx, supply),
        "task::Scope.cancel" => {
            let record = fx.load(PTR, supply.param(0).address(), 0);
            lo.call_routine(fx, Routine::Cancel, &[record]);
            supply.done(lo, fx);
        }
        "task::Scope.is_cancelled" => {
            let record = fx.load(PTR, supply.param(0).address(), 0);
            let origin = regions::origin(fx, record);
            let cancelled = fx.b.ins().icmp_imm_s(IntCC::NotEqual, origin, 0);
            supply.ret(lo, fx, Held::Scalar(cancelled));
        }
        "task::Scope.spawn" | "task::Scope.spawn_sized" => {
            let child_ty = fn_param(supply, 1);
            let scope_record = fx.load(PTR, supply.param(0).address(), 0);
            let child = supply.param(1).address();
            let stack =
                (supply.path == "task::Scope.spawn_sized").then(|| supply.param(2).scalar());
            let join = spawn_child(lo, fx, scope_record, child, &child_ty, None, stack);
            let sret = supply.sret.expect("a join handle's address");
            fx.store(join, sret, 0);
            supply.done(lo, fx);
        }
        "task::Join.join" => join(lo, fx, supply),
        other => panic!("no lowering of {other}"),
    }
}

/// A call of `task::Scope.spawn` or `spawn_sized` lowered where it is written: at a lexical
/// spawn, the child's failure converts to the failure type of its scope's body closure.
pub fn spawn_at(body: &mut Body, operands: &[Operand]) -> Held {
    let scope_fails = lexical_scope(body, &operands[0]);
    let (receiver, receiver_nty) = body.operand(&operands[0]);
    let receiver = super::address_of(body.lo, body.fx, receiver_nty.ty(), receiver);
    let scope_record = body.fx.load(PTR, receiver, 0);
    let (child, child_nty) = body.operand(&operands[1]);
    let Ty::Fn(child_ty) = child_nty.ty().clone() else {
        panic!("a spawned task fn value");
    };
    let child = super::address_of(body.lo, body.fx, child_nty.ty(), child);
    let stack = operands.get(2).map(|operand| {
        let (stack, stack_nty) = body.operand(operand);
        match stack_nty {
            NTy::Owned(_) => stack.scalar(),
            _ => body.fx.load(PTR, stack.address(), 0),
        }
    });
    let join = spawn_child(
        body.lo,
        body.fx,
        scope_record,
        child,
        &child_ty,
        scope_fails,
        stack,
    );
    let slot = body.fx.slot(8, 8);
    body.fx.store(join, slot, 0);
    Held::Address(slot)
}

/// Whether a call names `task::Scope.spawn` or `spawn_sized`.
pub fn is_spawn(lo: &Lowering, fn_ref: &FnRef) -> bool {
    matches!(fn_ref.callable, Callable::Item { item, role: Role::Body, .. }
        if lo.ck.db.is_std(item)
            && matches!(lo.ck.db.canonical(item).as_str(), "task::Scope.spawn" | "task::Scope.spawn_sized"))
}

/// The failure type of the body closure whose parameter a spawn's receiver is, reached through
/// the captures of the closures nested in it; none when the spawn is not lexical.
fn lexical_scope(body: &Body, receiver: &Operand) -> Option<Ty> {
    let value = match receiver {
        Operand::Value(value) => *value,
        Operand::Place(_, place) if place.steps.is_empty() => place.root,
        _ => return None,
    };
    let unit = body.unit.clone();
    let mut function = body.function;
    let mut value = value;
    loop {
        let nir = &unit.functions[function];
        let position = nir.params.iter().position(|param| param.value == value)?;
        nir.closure.as_ref()?;
        let captures = body.lo.closure_captures(&unit, nir.index);
        if position >= captures {
            let first = nir.params.get(captures)?;
            let is_scope = body.lo.ck.is_std(nir.ty(first.value).ty(), "task::Scope");
            if position != captures || !is_scope {
                return None;
            }
            return scope_failure(body, &unit, nir.index);
        }
        let (parent, operand) =
            unit.functions
                .iter()
                .enumerate()
                .find_map(|(index, candidate)| {
                    candidate
                        .blocks
                        .iter()
                        .flat_map(|block| &block.insts)
                        .find_map(|inst| match &inst.op {
                            Op::Closure {
                                index: closure,
                                captures,
                            } if *closure == nir.index => {
                                Some((index, captures.get(position)?.clone()))
                            }
                            _ => None,
                        })
                })?;
        value = match operand {
            Operand::Value(value) => value,
            Operand::Place(_, place) if place.steps.is_empty() => place.root,
            _ => return None,
        };
        function = parent;
    }
}

/// The failure type of the `task::scope` or `scope_on` call whose body argument is the closure of
/// index `closure`, written there.
fn scope_failure(body: &Body, unit: &crate::nir::Unit, closure: u32) -> Option<Ty> {
    for function in &unit.functions {
        let insts = function.blocks.iter().flat_map(|block| &block.insts);
        let Some(created) = insts
            .filter_map(|inst| match &inst.op {
                Op::Closure { index, .. } if *index == closure => inst.result,
                _ => None,
            })
            .next()
        else {
            continue;
        };
        let holders: Vec<NirValue> = std::iter::once(created)
            .chain(
                function
                    .blocks
                    .iter()
                    .flat_map(|block| &block.insts)
                    .filter_map(|inst| match &inst.op {
                        Op::Init(place, Operand::Value(value))
                            if *value == created && place.steps.is_empty() =>
                        {
                            Some(place.root)
                        }
                        _ => None,
                    }),
            )
            .collect();
        let names = |operand: &Operand| match operand {
            Operand::Value(value) => holders.contains(value),
            Operand::Place(_, place) => place.steps.is_empty() && holders.contains(&place.root),
            _ => false,
        };
        let calls = function.blocks.iter().flat_map(|block| {
            let terminator = match &block.term {
                crate::nir::Terminator::Call { call, .. } => Some(call),
                _ => None,
            };
            block
                .insts
                .iter()
                .filter_map(|inst| match &inst.op {
                    Op::Call(call) => Some(call),
                    _ => None,
                })
                .chain(terminator)
        });
        for call in calls {
            let crate::nir::Callee::Fn(fn_ref) = &call.callee else {
                continue;
            };
            let Callable::Item { item, .. } = fn_ref.callable else {
                continue;
            };
            if matches!(
                body.lo.ck.db.canonical(item).as_str(),
                "task::scope" | "task::scope_on"
            ) && call.args.last().is_some_and(names)
            {
                return fn_ref
                    .args
                    .first()
                    .and_then(crate::check::ty::Arg::ty)
                    .map(|ty| body.subst.ty(ty));
            }
        }
    }
    None
}

/// `task::scope(exec, body: b)`, and `task::scope_on(exec, alloc, body: b)` with the cell of
/// `alloc`, through which its children's stacks and records are drawn rather than through the
/// executor's.
fn scope_call(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, cell: Option<Value>) {
    let fails = supply.type_arg(0);
    let body_at = supply.params.len() - 1;
    let body_ty = fn_param(supply, body_at);
    let (live, [own, _, _, _]) = super::executor(lo, fx, supply.param(0).address());
    let stale = fx.b.ins().bxor_imm_s(live, 1);
    fx.when(stale, |fx| {
        let none = fx.ptr(0);
        super::fail_cancelled(lo, fx, supply, none);
    });
    let layout = lo.layout(&fails);
    let size = fx.ptr(scope::FAILURE + layout.size.max(8));
    let record = lo.call_routine(fx, Routine::RegionOpen, &[size])[0];
    fx.store(cell.unwrap_or(own), record, scope::EXECUTOR);
    let handle = fx.load(PTR, supply.param(0).address(), 0);
    fx.store(handle, record, scope::HANDLE);
    let one = fx.ptr(1);
    fx.store(one, record, scope::REFS);
    let current = tasks::current_task(lo, fx);
    let enclosing = fx.load(PTR, current, task::REGION);
    fx.store(record, current, task::REGION);
    let value = fx.slot(8, 8);
    fx.store(record, value, 0);
    let called = lo.call_value(
        fx,
        &body_ty,
        supply.param(body_at).address(),
        &[Held::Address(value)],
    );
    fx.store(enclosing, current, task::REGION);
    if let (Some(failed), Some(failure)) = (called.failed, called.failure) {
        fx.when(failed, |fx| {
            let held = lo.held_at(fx, &fails, failure);
            keep_failure(lo, fx, record, &fails, held);
        });
    }
    wait_children(lo, fx, record, region::LIVE);
    let state = fx.load(PTR, record, scope::FAILED);
    let target = supply.failure.expect("a scope's failure address");
    let value_kept = fx.b.ins().icmp_imm_s(IntCC::Equal, state, kept::VALUE);
    fx.when(value_kept, |fx| {
        let kept = fx.offset(record, scope::FAILURE);
        let held = lo.held_at(fx, &fails, kept);
        lo.store_held(fx, target, held, &fails);
    });
    let cancellation_kept =
        fx.b.ins()
            .icmp_imm_s(IntCC::Equal, state, kept::CANCELLATION);
    fx.when(cancellation_kept, |fx| {
        let origin = fx.load(PTR, record, scope::ORIGIN);
        let held = lo.cancellation(fx, &fails, origin);
        lo.store_held(fx, target, held, &fails);
    });
    let one = fx.ptr(1);
    fx.store(one, record, scope::RETURNED);
    unreference(lo, fx, record);
    let failed =
        fx.b.ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, state, kept::VALUE);
    fx.when(failed, |fx| supply.fail(fx));
    supply.done(lo, fx);
}

/// Keeps a failure of a scope's failure type as the scope's failure unless it is a cancellation
/// of the scope itself, which the scope absorbs, or another failure was kept first, which it
/// releases.
fn keep_failure(lo: &mut Lowering, fx: &mut Fx, record: Value, fails: &Ty, held: Held) {
    let id = fx.load(PTR, record, region::ID);
    let absorbed = match lo.cancellation_origin(fx, fails, held) {
        Some((is_cancellation, origin)) => {
            let own = fx.b.ins().icmp(IntCC::Equal, origin, id);
            fx.b.ins().band(is_cancellation, own)
        }
        None => fx.int(types::I8, 0),
    };
    let recorded = fx.b.ins().bxor_imm_s(absorbed, 1);
    fx.when(recorded, |fx| {
        let first = claim(lo, fx, record);
        let fails = fails.clone();
        fx.choose_in(
            lo,
            first,
            &[],
            |lo, fx| {
                let kept = fx.offset(record, scope::FAILURE);
                lo.store_held(fx, kept, held, &fails);
                settle_kept(lo, fx, record, kept::VALUE);
                Vec::new()
            },
            |lo, fx| {
                let address = super::address_of(lo, fx, &fails, held);
                lo.release(fx, &fails, address);
                Vec::new()
            },
        );
    });
}

/// Claims a scope's kept failure: nonzero for the first claimant.
fn claim(_lo: &mut Lowering, fx: &mut Fx, record: Value) -> Value {
    let state = fx.offset(record, scope::FAILED);
    let zero = fx.ptr(0);
    let recording = fx.ptr(kept::RECORDING as u64);
    let previous =
        fx.b.ins()
            .atomic_cas(MemFlagsData::trusted(), state, zero, recording);
    fx.b.ins().icmp_imm_s(IntCC::Equal, previous, 0)
}

/// Ends the recording of a scope's kept failure and cancels the scope.
fn settle_kept(lo: &mut Lowering, fx: &mut Fx, record: Value, state: i64) {
    let word = fx.offset(record, scope::FAILED);
    let state = fx.ptr(state as u64);
    fx.atomic_store(state, word);
    lo.call_routine(fx, Routine::Cancel, &[record]);
}

/// Waits until a construct has no live task, whatever cancellation reaches the waiting task.
fn wait_children(lo: &mut Lowering, fx: &mut Fx, record: Value, live_at: u64) {
    let lock = fx.offset(record, scope::LOCK);
    let current = tasks::current_task(lo, fx);
    fx.repeat(&[], |fx, _| {
        lo.call_routine(fx, Routine::Lock, &[lock]);
        let live = fx.load(PTR, record, live_at);
        let waiting = fx.b.ins().icmp_imm_s(IntCC::NotEqual, live, 0);
        fx.when(waiting, |fx| fx.store(current, record, region::WAITER));
        lo.call_routine(fx, Routine::Unlock, &[lock]);
        fx.when(waiting, |fx| {
            lo.call_routine(fx, Routine::Park, &[]);
        });
        (waiting, Vec::new())
    });
}

/// Drops one reference to a scope's record, freeing it with the last.
fn unreference(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let refs = fx.offset(record, scope::REFS);
    let minus = fx.ptr(u64::MAX);
    let previous = super::super::super::runtime::fetch_add(fx, refs, minus);
    let last = fx.b.ins().icmp_imm_s(IntCC::Equal, previous, 1);
    fx.when(last, |fx| {
        lo.record_free(fx, record);
    });
}

/// The offsets of a task's result and failure after its record, and the bytes they take.
fn storage(lo: &mut Lowering, fn_ty: &FnTy) -> (u64, u64) {
    let result = lo.layout(&fn_ty.result);
    let failure = fn_ty.fails.as_ref().map_or((8, 8), |fails| {
        let layout = lo.layout(fails);
        (layout.size, layout.align.max(1))
    });
    let failure_at = result.size.next_multiple_of(failure.1);
    (failure_at, failure_at + failure.0)
}

/// Starts a task running a `task fn` value of a type held at an address on an executor, in a
/// region, owned by a construct or domain record, its stack drawn through a cell for a domain, of
/// `stack` usable bytes or else of the size its type gives: its record, ready. It traps when the
/// stack cannot be drawn.
#[allow(clippy::too_many_arguments)]
pub fn start_task(
    lo: &mut Lowering,
    fx: &mut Fx,
    fn_ty: &FnTy,
    function: Value,
    exec: Value,
    cell: Value,
    domain: Value,
    region_record: Value,
    owner: Value,
    stack: Option<Value>,
    end: Option<FuncId>,
    done: Option<FuncId>,
) -> Value {
    let record = draw_task(lo, fx, fn_ty, function, cell, domain, region_record, stack);
    let missing = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
    fx.when(missing, |fx| report::raise_kind(lo, fx, "trap.exhausted"));
    prepare_task(lo, fx, fn_ty, record, exec, owner, end, done);
    record
}

/// The record of a new task for a `task fn` value of a type held at an address, in a region, its
/// stack drawn through a cell for a domain, of `stack` usable bytes or else of the size its type
/// gives; zero when they cannot be drawn.
#[allow(clippy::too_many_arguments)]
pub fn draw_task(
    lo: &mut Lowering,
    fx: &mut Fx,
    fn_ty: &FnTy,
    function: Value,
    cell: Value,
    domain: Value,
    region_record: Value,
    stack: Option<Value>,
) -> Value {
    let (_, extra) = storage(lo, fn_ty);
    let glue = entry_glue(lo, fn_ty);
    let glue = lo.func_ref(fx, glue);
    let glue = fx.b.ins().func_addr(PTR, glue);
    let code = fx.load(PTR, function, 0);
    let env = fx.load(PTR, function, 8);
    let extra = fx.ptr(extra);
    let stack = stack.unwrap_or_else(|| fx.ptr(super::stack_size(fn_ty)));
    lo.call_routine(
        fx,
        Routine::Spawn,
        &[glue, code, env, extra, stack, cell, domain, region_record],
    )[0]
}

/// Makes the record of a new task running a `task fn` value of a type ready to run on an
/// executor, owned by a construct or domain record.
#[allow(clippy::too_many_arguments)]
pub fn prepare_task(
    lo: &mut Lowering,
    fx: &mut Fx,
    fn_ty: &FnTy,
    record: Value,
    exec: Value,
    owner: Value,
    end: Option<FuncId>,
    done: Option<FuncId>,
) {
    let (failure_at, _) = storage(lo, fn_ty);
    let failure =
        fx.b.ins()
            .iadd_imm_s(record, (task::SIZE + failure_at) as i64);
    fx.store(failure, record, task::FAILURE);
    fx.store(owner, record, task::OWNER);
    record_executor(lo, fx, record, exec);
    if let Some(end) = end {
        let end = lo.func_ref(fx, end);
        let end = fx.b.ins().func_addr(PTR, end);
        fx.store(end, record, task::END);
    }
    if let Some(done) = done {
        let done = lo.func_ref(fx, done);
        let done = fx.b.ins().func_addr(PTR, done);
        fx.store(done, record, task::DONE);
    }
    if lo.needs_release(&fn_ty.result) {
        let release = lo.instance(super::super::super::Instance::Release(fn_ty.result.clone()));
        let release = lo.func_ref(fx, release);
        let release = fx.b.ins().func_addr(PTR, release);
        fx.store(release, record, task::RESULT_RELEASE);
    }
}

/// Records in a task's record the executor it runs on, with that executor's share, serial
/// executor and outermost account.
pub fn record_executor(lo: &mut Lowering, fx: &mut Fx, record: Value, exec: Value) {
    fx.store(exec, record, task::EXECUTOR);
    let [share, serial, account] = tables::executor_terms(lo, fx, exec);
    fx.store(share, record, task::SHARE);
    fx.store(serial, record, task::SERIAL);
    fx.store(account, record, task::ACCOUNT);
}

/// The glue running a task's entry, a function value of a type taking at most the argument the
/// record holds: it writes the result or failure after the record, records the outcome and
/// frees the closure's environment; on a nanos target the task owns extended state of its own
/// while its entry runs.
fn entry_glue(lo: &mut Lowering, fn_ty: &FnTy) -> FuncId {
    let fn_ty = fn_ty.clone();
    lo.glue_function(
        Glue::Entry(fn_ty.clone()),
        super::record_signature(),
        move |lo, fx| {
            let params = fx.entry();
            let record = params[0];
            let owned = lo.own_extended(fx);
            let abi = lo.fn_abi(&fn_ty);
            let code = fx.load(PTR, record, task::CODE);
            let env = fx.load(PTR, record, task::ENV);
            let result = fx.load(PTR, record, task::RESULT);
            let failure = fx.load(PTR, record, task::FAILURE);
            let mut args = vec![env];
            if abi.returned == super::super::super::abi::Returned::Indirect {
                args.push(result);
            }
            if abi.flagged {
                args.push(failure);
            }
            for (nty, repr) in &abi.params {
                let argument = fx.offset(record, task::ARGUMENT);
                let held = adapt_value(lo, fx, Held::Address(argument), nty, *repr);
                args.extend(held.values());
            }
            let call = lo.call_code(fx, abi.signature(), code, &args, fn_ty.limits.stack);
            fx.classify(call, Kind::Usable);
            let returns = fx.b.inst_results(call).to_vec();
            let mut returns = returns.into_iter();
            let failed = abi.flagged.then(|| returns.next().expect("a failure flag"));
            if let super::super::super::abi::Returned::Scalar(_) = abi.returned {
                let value = returns.next().expect("a result");
                lo.store_held(fx, result, Held::Scalar(value), &fn_ty.result);
            }
            let returned = fx.ptr(1);
            let outcome = match failed {
                Some(failed) => {
                    let failed = fx.b.ins().uextend(PTR, failed);
                    fx.b.ins().iadd(returned, failed)
                }
                None => returned,
            };
            fx.store(outcome, record, task::OUTCOME);
            lo.disown_extended(fx, owned);
            lo.call_routine(fx, Routine::HeldFree, &[env]);
            fx.b.ins().return_(&[]);
        },
    )
}

/// Makes a new task that no thread runs yet release what its closure captured in place of running
/// its code, unless the closure owns a linear value, which only its code consumes.
pub fn drop_closure(lo: &mut Lowering, fx: &mut Fx, record: Value) {
    let env = fx.load(PTR, record, task::ENV);
    let named = fx.b.ins().icmp_imm_s(IntCC::Equal, env, 0);
    let droppable = fx.choose(
        named,
        &[types::I8],
        |fx| vec![fx.int(types::I8, 1)],
        |fx| {
            let dropping = fx.load(PTR, env, transfer::ENV_DROP);
            vec![fx.b.ins().icmp_imm_s(IntCC::NotEqual, dropping, 0)]
        },
    )[0];
    fx.when(droppable, |fx| {
        let glue = dropped_glue(lo);
        let glue = lo.func_ref(fx, glue);
        let glue = fx.b.ins().func_addr(PTR, glue);
        fx.store(glue, record, task::GLUE);
    });
}

/// Releases what a `task fn` value of a type held at an address captured, and its environment,
/// without starting a task, on a stack with the room its task's would have; nothing when it owns a
/// linear value, which only its code consumes.
pub fn release_closure(lo: &mut Lowering, fx: &mut Fx, fn_ty: &FnTy, function: Value) {
    let env = fx.load(PTR, function, 8);
    let captures = fx.b.ins().icmp_imm_s(IntCC::NotEqual, env, 0);
    fx.when(captures, |fx| {
        let dropping = fx.load(PTR, env, transfer::ENV_DROP);
        let droppable = fx.b.ins().icmp_imm_s(IntCC::NotEqual, dropping, 0);
        fx.when(droppable, |fx| {
            let releases =
                fx.b.ins()
                    .icmp_imm_s(IntCC::NotEqual, dropping, transfer::NOTHING_DROPPED as i64);
            fx.when(releases, |fx| {
                let signature = super::record_signature();
                lo.call_with_room(fx, signature, dropping, &[env], super::stack_size(fn_ty));
            });
            lo.call_routine(fx, Routine::HeldFree, &[env]);
        });
    });
}

/// The glue a task starts with in place of its entry's once `drop_closure` dropped its closure.
fn dropped_glue(lo: &mut Lowering) -> FuncId {
    lo.glue_function(Glue::Dropped, super::record_signature(), |lo, fx| {
        let params = fx.entry();
        let record = params[0];
        let owned = lo.own_extended(fx);
        let env = fx.load(PTR, record, task::ENV);
        let captured = fx.b.ins().icmp_imm_s(IntCC::NotEqual, env, 0);
        fx.when(captured, |fx| {
            let dropping = fx.load(PTR, env, transfer::ENV_DROP);
            let releases =
                fx.b.ins()
                    .icmp_imm_s(IntCC::NotEqual, dropping, transfer::NOTHING_DROPPED as i64);
            fx.when(releases, |fx| {
                let call = lo.call_code(fx, super::record_signature(), dropping, &[env], None);
                fx.classify(call, Kind::Usable);
            });
        });
        let dropped = fx.ptr(3);
        fx.store(dropped, record, task::OUTCOME);
        lo.disown_extended(fx, owned);
        lo.call_routine(fx, Routine::HeldFree, &[env]);
        fx.b.ins().return_(&[]);
    })
}

/// Spawns a scope's child running a `task fn` value: its join handle, which is its record. When
/// the scope's executor is stale, the child's closure is dropped and its failure, a cancellation
/// without an origin, cancels the scope.
fn spawn_child(
    lo: &mut Lowering,
    fx: &mut Fx,
    scope_record: Value,
    child: Value,
    child_ty: &FnTy,
    scope_fails: Option<Ty>,
    stack: Option<Value>,
) -> Value {
    let cell = fx.load(PTR, scope_record, scope::EXECUTOR);
    let exec = fx.load(PTR, scope_record, scope::HANDLE);
    let domain = tasks::current_domain(lo, fx);
    let end = child_end(lo, child_ty, scope_fails);
    let done = child_done(lo);
    let lock = fx.offset(scope_record, scope::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let live = fx.load(PTR, scope_record, region::LIVE);
    let live = fx.b.ins().iadd_imm_s(live, 1);
    fx.store(live, scope_record, region::LIVE);
    let refs = fx.load(PTR, scope_record, scope::REFS);
    let refs = fx.b.ins().iadd_imm_s(refs, 1);
    fx.store(refs, scope_record, scope::REFS);
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    let record = start_task(
        lo,
        fx,
        child_ty,
        child,
        exec,
        cell,
        domain,
        scope_record,
        scope_record,
        stack,
        Some(end),
        Some(done),
    );
    let live = tables::live_entry(lo, fx, exec);
    let stale = fx.b.ins().icmp_imm_s(IntCC::Equal, live, 0);
    fx.when(stale, |fx| {
        drop_closure(lo, fx, record);
        let none = fx.ptr(0);
        keep_cancellation(lo, fx, scope_record, none);
    });
    tasks::spawned(lo, fx, record);
    record
}

/// Keeps a cancellation of an origin as a scope's failure unless another failure was kept first.
fn keep_cancellation(lo: &mut Lowering, fx: &mut Fx, scope_record: Value, origin: Value) {
    let first = claim(lo, fx, scope_record);
    fx.when(first, |fx| {
        fx.store(origin, scope_record, scope::ORIGIN);
        settle_kept(lo, fx, scope_record, kept::CANCELLATION);
    });
}

/// The end of a scope's child: a failure that is no cancellation of the scope itself becomes
/// the scope's kept failure, converted to the scope's failure type at a lexical spawn, or its
/// cancellation's origin.
fn child_end(lo: &mut Lowering, child_ty: &FnTy, scope_fails: Option<Ty>) -> FuncId {
    let child_ty = child_ty.clone();
    let glue = Glue::ChildEnd(child_ty.clone(), scope_fails.clone());
    lo.glue_function(glue, super::record_signature(), move |lo, fx| {
        let params = fx.entry();
        let record = params[0];
        let Some(fails) = child_ty.fails.clone() else {
            fx.b.ins().return_(&[]);
            return;
        };
        let outcome = fx.load(PTR, record, task::OUTCOME);
        let failed = fx.b.ins().icmp_imm_s(IntCC::Equal, outcome, 2);
        fx.when(failed, |fx| {
            let scope_record = fx.load(PTR, record, task::OWNER);
            let id = fx.load(PTR, scope_record, region::ID);
            let failure = fx.load(PTR, record, task::FAILURE);
            let held = lo.held_at(fx, &fails, failure);
            let (is_cancellation, origin) =
                lo.cancellation_origin(fx, &fails, held).unwrap_or_else(|| {
                    let no = fx.int(types::I8, 0);
                    let zero = fx.ptr(0);
                    (no, zero)
                });
            fx.choose_in(
                lo,
                is_cancellation,
                &[],
                |lo, fx| {
                    let other = fx.b.ins().icmp(IntCC::NotEqual, origin, id);
                    fx.when(other, |fx| keep_cancellation(lo, fx, scope_record, origin));
                    Vec::new()
                },
                |lo, fx| {
                    match &scope_fails {
                        Some(scope_fails) => {
                            let via = lo.ck.conversion_variant(&fails, scope_fails);
                            let converted =
                                lo.convert_failure(fx, held, &fails, scope_fails, via.as_deref());
                            keep_failure(lo, fx, scope_record, scope_fails, converted);
                        }
                        None => {
                            let address = super::address_of(lo, fx, &fails, held);
                            lo.release(fx, &fails, address);
                        }
                    }
                    Vec::new()
                },
            );
        });
        fx.b.ins().return_(&[]);
    })
}

/// What the executor thread does once a scope's child has ended: the joiner and, after the
/// last child, the scope's caller wake; a reaped child's result is released and its record
/// freed.
fn child_done(lo: &mut Lowering) -> FuncId {
    lo.glue_function(Glue::ChildDone, super::record_signature(), |lo, fx| {
        let params = fx.entry();
        let record = params[0];
        let scope_record = fx.load(PTR, record, task::OWNER);
        let lock = fx.offset(scope_record, scope::LOCK);
        lo.call_routine(fx, Routine::Lock, &[lock]);
        let flags = fx.load(PTR, record, task::FLAGS);
        let flags = fx.b.ins().bor_imm_s(flags, flag::DONE);
        fx.store(flags, record, task::FLAGS);
        let live = fx.load(PTR, scope_record, region::LIVE);
        let live = fx.b.ins().iadd_imm_s(live, -1);
        fx.store(live, scope_record, region::LIVE);
        let joiner = fx.load(PTR, record, task::JOINER);
        let last = fx.b.ins().icmp_imm_s(IntCC::Equal, live, 0);
        let waiter = fx.load(PTR, scope_record, region::WAITER);
        let zero = fx.ptr(0);
        let waiter = fx.b.ins().select(last, waiter, zero);
        for woken in [joiner, waiter] {
            let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, woken, 0);
            fx.when(present, |fx| {
                lo.call_routine(fx, Routine::Wake, &[woken]);
            });
        }
        lo.call_routine(fx, Routine::Unlock, &[lock]);
        let reaped = fx.b.ins().band_imm_s(flags, flag::REAPED);
        let reaped = fx.b.ins().icmp_imm_s(IntCC::NotEqual, reaped, 0);
        fx.when(reaped, |fx| {
            finish_child(lo, fx, record, scope_record, None)
        });
        fx.b.ins().return_(&[]);
    })
}

/// Frees an ended child's record, releasing its result when it returned one, and drops its
/// reference to its scope. The result's type, when known, releases it by a direct call; the
/// executor thread, which ends children of every type, releases it through the release the
/// child's record holds.
fn finish_child(
    lo: &mut Lowering,
    fx: &mut Fx,
    record: Value,
    scope_record: Value,
    result_ty: Option<&Ty>,
) {
    let outcome = fx.load(PTR, record, task::OUTCOME);
    let returned = fx.b.ins().icmp_imm_s(IntCC::Equal, outcome, 1);
    match result_ty {
        Some(ty) => {
            if lo.needs_release(ty) {
                fx.when(returned, |fx| {
                    let result = fx.load(PTR, record, task::RESULT);
                    lo.release(fx, ty, result);
                });
            }
        }
        None => {
            let release = fx.load(PTR, record, task::RESULT_RELEASE);
            let releases = fx.b.ins().icmp_imm_s(IntCC::NotEqual, release, 0);
            let releases = fx.b.ins().band(returned, releases);
            fx.when(releases, |fx| {
                let result = fx.load(PTR, record, task::RESULT);
                let signature = fx.b.import_signature(super::record_signature());
                let call = fx.b.ins().call_indirect(signature, release, &[result]);
                fx.classify(call, Kind::Glues(Family::Release));
            });
        }
    }
    lo.record_free(fx, record);
    unreference(lo, fx, scope_record);
}

/// `take h.join()`: waits until the child has ended, then yields its result, or fails with the
/// cancellation of its failure type when it did not return.
fn join(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let result_ty = supply.type_arg(0);
    let record = fx.load(PTR, supply.param(0).address(), 0);
    let scope_record = fx.load(PTR, record, task::OWNER);
    let returned = fx.load(PTR, scope_record, scope::RETURNED);
    let stale = fx.b.ins().icmp_imm_s(IntCC::NotEqual, returned, 0);
    fx.when(stale, |fx| report::raise_kind(lo, fx, "trap.stale-handle"));
    let lock = fx.offset(scope_record, scope::LOCK);
    let current = tasks::current_task(lo, fx);
    fx.repeat(&[], |fx, _| {
        lo.call_routine(fx, Routine::Lock, &[lock]);
        let flags = fx.load(PTR, record, task::FLAGS);
        let done = fx.b.ins().band_imm_s(flags, flag::DONE);
        let waiting = fx.b.ins().icmp_imm_s(IntCC::Equal, done, 0);
        fx.when(waiting, |fx| fx.store(current, record, task::JOINER));
        lo.call_routine(fx, Routine::Unlock, &[lock]);
        fx.when(waiting, |fx| {
            lo.call_routine(fx, Routine::Park, &[]);
        });
        (waiting, Vec::new())
    });
    let outcome = fx.load(PTR, record, task::OUTCOME);
    let child_returned = fx.b.ins().icmp_imm_s(IntCC::Equal, outcome, 1);
    let layout = lo.layout(&result_ty);
    let slot = supply
        .sret
        .unwrap_or_else(|| fx.slot(layout.size, layout.align));
    fx.when(child_returned, |fx| {
        let result = fx.load(PTR, record, task::RESULT);
        let held = lo.held_at(fx, &result_ty, result);
        lo.store_held(fx, slot, held, &result_ty);
    });
    lo.record_free(fx, record);
    unreference(lo, fx, scope_record);
    let failed = fx.b.ins().bxor_imm_s(child_returned, 1);
    fx.when(failed, |fx| {
        let origin = super::origin(lo, fx);
        super::fail_cancelled(lo, fx, supply, origin);
    });
    let held = lo.held_at(fx, &result_ty, slot);
    supply.ret(lo, fx, held);
}

/// Releases a join handle: reaps its child, releasing its result once it has ended.
pub fn release_join(lo: &mut Lowering, fx: &mut Fx, address: Value, result: &Ty) {
    let record = fx.load(PTR, address, 0);
    let scope_record = fx.load(PTR, record, task::OWNER);
    let lock = fx.offset(scope_record, scope::LOCK);
    lo.call_routine(fx, Routine::Lock, &[lock]);
    let flags = fx.load(PTR, record, task::FLAGS);
    let done = fx.b.ins().band_imm_s(flags, flag::DONE);
    let done = fx.b.ins().icmp_imm_s(IntCC::NotEqual, done, 0);
    let reaped = fx.b.ins().bor_imm_s(flags, flag::REAPED);
    let flags = fx.b.ins().select(done, flags, reaped);
    fx.store(flags, record, task::FLAGS);
    lo.call_routine(fx, Routine::Unlock, &[lock]);
    fx.when(done, |fx| {
        finish_child(lo, fx, record, scope_record, Some(result))
    });
}

/// `task::race(exec, left: l, right: r)`: the result or failure of the first of two tasks to
/// end, once both have ended.
fn race_call(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let result_ty = supply.type_arg(0);
    let fails = supply.type_arg(1);
    let task_ty = fn_param(supply, 1);
    let (live, [cell, _, _, _]) = super::executor(lo, fx, supply.param(0).address());
    let stale = fx.b.ins().bxor_imm_s(live, 1);
    fx.when(stale, |fx| {
        for index in [1, 2] {
            release_closure(lo, fx, &task_ty, supply.param(index).address());
        }
        let none = fx.ptr(0);
        super::fail_cancelled(lo, fx, supply, none);
    });
    let exec = fx.load(PTR, supply.param(0).address(), 0);
    let size = fx.ptr(race::SIZE);
    let record = lo.call_routine(fx, Routine::RegionOpen, &[size])[0];
    let two = fx.ptr(2);
    fx.store(two, record, region::LIVE);
    let domain = tasks::current_domain(lo, fx);
    let end = race_end(lo);
    let done = race_done(lo);
    let mut tasks = Vec::new();
    for index in [1, 2] {
        let function = supply.param(index).address();
        let started = start_task(
            lo,
            fx,
            &task_ty,
            function,
            exec,
            cell,
            domain,
            record,
            record,
            None,
            Some(end),
            Some(done),
        );
        tasks.push(started);
    }
    for started in &tasks {
        tasks::spawned(lo, fx, *started);
    }
    wait_children(lo, fx, record, region::LIVE);
    let decided = fx.load(PTR, record, race::DECIDED);
    let other = fx.b.ins().icmp(IntCC::Equal, decided, tasks[0]);
    let other = fx.b.ins().select(other, tasks[1], tasks[0]);
    release_outcome(lo, fx, other, &result_ty, &fails);
    let outcome = fx.load(PTR, decided, task::OUTCOME);
    let returned = fx.b.ins().icmp_imm_s(IntCC::Equal, outcome, 1);
    let layout = lo.layout(&result_ty);
    let slot = supply
        .sret
        .unwrap_or_else(|| fx.slot(layout.size, layout.align));
    let target = supply.failure.expect("a race's failure address");
    fx.choose_in(
        lo,
        returned,
        &[],
        |lo, fx| {
            let result = fx.load(PTR, decided, task::RESULT);
            let held = lo.held_at(fx, &result_ty, result);
            lo.store_held(fx, slot, held, &result_ty);
            Vec::new()
        },
        |lo, fx| {
            let failure = fx.load(PTR, decided, task::FAILURE);
            let held = lo.held_at(fx, &fails, failure);
            lo.store_held(fx, target, held, &fails);
            Vec::new()
        },
    );
    for started in &tasks {
        lo.record_free(fx, *started);
    }
    lo.record_free(fx, record);
    let failed = fx.b.ins().bxor_imm_s(returned, 1);
    fx.when(failed, |fx| supply.fail(fx));
    let held = lo.held_at(fx, &result_ty, slot);
    supply.ret(lo, fx, held);
}

/// Releases what an ended task's entry gave: its result or its failure.
fn release_outcome(lo: &mut Lowering, fx: &mut Fx, record: Value, result_ty: &Ty, fails: &Ty) {
    let outcome = fx.load(PTR, record, task::OUTCOME);
    let returned = fx.b.ins().icmp_imm_s(IntCC::Equal, outcome, 1);
    let (result_ty, fails) = (result_ty.clone(), fails.clone());
    fx.choose_in(
        lo,
        returned,
        &[],
        |lo, fx| {
            let result = fx.load(PTR, record, task::RESULT);
            lo.release(fx, &result_ty, result);
            Vec::new()
        },
        |lo, fx| {
            let failure = fx.load(PTR, record, task::FAILURE);
            lo.release(fx, &fails, failure);
            Vec::new()
        },
    );
}

/// The end of a race's task: the first to end decides the race, which then cancels.
fn race_end(lo: &mut Lowering) -> FuncId {
    lo.glue_function(Glue::RaceEnd, super::record_signature(), |lo, fx| {
        let params = fx.entry();
        let record = params[0];
        let owner = fx.load(PTR, record, task::OWNER);
        let decided = fx.offset(owner, race::DECIDED);
        let zero = fx.ptr(0);
        let previous =
            fx.b.ins()
                .atomic_cas(MemFlagsData::trusted(), decided, zero, record);
        let first = fx.b.ins().icmp_imm_s(IntCC::Equal, previous, 0);
        fx.when(first, |fx| {
            lo.call_routine(fx, Routine::Cancel, &[owner]);
        });
        fx.b.ins().return_(&[]);
    })
}

/// What the executor thread does once a race's task has ended: after the second, the race's
/// caller wakes.
fn race_done(lo: &mut Lowering) -> FuncId {
    lo.glue_function(Glue::RaceDone, super::record_signature(), |lo, fx| {
        let params = fx.entry();
        let record = params[0];
        let owner = fx.load(PTR, record, task::OWNER);
        let lock = fx.offset(owner, race::LOCK);
        lo.call_routine(fx, Routine::Lock, &[lock]);
        let live = fx.load(PTR, owner, region::LIVE);
        let live = fx.b.ins().iadd_imm_s(live, -1);
        fx.store(live, owner, region::LIVE);
        let waiter = fx.load(PTR, owner, region::WAITER);
        let last = fx.b.ins().icmp_imm_s(IntCC::Equal, live, 0);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, waiter, 0);
        let wakes = fx.b.ins().band(last, present);
        fx.when(wakes, |fx| {
            lo.call_routine(fx, Routine::Wake, &[waiter]);
        });
        lo.call_routine(fx, Routine::Unlock, &[lock]);
        fx.b.ins().return_(&[]);
    })
}
