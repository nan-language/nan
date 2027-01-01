//! Bundle builds: the entries a package adds to the loaded registries of a kernel, lowered against
//! the kernel's interface file, and that file, which a kernel's final build writes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::rc::Rc;

use super::{
    Build, closure_files, collisions, errors, final_closure, items, package_id, prefixes, roots,
    section, write_file,
};
use crate::artefact::{read_bytes, read_uvar};
use crate::check::db::{ItemId, PackageId};
use crate::check::{self, Checker};
use crate::diagnostic::{Code, Diagnostic, Reason};
use crate::encoding::{Record, bytes, list, uvar};
use crate::hash::Hash;
use crate::lower;
use crate::lower::load::Interface;
use crate::workspace::{Kind, Level, Package, Target, Workspace};

/// The magic and format version of an interface file.
const MAGIC: &[u8; 4] = b"NLIF";
const VERSION: u128 = 1;

/// A kernel's interface file: its toolchain hash, its target, the code root hash of each package
/// of its final closure by name, the names of its exports in order, the stack its interrupt
/// functions may use, and its codegen level's name, empty for the base set.
pub fn interface_file(
    target: Target,
    roots: &BTreeMap<String, Hash>,
    exports: &[String],
    interrupt_stack: u64,
    level: Option<Level>,
) -> Vec<u8> {
    let field = |write: &dyn Fn(&mut Vec<u8>)| {
        let mut out = Vec::new();
        write(&mut out);
        out
    };
    let mut record = Record::default();
    record.field(1, crate::toolchain::hash(1).0.to_vec());
    record.field(2, target.name().as_bytes().to_vec());
    record.field(
        3,
        field(&|out| {
            list(out, roots.iter(), |out, (name, root)| {
                bytes(out, name.as_bytes());
                bytes(out, &root.0);
            })
        }),
    );
    record.field(
        4,
        field(&|out| list(out, exports.iter(), |out, name| bytes(out, name.as_bytes()))),
    );
    record.field(5, field(&|out| uvar(out, u128::from(interrupt_stack))));
    record.field(6, level.map_or("", Level::name).as_bytes().to_vec());
    let mut out = MAGIC.to_vec();
    uvar(&mut out, VERSION);
    out.extend(record.finish());
    out
}

/// What an interface file records.
struct Read {
    toolchain: Hash,
    target: Target,
    roots: BTreeMap<String, Hash>,
    exports: Vec<String>,
    interrupt_stack: u64,
    level: Option<Level>,
}

/// The interface file a toolchain wrote, none for any other bytes.
fn read_interface(file: &[u8]) -> Option<Read> {
    let rest = file.strip_prefix(&MAGIC[..])?;
    let (version, rest) = read_uvar(rest)?;
    let (count, mut rest) = read_uvar(rest)?;
    if version != VERSION || count != 6 {
        return None;
    }
    let mut fields = Vec::new();
    for key in 1..=6 {
        let (held, after) = read_uvar(rest)?;
        let (content, after) = read_bytes(after)?;
        if held != key {
            return None;
        }
        fields.push(content);
        rest = after;
    }
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).ok();
    let mut roots = BTreeMap::new();
    let (count, mut list) = read_uvar(fields[2])?;
    for _ in 0..count {
        let (name, after) = read_bytes(list)?;
        let (root, after) = read_bytes(after)?;
        roots.insert(text(name)?, Hash(root.try_into().ok()?));
        list = after;
    }
    let mut exports = Vec::new();
    let (count, mut names) = read_uvar(fields[3])?;
    for _ in 0..count {
        let (name, after) = read_bytes(names)?;
        exports.push(text(name)?);
        names = after;
    }
    let (interrupt_stack, after) = read_uvar(fields[4])?;
    let level = match text(fields[5])?.as_str() {
        "" => None,
        name => Some(Level::from_name(name)?),
    };
    let read = Read {
        toolchain: Hash(fields[0].try_into().ok()?),
        target: Target::from_name(&text(fields[1])?)?,
        roots,
        exports,
        interrupt_stack: u64::try_from(interrupt_stack).ok()?,
        level,
    };
    (rest.is_empty() && list.is_empty() && names.is_empty() && after.is_empty()).then_some(read)
}

/// The largest `limits stack N` among the interrupt fns of packages.
pub fn interrupt_stack(checker: &Checker, packages: &[PackageId]) -> u64 {
    items(checker, packages)
        .filter_map(|item| checker.fn_sig(item))
        .filter(|sig| sig.modifier == Some(crate::syntax::ast::FnModifier::Interrupt))
        .filter_map(|sig| sig.limits.stack)
        .max()
        .unwrap_or(0)
}

/// A kernel's interface file as a bundle build of a package reads it: its bytes, what it records
/// and the target the bundle is built for.
pub struct Against {
    file: Vec<u8>,
    read: Read,
    target: Target,
}

