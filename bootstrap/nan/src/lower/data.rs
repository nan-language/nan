//! Read-only data: the bytes of text and byte-string literals, the values of consts and
//! contributions laid out as their types are, and registry tables; and the writable data: the
//! first version of each loaded registry's table, whose reads are counted in it, and the zeros a
//! machine image reserves for its support routines. An image writes no other data at run time.

use std::collections::HashMap;
use std::rc::Rc;

use cranelift_codegen::ir::{InstBuilder, Value, types};
use cranelift_module::{DataDescription, DataId, Linkage, Module};

use super::body::Held;
use super::fx::{Fx, PTR};
use super::layout::{Shape, Tag};
use super::reach::Refs;
use super::{Instance, Lowering};
use crate::check::db::ItemId;
use crate::check::sig::SigKind;
use crate::check::ty::{Arg, Const, Scalar, Ty};
use crate::interp::{ConstValue, FnVal, Interpreter, Val};
use crate::syntax::ast::ItemKind;

#[derive(Default)]
pub struct Data {
    /// Literal bytes and the view records of literals, by their bytes.
    bytes: HashMap<Vec<u8>, DataId>,
    views: HashMap<Vec<u8>, DataId>,
    /// The value of each const item and contribution, by item and type.
    consts: HashMap<(ItemId, Ty), DataId>,
    /// The table of each registry, and the table record and `sys::load::Table` value of each
    /// loaded registry.
    tables: HashMap<ItemId, DataId>,
    pub records: HashMap<ItemId, DataId>,
    handles: HashMap<ItemId, DataId>,
    next: u32,
}

/// A writable data object of zeros an image reserves: its name, size and alignment.
#[derive(Clone, Copy)]
pub struct Reserved {
    pub name: &'static str,
    pub size: u64,
    pub align: u64,
}

/// The bytes of a value with the addresses it holds: each a function's or data's, at an offset.
pub struct Image {
    pub bytes: Vec<u8>,
    pub functions: Vec<(u32, Instance)>,
    pub data: Vec<(u32, DataId, i64)>,
}

impl Lowering<'_, '_> {
    /// A read-only data object holding bytes, named after `kind`.
    fn define_data(&mut self, kind: &str, image: Image, align: u64) -> DataId {
        self.define_image(kind, image, align, false)
    }

    /// A data object holding bytes, named after `kind`.
    pub fn define_image(&mut self, kind: &str, image: Image, align: u64, writable: bool) -> DataId {
        let name = format!("_NSdata_{kind}{}", self.data.next);
        self.data.next += 1;
        let id = self
            .module
            .declare_data(&name, Linkage::Local, writable, false)
            .expect("a data object");
        let mut description = DataDescription::new();
        description.define(image.bytes.into_boxed_slice());
        description.set_align(align.max(1));
        let mut reached = Refs::default();
        for (offset, instance) in image.functions {
            let function = self.instance(instance);
            reached.functions.push(function);
            let reference = self.module.declare_func_in_data(function, &mut description);
            description.write_function_addr(offset, reference);
        }
        for (offset, target, addend) in image.data {
            reached.data.push(target);
            let reference = self.module.declare_data_in_data(target, &mut description);
            description.write_data_addr(offset, reference, addend);
        }
        self.module
            .define_data(id, &description)
            .expect("defining data");
        if let Some(reach) = &mut self.reach {
            reach.data(id, reached);
        }
        id
    }

    /// A read-only data object holding bytes, each relocation an offset in it at which the
    /// address of `target` plus an addend is written.
    pub fn relocated_data(
        &mut self,
        kind: &str,
        bytes: Vec<u8>,
        relocations: &[(u32, u64)],
        target: DataId,
    ) -> DataId {
        let data = relocations
            .iter()
            .map(|(offset, addend)| (*offset, target, *addend as i64))
            .collect();
        let image = Image {
            bytes,
            functions: Vec::new(),
            data,
        };
        self.define_data(kind, image, 8)
    }

    /// The writable data object of zeros an image reserves under a name, declared once; a bundle
    /// imports it from its kernel.
    pub fn reserved_data(&mut self, data: Reserved) -> DataId {
        let Reserved { name, size, align } = data;
        if let Some(id) = self.reserved.get(name) {
            return *id;
        }
        let linkage = match self.imports() {
            true => Linkage::Import,
            false => Linkage::Local,
        };
        let id = self
            .module
            .declare_data(name, linkage, true, false)
            .unwrap_or_else(|error| panic!("declaring {name}: {error}"));
        if linkage == Linkage::Local {
            let mut description = DataDescription::new();
            description.define_zeroinit(size as usize);
            description.set_align(align);
            self.module
                .define_data(id, &description)
                .unwrap_or_else(|error| panic!("defining {name}: {error}"));
        }
        self.reserved.insert(name, id);
        id
    }

