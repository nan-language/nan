//! Loading: the load ABI a kernel exports and the bundles built against its interface import,
//! the table records of loaded registries, the gates through which the entries a bundle adds
//! call its functions, and the load window into which the loader maps bundles.
//!
//! A kernel's export table `_NSexports` holds its interface hash, the address of its line
//! tables, the loader's lock, the address of the load window's table of 1 GiB entries, the next
//! address of the window the loader maps, the loader's list of retirements, its list of free
//! window tables, the export count and the address of each export, in the order its interface file lists their
//! names. The table record of a loaded registry holds the address of its current version, then
//! the count of its entry type's function fields and, for each, its offset, the gate calling
//! through it and a stale gate record. A version holds an entry array's address and length, the count of reads holding
//! it, and whether the loader made it. A gate's environment is a gate record holding the address
//! of its target record, once stale zero or, for a field whose type demands `notrap`, that of the
//! target record of the same field of the first entry of the registry's first version; a target
//! record holds the code of a function and the count of calls running it.

use std::rc::Rc;

use cranelift_codegen::ir::{InstBuilder, MemFlagsData, Value, condcodes::IntCC};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};

use super::data::{Image, Reserved};
use super::fx::{Fx, PTR};
use super::machine::{self, Stub};
use super::runtime::{self, Routine, fetch_add, holdings, report};
use super::stack::{self, Demand, Judged, Report, Site};
use super::supplied::hw::{irq_restore, irq_save};
use super::{Glue, Instance, Lowering, lines};
use crate::check::Checker;
use crate::check::db::ItemId;
use crate::check::sig::SigKind;
use crate::check::ty::{Arg, Const, FnTy, Scalar, Ty};
use crate::interp::{FnVal, Val};
use crate::nir::Span;
use crate::workspace::{Arch, Target};

/// What lowering reads of a kernel's interface: its hash, the names of its exports in export
/// order, and the stack its interrupt functions may use.
pub struct Interface {
    pub hash: Vec<u8>,
    pub exports: Vec<String>,
    pub interrupt_stack: u64,
}

/// How an image takes part in loading: as a kernel exporting the load ABI, as a bundle built
/// against a kernel's interface, as the user-mode runtime of a kernel's isolated spaces, which
/// defines the exports a bundle running there imports, or not at all.
pub enum Linking {
    Image,
    Kernel(Rc<Interface>),
    Bundle,
    Runtime,
}

/// The symbol of the export table, and the offsets in it of the line tables' address, the load
/// window's table, the window's next address, the export count and the first export's address.
pub const EXPORTS: &str = "_NSexports";
const EXPORT_LINES: u32 = 40;
const EXPORT_WINDOW: u32 = 56;
const EXPORT_NEXT: usize = 64;
const EXPORT_COUNT: usize = 88;
const EXPORT_FIRST: u32 = 96;

/// The load window's tables, and the window's first address: on x86_64 the table of 1 GiB
/// entries to which the entry root's top-level entry 256 points, the window starting at that
/// entry's addresses; on AArch64 the top-level table `TTBR1_EL1` holds, whose first entry points
/// to the table of 1 GiB entries following it, the window starting at the first address
/// `TTBR1_EL1` translates.
const WINDOW: &str = "_NSload_window";
const X64_WINDOW: u64 = 0xFFFF_8000_0000_0000;
const A64_WINDOW: u64 = 0xFFFF_0000_0000_0000;
pub const WINDOW_ENTRY: usize = 256;

/// The `TCR_EL1` and `TTBR1_EL1` system registers, and the translation control's fields for
/// `TTBR1_EL1`: its region size, walks disabled, cacheability, shareability and granule, which
/// the window sets to a 48-bit region walked with write-back, inner-shareable 4 KiB tables.
const TCR_EL1: u16 = 0x4102;
const TTBR1_EL1: u16 = 0x4101;
const TCR_HIGH_FIELDS: i64 = 0xFFBF_0000;
const TCR_HIGH: i64 = 0xB510_0000;

/// The bits of the window's entries the loader writes, by kind: a table, a page of code, of
/// read-only data and of writable data. On x86_64 present, writable and execute-disable; on
/// AArch64 a table or page descriptor, the access flag, inner-shareable normal write-back memory,
/// non-global, so that a user root's ASID finds none of its translations, read-only and
/// execute-never for EL1 and for EL0.
const X64_ENTRIES: [u64; 4] = [0x1, 0x8000_0000_0000_0001, 0x8000_0000_0000_0003, 0x3];
const A64_PAGE: u64 = 0x3 | 0x800 | 0x400 | 0x300 | (2 << 2) | 1 << 54;
const A64_ENTRIES: [u64; 4] = [
    A64_PAGE | 0x80,
    A64_PAGE | 0x80 | 1 << 53,
    A64_PAGE | 1 << 53,
    0x3,
];

