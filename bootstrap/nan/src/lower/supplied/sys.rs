//! System capabilities: the root grant, the operations of `sys::Fs`, `sys::Net`, `sys::Clock`,
//! `sys::WallClock`, `sys::Random`, `sys::Log` and `sys::Stdio` through the host platform, in a
//! test image through the sims, or through the kinds serving them, a machine's runtime serving
//! no other file or network operation, the operations of `sys::Runner` through the kinds
//! serving it, capabilities denying every operation, files, listeners and connections,
//! revocation, and the submission of io_uring operations.
//!
//! Each operation checks its capability's entry first, reading its state words through a
//! snapshot and its text through a copy. An `Fs` entry's state is its directory's descriptor,
//! the address and length of its path prefix, and whether it is read-only; a `Net` entry's is
//! the address and length of its host and whether it reaches every host, only that one or
//! none. A file, listener or connection is the entry it was opened through and the holding of
//! its descriptor, or of a kind's record for a served one; a revoker is the holding of its entry
//! or cell.

use cranelift_codegen::ir::{InstBuilder, Value, condcodes::IntCC, types};

use super::super::body::{Body, Held};
use super::super::call::Called;
use super::super::fx::{Fx, PTR};
use super::super::runtime::tables::{self, RESOLUTION, entry, kind, live_entry};
use super::super::runtime::{Routine, holdings, seeded, state, tasks, timers};
use super::super::transfer;
use super::super::{Lowering, host};
use super::Supply;
use super::render;
use super::served;
use super::sims;
use crate::check::ty::Ty;

/// The state word of an `Fs` entry holding whether it is read-only, and of a `Net` entry
/// which hosts it reaches: every host, `ONLY_HOST` or `NO_HOST`.
const FLAGS: u64 = entry::STATE + 24;
const ONLY_HOST: i64 = 1;
const NO_HOST: i64 = 2;

/// The render budget of a log record's value.
const LOG_BUDGET: u64 = 1_024;

/// `hw::mint_root()`: a new root grant of the target, a `host::World`, `boot::Kernel` or
/// `boot::Machine`.
pub fn mint_root(body: &mut Body) -> Held {
    let grant = body.lo.root_grant();
    let layout = body.lo.layout(&grant);
    let slot = body.fx.slot(layout.size, layout.align);
    body.lo.call_routine(body.fx, Routine::MintRoot, &[slot]);
    Held::Address(slot)
}

pub fn lower(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) -> bool {
    let owner = supply
        .path
        .rsplit_once('.')
        .map_or(supply.path.as_str(), |(owner, _)| owner);
    match (owner, supply.member()) {
        ("sys::Fs" | "sys::Net" | "sys::WallClock" | "sys::Runner", "denied") => {
            let handle = tables::denied(lo, fx);
            let sret = supply.sret.expect("a capability's address");
            fx.store(handle, sret, 0);
            supply.done(lo, fx);
            return true;
        }
        ("sys::Fs", "served") => return served::served(lo, fx, supply, kind::FS, "FsService"),
        ("sys::Net", "served") => return served::served(lo, fx, supply, kind::NET, "NetService"),
        ("sys::Log", "served") => return served::served(lo, fx, supply, kind::LOG, "LogService"),
        ("sys::Clock", "served") => {
            return served::served(lo, fx, supply, kind::CLOCK, "ClockService");
        }
        ("sys::WallClock", "served") => {
            return served::served(lo, fx, supply, kind::WALL, "WallClockService");
        }
        ("sys::Random", "served") => {
            return served::served(lo, fx, supply, kind::RANDOM, "RandomService");
        }
        ("sys::Stdio", "served") => {
            return served::served(lo, fx, supply, kind::STDIO, "StdioService");
        }
        ("sys::Runner", "served") => {
            return served::served(lo, fx, supply, kind::RUNNER, "RunnerService");
        }
        _ => {}
    }
    match owner {
        "sys::Fs" => fs(lo, fx, supply),
        "sys::Net" => net(lo, fx, supply),
        "sys::Clock" => clock(lo, fx, supply),
        "sys::WallClock" => wall_clock(lo, fx, supply),
        "sys::Random" => random(lo, fx, supply),
        "sys::Log" => log(lo, fx, supply),
        "sys::Stdio" => stdio(lo, fx, supply),
        "sys::Runner" => runner(lo, fx, supply),
        "sys::fs::File" | "sys::net::Listener" | "sys::net::Conn" => resource(lo, fx, supply),
        "sys::revocable" | "sys::Revoker" => revocation(lo, fx, supply),
        "linux_platform::submit" => submit(lo, fx, supply),
        path if path.starts_with("windows_platform::") => windows_platform(lo, fx, supply),
        "macos_platform::watch" => watch(lo, fx, supply),
        _ => return false,
    }
    true
}

/// Fails the operation with `Revoked.Stale` when the handle of the capability held at an
/// address is stale.
fn check(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, capability: Value) {
    let handle = fx.load(PTR, capability, 0);
    let record = live_entry(lo, fx, handle);
    let stale = fx.b.ins().icmp_imm_s(IntCC::Equal, record, 0);
    fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
}

/// The state words of the entry of the capability held at an address, failing the operation
/// with `Revoked.Stale` when its handle is stale.
fn checked(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, capability: Value) -> [Value; 4] {
    let handle = fx.load(PTR, capability, 0);
    let (live, words) = tables::snapshot(lo, fx, handle);
    let stale = fx.b.ins().bxor_imm_s(live, 1);
    fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
    words
}

/// The state words and the method table of the entry of the `Fs` or `Net` held at an address,
/// failing the operation with `Revoked.Stale` when its handle is stale.
fn checked_served(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    capability: Value,
) -> ([Value; 4], Value) {
    let handle = fx.load(PTR, capability, 0);
    let (live, words, table) = tables::served_snapshot(lo, fx, handle);
    let stale = fx.b.ins().bxor_imm_s(live, 1);
    fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
    (words, table)
}