    /// The address of the writable data object of zeros an image reserves under a name.
    pub fn reserved(&mut self, fx: &mut Fx, data: Reserved) -> Value {
        let id = self.reserved_data(data);
        self.data_address(fx, id)
    }

    /// The address of a data object of the image.
    pub fn data_address(&mut self, fx: &mut Fx, id: DataId) -> Value {
        let global = self.data_ref(fx, id);
        fx.b.ins().symbol_value(PTR, global)
    }

    /// The data object holding bytes.
    pub fn bytes_data(&mut self, bytes: &[u8]) -> DataId {
        if let Some(id) = self.data.bytes.get(bytes) {
            return *id;
        }
        let id = self.define_data(
            "bytes",
            Image {
                bytes: if bytes.is_empty() {
                    vec![0]
                } else {
                    bytes.to_vec()
                },
                functions: Vec::new(),
                data: Vec::new(),
            },
            1,
        );
        self.data.bytes.insert(bytes.to_vec(), id);
        id
    }

    /// A text or byte-string literal: a view record in read-only data.
    pub fn view_literal(&mut self, fx: &mut Fx, bytes: &[u8]) -> Held {
        let id = match self.data.views.get(bytes) {
            Some(id) => *id,
            None => {
                let target = self.bytes_data(bytes);
                let mut record = vec![0; 16];
                record[8..].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
                let id = self.define_data(
                    "view",
                    Image {
                        bytes: record,
                        functions: Vec::new(),
                        data: vec![(0, target, 0)],
                    },
                    8,
                );
                self.data.views.insert(bytes.to_vec(), id);
                id
            }
        };
        let global = self.data_ref(fx, id);
        Held::Address(fx.b.ins().symbol_value(PTR, global))
    }

    /// The value of a const item or contribution, or of a path naming a registry: its table as
    /// a slice, or a loaded registry's `sys::load::Table`.
    pub fn const_item(&mut self, fx: &mut Fx, item: ItemId, ty: &Ty) -> Held {
        if let ItemKind::Registry(registry) = &self.ck.db.ast(item).kind {
            let id = match registry.loaded {
                true => self.table_handle(item),
                false => self.table(item),
            };
            let global = self.data_ref(fx, id);
            return Held::Address(fx.b.ins().symbol_value(PTR, global));
        }
        let value = self
            .ck
            .const_value(item)
            .unwrap_or_else(|| panic!("the value of {}", self.ck.db.canonical(item)));
        let layout = self.layout(ty);
        match &layout.shape {
            Shape::Scalar { ty: scalar, .. } => {
                let bits = self.scalar_bits(ty, &value.value);
                Held::Scalar(match *scalar {
                    types::F32 => fx.b.ins().f32const(f32::from_bits(bits as u32)),
                    types::F64 => fx.b.ins().f64const(f64::from_bits(bits as u64)),
                    _ => fx.b.ins().iconst(*scalar, bits as i64),
                })
            }
            Shape::Empty => Held::Empty,
            _ => {
                let id = self.const_data(item, ty);
                let global = self.data_ref(fx, id);
                Held::Address(fx.b.ins().symbol_value(PTR, global))
            }
        }
    }

    /// A data object holding a const value of a type.
    fn value_data(&mut self, value: &Rc<ConstValue>, ty: &Ty) -> DataId {
        let (image, align) = self.value_image(value, ty);
        self.define_data("const", image, align)
    }

    /// The image of a value of a type, and its alignment.
    fn value_image(&mut self, value: &Rc<ConstValue>, ty: &Ty) -> (Image, u64) {
        let layout = self.layout(ty);
        let mut image = Image {
            bytes: vec![0; layout.size.max(1) as usize],
            functions: Vec::new(),
            data: Vec::new(),
        };
        let mut extents = HashMap::new();
        self.write_val(value, &value.value, ty, 0, &mut image, &mut extents);
        (image, layout.align)
    }