/// The bits of user-mode entries by kind: a page of code, of read-only data and of writable
/// data, a table, a writable 2 MiB block and a page of device registers. On x86_64 present, user
/// and execute-disable, the pages and the block writable but code, the table writable, the block
/// large and the device page uncached; on AArch64 a page, table or block descriptor, the access
/// flag, inner-shareable normal write-back memory but device registers, non-global and accessible
/// at EL0, read-only but writable data and registers, execute-never at EL1 and, for data and
/// registers, at EL0.
const X64_USER_ENTRIES: [u64; 6] = [
    0x5,
    0x8000_0000_0000_0005,
    0x8000_0000_0000_0007,
    0x7,
    0x8000_0000_0000_0087,
    0x8000_0000_0000_001F,
];
const A64_USER_PAGE: u64 = 0x3 | 0x400 | 0x300 | (2 << 2) | 0x800 | 0x40 | 1 << 53;
const A64_USER_ENTRIES: [u64; 6] = [
    A64_USER_PAGE | 0x80,
    A64_USER_PAGE | 0x80 | 1 << 54,
    A64_USER_PAGE | 1 << 54,
    0x3,
    (A64_USER_PAGE & !0x2) | 1 << 54,
    (A64_USER_PAGE & !0x1C) | 1 << 54,
];

/// The address bits of an x86_64 CR3 value and of an AArch64 `TTBR0_EL1` value.
const X64_ADDRESS: i64 = 0x000F_FFFF_FFFF_F000;
const A64_ADDRESS: i64 = 0x0000_FFFF_FFFF_F000;

/// The address bits of a leaf entry mapping 1 GiB and of one mapping 2 MiB, by architecture.
const X64_LEAF_ADDRESS: [i64; 2] = [0x000F_FFFF_C000_0000, 0x000F_FFFF_FFE0_0000];
const A64_LEAF_ADDRESS: [i64; 2] = [0x0000_FFFF_C000_0000, 0x0000_FFFF_FFE0_0000];

/// The bits of an x86_64 leaf entry above 4 KiB that a page entry keeps: every flag but the
/// large-page bit and the PAT bit, which moves from bit 12 to bit 7.
const X64_LEAF_KEPT: i64 = 0xFFF0_0000_0000_0F7F_u64 as i64;
const X64_LARGE: i64 = 0x80;

/// The attributes of an AArch64 block entry that a page entry keeps: every one but the
/// contiguous hint, which a page split from a block no longer meets.
const A64_LEAF_KEPT: i64 = 0xFFEC_0000_0000_0FFC_u64 as i64;
const A64_CONTIGUOUS: i64 = 1 << 52;

/// The entry of the kind at index `kind` of `entries` over a physical address, the last kind for
/// an index past the others.
fn entry_of(fx: &mut Fx, entries: &[u64], physical: Value, kind: Value) -> Value {
    let (last, others) = entries.split_last().expect("entry kinds");
    let mut bits = fx.ptr(*last);
    for (index, entry) in others.iter().enumerate() {
        let this = fx.b.ins().icmp_imm_s(IntCC::Equal, kind, index as i64);
        let value = fx.ptr(*entry);
        bits = fx.b.ins().select(this, value, bits);
    }
    fx.b.ins().bor(physical, bits)
}

/// The bytes of the stack a gate's own frame and calls use within the `stack N` of its function
/// type, and those a gate of a type demanding `notrap`, which calls no support routine, uses; the
/// function it calls fits in the rest.
const GATE_STACK: u64 = 1_024;
const BARE_GATE_STACK: u64 = 256;

/// The bytes of a table record before its function fields, and of each of those: its offset, its
/// gate and a stale gate record.
const RECORD_HEAD: usize = 16;
const RECORD_FIELD: usize = 24;

fn gate_stack(fn_ty: &FnTy) -> u64 {
    match fn_ty.limits.notrap {
        true => BARE_GATE_STACK,
        false => GATE_STACK,
    }
}

/// The symbol of a bundle's own line tables.
pub const BUNDLE_LINES: &str = lines::BUNDLE_SYMBOL;

/// The prefix of the symbol of a loaded registry's table record, before its canonical path.
const RECORD: &str = "_NSloaded_";