/// A copy of the text of the entry of the capability held at an address, which the caller
/// frees, failing the operation with `Revoked.Stale` when its handle is stale.
pub fn checked_text(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    capability: Value,
) -> (Value, Value) {
    let handle = fx.load(PTR, capability, 0);
    let (copy, len) = tables::copy_text(lo, fx, handle);
    let stale = fx.b.ins().icmp_imm_s(IntCC::Equal, copy, 0);
    fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
    (copy, len)
}

/// Fails with a failure value of the operation's failure type: the variant of that name, or
/// for a stale handle `Revoked.Stale` itself or the `Revoked` variant holding it.
pub fn fail_with(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, variant: &str) {
    let fails = supply.abi.fails.clone().expect("a failing operation");
    let value = if variant == "Revoked" {
        let revoked = lo.std_ty("sys", "Revoked", Vec::new());
        let stale = lo.variant_value(fx, &revoked, "Stale", &[], None);
        if fails == revoked {
            stale
        } else {
            lo.variant_value(fx, &fails, "Revoked", &[stale], None)
        }
    } else {
        lo.variant_value(fx, &fails, variant, &[], None)
    };
    let failure = supply.failure.expect("a failure address");
    lo.store_held(fx, failure, value, &fails);
    supply.fail(fx);
}

/// Ends the operation after a host platform call: its failure, when it failed, becomes the
/// operation's, and `then` returns its result otherwise.
fn after(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    called: &Called,
    then: impl FnOnce(&mut Lowering, &mut Fx, Held),
) {
    supply.forward_failure(lo, fx, called);
    then(lo, fx, called.result);
}

/// A view held in memory: its address and length.
pub fn view(fx: &mut Fx, held: Held) -> (Value, Value) {
    let address = held.address();
    (fx.load(PTR, address, 0), fx.load(PTR, address, 8))
}

/// A new view value of `len` bytes from `start`.
pub fn new_view(fx: &mut Fx, start: Value, len: Value) -> Held {
    let slot = fx.slot(16, 8);
    fx.store(start, slot, 0);
    fx.store(len, slot, 8);
    Held::Address(slot)
}

/// Whether a path has the form a `sys::Fs` path has: relative segments separated by `/`, none
/// empty, `.`, `..` or holding a NUL.
fn valid_path(fx: &mut Fx, start: Value, len: Value) -> Value {
    let zero = fx.ptr(0);
    let valid = fx.int(types::I8, 1);
    let state = fx.repeat(&[zero, zero, zero, valid], |fx, state| {
        let (index, segment, dots, valid) = (state[0], state[1], state[2], state[3]);
        let inside = fx.b.ins().icmp(IntCC::UnsignedLessThanOrEqual, index, len);
        let going = fx.b.ins().band(inside, valid);
        let next = fx.choose(
            going,
            &[PTR, PTR, PTR, types::I8],
            |fx| {
                let at_end = fx.b.ins().icmp(IntCC::Equal, index, len);
                let byte = fx.choose(
                    at_end,
                    &[types::I8],
                    |fx| vec![fx.int(types::I8, i64::from(b'/'))],
                    |fx| {
                        let address = fx.b.ins().iadd(start, index);
                        vec![fx.load(types::I8, address, 0)]
                    },
                )[0];
                let separator = fx.b.ins().icmp_imm_s(IntCC::Equal, byte, i64::from(b'/'));
                let nul = fx.b.ins().icmp_imm_s(IntCC::Equal, byte, 0);
                let dot = fx.b.ins().icmp_imm_s(IntCC::Equal, byte, i64::from(b'.'));
                let empty = fx.b.ins().icmp_imm_s(IntCC::Equal, segment, 0);
                let all_dots = fx.b.ins().icmp(IntCC::Equal, dots, segment);
                let short =
                    fx.b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, segment, 2);
                let dotted = fx.b.ins().band(all_dots, short);
                let bad_end = fx.b.ins().bor(empty, dotted);
                let bad_end = fx.b.ins().band(separator, bad_end);
                let bad = fx.b.ins().bor(bad_end, nul);
                let still = fx.b.ins().bxor_imm_s(bad, 1);
                let valid = fx.b.ins().band(valid, still);
                let grown = fx.b.ins().iadd_imm_s(segment, 1);
                let zero = fx.ptr(0);
                let segment = fx.b.ins().select(separator, zero, grown);
                let more_dots = fx.b.ins().iadd_imm_s(dots, 1);
                let dots = fx.b.ins().select(dot, more_dots, dots);
                let dots = fx.b.ins().select(separator, zero, dots);
                vec![fx.b.ins().iadd_imm_s(index, 1), segment, dots, valid]
            },
            |_| vec![index, segment, dots, valid],
        );
        (going, next)
    });
    state[3]
}