    /// The entry a contribution adds to a loaded registry: its value, the code of each function
    /// field but one whose type demands `notrap` entered as code of another target enters a nanos
    /// bundle's code.
    pub(super) fn entry_data(&mut self, contribution: ItemId, ty: &Ty) -> DataId {
        if !self.ck.db.target.is_nanos() {
            return self.const_data(contribution, ty);
        }
        let value = self
            .ck
            .const_value(contribution)
            .expect("a contribution's value");
        let (mut image, align) = self.value_image(&value, ty);
        let bare: Vec<u64> = self
            .ck
            .bare_fields(ty)
            .iter()
            .map(|name| self.layouts.field(self.ck, ty, None, name).offset)
            .collect();
        for (offset, function) in &mut image.functions {
            if !bare.contains(&u64::from(*offset)) {
                *function = Instance::Entered(Box::new(function.clone()));
            }
        }
        self.define_data("const", image, align)
    }

    /// Writes a value of a type at an offset of an image.
    fn write_val(
        &mut self,
        constant: &Rc<ConstValue>,
        value: &Val,
        ty: &Ty,
        offset: u64,
        image: &mut Image,
        extents: &mut HashMap<(u32, Ty), DataId>,
    ) {
        if self.write_held(constant, value, ty, offset, image, extents) {
            return;
        }
        let layout = self.layout(ty);
        match (&layout.shape, value) {
            (Shape::Empty, _) => {}
            (Shape::Scalar { ty: scalar, big }, value) => {
                let bits = self.scalar_bits(ty, value);
                let size = scalar.bytes() as usize;
                let at = offset as usize;
                let bytes = bits.to_le_bytes();
                let target = &mut image.bytes[at..at + size];
                target.copy_from_slice(&bytes[..size]);
                if *big {
                    target.reverse();
                }
            }
            (Shape::Array { element, .. }, Val::Array(elements)) => {
                let element_layout = self.layout(element);
                for (index, element_value) in elements.iter().enumerate() {
                    let at = offset + index as u64 * element_layout.size;
                    self.write_val(constant, element_value, element, at, image, extents);
                }
            }
            (Shape::Record(_), Val::View(view)) => {
                let element = self.view_element(ty);
                let element_layout = self.layout(&element);
                let extent = view.array.extent;
                let (target, at) = match constant.of[extent as usize] {
                    Some(item) => {
                        let item_ty = self.ck.const_ty(item);
                        let whole = &constant.data[extent as usize];
                        let at = self.part_offset(&item_ty, whole, &view.array.path);
                        (self.const_data(item, &item_ty), at)
                    }
                    None => {
                        assert!(
                            view.array.path.is_empty(),
                            "a const view into a part of its data"
                        );
                        let key = (extent, element.clone());
                        let target = match extents.get(&key) {
                            Some(id) => *id,
                            None => {
                                let id = self.extent_data(constant, extent, &element);
                                extents.insert(key, id);
                                id
                            }
                        };
                        (target, 0)
                    }
                };
                let addend = at + view.start as u64 * element_layout.size;
                image.data.push((offset as u32, target, addend as i64));
                let len = (view.len as u64).to_le_bytes();
                let at = offset as usize + 8;
                image.bytes[at..at + 8].copy_from_slice(&len);
            }
            (Shape::Record(fields), Val::Struct(_, values)) => {
                let fields = fields.clone();
                for (field, field_value) in fields.iter().zip(values.iter()) {
                    self.write_val(
                        constant,
                        field_value,
                        &field.ty,
                        offset + field.offset,
                        image,
                        extents,
                    );
                }
            }
            (Shape::Record(_), Val::Fn(function)) => {
                let instance = match function.as_ref() {
                    FnVal::Function(fn_ref) => self.callable_instance(fn_ref, true),
                    FnVal::Closure { .. } => panic!("a closure in a const"),
                };
                image
                    .functions
                    .push((offset as u32, Instance::Value(Box::new(instance))));
            }
            (Shape::Enum(shape), Val::Variant(_, variant, payload)) => {
                let index = *variant as usize;
                let fields = shape.variants[index].fields.clone();
                for (field, field_value) in fields.iter().zip(payload.iter()) {
                    self.write_val(
                        constant,
                        field_value,
                        &field.ty,
                        offset + field.offset,
                        image,
                        extents,
                    );
                }
                match &shape.tag {
                    Tag::Index(tag) => {
                        let size = tag.bytes() as usize;
                        let at = offset as usize;
                        image.bytes[at..at + size]
                            .copy_from_slice(&(index as u64).to_le_bytes()[..size]);
                    }
                    Tag::Packed { niche, .. } => {
                        if let Some(value) = shape.tag.value_of(index) {
                            let size = niche.ty.bytes() as usize;
                            let at = (offset + niche.offset) as usize;
                            let mut bytes = (value << niche.bit).to_le_bytes()[..size].to_vec();
                            if niche.big {
                                bytes.reverse();
                            }
                            image.bytes[at..at + size].copy_from_slice(&bytes);
                        }
                    }
                }
            }
            (Shape::Bytes { fields, .. }, Val::Struct(_, values)) => {
                let fields = fields.clone();
                for (field, field_value) in fields.iter().zip(values.iter()) {
                    self.write_val(
                        constant,
                        field_value,
                        &field.ty,
                        offset + field.offset,
                        image,
                        extents,
                    );
                }
            }
            (shape, value) => panic!("a const value {value:?} laid out as {shape:?}"),
        }
    }