/// The support routines a kernel exports: every one the lowered code of a kernel or of a nanos
/// bundle calls.
pub const ROUTINES: [Routine; 68] = [
    Routine::Copy,
    Routine::Fill,
    Routine::Compare,
    Routine::Alloc,
    Routine::AllocIn,
    Routine::Free,
    Routine::RecordAlloc,
    Routine::RecordFree,
    Routine::RecordResize,
    Routine::Split,
    Routine::Close,
    Routine::Charged,
    Routine::Peak,
    Routine::Limit,
    Routine::Lift,
    Routine::FreeChunks,
    Routine::Hold,
    Routine::Unhold,
    Routine::Rehome,
    Routine::HeldAlloc,
    Routine::HeldFree,
    Routine::ShareEnd,
    Routine::ShareOwn,
    Routine::ShareKeep,
    Routine::MintRoot,
    Routine::Derive,
    Routine::Revoke,
    Routine::OutboxMint,
    Routine::OutboxRetire,
    Routine::OutboxClaim,
    Routine::KindMint,
    Routine::KindPin,
    Routine::KindDerive,
    Routine::KindRevoke,
    Routine::KindClose,
    Routine::TrapRaise,
    Routine::TrapReport,
    Routine::Reacquired,
    Routine::Settle,
    Routine::ReportScalar,
    Routine::ReportText,
    Routine::WriteErr,
    Routine::OverflowRaise,
    Routine::Stop,
    Routine::Spawn,
    Routine::Wake,
    Routine::Park,
    Routine::RegionOpen,
    Routine::Cancel,
    Routine::Origin,
    Routine::CownRelease,
    Routine::Lock,
    Routine::Unlock,
    Routine::ClockNow,
    Routine::IommuFlush,
    Routine::Extended,
    Routine::Ready,
    Routine::Enqueue,
    Routine::Grow,
    Routine::Nested,
    Routine::Thread,
    Routine::TimerArm,
    Routine::ExtendedOwn,
    Routine::Current,
    Routine::IrqSave,
    Routine::IrqRestore,
    Routine::Serving,
    Routine::EntryRoot,
];

/// The names of the exports of a kernel of a target whose final closure declares the loaded
/// registries of these canonical paths, in export order.
pub fn export_names(target: Target, registries: &[String]) -> Vec<String> {
    let arch = target.arch().expect("a machine target's architecture");
    let mut names = vec![runtime::STATE.to_owned(), lines::SYMBOL.to_owned()];
    names.extend(ROUTINES.iter().map(|routine| routine.name().to_owned()));
    names.extend(
        machine::shared_data(arch)
            .iter()
            .map(|data| data.name.to_owned()),
    );
    names.extend(registries.iter().map(|path| format!("{RECORD}{path}")));
    names
}

/// The form in which loading compares a key or unique field of a type: 0 for `Str`, `0x100`
/// plus `N` for `text::Fixed[N]`, otherwise the integer's width in bytes, with `0x80` set for a
/// signed one.
fn form(ck: &Checker, ty: &Ty) -> u64 {
    if let Ty::Item(_, args) = ty
        && ck.is_std(ty, "text::Fixed")
    {
        let Some(Arg::Const(Const::Int(capacity))) = args.first() else {
            unreachable!("text::Fixed takes its capacity")
        };
        return 0x100 + *capacity as u64;
    }
    let Ty::Scalar(scalar) = ty else {
        return 0;
    };
    match scalar {
        Scalar::U8 | Scalar::Bool => 1,
        Scalar::U16 => 2,
        Scalar::U32 | Scalar::Char => 4,
        Scalar::I8 => 0x81,
        Scalar::I16 => 0x82,
        Scalar::I32 => 0x84,
        Scalar::I64 | Scalar::Isize => 0x88,
        _ => 8,
    }
}

/// An entry a bundle adds to a loaded registry, by the symbols that hold it: the export name of
/// the registry's table record, the entry's data, its size, its key and unique fields as offset
/// and form, and the offset of each function field.
pub struct Contributed {
    pub record: String,
    pub entry: String,
    pub size: u64,
    pub key: (u64, u64),
    pub unique: Vec<(u64, u64)>,
    pub gates: Vec<u64>,
}

/// A function field of a loaded registry's entry type: its offset, the gate of its type and a
/// stale gate record.
struct FieldGate {
    offset: u64,
    gate: FuncId,
    stale: DataId,
}

/// The load window's tables of an architecture.
fn window_tables(arch: Arch) -> Reserved {
    Reserved {
        name: WINDOW,
        size: match arch {
            Arch::Amd64 => 4_096,
            Arch::Aarch64 => 8_192,
        },
        align: 4_096,
    }
}

/// Counts one more at `count` bytes into the record whose address the word at `named` holds,
/// giving that record once the word still names it after the count, `check` seeing each record
/// read before it is counted on.
pub fn count_on(
    fx: &mut Fx,
    named: Value,
    count: u64,
    mut check: impl FnMut(&mut Fx, Value),
) -> Value {
    let zero = fx.ptr(0);
    fx.repeat(&[zero], |fx, _| {
        let record = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), named);
        check(fx, record);
        let counts = fx.offset(record, count);
        let one = fx.ptr(1);
        fetch_add(fx, counts, one);
        let again = fx.b.ins().atomic_load(PTR, MemFlagsData::trusted(), named);
        let moved = fx.b.ins().icmp(IntCC::NotEqual, again, record);
        fx.when(moved, |fx| {
            let less = fx.int(PTR, -1);
            fetch_add(fx, counts, less);
        });
        (moved, vec![record])
    })[0]
}