fn fs(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.param(0).address();
    let ([directory, _, _, flags], table) = checked_served(lo, fx, supply, capability);
    let member = supply.member();
    if matches!(
        member,
        "create" | "write_all" | "remove" | "create_dir" | "rename"
    ) {
        let read_only = fx.b.ins().icmp_imm_s(IntCC::NotEqual, flags, 0);
        fx.when(read_only, |fx| fail_with(lo, fx, supply, "Denied"));
    }
    let paths = match member {
        "read_only" => 0,
        "rename" => 2,
        _ => 1,
    };
    for index in 1..=paths {
        let (start, len) = view(fx, supply.param(index));
        let mut valid = valid_path(fx, start, len);
        if matches!(member, "kind" | "list") {
            let root = fx.b.ins().icmp_imm_s(IntCC::Equal, len, 0);
            valid = fx.b.ins().bor(valid, root);
        }
        let invalid = fx.b.ins().bxor_imm_s(valid, 1);
        fx.when(invalid, |fx| fail_with(lo, fx, supply, "InvalidPath"));
    }
    match member {
        "subdir" => {
            let (start, len) = view(fx, supply.param(1));
            let floor = fx.ptr(0);
            attenuate(lo, fx, supply, FLAGS, floor, Some((start, len)));
            return;
        }
        "read_only" => {
            let floor = fx.ptr(1);
            attenuate(lo, fx, supply, FLAGS, floor, None);
            return;
        }
        _ => {}
    }
    let served = fx.b.ins().icmp_imm_s(IntCC::NotEqual, table, 0);
    if lo.kernel() {
        let unserved = fx.b.ins().bxor_imm_s(served, 1);
        fx.when(unserved, |fx| fail_with(lo, fx, supply, "Denied"));
        served::fs(lo, fx, supply, capability, (directory, table));
        return;
    }
    fx.when(served, |fx| {
        served::fs(lo, fx, supply, capability, (directory, table))
    });
    if lo.seeded() {
        match member {
            "open" | "create" => sims::fs::open(lo, fx, supply, directory, member == "create"),
            "read_all" => sims::fs::read_all(lo, fx, supply, directory),
            "write_all" => sims::fs::write_all(lo, fx, supply, directory),
            "remove" => sims::fs::remove(lo, fx, supply, directory),
            "create_dir" => sims::fs::create_dir(lo, fx, supply, directory),
            "rename" => sims::fs::rename(lo, fx, supply, directory),
            "kind" => sims::fs::kind(lo, fx, supply, directory),
            "list" => sims::fs::list(lo, fx, supply, directory),
            member => panic!("no lowering of sys::Fs.{member}"),
        }
        return;
    }
    let prefix = checked_text(lo, fx, supply, capability);
    let directory = fx.b.ins().ireduce(types::I32, directory);
    let directory = Held::Scalar(directory);
    let path = new_view(fx, prefix.0, prefix.1);
    let (name, args) = match member {
        "open" => ("fs_open", vec![directory, path, supply.param(1)]),
        "create" => ("fs_create", vec![directory, path, supply.param(1)]),
        "read_all" => (
            "fs_read_all",
            vec![directory, path, supply.param(1), supply.param(2)],
        ),
        "write_all" => (
            "fs_write_all",
            vec![directory, path, supply.param(1), supply.param(2)],
        ),
        "remove" => ("fs_remove", vec![directory, path, supply.param(1)]),
        "create_dir" => ("fs_create_dir", vec![directory, path, supply.param(1)]),
        "rename" => (
            "fs_rename",
            vec![directory, path, supply.param(1), supply.param(2)],
        ),
        "kind" => ("fs_kind", vec![directory, path, supply.param(1)]),
        "list" => (
            "fs_list",
            vec![directory, path, supply.param(1), supply.param(2)],
        ),
        member => panic!("no lowering of sys::Fs.{member}"),
    };
    let called = lo.platform_call(fx, name, &args);
    lo.record_free(fx, prefix.0);
    after(lo, fx, supply, &called, |lo, fx, result| match member {
        "open" | "create" => {
            let handle = fx.load(PTR, capability, 0);
            let fd = fx.b.ins().sextend(PTR, result.scalar());
            ret_resource(lo, fx, supply, handle, fd);
        }
        "read_all" | "kind" | "list" => supply.ret(lo, fx, result),
        _ => supply.done(lo, fx),
    });
}

/// Returns a file, listener or connection: the entry it was opened through and the holding of
/// a descriptor or sim, which settlement closes, or abandons for a connection.
pub fn ret_resource(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    handle: Value,
    descriptor: Value,
) {
    let sret = supply.sret.expect("a resource's address");
    fx.store(handle, sret, 0);
    let linear = lo.ck.is_std(&supply.abi.result, "sys::net::Conn");
    let kind = if linear {
        holdings::kind::ABANDON
    } else {
        holdings::kind::CLOSE
    };
    let kind = fx.ptr(kind as u64);
    let holding = lo.call_routine(fx, Routine::Hold, &[kind, descriptor])[0];
    fx.store(holding, sret, 8);
    supply.done(lo, fx);
}

/// The descriptor of the resource at an address.
fn descriptor(fx: &mut Fx, address: Value) -> Value {
    let holding = fx.offset(address, 8);
    let descriptor = holdings::payload(fx, holding);
    fx.b.ins().ireduce(types::I32, descriptor)
}