    /// Writes a value of a std type the interpreter models by fields of its own as its layout
    /// holds it: a wrapper's as the value it wraps, a cursor over a view as its view, and the
    /// others' as a count and the array it counts; false for a value of another type.
    fn write_held(
        &mut self,
        constant: &Rc<ConstValue>,
        value: &Val,
        ty: &Ty,
        offset: u64,
        image: &mut Image,
        extents: &mut HashMap<(u32, Ty), DataId>,
    ) -> bool {
        let (Ty::Item(owner, _), Val::Struct(_, fields)) = (ty, value) else {
            return false;
        };
        if !self.ck.db.is_std(*owner) {
            return false;
        }
        if let Some(inner) = self.wrapped(ty) {
            self.write_val(constant, &fields[0], &inner, offset, image, extents);
            return true;
        }
        let path = self.ck.db.canonical(*owner);
        match path.as_str() {
            "core::SliceCursor" | "core::CharCursor" => {
                self.write_val(constant, &fields[0], ty, offset, image, extents);
            }
            "text::Fixed" | "core::ArrayCursor" => {
                self.write_counted(constant, &fields[1], &fields[0], ty, offset, image, extents);
            }
            "mem::Bounded" => {
                let count = Val::Int(fields[0].fields().len() as i128);
                self.write_counted(constant, &count, &fields[0], ty, offset, image, extents);
            }
            "mem::BoundedCursor" => {
                let layout = self.layout(ty);
                let Shape::Record(parts) = &layout.shape else {
                    panic!("a bounded cursor laid out as no record");
                };
                let parts = parts.clone();
                let at = offset + parts[0].offset;
                self.write_val(constant, &fields[1], &parts[0].ty, at, image, extents);
                let count = Val::Int(fields[0].fields().len() as i128);
                let at = offset + parts[1].offset;
                self.write_counted(
                    constant,
                    &count,
                    &fields[0],
                    &parts[1].ty,
                    at,
                    image,
                    extents,
                );
            }
            _ => return false,
        }
        true
    }

    /// Writes a value laid out as a record of a count and an array: `count`, then `array`.
    #[allow(clippy::too_many_arguments)]
    fn write_counted(
        &mut self,
        constant: &Rc<ConstValue>,
        count: &Val,
        array: &Val,
        ty: &Ty,
        offset: u64,
        image: &mut Image,
        extents: &mut HashMap<(u32, Ty), DataId>,
    ) {
        let layout = self.layout(ty);
        let Shape::Record(parts) = &layout.shape else {
            panic!("a counted array laid out as no record");
        };
        let parts = parts.clone();
        self.write_val(
            constant,
            count,
            &parts[0].ty,
            offset + parts[0].offset,
            image,
            extents,
        );
        self.write_val(
            constant,
            array,
            &parts[1].ty,
            offset + parts[1].offset,
            image,
            extents,
        );
    }

    /// The offset, within a value of a type laid out as `write_val` lays it out, of the part a
    /// path of field, payload and element indexes reaches.
    fn part_offset(&mut self, ty: &Ty, value: &Val, path: &[u32]) -> u64 {
        let Some((&index, rest)) = path.split_first() else {
            return 0;
        };
        let (offset, part_ty) = self.part_at(ty, value, index);
        offset + self.part_offset(&part_ty, &value.fields()[index as usize], rest)
    }