impl Lowering<'_, '_> {
    /// Whether the image is a bundle, importing the load ABI.
    pub fn imports(&self) -> bool {
        matches!(self.linking, Linking::Bundle)
    }

    /// Whether the image is a kernel exporting the load ABI.
    pub fn exports(&self) -> bool {
        matches!(self.linking, Linking::Kernel(_))
    }

    /// Whether the image is the user-mode runtime of a kernel's isolated spaces.
    pub fn user(&self) -> bool {
        matches!(self.linking, Linking::Runtime)
    }

    /// Whether the image's code reaches the executor it runs on only through support routines:
    /// a nanos bundle's, which runs on its kernel's runtime or on an isolated space's.
    pub fn portable(&self) -> bool {
        self.imports() && self.ck.db.target.is_nanos()
    }

    /// The stack a kernel's interface lets interrupt functions use, zero for another image.
    pub fn interface_interrupt_stack(&self) -> u64 {
        match &self.linking {
            Linking::Kernel(interface) => interface.interrupt_stack,
            _ => 0,
        }
    }

    /// The address of the export table, zero in an image that exports none.
    pub fn export_table(&mut self, fx: &mut super::fx::Fx) -> cranelift_codegen::ir::Value {
        match self.exports() {
            true => {
                let id = self
                    .module
                    .declare_data(EXPORTS, Linkage::Local, true, false)
                    .expect("the export table");
                self.data_address(fx, id)
            }
            false => fx.ptr(0),
        }
    }

    /// Defines a kernel's export table over every export its interface names, the loaded
    /// registries of its final closure being `registries`.
    pub fn export_abi(&mut self, registries: &[ItemId]) {
        let Linking::Kernel(interface) = &self.linking else {
            return;
        };
        let interface = interface.clone();
        let arch = self.ck.db.target.arch().expect("a machine target");
        let shared = machine::shared_data(arch);
        let mut functions = Vec::new();
        let window = self.reserved_data(window_tables(arch));
        let (window_table, base) = match arch {
            Arch::Amd64 => (0, X64_WINDOW),
            Arch::Aarch64 => (4_096, A64_WINDOW),
        };
        let mut data = vec![
            (
                EXPORT_LINES,
                self.lines.table(&mut self.module, &self.linking),
                0,
            ),
            (EXPORT_WINDOW, window, window_table),
        ];
        for (index, name) in interface.exports.iter().enumerate() {
            let at = EXPORT_FIRST + 8 * index as u32;
            if let Some(routine) = ROUTINES.iter().find(|routine| routine.name() == name) {
                functions.push((at, self.routine(*routine)));
                continue;
            }
            let id = if name == runtime::STATE {
                self.state_data()
            } else if name == lines::SYMBOL {
                self.lines.table(&mut self.module, &self.linking)
            } else if let Some(reserved) = shared.iter().find(|data| data.name == name) {
                self.reserved_data(*reserved)
            } else {
                let registry = registries
                    .iter()
                    .find(|registry| {
                        format!("{RECORD}{}", self.ck.db.canonical(**registry)) == *name
                    })
                    .unwrap_or_else(|| panic!("the export {name}"));
                self.loaded_record(*registry)
            };
            data.push((at, id, 0));
        }
        let mut bytes = interface.hash.clone();
        bytes.resize(EXPORT_FIRST as usize, 0);
        bytes[EXPORT_NEXT..EXPORT_NEXT + 8].copy_from_slice(&base.to_le_bytes());
        bytes[EXPORT_COUNT..EXPORT_COUNT + 8]
            .copy_from_slice(&(interface.exports.len() as u64).to_le_bytes());
        bytes.resize(EXPORT_FIRST as usize + 8 * interface.exports.len(), 0);
        let mut description = DataDescription::new();
        description.define(bytes.into_boxed_slice());
        description.set_align(8);
        for (at, function) in functions {
            let reference = self.module.declare_func_in_data(function, &mut description);
            description.write_function_addr(at, reference);
        }
        for (at, id, addend) in data {
            let reference = self.module.declare_data_in_data(id, &mut description);
            description.write_data_addr(at, reference, addend);
        }
        let id = self
            .module
            .declare_data(EXPORTS, Linkage::Local, true, false)
            .expect("the export table");
        self.module
            .define_data(id, &description)
            .expect("the export table");
    }