fn net(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.param(0).address();
    let ([network, _, _, hosts], table) = checked_served(lo, fx, supply, capability);
    let served = fx.b.ins().icmp_imm_s(IntCC::NotEqual, table, 0);
    if lo.kernel() && supply.member() != "only_host" {
        let unserved = fx.b.ins().bxor_imm_s(served, 1);
        fx.when(unserved, |fx| fail_with(lo, fx, supply, "Denied"));
    }
    let kind = (network, table);
    match supply.member() {
        "only_host" => {
            let reached = reaches(lo, fx, supply, capability, hosts, supply.param(1));
            let only = fx.int(PTR, ONLY_HOST);
            let none = fx.int(PTR, NO_HOST);
            let floor = fx.b.ins().select(reached, only, none);
            let host = view(fx, supply.param(1));
            attenuate(lo, fx, supply, FLAGS, floor, Some(host));
        }
        "listen" => {
            let restricted = fx.b.ins().icmp_imm_s(IntCC::NotEqual, hosts, 0);
            fx.when(restricted, |fx| fail_with(lo, fx, supply, "Denied"));
            if lo.kernel() {
                served::net(lo, fx, supply, capability, kind);
                return;
            }
            fx.when(served, |fx| served::net(lo, fx, supply, capability, kind));
            if lo.seeded() {
                sims::net::listen(lo, fx, supply, network);
                return;
            }
            let called = lo.platform_call(fx, "net_listen", &[supply.param(1)]);
            after(lo, fx, supply, &called, |lo, fx, fd| {
                let handle = fx.load(PTR, capability, 0);
                let fd = fx.b.ins().sextend(PTR, fd.scalar());
                ret_resource(lo, fx, supply, handle, fd);
            });
        }
        "connect" => {
            let host = supply.param(1);
            let reached = reaches(lo, fx, supply, capability, hosts, host);
            let denied = fx.b.ins().bxor_imm_s(reached, 1);
            fx.when(denied, |fx| fail_with(lo, fx, supply, "Denied"));
            if lo.kernel() {
                served::net(lo, fx, supply, capability, kind);
                return;
            }
            fx.when(served, |fx| served::net(lo, fx, supply, capability, kind));
            if lo.seeded() {
                sims::net::connect(lo, fx, supply, network);
                return;
            }
            let called = lo.platform_call(fx, "net_connect", &[host, supply.param(2)]);
            after(lo, fx, supply, &called, |lo, fx, fd| {
                let handle = fx.load(PTR, capability, 0);
                let fd = fx.b.ins().sextend(PTR, fd.scalar());
                ret_resource(lo, fx, supply, handle, fd);
            });
        }
        member => panic!("no lowering of sys::Net.{member}"),
    }
}

/// Whether the `Net` held at `capability`, whose entry's flags word is `hosts`, reaches
/// `host`: compared byte for byte with its own host when it reaches only that one.
fn reaches(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    capability: Value,
    hosts: Value,
    host: Held,
) -> Value {
    let only = fx.b.ins().icmp_imm_s(IntCC::Equal, hosts, ONLY_HOST);
    fx.choose(
        only,
        &[types::I8],
        |fx| {
            let (copy, len) = checked_text(lo, fx, supply, capability);
            let stored = new_view(fx, copy, len);
            let same = lo.views_equal(fx, stored, host);
            lo.record_free(fx, copy);
            vec![same]
        },
        |fx| vec![fx.b.ins().icmp_imm_s(IntCC::Equal, hosts, 0)],
    )[0]
}

fn clock(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.param(0).address();
    let handle = fx.load(PTR, capability, 0);
    let (live, [minted, resolution, service, table]) = tables::snapshot(lo, fx, handle);
    let stale = fx.b.ins().bxor_imm_s(live, 1);
    let served = fx.b.ins().icmp_imm_s(IntCC::NotEqual, table, 0);
    match supply.member() {
        member @ ("elapsed_ms" | "elapsed_ns") => {
            fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
            fx.when(served, |fx| {
                let called =
                    served::call(lo, fx, "ClockService", "elapsed_ns", (service, table), &[]);
                supply.forward_failure(lo, fx, &called);
                let elapsed = round_down(fx, resolution, called.result.scalar());
                let elapsed = in_unit(fx, member, elapsed);
                supply.ret(lo, fx, Held::Scalar(elapsed));
            });
            let now = lo.now_ns(fx);
            let elapsed = fx.b.ins().isub(now, minted);
            let elapsed = round_down(fx, resolution, elapsed);
            let elapsed = in_unit(fx, member, elapsed);
            supply.ret(lo, fx, Held::Scalar(elapsed));
        }
        member @ ("sleep" | "sleep_ns") => {
            fx.when(stale, |fx| supply.done(lo, fx));
            let ns = match member {
                "sleep" => timers::from_ms(fx, supply.param(1).scalar()),
                _ => supply.param(1).scalar(),
            };
            fx.when(served, |fx| {
                sims::cancellation_point(lo, fx, supply);
                let args = [Held::Scalar(ns)];
                let called =
                    served::call(lo, fx, "ClockService", "sleep_ns", (service, table), &args);
                supply.forward_failure(lo, fx, &called);
                supply.done(lo, fx);
            });
            let delay = clock_delay(lo, fx, minted, resolution, ns);
            if lo.seeded() || lo.kernel() || lo.keeps_timers() {
                let cancelled = sims::wait(lo, fx, None, |lo, fx, op| {
                    if lo.seeded() {
                        seeded::arm(lo, fx, op, delay);
                    } else if lo.keeps_timers() {
                        lo.call_routine(fx, Routine::TimerArm, &[op, delay]);
                    } else {
                        lo.kernel_arm(fx, op, delay);
                    }
                });
                fx.when(cancelled, |fx| sims::fail_cancelled(lo, fx, supply));
                supply.done(lo, fx);
                return;
            }
            let called = lo.platform_call(fx, "sleep", &[Held::Scalar(delay)]);
            after(lo, fx, supply, &called, |lo, fx, _| supply.done(lo, fx));
        }
        "coarse" => coarse(lo, fx, supply, RESOLUTION),
        member => panic!("no lowering of sys::Clock.{member}"),
    }
}

/// An elapsed time in nanoseconds in the unit of the `Clock` member reading it: whole
/// milliseconds for `elapsed_ms`.
fn in_unit(fx: &mut Fx, member: &str, elapsed: Value) -> Value {
    match member {
        "elapsed_ms" => {
            let per_ms = fx.ptr(timers::NS_PER_MS);
            fx.b.ins().udiv(elapsed, per_ms)
        }
        _ => elapsed,
    }
}