impl Against {
    /// The interface file at `against` that a bundle of the package `source` is built against, or
    /// the `target.bundle-interface` error refusing it.
    pub fn read(source: &Package, against: &Path) -> Result<Against, Box<Diagnostic>> {
        let unusable = |reason: &str| Err(Box::new(interface_error(source, reason)));
        let Ok(file) = fs::read(against) else {
            return unusable("the interface file cannot be read");
        };
        let Some(read) = read_interface(&file) else {
            return unusable("the interface file does not decode");
        };
        if read.toolchain != crate::toolchain::hash(1) {
            return unusable("another toolchain built the kernel");
        }
        let manifest = source.manifest.as_ref().expect("a bundle's manifest");
        let target = match (manifest.entry.is_some(), read.target.arch()) {
            (true, Some(arch)) => Target::of(arch, Kind::Nanos),
            _ => read.target,
        };
        if !manifest.targets.contains(&target) {
            return unusable(&format!("the package does not declare {}", target.name()));
        }
        Ok(Against { file, read, target })
    }

    /// Whether the current state of the workspace package at `index` is the kernel's: the
    /// interface file records its code root under its name.
    pub fn holds(&self, workspace: &Workspace, index: usize) -> bool {
        let recorded = workspace.packages[index]
            .name()
            .and_then(|name| self.read.roots.get(name));
        recorded.is_some_and(|root| check::root::code_root(workspace, index) == Some(*root))
    }
}

/// Builds the bundle of the package at index `package` of the workspace against the interface
/// file at `against`, signed with the secret key of `seed` when given, writing it into
/// `.nan/images/<target>/`: a library's for the interface's target, a nanos program's for the
/// nanos target of its architecture.
pub fn bundle(
    workspace: &Workspace,
    package: usize,
    against: &Path,
    seed: Option<[u8; 32]>,
) -> io::Result<Build> {
    let source = &workspace.packages[package];
    let Against { file, read, target } = match Against::read(source, against) {
        Ok(read) => read,
        Err(refused) => return Ok(Build::failed(vec![*refused])),
    };
    let manifest = source.manifest.as_ref().expect("a bundle's manifest");
    let names = manifest.entry.as_ref().map(|(names, _)| names);
    let program = names.is_some();
    let mut diagnostics = check::reported(workspace, &crate::scope::Scope::Workspace);
    let Some(checked) = workspace.closure_of(source) else {
        return Ok(Build::failed(diagnostics));
    };
    let checker = check::checked(workspace, checked, crate::stdlib::packages(), target);
    let root = package_id(&checker, source);
    let closure = checker.reached(root);
    diagnostics.retain(|diagnostic| {
        diagnostic.path.as_deref().is_none_or(|path| {
            workspace.file(path).is_some_and(|(package, _)| {
                closure
                    .iter()
                    .any(|id| std::ptr::eq(checker.db.package(*id).source, package))
            })
        })
    });
    diagnostics.extend(check::release_errors(&checker, root));
    if errors(&diagnostics) {
        return Ok(Build::failed(diagnostics));
    }
    let packed = closure_files(workspace, &checker, root);
    let artefacts = &packed.artefacts;
    for (name, root) in roots(artefacts) {
        if read.roots.get(&name).is_some_and(|kernel| *kernel != root) {
            let reason = format!("{name} differs from the kernel's release of it");
            diagnostics.push(interface_error(source, &reason));
        }
    }
    let own: Vec<PackageId> = final_closure(&checker, root)
        .into_iter()
        .filter(|id| !read.roots.contains_key(&checker.db.package(*id).name))
        .collect();
    if interrupt_stack(&checker, &own) > read.interrupt_stack {
        let reason = "an interrupt fn demands more stack than the kernel's interrupt stacks hold";
        diagnostics.push(interface_error(source, reason));
    }
    let contributions = contributions(&checker, root, &read.roots);
    if program {
        let registries: BTreeSet<ItemId> = contributions
            .iter()
            .map(|(_, registry)| *registry)
            .collect();
        for registry in registries {
            for field in checker.float_fields(registry) {
                let registry = checker.db.canonical(registry);
                let reason =
                    format!("the entries it adds to {registry} pass a float through {field}");
                diagnostics.push(interface_error(source, &reason));
            }
        }
    }
    if errors(&diagnostics) {
        return Ok(Build::failed(diagnostics));
    }
    let interface = Rc::new(Interface {
        hash: Hash::of(&file).0.to_vec(),
        exports: read.exports,
        interrupt_stack: read.interrupt_stack,
    });
    let module = checker.db.package(root).root;
    let mut entries: Vec<(String, ItemId)> = names
        .into_iter()
        .flatten()
        .map(|name| {
            let item = module.and_then(|module| checker.db.lookup(module, name));
            (name.clone(), item.expect("a checked program's entry"))
        })
        .collect();
    entries.sort();
    let (entry, components) = match &entries[..] {
        [(name, main)] if name == "main" => (Some(*main), Vec::new()),
        _ => (None, entries),
    };
    let bundle = lower::Bundle {
        contributions,
        entry,
        components,
        roots: vec![root],
        prefixes: prefixes(artefacts),
        level: read.level,
    };
    let lowered = lower::lower_bundle(&checker, &bundle);
    diagnostics.extend(collisions(source, &lowered.collisions));
    diagnostics.extend(lower::stack::judge(
        &checker,
        &lowered.frames,
        &lowered.demands,
    ));
    for (contribution, field) in &lowered.extended {
        let contribution = checker.db.canonical(*contribution);
        let reason = format!("{contribution} uses floats or lanes through {field}");
        diagnostics.push(interface_error(source, &reason));
    }
    if errors(&diagnostics) {
        return Ok(Build::failed(diagnostics));
    }
    let contributed = &lowered.contributed;
    let written = match crate::image::bundle::write(
        &lowered.object,
        contributed,
        lowered.job,
        &lowered.components,
        &interface,
        seed.as_ref(),
    ) {
        Ok(written) => written,
        Err(missing) => {
            let reason = format!("the kernel exports no {}", missing.join(", "));
            diagnostics.push(interface_error(source, &reason));
            return Ok(Build::failed(diagnostics));
        }
    };
    let name = &checker.db.package(root).name;
    let path = format!(".nan/images/{}/{name}.nbun", target.name());
    write_file(&workspace.root.join(&path), &written)?;
    let images = format!(".nan/images/{}/{name}", target.name());
    let artefacts_path = format!("{images}.narts");
    write_file(&workspace.root.join(&artefacts_path), &section(artefacts))?;
    let tree_path = format!("{images}.ntree");
    write_file(&workspace.root.join(&tree_path), &packed.tree.0)?;
    Ok(Build {
        diagnostics,
        image: Some(path),
        companions: vec![artefacts_path, tree_path],
    })
}