    /// The table record of a loaded registry, declared once: a bundle imports it, any other
    /// image defines it holding the registry's table as its first version, with the gate of each
    /// function field of the entry type.
    pub fn loaded_record(&mut self, registry: ItemId) -> DataId {
        if let Some(id) = self.data.records.get(&registry) {
            return *id;
        }
        let name = format!("{RECORD}{}", self.ck.db.canonical(registry));
        let id = match self.imports() {
            true => self
                .module
                .declare_data(&name, Linkage::Import, true, false)
                .expect("a table record"),
            false => {
                let id = self
                    .module
                    .declare_data(&name, Linkage::Local, true, false)
                    .expect("a table record");
                let table = self.table(registry);
                let gates = self.gates(registry);
                let mut bytes = vec![0; RECORD_HEAD + RECORD_FIELD * gates.len()];
                bytes[8..16].copy_from_slice(&(gates.len() as u64).to_le_bytes());
                for (index, field) in gates.iter().enumerate() {
                    let at = RECORD_HEAD + RECORD_FIELD * index;
                    bytes[at..at + 8].copy_from_slice(&field.offset.to_le_bytes());
                }
                let mut description = DataDescription::new();
                description.define(bytes.into_boxed_slice());
                description.set_align(8);
                let reference = self.module.declare_data_in_data(table, &mut description);
                description.write_data_addr(0, reference, 0);
                for (index, field) in gates.iter().enumerate() {
                    let at = (RECORD_HEAD + RECORD_FIELD * index) as u32;
                    let gate = self
                        .module
                        .declare_func_in_data(field.gate, &mut description);
                    description.write_function_addr(at + 8, gate);
                    let stale = self
                        .module
                        .declare_data_in_data(field.stale, &mut description);
                    description.write_data_addr(at + 16, stale, 0);
                }
                self.module
                    .define_data(id, &description)
                    .expect("a table record");
                id
            }
        };
        self.data.records.insert(registry, id);
        id
    }

    /// The function fields of a loaded registry's entry type.
    fn gates(&mut self, registry: ItemId) -> Vec<FieldGate> {
        let SigKind::Registry { entry } = &self.ck.sig(registry).kind else {
            panic!("a registry's entry type");
        };
        let entry = entry.clone();
        let Ty::Item(structure, _) = &entry else {
            panic!("a struct entry type");
        };
        let SigKind::Struct { fields } = &self.ck.sig(*structure).kind else {
            panic!("a struct entry type");
        };
        let mut gates = Vec::new();
        for (index, field) in fields.clone().iter().enumerate() {
            let Ty::Fn(fn_ty) = &field.ty else {
                continue;
            };
            let offset = self
                .layouts
                .field(self.ck, &entry, None, &field.name)
                .offset;
            let fallback = match fn_ty.limits.notrap {
                true => self.fallback(registry, index, fn_ty),
                false => None,
            };
            let record = Image {
                bytes: vec![0; 8],
                functions: Vec::new(),
                data: fallback.into_iter().map(|target| (0, target, 0)).collect(),
            };
            gates.push(FieldGate {
                offset,
                gate: self.gate(fn_ty, registry),
                stale: self.define_image("stale", record, 8, false),
            });
        }
        gates
    }

    /// The target record of the function at a field of the first entry of a loaded registry's
    /// table, none for an empty one.
    fn fallback(&mut self, registry: ItemId, field: usize, fn_ty: &FnTy) -> Option<DataId> {
        let (contribution, value) = self.table_entries(registry).into_iter().next()?;
        let Val::Struct(_, values) = &value.value else {
            panic!("a contribution's struct value");
        };
        let Val::Fn(function) = &values[field] else {
            panic!("a function field's value");
        };
        let code = self.contributed_code(contribution, function, fn_ty);
        let target = Image {
            bytes: vec![0; 16],
            functions: vec![(0, code)],
            data: Vec::new(),
        };
        Some(self.define_image("target", target, 8, true))
    }

    /// The code a gate calls for the function a contribution holds in a field of a type: entered
    /// as code of another target enters a nanos bundle's, but for a type that demands `notrap`. A
    /// `stack N` of the type demands of it `N` less what the gate uses, reported at the
    /// contribution.
    fn contributed_code(
        &mut self,
        contribution: ItemId,
        function: &FnVal,
        fn_ty: &FnTy,
    ) -> Instance {
        let FnVal::Function(fn_ref) = function else {
            panic!("a closure in a contribution");
        };
        let value = Instance::Value(Box::new(self.callable_instance(fn_ref, true)));
        let code = match self.ck.db.target.is_nanos() && !fn_ty.limits.notrap {
            true => Instance::Entered(Box::new(value)),
            false => value,
        };
        if let Some(stack) = fn_ty.limits.stack {
            let id = self.instance(code.clone());
            let span = Span::at(self.ck.db.item(contribution).ast.token);
            self.demands.push(Demand {
                judged: Judged::Function(id),
                stack: stack.saturating_sub(gate_stack(fn_ty)),
                report: Report::Fit(stack::At {
                    item: contribution,
                    span,
                }),
            });
        }
        code
    }