fn wall_clock(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    match supply.member() {
        "now_ns" => {
            let [ahead, resolution, service, table] =
                checked(lo, fx, supply, supply.param(0).address());
            let served = fx.b.ins().icmp_imm_s(IntCC::NotEqual, table, 0);
            fx.when(served, |fx| {
                let called =
                    served::call(lo, fx, "WallClockService", "now_ns", (service, table), &[]);
                let now = round_down(fx, resolution, called.result.scalar());
                supply.ret(lo, fx, Held::Scalar(now));
            });
            let now = match lo.seeded() || lo.machine() {
                true => {
                    let now = lo.now_ns(fx);
                    fx.b.ins().iadd(now, ahead)
                }
                false => lo.platform_call(fx, "wall_ns", &[]).result.scalar(),
            };
            let now = round_down(fx, resolution, now);
            supply.ret(lo, fx, Held::Scalar(now));
        }
        "coarse" => coarse(lo, fx, supply, RESOLUTION),
        member => panic!("no lowering of sys::WallClock.{member}"),
    }
}

/// `c.coarse(ns)` of a `Clock`, `WallClock` or `task::Executor`: an entry deriving from `c`'s,
/// with the coarser of its resolution, held in the state word at `word`, and `ns`.
pub fn coarse(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, word: u64) {
    let ns = supply.param(1).scalar();
    attenuate(lo, fx, supply, word, ns, None);
}

/// Returns an entry deriving from the entry of the capability held at the operation's first
/// parameter: its state word at offset `word` raised to at least `floor` and its text extended
/// or replaced by `text`, failing the operation with `Revoked.Stale` when its handle is stale.
fn attenuate(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    word: u64,
    floor: Value,
    text: Option<(Value, Value)>,
) {
    let handle = fx.load(PTR, supply.param(0).address(), 0);
    let word = fx.ptr(word);
    let (text, len) = text.unwrap_or_else(|| (fx.ptr(0), fx.ptr(0)));
    let derived = lo.call_routine(fx, Routine::Derive, &[handle, word, floor, text, len])[0];
    let stale = fx.b.ins().icmp_imm_s(IntCC::Equal, derived, -1);
    fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
    let sret = supply.sret.expect("a capability's address");
    fx.store(derived, sret, 0);
    supply.done(lo, fx);
}

/// A reading of a clock rounded down to a multiple of its resolution.
pub fn round_down(fx: &mut Fx, resolution: Value, reading: Value) -> Value {
    let one = fx.ptr(1);
    let resolution = fx.b.ins().umax(resolution, one);
    let rest = fx.b.ins().urem(reading, resolution);
    fx.b.ins().isub(reading, rest)
}

/// The delay after which `ns` nanoseconds have elapsed on the clock of a live `Clock` entry
/// minted at `minted` with a resolution, rounded up so that it ends when the clock's elapsed
/// time is a multiple of its resolution.
pub fn clock_delay(
    lo: &mut Lowering,
    fx: &mut Fx,
    minted: Value,
    resolution: Value,
    ns: Value,
) -> Value {
    let now = lo.now_ns(fx);
    timers::on_grid(fx, now, minted, resolution, ns)
}

fn random(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.param(0).address();
    let words = checked(lo, fx, supply, capability);
    let args = [supply.param(1)];
    let kind = (words[0], words[1]);
    if lo.kernel() {
        random_service(lo, fx, supply, kind, &args);
    } else {
        let served = served_entry(fx, &words);
        fx.choose_in(
            lo,
            served,
            &[],
            |lo, fx| {
                random_service(lo, fx, supply, kind, &args);
                Vec::new()
            },
            |lo, fx| {
                match lo.seeded() {
                    true => sims::random_fill(lo, fx, words[0], args[0]),
                    false => {
                        lo.platform_call(fx, "random_fill", &args);
                    }
                }
                Vec::new()
            },
        );
    }
    supply.done(lo, fx);
}

/// Calls the `fill` method of the kind serving a `Random` entry, its failure becoming the
/// operation's.
fn random_service(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    kind: (Value, Value),
    args: &[Held],
) {
    let called = served::call(lo, fx, "RandomService", "fill", kind, args);
    supply.forward_failure(lo, fx, &called);
}

fn log(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.param(0).address();
    let handle = fx.load(PTR, capability, 0);
    let (live, words) = tables::snapshot(lo, fx, handle);
    let value_ty = supply.type_arg(0);
    let level = supply.member().to_owned();
    fx.when(live, |fx| {
        if lo.kernel() {
            log_service(lo, fx, supply, &level, &words);
            return;
        }
        let served = served_entry(fx, &words);
        fx.choose_in(
            lo,
            served,
            &[],
            |lo, fx| {
                log_service(lo, fx, supply, &level, &words);
                Vec::new()
            },
            |lo, fx| {
                if lo.seeded() {
                    sims::log_line(lo, fx, &level, supply.param(1), &value_ty, supply.param(2));
                    return Vec::new();
                }
                let (buffer, len) =
                    render::render_value(lo, fx, &value_ty, supply.param(2), LOG_BUDGET);
                let rendering = new_view(fx, buffer, len);
                let level = lo.view_literal(fx, level.as_bytes());
                lo.platform_call(fx, "log_line", &[level, supply.param(1), rendering]);
                Vec::new()
            },
        );
    });
    supply.done(lo, fx);
}

/// Calls the `log` method of the kind serving a `Log` entry with the operation's level, message
/// and value rendered within the log's budget.
fn log_service(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, level: &str, words: &[Value; 4]) {
    let value_ty = supply.type_arg(0);
    let (buffer, len) = render::render_value(lo, fx, &value_ty, supply.param(2), LOG_BUDGET);
    let rendering = new_view(fx, buffer, len);
    let level_ty = lo.std_ty("sys", "LogLevel", Vec::new());
    let variant = match level {
        "info" => "Info",
        "warn" => "Warn",
        _ => "Error",
    };
    let level = lo.variant_value(fx, &level_ty, variant, &[], None);
    let args = [level, supply.param(1), rendering];
    served::call(lo, fx, "LogService", "log", (words[0], words[1]), &args);
}