    /// The offset and type of the part at an index of a value of a type.
    fn part_at(&mut self, ty: &Ty, value: &Val, index: u32) -> (u64, Ty) {
        if let Some(inner) = self.wrapped(ty) {
            return (0, inner);
        }
        let layout = self.layout(ty);
        let counted = match ty {
            Ty::Item(owner, _) if self.ck.db.is_std(*owner) => matches!(
                self.ck.db.canonical(*owner).as_str(),
                "text::Fixed" | "core::ArrayCursor" | "mem::Bounded"
            ),
            _ => false,
        };
        let field =
            |fields: &[super::layout::Field], at: usize| (fields[at].offset, fields[at].ty.clone());
        match (&layout.shape, value) {
            (Shape::Record(parts), _) if counted => {
                assert_eq!(index, 0, "a part of a counted array other than its array");
                field(parts, 1)
            }
            (Shape::Array { element, .. }, _) => {
                let element = element.clone();
                (u64::from(index) * self.layout(&element).size, element)
            }
            (Shape::Record(fields) | Shape::Bytes { fields, .. }, Val::Struct(..)) => {
                field(fields, index as usize)
            }
            (Shape::Enum(shape), Val::Variant(_, variant, _)) => {
                field(&shape.variants[*variant as usize].fields, index as usize)
            }
            (shape, value) => panic!("a part {index} of {value:?} laid out as {shape:?}"),
        }
    }

    /// The type a `core::Secret` or `core::Untrusted` type wraps; none for another type.
    fn wrapped(&self, ty: &Ty) -> Option<Ty> {
        match self.ck.is_std(ty, "core::Secret") || self.ck.is_std(ty, "core::Untrusted") {
            true => ty.type_arg(0).cloned(),
            false => None,
        }
    }

    /// The element type of a view type: a slice's element, or `u8` for a text.
    fn view_element(&self, ty: &Ty) -> Ty {
        if self.ck.is_std(ty, "core::Str") || self.ck.is_std(ty, "core::CharCursor") {
            return Ty::Scalar(Scalar::U8);
        }
        ty.type_arg(0).cloned().expect("a view's element type")
    }

    /// A data object holding an extent of a const value: an array of elements of a type.
    fn extent_data(&mut self, constant: &Rc<ConstValue>, extent: u32, element: &Ty) -> DataId {
        let elements = constant.data[extent as usize].fields().to_vec();
        let element_layout = self.layout(element);
        let mut image = Image {
            bytes: vec![0; (element_layout.size * elements.len() as u64).max(1) as usize],
            functions: Vec::new(),
            data: Vec::new(),
        };
        let mut extents = HashMap::new();
        for (index, value) in elements.iter().enumerate() {
            let at = index as u64 * element_layout.size;
            self.write_val(constant, value, element, at, &mut image, &mut extents);
        }
        self.define_data("extent", image, element_layout.align)
    }

    /// The bits of a scalar const value.
    fn scalar_bits(&mut self, ty: &Ty, value: &Val) -> u128 {
        match value {
            Val::Int(value) => *value as u128,
            Val::Bool(value) => u128::from(*value),
            Val::Char(c) => u128::from(u32::from(*c)),
            Val::F32(value) => u128::from(value.to_bits()),
            Val::F64(value) => u128::from(value.to_bits()),
            Val::Ptr(pointer) => u128::from(pointer.address),
            Val::Struct(item, fields) => match self.wrapped(ty) {
                Some(inner) => self.scalar_bits(&inner, &fields[0]),
                None => self.layout_bits(*item, fields),
            },
            Val::Variant(item, index, _) => {
                let name = match &self.ck.sig(*item).kind {
                    SigKind::Layout { tags, .. } => tags[*index as usize].clone(),
                    SigKind::Enum { variants } => variants[*index as usize].name.clone(),
                    _ => panic!("a variant of no enum"),
                };
                u128::from(self.tag_value(ty, &name))
            }
            Val::Unit => 0,
            other => panic!("the bits of {other:?}"),
        }
    }

    /// The bits of an integer layout value from its fields.
    fn layout_bits(&mut self, item: ItemId, fields: &[Val]) -> u128 {
        let ty = Ty::item(item, Vec::new());
        let SigKind::Layout {
            fields: declared, ..
        } = &self.ck.sig(item).kind
        else {
            panic!("bits of a non-layout struct");
        };
        let declared = declared.clone();
        let mut bits = 0u128;
        for (field, value) in declared.iter().zip(fields) {
            let (low, mask, field_ty) = self.bit_field(&ty, &field.name);
            let value = self.scalar_bits(&field_ty, value);
            bits |= (value & u128::from(mask)) << low;
        }
        bits
    }