    /// The gate of a function type, called with a gate record as its environment. It pins the
    /// target its record names, calls the target's code, then releases the pin. The pin is a
    /// holding, which the settlement of a domain abandoned in the call releases, and the gate traps
    /// with `trap.stale-handle` when the record names no target; but for a type demanding `notrap`,
    /// whose records always name one, the call runs with maskable interrupts disabled, so that it
    /// returns, and counts alone. A `stack N` of the type demands it of the gate with the target
    /// bounded by `N` less what the gate uses, reported at the registry.
    fn gate(&mut self, fn_ty: &FnTy, registry: ItemId) -> FuncId {
        let masked = fn_ty.limits.notrap;
        let glue = Glue::Gate(fn_ty.clone());
        let new = !self.glues.contains_key(&glue);
        let abi = self.fn_abi(fn_ty);
        let signature = abi.signature();
        let bound = fn_ty
            .limits
            .stack
            .map(|stack| stack.saturating_sub(gate_stack(fn_ty)));
        let id = self.glue_function(glue, signature.clone(), |lo, fx| {
            let params = fx.entry();
            let record = params[0];
            let flags = match masked {
                true => irq_save(lo, fx),
                false => None,
            };
            let holding = (!masked).then(|| {
                let pin = fx.ptr(holdings::kind::PIN as u64);
                let zero = fx.ptr(0);
                lo.call_routine(fx, Routine::Hold, &[pin, zero])[0]
            });
            let target = count_on(fx, record, 8, |fx, target| {
                let Some(holding) = holding else {
                    return;
                };
                let stale = fx.b.ins().icmp_imm_s(IntCC::Equal, target, 0);
                fx.when(stale, |fx| {
                    lo.call_routine(fx, Routine::Unhold, &[holding]);
                    report::raise_kind(lo, fx, "trap.stale-handle")
                });
            });
            let pins = fx.offset(target, 8);
            if let Some(holding) = holding {
                fx.store(pins, holding, holdings::holding::PAYLOAD);
            }
            let code = fx.load(PTR, target, 0);
            let mut args = params.clone();
            args[0] = fx.ptr(0);
            let inst = lo.call_code(fx, signature, code, &args, bound);
            fx.sites.push((
                inst,
                Site {
                    kind: stack::Kind::Bounded(bound),
                    at: None,
                },
            ));
            let results = fx.b.inst_results(inst).to_vec();
            if let Some(holding) = holding {
                lo.call_routine(fx, Routine::Unhold, &[holding]);
            }
            let less = fx.int(PTR, -1);
            fetch_add(fx, pins, less);
            irq_restore(lo, fx, flags);
            fx.b.ins().return_(&results);
        });
        if let (true, Some(stack)) = (new, fn_ty.limits.stack) {
            let span = Span::at(self.ck.db.item(registry).ast.token);
            self.demands.push(Demand {
                judged: Judged::Function(id),
                stack,
                report: Report::Fit(stack::At {
                    item: registry,
                    span,
                }),
            });
        }
        id
    }

    /// The entry a bundle's contribution adds to a loaded registry, lowering its value.
    pub fn contribute(&mut self, contribution: ItemId, registry: ItemId) -> Contributed {
        let SigKind::Registry { entry } = &self.ck.sig(registry).kind else {
            panic!("a registry's entry type");
        };
        let entry = entry.clone();
        let crate::syntax::ast::ItemKind::Registry(declared) = &self.ck.db.ast(registry).kind
        else {
            panic!("a registry item");
        };
        let declared = declared.clone();
        let value = self
            .ck
            .const_value(contribution)
            .expect("a contribution's value");
        let data = self.entry_data(contribution, &entry);
        let layout = self.layout(&entry);
        let field = |lo: &mut Self, name: &str| {
            let field = lo.layouts.field(lo.ck, &entry, None, name);
            (field.offset, form(lo.ck, &field.ty))
        };
        let key = field(self, &declared.key.text);
        let unique = declared
            .unique
            .iter()
            .map(|name| field(self, &name.text))
            .collect();
        let Val::Struct(_, values) = &value.value else {
            panic!("a contribution's struct value");
        };
        let Ty::Item(structure, _) = &entry else {
            panic!("a struct entry type");
        };
        let SigKind::Struct { fields } = &self.ck.sig(*structure).kind else {
            panic!("a struct entry type");
        };
        let fields = fields.clone();
        let mut gates = Vec::new();
        for (field_sig, field_value) in fields.iter().zip(values.iter()) {
            let (Ty::Fn(fn_ty), Val::Fn(function)) = (&field_sig.ty, field_value) else {
                continue;
            };
            let code = self.contributed_code(contribution, function, fn_ty);
            if fn_ty.limits.notrap {
                let id = self.instance(code);
                self.bare.push((contribution, field_sig.name.clone(), id));
            }
            let offset = self
                .layouts
                .field(self.ck, &entry, None, &field_sig.name)
                .offset;
            gates.push(offset);
        }
        Contributed {
            record: format!("{RECORD}{}", self.ck.db.canonical(registry)),
            entry: self.data_symbol(data),
            size: layout.size,
            key,
            unique,
            gates,
        }
    }