fn stdio(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.param(0).address();
    let words = checked(lo, fx, supply, capability);
    if lo.kernel() {
        stdio_service(lo, fx, supply, &words);
        return;
    }
    let served = served_entry(fx, &words);
    fx.when(served, |fx| stdio_service(lo, fx, supply, &words));
    if lo.seeded() {
        match supply.member() {
            "read_in" => sims::stdio_read(lo, fx, supply, words[0]),
            _ => sims::stdio_write(lo, fx, supply),
        }
        return;
    }
    let called = match supply.member() {
        "read_in" => {
            let (start, len) = view(fx, supply.param(1));
            let fd = fx.int(types::I32, 0);
            let args = [Held::Scalar(fd), Held::Scalar(start), Held::Scalar(len)];
            lo.platform_call(fx, "stdio_read", &args)
        }
        member => {
            let fd = fx.int(types::I32, if member == "write_out" { 1 } else { 2 });
            lo.platform_call(fx, "stdio_write", &[Held::Scalar(fd), supply.param(1)])
        }
    };
    after(lo, fx, supply, &called, |lo, fx, result| {
        supply.ret(lo, fx, result)
    });
}

/// Calls the method of the kind serving a `Stdio` entry that the operation names, its failure
/// becoming the operation's, a count read past `buf`'s length counting as that length.
fn stdio_service(lo: &mut Lowering, fx: &mut Fx, supply: &Supply, words: &[Value; 4]) {
    sims::cancellation_point(lo, fx, supply);
    let member = supply.member();
    let kind = (words[0], words[1]);
    let called = served::call(lo, fx, "StdioService", member, kind, &[supply.param(1)]);
    supply.forward_failure(lo, fx, &called);
    if member == "read_in" {
        let (_, len) = view(fx, supply.param(1));
        let read = fx.b.ins().umin(called.result.scalar(), len);
        supply.ret(lo, fx, Held::Scalar(read));
    } else {
        supply.done(lo, fx);
    }
}

/// An operation of a `Runner`: the method of its name of the kind serving it, its failure
/// becoming the operation's. The resource `put_resource` takes is released when the runner is
/// stale or the call cancelled, and the one `resource` or `take_resource` gives passes to the
/// calling task's domain.
fn runner(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let member = supply.member();
    let capability = supply.param(0).address();
    let words = if member == "put_resource" {
        checked_releasing(lo, fx, supply, capability)
    } else {
        checked(lo, fx, supply, capability)
    };
    match member {
        "call" | "resource" | "take_resource" => sims::cancellation_point(lo, fx, supply),
        "put_resource" => sims::cancellation_point_releasing(lo, fx, supply, |lo, fx| {
            release_held(lo, fx, supply)
        }),
        _ => {}
    }
    let kind = (words[0], words[1]);
    let called = served::call(lo, fx, "RunnerService", member, kind, &supply.params[1..]);
    supply.forward_failure(lo, fx, &called);
    if matches!(member, "resource" | "take_resource") {
        let domain = tasks::current_domain(lo, fx);
        let state_address = lo.state(fx);
        let process = fx.load(PTR, state_address, state::PROCESS);
        let target = transfer::taking(fx, process, domain);
        let result = supply.abi.result.clone();
        lo.transfer(fx, &result, called.result.address(), target, domain);
    }
    supply.ret(lo, fx, called.result);
}

/// The state words of the entry of the `Runner` held at an address, failing `put_resource` with
/// `Revoked.Stale` once it releases the `sys::Held` it takes when its handle is stale.
fn checked_releasing(
    lo: &mut Lowering,
    fx: &mut Fx,
    supply: &Supply,
    capability: Value,
) -> [Value; 4] {
    let handle = fx.load(PTR, capability, 0);
    let (live, words) = tables::snapshot(lo, fx, handle);
    let stale = fx.b.ins().bxor_imm_s(live, 1);
    fx.when(stale, |fx| {
        release_held(lo, fx, supply);
        fail_with(lo, fx, supply, "Revoked");
    });
    words
}

/// Releases the `sys::Held` that `put_resource` takes.
fn release_held(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let held = lo.std_ty("sys", "Held", Vec::new());
    lo.release(fx, &held, supply.param(2).address());
}

/// Whether the state words of a `Log`, `Random` or `Stdio` entry are a served entry's, which
/// names a method table where others hold zero.
fn served_entry(fx: &mut Fx, words: &[Value; 4]) -> Value {
    fx.b.ins().icmp_imm_s(IntCC::NotEqual, words[1], 0)
}