    /// The data object holding the value of a const item or contribution of a type.
    pub fn const_data(&mut self, item: ItemId, ty: &Ty) -> DataId {
        let key = (item, ty.clone());
        if let Some(id) = self.data.consts.get(&key) {
            return *id;
        }
        let value = self
            .ck
            .const_value(item)
            .unwrap_or_else(|| panic!("the value of {}", self.ck.db.canonical(item)));
        let id = self.value_data(&value, ty);
        self.data.consts.insert(key, id);
        id
    }

    /// The `sys::load::Table` value of a loaded registry: the address of its table record.
    fn table_handle(&mut self, registry: ItemId) -> DataId {
        if let Some(id) = self.data.handles.get(&registry) {
            return *id;
        }
        let record = self.loaded_record(registry);
        let id = self.relocated_data("handle", vec![0; 8], &[(0, 0)], record);
        self.data.handles.insert(registry, id);
        id
    }

    /// The table of a registry: its admitted contributions in key order, as a slice record,
    /// which for a loaded registry is its first version, read by no one and made by the build.
    pub(super) fn table(&mut self, registry: ItemId) -> DataId {
        if let Some(id) = self.data.tables.get(&registry) {
            return *id;
        }
        let SigKind::Registry { entry } = &self.ck.sig(registry).kind else {
            panic!("a registry's entry type");
        };
        let entry = entry.clone();
        let entries = self.table_entries(registry);
        let layout = self.layout(&entry);
        let mut image = Image {
            bytes: vec![0; (layout.size * entries.len() as u64).max(1) as usize],
            functions: Vec::new(),
            data: Vec::new(),
        };
        for (index, (_, value)) in entries.iter().enumerate() {
            let mut extents = HashMap::new();
            let at = index as u64 * layout.size;
            self.write_val(value, &value.value, &entry, at, &mut image, &mut extents);
        }
        let array = self.define_data("table", image, layout.align);
        let loaded = matches!(&self.ck.db.ast(registry).kind, ItemKind::Registry(declared) if declared.loaded);
        let mut record = vec![0; if loaded { 32 } else { 16 }];
        record[8..16].copy_from_slice(&(entries.len() as u64).to_le_bytes());
        let id = self.define_image(
            "registry",
            Image {
                bytes: record,
                functions: Vec::new(),
                data: vec![(0, array, 0)],
            },
            8,
            loaded,
        );
        self.data.tables.insert(registry, id);
        id
    }

    /// A registry's admitted contributions with their values in table order: by canonical path, each
    /// inserted before the first entry whose key is greater.
    pub(super) fn table_entries(&mut self, registry: ItemId) -> Vec<(ItemId, Rc<ConstValue>)> {
        let ItemKind::Registry(declared) = &self.ck.db.ast(registry).kind else {
            panic!("a registry item");
        };
        let key_name = declared.key.text.clone();
        let SigKind::Registry {
            entry: Ty::Item(entry, _),
        } = &self.ck.sig(registry).kind
        else {
            panic!("a registry of a struct");
        };
        let SigKind::Struct { fields } = &self.ck.sig(*entry).kind else {
            panic!("a registry of a struct");
        };
        let key = fields
            .iter()
            .position(|field| field.name == key_name)
            .expect("the key field");
        let mut contributions: Vec<(String, ItemId)> = self
            .roots
            .iter()
            .flat_map(|root| self.ck.contributions(*root))
            .filter(|contribution| contribution.admitted && contribution.registry == registry)
            .map(|contribution| (self.ck.db.canonical(contribution.item), contribution.item))
            .collect();
        contributions.sort();
        contributions.dedup();
        let mut interpreter = Interpreter::new(self.ck);
        let mut table: Vec<(ItemId, Rc<ConstValue>)> = Vec::new();
        for (_, item) in contributions {
            let Some(value) = self.ck.const_value(item) else {
                continue;
            };
            let at = table
                .iter()
                .position(|(_, known)| interpreter.field_order(known, &value, key).is_gt())
                .unwrap_or(table.len());
            table.insert(at, (item, value));
        }
        table
    }
}

/// The argument of a const generic parameter.
pub fn const_arg(arg: &Arg) -> i128 {
    match arg {
        Arg::Const(Const::Int(value)) => *value,
        Arg::Const(Const::Bool(value)) => i128::from(*value),
        other => panic!("a const argument, found {other:?}"),
    }
}