    /// Opens the load window to the running CPU of an AArch64 kernel exporting the load ABI:
    /// `TTBR1_EL1` walks the window's tables. The entry root's top-level entry maps it on x86_64.
    pub fn open_window(&mut self, fx: &mut Fx) {
        let arch = self.ck.db.target.arch().expect("a machine target");
        if !self.exports() || arch != Arch::Aarch64 {
            return;
        }
        let window = self.reserved(fx, window_tables(arch));
        let table = fx.offset(window, 4_096);
        let entry = fx.b.ins().bor_imm_s(table, A64_ENTRIES[3] as i64);
        fx.store(entry, window, 0);
        self.call_stub(fx, Stub::WriteSysReg(TTBR1_EL1), &[window]);
        let control = self.call_stub(fx, Stub::ReadSysReg(TCR_EL1), &[])[0];
        let control = fx.b.ins().band_imm_s(control, !TCR_HIGH_FIELDS);
        let control = fx.b.ins().bor_imm_s(control, TCR_HIGH);
        self.call_stub(fx, Stub::WriteSysReg(TCR_EL1), &[control]);
        self.call_stub(fx, Stub::TlbiAll, &[]);
    }

    /// The window entry of a kind, `kind` being 0 for code, 1 for read-only data, 2 for
    /// writable data and 3 for a table, over the page or table at a physical address.
    pub fn window_entry(&mut self, fx: &mut Fx, physical: Value, kind: Value) -> Value {
        let entries = match self.ck.db.target.arch() {
            Some(Arch::Aarch64) => A64_ENTRIES,
            _ => X64_ENTRIES,
        };
        entry_of(fx, &entries, physical, kind)
    }

    /// The entry of a kind mapping a page, table or 2 MiB block at a physical address for user
    /// mode, `kind` being 0 for code, 1 for read-only data, 2 for writable data, 3 for a table,
    /// 4 for a writable block and 5 for a page of device registers; non-global, so that a space's translations end with its tag's.
    pub fn user_entry(&mut self, fx: &mut Fx, physical: Value, kind: Value) -> Value {
        let entries = match self.ck.db.target.arch() {
            Some(Arch::Aarch64) => A64_USER_ENTRIES,
            _ => X64_USER_ENTRIES,
        };
        entry_of(fx, &entries, physical, kind)
    }