/// The operations of files, listeners and connections, through the entry each was opened by;
/// a release completes whether or not that entry is revoked, and a cancelled `close` abandons its
/// connection. A machine's runtime has only those a kind serves.
fn resource(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let address = supply.param(0).address();
    let member = supply.member();
    match member {
        "abandon" => {
            abandon(lo, fx, address);
            supply.done(lo, fx);
            return;
        }
        "close" => {
            sims::cancellation_point_releasing(lo, fx, supply, |lo, fx| abandon(lo, fx, address))
        }
        _ => check(lo, fx, supply, address),
    }
    if lo.kernel() {
        served::resource(lo, fx, supply, address);
        return;
    }
    let served = is_served(fx, address);
    fx.when(served, |fx| served::resource(lo, fx, supply, address));
    let descriptor = Held::Scalar(descriptor(fx, address));
    let owner = supply.path.rsplit_once('.').map_or("", |(owner, _)| owner);
    if lo.seeded() {
        match (owner, member) {
            ("sys::fs::File", "read") => sims::fs::read(lo, fx, supply),
            ("sys::fs::File", "write") => sims::fs::write(lo, fx, supply),
            ("sys::fs::File", "byte_len") => sims::fs::byte_len(lo, fx, supply),
            ("sys::net::Listener", "accept") => sims::net::accept(lo, fx, supply),
            ("sys::net::Conn", "read") => sims::net::read(lo, fx, supply),
            ("sys::net::Conn", "write") => sims::net::write(lo, fx, supply),
            ("sys::net::Conn", "close") => {
                sims::net::close(lo, fx, supply);
                let holding = fx.load(PTR, address, 8);
                lo.call_routine(fx, Routine::Unhold, &[holding]);
                supply.done(lo, fx);
            }
            (owner, member) => panic!("no lowering of {owner}.{member}"),
        }
        return;
    }
    let called = match (owner, member) {
        ("sys::fs::File", "read") | ("sys::net::Conn", "read") => {
            let (start, len) = view(fx, supply.param(1));
            let name = match owner {
                "sys::fs::File" => "file_read",
                _ => "conn_read",
            };
            lo.platform_call(
                fx,
                name,
                &[descriptor, Held::Scalar(start), Held::Scalar(len)],
            )
        }
        ("sys::fs::File", "write") => {
            lo.platform_call(fx, "file_write", &[descriptor, supply.param(1)])
        }
        ("sys::net::Conn", "write") => {
            lo.platform_call(fx, "conn_write", &[descriptor, supply.param(1)])
        }
        ("sys::fs::File", "byte_len") => lo.platform_call(fx, "file_byte_len", &[descriptor]),
        ("sys::net::Listener", "accept") => {
            let called = lo.platform_call(fx, "listener_accept", &[descriptor]);
            after(lo, fx, supply, &called, |lo, fx, fd| {
                let handle = fx.load(PTR, address, 0);
                let fd = fx.b.ins().sextend(PTR, fd.scalar());
                ret_resource(lo, fx, supply, handle, fd);
            });
            return;
        }
        ("sys::net::Conn", "close") => {
            let called = lo.platform_call(fx, "conn_close", &[descriptor]);
            let holding = fx.load(PTR, address, 8);
            lo.call_routine(fx, Routine::Unhold, &[holding]);
            called
        }
        (owner, member) => panic!("no lowering of {owner}.{member}"),
    };
    after(lo, fx, supply, &called, |lo, fx, result| {
        supply.ret(lo, fx, result)
    });
}

/// Abandons the connection at an address: its peer is reset.
fn abandon(lo: &mut Lowering, fx: &mut Fx, address: Value) {
    release_through(lo, fx, address, |lo, fx, payload| {
        if lo.seeded() {
            sims::abandon(lo, fx, payload);
        } else {
            let descriptor = fx.b.ins().ireduce(types::I32, payload);
            lo.platform_call(fx, "conn_abandon", &[Held::Scalar(descriptor)]);
        }
    });
}

/// Releases the resource at an address and its holding: through the kind serving it, or by `given`
/// on the holding's payload for one the platform or a sim gave.
fn release_through(
    lo: &mut Lowering,
    fx: &mut Fx,
    address: Value,
    given: impl FnOnce(&mut Lowering, &mut Fx, Value),
) {
    let holding = fx.offset(address, 8);
    let payload = holdings::payload(fx, holding);
    if lo.kernel() {
        served::release(lo, fx, payload);
    } else {
        let served = is_served(fx, address);
        fx.choose_in(
            lo,
            served,
            &[],
            |lo, fx| {
                served::release(lo, fx, payload);
                Vec::new()
            },
            |lo, fx| {
                given(lo, fx, payload);
                Vec::new()
            },
        );
    }
    let holding = fx.load(PTR, address, 8);
    lo.call_routine(fx, Routine::Unhold, &[holding]);
}

/// Whether the resource at an address is one a kind serves.
fn is_served(fx: &mut Fx, address: Value) -> Value {
    let holding = fx.load(PTR, address, 8);
    let kind = fx.load(PTR, holding, holdings::holding::KIND);
    fx.b.ins()
        .icmp_imm_s(IntCC::Equal, kind, holdings::kind::SERVED)
}

/// Releases a file or listener: its descriptor closes, or the kind serving it releases it.
pub fn release(lo: &mut Lowering, fx: &mut Fx, path: &str, _ty: &Ty, address: Value) -> bool {
    match path {
        "sys::fs::File" | "sys::net::Listener" => {
            release_through(lo, fx, address, |lo, fx, payload| {
                if lo.seeded() {
                    sims::release(lo, fx, payload);
                } else {
                    let descriptor = fx.b.ins().ireduce(types::I32, payload);
                    lo.platform_call(fx, "release", &[Held::Scalar(descriptor)]);
                }
            });
            true
        }
        _ => false,
    }
}

/// Whether moving a sys type into another domain's reach does anything, none for a type std
/// declares in full.
pub fn transfers(path: &str) -> Option<bool> {
    match path {
        "sys::fs::File" | "sys::net::Listener" | "sys::net::Conn" | "sys::Revoker"
        | "sys::Minter" => Some(true),
        _ => None,
    }
}

/// Moves a resource, revoker or minter into another domain's reach: its holding passes to
/// `owner`.
pub fn transfer(lo: &mut Lowering, fx: &mut Fx, path: &str, address: Value, owner: Value) -> bool {
    match path {
        "sys::fs::File" | "sys::net::Listener" | "sys::net::Conn" => {
            let holding = fx.offset(address, 8);
            transfer::rehome(lo, fx, holding, owner);
        }
        "sys::Revoker" | "sys::Minter" => transfer::rehome(lo, fx, address, owner),
        _ => return false,
    }
    true
}

/// Whether releasing a sys type does anything, none for a type std declares in full.
pub fn needs_release(path: &str) -> Option<bool> {
    match path {
        "sys::fs::File" | "sys::net::Listener" => Some(true),
        "sys::net::Conn" | "sys::Revoker" | "sys::Minter" => Some(false),
        _ => None,
    }
}

