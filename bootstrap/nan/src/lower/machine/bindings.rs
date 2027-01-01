//! The devices `hw::IrqShared` installs: the binding table, whose first row of vectors serves
//! every CPU and whose other rows serve one CPU each; the chains of devices sharing a binding,
//! which the dispatcher runs and installs and uninstalls change under the bindings lock; and the
//! vectors of x86_64 message-signalled interrupts, with their remapping entries once the IOMMU
//! remaps interrupts. On AArch64 a vector from 32 up is a shared peripheral interrupt, routed to
//! the CPU of its devices. Level-triggered lines are installed for the boot CPU in the row of
//! every CPU.

use super::super::data::Reserved;
use cranelift_codegen::ir::{
    AbiParam, InstBuilder, MemFlagsData, Signature, Value, condcodes::IntCC, types,
};

use super::super::fx::{Fx, PTR};
use super::super::runtime::{Routine, fetch_add, report, state};
use super::Lowering;
use super::cpus::{MAX_CPUS, cpu};
use super::stubs::Stub;
use crate::workspace::Arch;

/// A binding: the record of its first device, zero while none is installed, then the number of
/// CPUs running its devices.
pub mod binding {
    pub const RUNNING: u64 = 8;
    pub const SIZE: u64 = 16;
}

/// The vectors of a row of the binding table, and its rows: the row of every CPU, then one per
/// CPU.
const VECTORS: u64 = 256;
const ROWS: u64 = MAX_CPUS + 1;

/// The offsets of a device record's fields: the words of its guard, the vector or, for an AArch64
/// message-signalled interrupt, the LPI's identifier, the glue the dispatcher calls with the
/// record, the interrupt fn as a function value, the next device of its binding, the binding,
/// the address and data of its message, zero without one, the ITS device id and CPU of an
/// AArch64 message-signalled interrupt, the holding through which its owner's settlement
/// uninstalls it, the x86_64 line it is installed on, zero for none, its storm limit, zero for
/// none, the kernel clock's nanosecond its window started at and the runs of its interrupt fn
/// in that window, zero while it is not masked and otherwise `STORMING` or `WITHHELD`, and the
/// device from `VALUE` on, at its alignment.
pub mod device {
    pub const LOCK: u64 = 0;
    pub const VECTOR: u64 = 24;
    pub const GLUE: u64 = 32;
    pub const HANDLER: u64 = 40;
    pub const NEXT: u64 = 56;
    pub const BINDING: u64 = 64;
    pub const MESSAGE: u64 = 72;
    pub const DATA: u64 = 80;
    pub const SOURCE: u64 = 88;
    pub const CPU: u64 = 96;
    pub const HOLDING: u64 = 104;
    pub const LINE: u64 = 112;
    pub const LIMIT: u64 = 120;
    pub const WINDOW: u64 = 128;
    pub const RUNS: u64 = 136;
    pub const MASKED: u64 = 144;
    pub const VALUE: u64 = 152;

    /// Masked by its storm limit, or by its interrupt fn withholding its interrupt.
    pub const STORMING: i64 = 1;
    pub const WITHHELD: i64 = 2;
}

/// The nanoseconds of a device's window.
const WINDOW_NS: i64 = 1_000_000_000;

/// What `install_msi` gives: the interrupt installed, or the `hw::MsiError` variant refusing it.
pub mod msi {
    pub const INSTALLED: i64 = 0;
    pub const EXHAUSTED: i64 = 1;
    pub const UNREACHABLE: i64 = 2;
    pub const UNSUPPORTED: i64 = 3;
}

/// The vectors an x86_64 message-signalled interrupt or line may take, past the timer's and short
/// of the CPU signal's, the largest local APIC id a message names, and the base of its address.
pub(super) const MSI_VECTORS: (i64, i64) = (0x21, 0xFE);
pub(super) const MSI_ID_MAX: i64 = 255;
const MSI_ADDRESS: i64 = 0xFEE0_0000;

/// The binding table.
pub const IRQ_BINDINGS: Reserved = Reserved {
    name: "_NSirq_bindings",
    size: ROWS * VECTORS * binding::SIZE,
    align: 8,
};