    /// The physical address of the table an entry of a page-table level links to, the root's
    /// level 0, or zero for an entry linking none: one absent, mapping memory, or of level 3.
    pub fn linked_table(&mut self, fx: &mut Fx, entry: Value, level: Value) -> Value {
        let links = match self.ck.db.target.arch() {
            Some(Arch::Aarch64) => {
                let kind = fx.b.ins().band_imm_s(entry, 0x3);
                fx.b.ins().icmp_imm_s(IntCC::Equal, kind, 0x3)
            }
            _ => {
                let present = fx.b.ins().band_imm_s(entry, 0x1);
                let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, present, 0);
                let large = fx.b.ins().band_imm_s(entry, X64_LARGE);
                let small = fx.b.ins().icmp_imm_s(IntCC::Equal, large, 0);
                let root = fx.b.ins().icmp_imm_s(IntCC::Equal, level, 0);
                let table = fx.b.ins().bor(small, root);
                fx.b.ins().band(present, table)
            }
        };
        let above = fx.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, level, 3);
        let links = fx.b.ins().band(links, above);
        let address = match self.ck.db.target.arch() {
            Some(Arch::Aarch64) => fx.b.ins().band_imm_s(entry, A64_ADDRESS),
            _ => fx.b.ins().band_imm_s(entry, X64_ADDRESS),
        };
        let zero = fx.ptr(0);
        fx.b.ins().select(links, address, zero)
    }

    /// The entry of the 4 KiB page `offset` bytes into what an entry of a page-table level maps,
    /// with that entry's attributes, or zero for an entry mapping no memory there: one absent,
    /// linking a table, or of level 0.
    pub fn page_of(&mut self, fx: &mut Fx, entry: Value, level: Value, offset: Value) -> Value {
        let aarch64 = self.ck.db.target.arch() == Some(Arch::Aarch64);
        let (addresses, kept) = match aarch64 {
            true => (A64_LEAF_ADDRESS, A64_LEAF_KEPT),
            false => (X64_LEAF_ADDRESS, X64_LEAF_KEPT),
        };
        let within = fx.b.ins().band_imm_s(offset, !0xFFF);
        let attributes = fx.b.ins().band_imm_s(entry, kept);
        let attributes = match aarch64 {
            true => fx.b.ins().bor_imm_s(attributes, 0x3),
            false => {
                let pat = fx.b.ins().ushr_imm_s(entry, 5);
                let pat = fx.b.ins().band_imm_s(pat, 0x80);
                fx.b.ins().bor(attributes, pat)
            }
        };
        let mut split = Vec::new();
        for address in addresses {
            let base = fx.b.ins().band_imm_s(entry, address);
            let base = fx.b.ins().iadd(base, within);
            split.push(fx.b.ins().bor(base, attributes));
        }
        let (page, leaf, block) = match aarch64 {
            true => {
                let page = fx.b.ins().band_imm_s(entry, !A64_CONTIGUOUS);
                let kind = fx.b.ins().band_imm_s(entry, 0x3);
                let leaf = fx.b.ins().icmp_imm_s(IntCC::Equal, kind, 0x3);
                let block = fx.b.ins().icmp_imm_s(IntCC::Equal, kind, 0x1);
                (page, leaf, block)
            }
            false => {
                let present = fx.b.ins().band_imm_s(entry, 0x1);
                let present = fx.b.ins().icmp_imm_s(IntCC::NotEqual, present, 0);
                let large = fx.b.ins().band_imm_s(entry, X64_LARGE);
                let large = fx.b.ins().icmp_imm_s(IntCC::NotEqual, large, 0);
                (entry, present, fx.b.ins().band(present, large))
            }
        };
        let zero = fx.ptr(0);
        let last = fx.b.ins().icmp_imm_s(IntCC::Equal, level, 3);
        let mapped = fx.b.ins().select(leaf, page, zero);
        let mut result = fx.b.ins().select(last, mapped, zero);
        for (index, split) in split.into_iter().enumerate() {
            let this = fx.b.ins().icmp_imm_s(IntCC::Equal, level, index as i64 + 1);
            let this = fx.b.ins().band(this, block);
            result = fx.b.ins().select(this, split, result);
        }
        result
    }

    /// A page entry with the restrictions a table entry it lies under imposes: on x86_64 no
    /// write or user access the table entry denies and execution it disables; on AArch64 the
    /// access and execute-never limits of its table attributes.
    pub fn restricted_page(&mut self, fx: &mut Fx, page: Value, table: Value) -> Value {
        if self.ck.db.target.arch() != Some(Arch::Aarch64) {
            let allowed = fx.b.ins().bor_imm_s(table, !0x6);
            let page = fx.b.ins().band(page, allowed);
            let disabled = fx.b.ins().band_imm_s(table, i64::MIN);
            return fx.b.ins().bor(page, disabled);
        }
        let mut page = page;
        // APTable[0] denies EL0 access, AP[1] grants it; APTable[1] and UXNTable and PXNTable
        // set AP[2], UXN and PXN.
        let denied = fx.b.ins().ushr_imm_s(table, 61);
        let denied = fx.b.ins().band_imm_s(denied, 1);
        let denied = fx.b.ins().ishl_imm_s(denied, 6);
        let kept = fx.b.ins().bnot(denied);
        page = fx.b.ins().band(page, kept);
        for (from, to) in [(62, 7), (60, 54), (59, 53)] {
            let bit = fx.b.ins().ushr_imm_s(table, from);
            let bit = fx.b.ins().band_imm_s(bit, 1);
            let bit = fx.b.ins().ishl_imm_s(bit, to);
            page = fx.b.ins().bor(page, bit);
        }
        page
    }

    /// The physical address of the running root's top-level table.
    pub fn running_root(&mut self, fx: &mut Fx) -> Value {
        match self.ck.db.target.arch() {
            Some(Arch::Aarch64) => {
                let root = self.call_stub(fx, Stub::ReadTtbr0, &[])[0];
                fx.b.ins().band_imm_s(root, A64_ADDRESS)
            }
            _ => {
                let root = self.call_stub(fx, Stub::ReadCr3, &[])[0];
                fx.b.ins().band_imm_s(root, X64_ADDRESS)
            }
        }
    }

    /// The entry-root top-level entry of the load window on x86_64: its table, writable.
    pub fn window_root_entry(&mut self) -> Option<(DataId, i64)> {
        if !self.exports() || self.ck.db.target.arch() != Some(Arch::Amd64) {
            return None;
        }
        Some((self.reserved_data(window_tables(Arch::Amd64)), 0x3))
    }

    /// The symbol of a data object of the object.
    fn data_symbol(&self, id: DataId) -> String {
        let declaration = self.module.declarations().get_data_decl(id);
        declaration.name.clone().expect("a named data object")
    }
}