/// `sys::revocable`, `sys::Revoker.capability` and `sys::Revoker.revoke`: an allocator's
/// revoker keeps a new cell, any other capability's a new entry deriving from its entry.
fn revocation(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let capability = supply.type_arg(0);
    let alloc = lo.ck.is_std(&capability, "mem::Alloc");
    match supply.member() {
        "" => {
            let capability = supply.param(0).address();
            let handle = fx.load(PTR, capability, 0);
            let derived = if alloc {
                let unlimited = fx.int(PTR, -1);
                lo.call_routine(fx, Routine::Split, &[handle, unlimited])[0]
            } else {
                check(lo, fx, supply, capability);
                let word = fx.ptr(entry::STATE);
                let zero = fx.ptr(0);
                let args = [handle, word, zero, zero, zero];
                let derived = lo.call_routine(fx, Routine::Derive, &args)[0];
                let stale = fx.b.ins().icmp_imm_s(IntCC::Equal, derived, -1);
                fx.when(stale, |fx| fail_with(lo, fx, supply, "Revoked"));
                derived
            };
            let kind = if alloc {
                holdings::kind::CLOSE_CELL
            } else {
                holdings::kind::REVOKE
            };
            let kind = fx.ptr(kind as u64);
            let holding = lo.call_routine(fx, Routine::Hold, &[kind, derived])[0];
            let sret = supply.sret.expect("a revoker's address");
            fx.store(holding, sret, 0);
            supply.done(lo, fx);
        }
        "capability" => {
            let handle = holdings::payload(fx, supply.param(0).address());
            let sret = supply.sret.expect("a capability's address");
            fx.store(handle, sret, 0);
            supply.done(lo, fx);
        }
        "revoke" => {
            let revoker = supply.param(0).address();
            let handle = holdings::payload(fx, revoker);
            let routine = if alloc {
                Routine::Close
            } else {
                Routine::Revoke
            };
            lo.call_routine(fx, routine, &[handle]);
            let holding = fx.load(PTR, revoker, 0);
            lo.call_routine(fx, Routine::Unhold, &[holding]);
            supply.done(lo, fx);
        }
        member => panic!("no lowering of sys::Revoker.{member}"),
    }
}

/// `macos_platform::watch(fd, filter)`, which the platform declares without a body: the wait of
/// the running task until a descriptor is ready for a kqueue filter, whose result it gives.
fn watch(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let args = [supply.param(0).scalar(), supply.param(1).scalar()];
    let results = lo.call_routine(fx, Routine::Watch, &args);
    fx.when(results[0], |fx| {
        let origin = super::tasks::origin(lo, fx);
        super::tasks::fail_cancelled(lo, fx, supply, origin);
    });
    supply.ret(lo, fx, Held::Scalar(results[1]));
}

/// The operations `windows_platform` declares without a body: `call`, a call of the function
/// at an address with nine arguments under the system's calling convention; `generate`, the
/// system's random bytes; `associate`, the association of a handle with the completion port;
/// and `transfer`, `accept` and `connect`, the requests a task waits for, whose result they
/// give.
fn windows_platform(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let scalar = |index: usize| supply.param(index).scalar();
    let name = supply.path.trim_start_matches("windows_platform::");
    match name {
        "call" => {
            let args: Vec<Value> = (1..10).map(scalar).collect();
            let result = lo.call_address(fx, scalar(0), &args, types::I64);
            supply.ret(lo, fx, Held::Scalar(result));
            return;
        }
        "generate" => {
            let args = [scalar(0), scalar(1)];
            lo.call_system(fx, "bcryptprimitives.dll!ProcessPrng", &args, &[types::I32]);
            supply.done(lo, fx);
            return;
        }
        "associate" => {
            let associated = host::windows::associate(lo, fx, scalar(0));
            supply.ret(lo, fx, Held::Scalar(associated));
            return;
        }
        _ => {}
    }
    let request = |fx: &mut Fx, kind: i64| fx.int(types::I64, kind);
    let args = match name {
        "transfer" => {
            let writes = fx.b.ins().uextend(types::I64, scalar(3));
            let blocking = fx.b.ins().uextend(types::I64, scalar(4));
            let blocking = fx.b.ins().ishl_imm_s(blocking, 1);
            let kind = fx.b.ins().bor(writes, blocking);
            let len = fx.b.ins().uextend(types::I64, scalar(2));
            let none = fx.ptr(0);
            [kind, scalar(0), scalar(1), len, none]
        }
        "accept" => {
            let kind = request(fx, host::windows::request::ACCEPT);
            [kind, scalar(1), scalar(0), scalar(2), scalar(3)]
        }
        "connect" => {
            let kind = request(fx, host::windows::request::CONNECT);
            let len = fx.b.ins().uextend(types::I64, scalar(3));
            [kind, scalar(1), scalar(0), scalar(2), len]
        }
        name => panic!("no lowering of windows_platform::{name}"),
    };
    let results = lo.call_routine(fx, Routine::Request, &args);
    fx.when(results[0], |fx| {
        let origin = super::tasks::origin(lo, fx);
        super::tasks::fail_cancelled(lo, fx, supply, origin);
    });
    supply.ret(lo, fx, Held::Scalar(results[1]));
}

/// `linux_platform::submit(entry)`: the operation's result once its completion arrives.
fn submit(lo: &mut Lowering, fx: &mut Fx, supply: &Supply) {
    let entry = supply.param(0).address();
    let results = lo.call_routine(fx, Routine::IoSubmit, &[entry]);
    let (cancelled, result) = (results[0], results[1]);
    fx.when(cancelled, |fx| {
        let origin = super::tasks::origin(lo, fx);
        super::tasks::fail_cancelled(lo, fx, supply, origin);
    });
    supply.ret(lo, fx, Held::Scalar(result));
}