impl Lowering<'_, '_> {
    /// The binding of a vector in a row of the binding table.
    pub fn irq_binding(&mut self, fx: &mut Fx, row: Value, vector: Value) -> Value {
        let table = self.reserved(fx, IRQ_BINDINGS);
        let at = fx.b.ins().imul_imm_s(row, VECTORS as i64);
        let at = fx.b.ins().iadd(at, vector);
        let at = fx.b.ins().imul_imm_s(at, binding::SIZE as i64);
        fx.b.ins().iadd(table, at)
    }

    /// Runs the devices installed on a vector of 32 or more for the running CPU, then those
    /// installed for every CPU. Gives whether any was installed and, when one was, whether any
    /// interrupt fn gave `Reschedule`.
    pub(super) fn installed_reschedule(&mut self, fx: &mut Fx, vector: Value) -> (Value, Value) {
        let index = self.running_index(fx);
        let row = fx.b.ins().iadd_imm_s(index, 1);
        let own = self.irq_binding(fx, row, vector);
        let every = fx.ptr(0);
        let every = self.irq_binding(fx, every, vector);
        self.run_installed(fx, &[own, every])
    }

    /// Runs the devices chained in `bindings`, in order, each deferring the interrupt in the
    /// running CPU's record so that its `complete` leaves it to this, then ends it when any
    /// device ran. Gives whether any ran and whether any interrupt fn gave `Reschedule`.
    pub(super) fn run_installed(&mut self, fx: &mut Fx, bindings: &[Value]) -> (Value, Value) {
        let record = self.running_cpu(fx);
        let mut present = fx.int(types::I8, 0);
        let mut reschedule = fx.int(types::I8, 0);
        for slot in bindings {
            let (ran, rescheduled) = self.run_chain(fx, *slot, record);
            present = fx.b.ins().bor(present, ran);
            reschedule = fx.b.ins().bor(reschedule, rescheduled);
        }
        let ended = fx.ptr(0);
        fx.store(ended, record, cpu::DEFERRED);
        fx.when(present, |fx| self.end_of_interrupt(fx));
        (present, reschedule)
    }

