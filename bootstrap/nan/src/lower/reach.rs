//! What the code of a nanos bundle reaches, and which of it uses extended state: a function that a
//! gate enters without extended state may reach none that computes in floats or lanes.

use std::collections::{HashMap, HashSet};

use cranelift_codegen::ir::{self, ExternalName};
use cranelift_module::{DataId, FuncId};

/// The functions and data that code or a data object names.
#[derive(Default)]
pub struct Refs {
    pub functions: Vec<FuncId>,
    pub data: Vec<DataId>,
}

/// What each function and data object names, and the functions holding a float or lanes.
#[derive(Default)]
pub struct Reach {
    functions: HashMap<FuncId, Refs>,
    data: HashMap<DataId, Refs>,
    extended: HashSet<FuncId>,
}

impl Reach {
    /// Records a function built.
    pub fn function(&mut self, id: FuncId, func: &ir::Function) {
        let mut refs = Refs::default();
        let named = func.params.user_named_funcs();
        for callee in func.dfg.ext_funcs.values() {
            if let ExternalName::User(name) = callee.name {
                refs.functions.push(FuncId::from_u32(named[name].index));
            }
        }
        for global in func.global_values.values() {
            if let ir::GlobalValueData::Symbol {
                name: ExternalName::User(name),
                ..
            } = global
            {
                refs.data.push(DataId::from_u32(named[*name].index));
            }
        }
        self.functions.insert(id, refs);
        let holds = |value| {
            let ty = func.dfg.value_type(value);
            ty.is_float() || ty.is_vector()
        };
        if func.dfg.values().any(holds) {
            self.extended.insert(id);
        }
    }

    /// Records a data object defined.
    pub fn data(&mut self, id: DataId, refs: Refs) {
        self.data.insert(id, refs);
    }

    /// Whether a function, or one it reaches, holds a float or lanes.
    pub fn extended(&self, function: FuncId) -> bool {
        let mut functions = vec![function];
        let mut data = Vec::new();
        let mut seen: HashSet<FuncId> = HashSet::from([function]);
        let mut read: HashSet<DataId> = HashSet::new();
        loop {
            let refs = match (functions.pop(), data.pop()) {
                (Some(function), object) => {
                    data.extend(object);
                    if self.extended.contains(&function) {
                        return true;
                    }
                    self.functions.get(&function)
                }
                (None, Some(object)) => self.data.get(&object),
                (None, None) => return false,
            };
            let Some(refs) = refs else {
                continue;
            };
            functions.extend(refs.functions.iter().filter(|id| seen.insert(**id)));
            data.extend(refs.data.iter().filter(|id| read.insert(**id)));
        }
    }
}