/// The bundle build of the nanos program at index `program` of the workspace against the one
/// interface file among `companions` of a kernel of its architecture.
pub fn kernel_bundle(
    workspace: &Workspace,
    program: usize,
    companions: &[String],
) -> io::Result<Build> {
    let source = &workspace.packages[program];
    let arch = source
        .program_target()
        .arch()
        .expect("a nanos target's architecture");
    let directory = format!(".nan/images/{}/", Target::of(arch, Kind::Bare).name());
    let interfaces: Vec<&String> = companions
        .iter()
        .filter(|path| path.starts_with(&directory) && path.ends_with(".nlif"))
        .collect();
    let reason = match interfaces[..] {
        [interface] => return bundle(workspace, program, &workspace.root.join(interface), None),
        [] => "a nanos program builds only against a kernel's interface file",
        _ => "several kernels of its architecture export their load ABI",
    };
    Ok(Build::failed(vec![interface_error(source, reason)]))
}

/// The admitted contributions of a bundle's closure to loaded registries by packages outside the
/// kernel's final closure, whose packages `kernel` names, with their registries, in byte order of
/// canonical path.
fn contributions(
    checker: &Checker,
    root: PackageId,
    kernel: &BTreeMap<String, Hash>,
) -> Vec<(ItemId, ItemId)> {
    let mut found: Vec<(String, ItemId, ItemId)> = checker
        .contributions(root)
        .into_iter()
        .filter(|contribution| {
            contribution.admitted
                && super::is_loaded(checker, contribution.registry)
                && !kernel.contains_key(&checker.db.package(contribution.contributor).name)
        })
        .map(|contribution| {
            let path = checker.db.canonical(contribution.item);
            (path, contribution.item, contribution.registry)
        })
        .collect();
    found.sort();
    found.dedup();
    found
        .into_iter()
        .map(|(_, item, registry)| (item, registry))
        .collect()
}

/// A `target.bundle-interface` error on a package's `package` line, with its reason.
pub fn interface_error(package: &Package, reason: &str) -> Diagnostic {
    let mut diagnostic = at_manifest(package, Diagnostic::new(Code::TargetBundleInterface));
    diagnostic.because.push(Reason::note(reason));
    diagnostic
}

/// A diagnostic located on a package's `package` line.
pub fn at_manifest(package: &Package, diagnostic: Diagnostic) -> Diagnostic {
    let line = package
        .manifest
        .as_ref()
        .map_or(1, |manifest| manifest.line);
    Diagnostic {
        because: diagnostic.because,
        ..Diagnostic::at(diagnostic.code, &package.files[0].path, line)
    }
}