    /// Calls the glue of each device chained in a binding, its record in the `DEFERRED` of the
    /// running CPU's record `cpu`, counting the CPU among the binding's runners meanwhile so an
    /// uninstall waits for it. Gives whether one was chained and whether any gave `Reschedule`.
    fn run_chain(&mut self, fx: &mut Fx, slot: Value, cpu: Value) -> (Value, Value) {
        let running = fx.offset(slot, binding::RUNNING);
        let one = fx.ptr(1);
        fetch_add(fx, running, one);
        let first = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), slot);
        let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
        let reschedule = fx.choose(
            present,
            &[types::I8],
            |fx| {
                let none = fx.int(types::I8, 0);
                let done = fx.repeat(&[first, none], |fx, state| {
                    let (device, reschedule) = (state[0], state[1]);
                    let at = fx.offset(device, device::NEXT);
                    let next = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), at);
                    fx.store(device, cpu, cpu::DEFERRED);
                    let glue = fx.load(PTR, device, device::GLUE);
                    let mut call = Signature::new(super::super::CALL_CONV);
                    call.params.push(AbiParam::new(PTR));
                    call.returns.push(AbiParam::new(types::I8));
                    let call = fx.b.import_signature(call);
                    let inst = fx.b.ins().call_indirect(call, glue, &[device]);
                    let rescheduled = fx.b.inst_results(inst)[0];
                    let reschedule = fx.b.ins().bor(reschedule, rescheduled);
                    let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
                    (more, vec![next, reschedule])
                });
                vec![done[1]]
            },
            |fx| vec![fx.int(types::I8, 0)],
        )[0];
        let minus = fx.int(PTR, -1);
        fetch_add(fx, running, minus);
        (present, reschedule)
    }

    /// Whether an interrupt reaching a device record runs its interrupt fn, the caller holding
    /// the device's lock: not once the device is masked, and an interrupt reaching it once its
    /// window holds as many runs as its storm limit masks it, with its line or shared peripheral
    /// interrupt.
    pub fn admitted(&mut self, fx: &mut Fx, record: Value) -> Value {
        let masked = fx.load(PTR, record, device::MASKED);
        let live = fx.b.ins().icmp_imm_s(IntCC::Equal, masked, 0);
        fx.choose_in(
            self,
            live,
            &[types::I8],
            |lo, fx| {
                let limit = fx.load(PTR, record, device::LIMIT);
                let limited = fx.b.ins().icmp_imm_s(IntCC::NotEqual, limit, 0);
                fx.choose_in(
                    lo,
                    limited,
                    &[types::I8],
                    |lo, fx| vec![lo.counted(fx, record, limit)],
                    |_, fx| vec![fx.int(types::I8, 1)],
                )
            },
            |_, fx| vec![fx.int(types::I8, 0)],
        )[0]
    }

    /// Counts a run of a limited device's interrupt fn in its window, a new window starting at
    /// the first run after one second of the last, or masks the device once the window holds
    /// `limit` runs. Gives whether the interrupt fn runs.
    fn counted(&mut self, fx: &mut Fx, record: Value, limit: Value) -> Value {
        let now = self.call_routine(fx, Routine::ClockNow, &[])[0];
        let start = fx.load(PTR, record, device::WINDOW);
        let runs = fx.load(PTR, record, device::RUNS);
        let elapsed = fx.b.ins().isub(now, start);
        let over =
            fx.b.ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, elapsed, WINDOW_NS);
        let none = fx.b.ins().icmp_imm_s(IntCC::Equal, runs, 0);
        let fresh = fx.b.ins().bor(over, none);
        let start = fx.b.ins().select(fresh, now, start);
        let zero = fx.ptr(0);
        let runs = fx.b.ins().select(fresh, zero, runs);
        let full =
            fx.b.ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, runs, limit);
        fx.choose_in(
            self,
            full,
            &[types::I8],
            |lo, fx| {
                let storming = fx.ptr(device::STORMING as u64);
                fx.store(storming, record, device::MASKED);
                let flags = lo.lock_bindings(fx);
                lo.mask_line(fx, record, true);
                lo.unlock_bindings(fx, flags);
                vec![fx.int(types::I8, 0)]
            },
            |_, fx| {
                fx.store(start, record, device::WINDOW);
                let runs = fx.b.ins().iadd_imm_s(runs, 1);
                fx.store(runs, record, device::RUNS);
                vec![fx.int(types::I8, 1)]
            },
        )[0]
    }

    /// Masks the device of `record`, whose lock the caller holds, until `mut shared.unmask()`
    /// when what it is installed on is level-triggered.
    pub(super) fn withhold_device(&mut self, fx: &mut Fx, record: Value) {
        let flags = self.lock_bindings(fx);
        let level = self.level_triggered(fx, record);
        fx.when(level, |fx| {
            let withheld = fx.ptr(device::WITHHELD as u64);
            fx.store(withheld, record, device::MASKED);
            self.mask_line(fx, record, true);
        });
        self.unlock_bindings(fx, flags);
    }

    /// Whether a device record is installed on a level-triggered line or shared peripheral
    /// interrupt. The caller holds the bindings lock.
    fn level_triggered(&mut self, fx: &mut Fx, record: Value) -> Value {
        let arch = self.arch();
        let (at, held) = match arch {
            Arch::Amd64 => {
                let line = fx.load(PTR, record, device::LINE);
                (line, fx.b.ins().icmp_imm_s(IntCC::NotEqual, line, 0))
            }
            Arch::Aarch64 => {
                let vector = fx.load(PTR, record, device::VECTOR);
                let spi =
                    fx.b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThan, vector, super::its::LPI_BASE);
                (vector, spi)
            }
        };
        fx.choose_in(
            self,
            held,
            &[types::I8],
            |lo, fx| {
                vec![match arch {
                    Arch::Amd64 => lo.x64_is_level(fx, at),
                    Arch::Aarch64 => {
                        let edge = lo.aarch64_is_edge(fx, at);
                        fx.b.ins().icmp_imm_s(IntCC::Equal, edge, 0)
                    }
                }]
            },
            |_, fx| vec![fx.int(types::I8, 0)],
        )[0]
    }

    /// Masks at the interrupt controller, or unmasks for `masked` false, what a device record is
    /// installed on: its line on x86_64, and on AArch64 its shared peripheral interrupt. The
    /// caller holds the bindings lock.
    fn mask_line(&mut self, fx: &mut Fx, record: Value, masked: bool) {
        match self.arch() {
            Arch::Amd64 => {
                let line = fx.load(PTR, record, device::LINE);
                let lined = fx.b.ins().icmp_imm_s(IntCC::NotEqual, line, 0);
                fx.when(lined, |fx| self.x64_mask_pin(fx, line, masked));
            }
            Arch::Aarch64 => {
                let vector = fx.load(PTR, record, device::VECTOR);
                let spi =
                    fx.b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThan, vector, super::its::LPI_BASE);
                fx.when(spi, |fx| match masked {
                    true => self.aarch64_disable(fx, vector),
                    false => self.aarch64_enable(fx, vector),
                });
            }
        }
    }

    /// Unmasks the line or shared peripheral interrupt a device record is or was installed on,
    /// once a device is installed on it and none of them is masked. The caller holds the
    /// bindings lock.
    fn line_unmasked(&mut self, fx: &mut Fx, record: Value) {
        let (installed, masked) = match self.arch() {
            Arch::Amd64 => {
                let slot = fx.load(PTR, record, device::BINDING);
                let line = fx.load(PTR, record, device::LINE);
                (self.line_chained(fx, slot, line), self.masked_in(fx, slot))
            }
            Arch::Aarch64 => {
                let vector = fx.load(PTR, record, device::VECTOR);
                (
                    self.installed_for(fx, vector, None),
                    self.masked_on(fx, vector),
                )
            }
        };
        let clear = fx.b.ins().bxor_imm_s(masked, 1);
        let unmasks = fx.b.ins().band(installed, clear);
        fx.when(unmasks, |fx| self.mask_line(fx, record, false));
    }

    /// Whether a device chained in the binding at `slot` is masked.
    fn masked_in(&mut self, fx: &mut Fx, slot: Value) -> Value {
        let first = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), slot);
        let none = fx.int(types::I8, 0);
        fx.repeat(&[first, none], |fx, state| {
            let (current, found) = (state[0], state[1]);
            let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, current, 0);
            let seen = fx.choose(
                present,
                &[PTR, types::I8],
                |fx| {
                    let next = fx.load(PTR, current, device::NEXT);
                    let masked = fx.load(PTR, current, device::MASKED);
                    vec![next, fx.b.ins().icmp_imm_s(IntCC::NotEqual, masked, 0)]
                },
                |fx| vec![fx.ptr(0), fx.int(types::I8, 0)],
            );
            let found = fx.b.ins().bor(found, seen[1]);
            let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, seen[0], 0);
            (more, vec![seen[0], found])
        })[1]
    }

    /// Whether a device installed on a vector for any CPU is masked.
    fn masked_on(&mut self, fx: &mut Fx, vector: Value) -> Value {
        let state_address = self.state(fx);
        let count = fx.load(PTR, state_address, state::THREAD_COUNT);
        let rows = fx.b.ins().iadd_imm_s(count, 1);
        let none = fx.int(types::I8, 0);
        let found = fx.var(types::I8, none);
        let zero = fx.ptr(0);
        fx.each(zero, rows, |fx, row| {
            let slot = self.irq_binding(fx, row, vector);
            let masked = self.masked_in(fx, slot);
            let seen = fx.b.use_var(found);
            let seen = fx.b.ins().bor(seen, masked);
            fx.b.def_var(found, seen);
        });
        fx.b.use_var(found)
    }

    /// `mut shared.unmask()` on a device record whose lock the caller released: unmasks its
    /// line or shared peripheral interrupt once none of its devices is masked.
    pub fn unmask_device(&mut self, fx: &mut Fx, record: Value) {
        let flags = self.lock_bindings(fx);
        self.line_unmasked(fx, record);
        self.unlock_bindings(fx, flags);
    }

    /// Takes the bindings lock, with maskable interrupts disabled so that its holder stays on
    /// its CPU, giving the flags to restore.
    fn lock_bindings(&mut self, fx: &mut Fx) -> Value {
        let flags = self.call_stub(fx, Stub::IrqSave, &[])[0];
        let state_address = self.state(fx);
        let lock = fx.offset(state_address, state::IRQ_LOCK);
        fx.repeat(&[], |fx, _| {
            let free = fx.ptr(0);
            let held = fx.ptr(1);
            let seen =
                fx.b.ins()
                    .atomic_cas(MemFlagsData::trusted(), lock, free, held);
            let busy = fx.b.ins().icmp_imm_s(IntCC::NotEqual, seen, 0);
            fx.when(busy, |fx| {
                self.call_stub(fx, Stub::Pause, &[]);
            });
            (busy, Vec::new())
        });
        flags
    }

    fn unlock_bindings(&mut self, fx: &mut Fx, flags: Value) {
        let state_address = self.state(fx);
        let lock = fx.offset(state_address, state::IRQ_LOCK);
        let free = fx.ptr(0);
        fx.release_store(free, lock);
        self.call_stub(fx, Stub::IrqRestore, &[flags]);
    }

    /// Installs a device record on a vector of CPU `cpu`, or of every CPU for `None`, at the end
    /// of its binding's chain, trapping on a vector the final build binds, the CPU signal's,
    /// or, on AArch64, one whose devices are installed for another CPU, to which the interrupt
    /// controller routes it. The routing CPU of devices installed for every CPU is the boot
    /// CPU.
    pub fn install_device(
        &mut self,
        fx: &mut Fx,
        record: Value,
        cpu: Option<Value>,
        vector: Value,
    ) {
        for bound in self.statically_bound() {
            let same = fx.b.ins().icmp_imm_s(IntCC::Equal, vector, bound);
            fx.when(same, |fx| {
                report::raise_kind(self, fx, "trap.duplicate-access")
            });
        }
        let flags = self.lock_bindings(fx);
        let (row, target) = match cpu {
            Some(cpu) => (fx.b.ins().iadd_imm_s(cpu, 1), cpu),
            None => (fx.ptr(0), fx.ptr(0)),
        };
        let aarch64 = self.arch() == Arch::Aarch64;
        if aarch64 {
            let taken = self.installed_for(fx, vector, Some(target));
            fx.when(taken, |fx| {
                report::raise_kind(self, fx, "trap.duplicate-access")
            });
        }
        fx.store(vector, record, device::VECTOR);
        let slot = self.irq_binding(fx, row, vector);
        self.chain(fx, record, slot);
        if aarch64 {
            self.route_device(fx, vector, target);
        }
        self.unlock_bindings(fx, flags);
    }

    /// Routes the shared peripheral interrupt a device is installed on to CPU `cpu`, enabling it
    /// unless a device installed on it is masked.
    fn route_device(&mut self, fx: &mut Fx, vector: Value, cpu: Value) {
        self.aarch64_steer(fx, vector, cpu);
        let masked = self.masked_on(fx, vector);
        let clear = fx.b.ins().bxor_imm_s(masked, 1);
        fx.when(clear, |fx| self.aarch64_enable(fx, vector));
    }

    /// Whether devices are installed on a vector for a CPU other than `cpu`, or for any CPU for
    /// `None`, the devices installed for every CPU counting as the boot CPU's.
    pub(super) fn installed_for(
        &mut self,
        fx: &mut Fx,
        vector: Value,
        cpu: Option<Value>,
    ) -> Value {
        let state_address = self.state(fx);
        let count = fx.load(PTR, state_address, state::THREAD_COUNT);
        let rows = fx.b.ins().iadd_imm_s(count, 1);
        let none = fx.int(types::I8, 0);
        let found = fx.var(types::I8, none);
        let zero = fx.ptr(0);
        fx.each(zero, rows, |fx, row| {
            let slot = self.irq_binding(fx, row, vector);
            let first = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), slot);
            let mut hit = fx.b.ins().icmp_imm_s(IntCC::NotEqual, first, 0);
            if let Some(cpu) = cpu {
                let every = fx.b.ins().icmp_imm_s(IntCC::Equal, row, 0);
                let own = fx.b.ins().iadd_imm_s(row, -1);
                let boot = fx.ptr(0);
                let owner = fx.b.ins().select(every, boot, own);
                let other = fx.b.ins().icmp(IntCC::NotEqual, owner, cpu);
                hit = fx.b.ins().band(hit, other);
            }
            let seen = fx.b.use_var(found);
            let seen = fx.b.ins().bor(seen, hit);
            fx.b.def_var(found, seen);
        });
        fx.b.use_var(found)
    }

    /// Chains a device record at the end of a binding's devices.
    pub(super) fn chain(&mut self, fx: &mut Fx, record: Value, slot: Value) {
        fx.store(slot, record, device::BINDING);
        let link = fx.repeat(&[slot], |fx, at| {
            let next = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), at[0]);
            let more = fx.b.ins().icmp_imm_s(IntCC::NotEqual, next, 0);
            let following = fx.b.ins().iadd_imm_s(next, device::NEXT as i64);
            (more, vec![fx.b.ins().select(more, following, at[0])])
        })[0];
        fx.atomic_store(record, link);
    }

    /// Installs a device record on a new message-signalled interrupt of CPU `cpu`, from the
    /// device `source`, giving one of the `msi` outcomes; with interrupt remapping on x86_64, the
    /// remapping entry accepts that device alone when `validated` holds.
    pub fn install_msi(
        &mut self,
        fx: &mut Fx,
        record: Value,
        cpu: Value,
        source: Value,
        validated: bool,
    ) -> Value {
        let flags = self.lock_bindings(fx);
        let outcome = match self.arch() {
            Arch::Amd64 => self.x64_install_msi(fx, record, cpu, source, validated),
            Arch::Aarch64 => self.its_install(fx, record, cpu, source),
        };
        self.unlock_bindings(fx, flags);
        outcome
    }

    /// Installs a device record on a line delivered to the boot CPU, which `line` names as
    /// `hw::IrqShared.install_line` takes it, edge-triggered when `edge` is 1 and otherwise
    /// level-triggered behind the level devices installed on it before in the same mode; on
    /// x86_64 the pin is active low when `active_low` is 1, and the remapping entry of a line no
    /// device is installed on accepts only requester `source`. Gives one of the `msi` outcomes.
    pub fn install_line(
        &mut self,
        fx: &mut Fx,
        record: Value,
        line: Value,
        source: Value,
        edge: Value,
        active_low: Value,
    ) -> Value {
        let flags = self.lock_bindings(fx);
        let outcome = match self.arch() {
            Arch::Amd64 => self.x64_install_line(fx, record, line, source, edge, active_low),
            Arch::Aarch64 => self.aarch64_install_line(fx, record, line, edge),
        };
        self.unlock_bindings(fx, flags);
        outcome
    }

    /// The AArch64 part of `install_line`: the shared peripheral interrupt `line` takes the record
    /// for the boot CPU, made edge-triggered or level-sensitive while no device is installed on
    /// it, unless a row has no vector for it, the final build binds it, devices are installed on
    /// it for another CPU, or devices are installed on it and it or the record is edge-triggered.
    fn aarch64_install_line(
        &mut self,
        fx: &mut Fx,
        record: Value,
        line: Value,
        edge: Value,
    ) -> Value {
        let above =
            fx.b.ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, line, 32);
        let below =
            fx.b.ins()
                .icmp_imm_s(IntCC::UnsignedLessThan, line, VECTORS as i64);
        let mut inside = fx.b.ins().band(above, below);
        for bound in self.statically_bound() {
            let other = fx.b.ins().icmp_imm_s(IntCC::NotEqual, line, bound);
            inside = fx.b.ins().band(inside, other);
        }
        let unsupported = fx.ptr(msi::UNSUPPORTED as u64);
        let outcome = fx.var(PTR, unsupported);
        fx.when(inside, |fx| {
            let boot = fx.ptr(0);
            let elsewhere = self.installed_for(fx, line, Some(boot));
            let unreachable = fx.ptr(msi::UNREACHABLE as u64);
            fx.b.def_var(outcome, unreachable);
            let free = fx.b.ins().bxor_imm_s(elsewhere, 1);
            fx.when(free, |fx| {
                let installed = self.installed_for(fx, line, None);
                let held_edge = self.aarch64_is_edge(fx, line);
                let edges = fx.b.ins().bor(held_edge, edge);
                let edges = fx.b.ins().icmp_imm_s(IntCC::NotEqual, edges, 0);
                let refused = fx.b.ins().band(installed, edges);
                let unsupported = fx.ptr(msi::UNSUPPORTED as u64);
                fx.b.def_var(outcome, unsupported);
                let joins = fx.b.ins().bxor_imm_s(refused, 1);
                fx.when(joins, |fx| {
                    let fresh = fx.b.ins().bxor_imm_s(installed, 1);
                    fx.when(fresh, |fx| self.aarch64_trigger(fx, line, edge));
                    fx.store(line, record, device::VECTOR);
                    let every = fx.ptr(0);
                    let slot = self.irq_binding(fx, every, line);
                    self.chain(fx, record, slot);
                    self.route_device(fx, line, boot);
                    let done = fx.ptr(msi::INSTALLED as u64);
                    fx.b.def_var(outcome, done);
                });
            });
        });
        fx.b.use_var(outcome)
    }

    /// The x86_64 part of `install_msi`: the lowest vector of `MSI_VECTORS` the final build does
    /// not bind and no device is installed on for the CPU. Its message names the CPU's local
    /// APIC id, which no message reaches past `MSI_ID_MAX`, or once the IOMMU remaps
    /// interrupts, the remapping entry of the CPU and vector.
    fn x64_install_msi(
        &mut self,
        fx: &mut Fx,
        record: Value,
        cpu: Value,
        source: Value,
        validated: bool,
    ) -> Value {
        let row = fx.b.ins().iadd_imm_s(cpu, 1);
        let bound = self.statically_bound();
        let first = fx.ptr(MSI_VECTORS.0 as u64);
        let vector = fx.repeat(&[first], |fx, at| {
            let vector = at[0];
            let own = self.irq_binding(fx, row, vector);
            let own = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), own);
            let every = fx.ptr(0);
            let every = self.irq_binding(fx, every, vector);
            let every = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), every);
            let installed = fx.b.ins().bor(own, every);
            let mut taken = fx.b.ins().icmp_imm_s(IntCC::NotEqual, installed, 0);
            for bound in &bound {
                let same = fx.b.ins().icmp_imm_s(IntCC::Equal, vector, *bound);
                taken = fx.b.ins().bor(taken, same);
            }
            let next = fx.b.ins().iadd_imm_s(vector, 1);
            let inside =
                fx.b.ins()
                    .icmp_imm_s(IntCC::UnsignedLessThan, next, MSI_VECTORS.1);
            let more = fx.b.ins().band(taken, inside);
            (more, vec![fx.b.ins().select(taken, next, vector)])
        })[0];
        let found =
            fx.b.ins()
                .icmp_imm_s(IntCC::UnsignedLessThan, vector, MSI_VECTORS.1);
        let exhausted = fx.ptr(msi::EXHAUSTED as u64);
        let outcome = fx.var(PTR, exhausted);
        fx.when(found, |fx| {
            let id = self.hardware_id(fx, cpu);
            let unit = self.iommu_unit(fx);
            let remapping = fx.b.ins().icmp_imm_s(IntCC::NotEqual, unit, 0);
            let message = fx.choose_in(
                self,
                remapping,
                &[PTR, PTR],
                |lo, fx| {
                    let address = lo.remap(fx, unit, cpu, vector, id, source, validated, None);
                    vec![address, fx.ptr(0)]
                },
                |_, fx| {
                    let address = fx.b.ins().ishl_imm_s(id, 12);
                    let address = fx.b.ins().bor_imm_s(address, MSI_ADDRESS);
                    let far =
                        fx.b.ins()
                            .icmp_imm_s(IntCC::UnsignedGreaterThan, id, MSI_ID_MAX);
                    let none = fx.ptr(0);
                    vec![fx.b.ins().select(far, none, address), vector]
                },
            );
            let reached = fx.b.ins().icmp_imm_s(IntCC::NotEqual, message[0], 0);
            let installed = fx.ptr(msi::INSTALLED as u64);
            let unreachable = fx.ptr(msi::UNREACHABLE as u64);
            let chosen = fx.b.ins().select(reached, installed, unreachable);
            fx.b.def_var(outcome, chosen);
            fx.when(reached, |fx| {
                fx.store(vector, record, device::VECTOR);
                fx.store(message[0], record, device::MESSAGE);
                fx.store(message[1], record, device::DATA);
                let slot = self.irq_binding(fx, row, vector);
                self.chain(fx, record, slot);
            });
        });
        fx.b.use_var(outcome)
    }

    /// Removes a device record from its binding's chain, on x86_64 masks a line no device is left
    /// on, and on AArch64 disables a shared peripheral interrupt no device is left on or discards
    /// an LPI's translation, then spins until no CPU runs the binding's devices.
    pub fn uninstall_device(&mut self, fx: &mut Fx, record: Value) {
        let flags = self.lock_bindings(fx);
        let slot = fx.load(PTR, record, device::BINDING);
        let link = fx.repeat(&[slot], |fx, at| {
            let current = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), at[0]);
            let other = fx.b.ins().icmp(IntCC::NotEqual, current, record);
            let following = fx.b.ins().iadd_imm_s(current, device::NEXT as i64);
            (other, vec![fx.b.ins().select(other, following, at[0])])
        })[0];
        let next = fx.load(PTR, record, device::NEXT);
        fx.atomic_store(next, link);
        if self.arch() == Arch::Amd64 {
            let message = fx.load(PTR, record, device::MESSAGE);
            let remapped = self.is_remapped(fx, message);
            fx.when(remapped, |fx| {
                let unit = self.iommu_unit(fx);
                self.unremap(fx, unit, message);
            });
            self.x64_line_left(fx, record, slot);
        }
        if self.arch() == Arch::Aarch64 {
            let vector = fx.load(PTR, record, device::VECTOR);
            let lpi = fx.b.ins().icmp_imm_s(
                IntCC::UnsignedGreaterThanOrEqual,
                vector,
                super::its::LPI_BASE,
            );
            fx.choose_in(
                self,
                lpi,
                &[],
                |lo, fx| {
                    lo.its_discard(fx, record);
                    Vec::new()
                },
                |lo, fx| {
                    let installed = lo.installed_for(fx, vector, None);
                    let unused = fx.b.ins().bxor_imm_s(installed, 1);
                    fx.when(unused, |fx| lo.aarch64_disable(fx, vector));
                    Vec::new()
                },
            );
        }
        let masked = fx.load(PTR, record, device::MASKED);
        let masked = fx.b.ins().icmp_imm_s(IntCC::NotEqual, masked, 0);
        fx.when(masked, |fx| self.line_unmasked(fx, record));
        self.unlock_bindings(fx, flags);
        let running = fx.offset(slot, binding::RUNNING);
        fx.repeat(&[], |fx, _| {
            let count =
                fx.b.ins()
                    .atomic_load(PTR, MemFlagsData::trusted(), running);
            let busy = fx.b.ins().icmp_imm_s(IntCC::NotEqual, count, 0);
            fx.when(busy, |fx| {
                self.call_stub(fx, Stub::Pause, &[]);
            });
            (busy, Vec::new())
        });
    }
}
