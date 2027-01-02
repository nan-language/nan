use crate::check::db::ItemId;
use crate::check::reversibility::Class;
use crate::check::{Checker, unchecked};
use crate::workspace::tests::Scratch;
use crate::workspace::{Target, Workspace};

const MANIFEST: &str =
    "//! Specification example.\n\npackage example {\n    language 1\n    targets any\n} example\n";

/// `grow` allocates and calls `relay`, which only calls `grow` back: one cycle.
const CYCLE: &str = "//! Specification example.\n\npub fn grow(mut log: mem::List[u32], count: u32) {\n    mut log.push(count)\n    if count > 0 {\n        relay(mut log, count: count - 1)\n    }\n} grow\n\npub fn relay(mut log: mem::List[u32], count: u32) {\n    if count > 0 {\n        grow(mut log, count: count - 1)\n    }\n} relay\n";

/// What `read` gives of each function of the module of text `source` that `paths` names, in order.
fn read<T>(source: &str, paths: &[&str], read: impl Fn(&Checker, ItemId) -> T) -> Vec<T> {
    let scratch = Scratch::new(&[
        ("example/package.nan", MANIFEST),
        ("example/example.nan", source),
    ]);
    let workspace = Workspace::load(scratch.0.clone(), &mut Vec::new()).expect("a workspace");
    let checker = unchecked(
        &workspace,
        &workspace.closures[0],
        crate::stdlib::packages(),
        Target::Any,
    );
    let item = |path: &str| {
        (0..checker.db.items.len())
            .map(|index| ItemId(index as u32))
            .find(|id| !checker.db.is_std(*id) && checker.db.canonical(*id) == path)
            .expect("the function")
    };
    paths
        .iter()
        .map(|path| read(&checker, item(path)))
        .collect()
}

/// Whether each function of the cycle allocates, their digests computed in `order`.
fn allocating(order: [&str; 2]) -> Vec<bool> {
    read(CYCLE, &order, |checker, item| checker.digest(item).alloc)
}

#[test]
fn every_member_of_a_cycle_has_its_facts_whichever_is_computed_first() {
    assert_eq!(
        allocating(["example::grow", "example::relay"]),
        [true, true]
    );
    assert_eq!(
        allocating(["example::relay", "example::grow"]),
        [true, true]
    );
}

/// Functions encoding a call that wipes a disk, one without limits and the others stating a class.
const ENCODINGS: &str = "//! Specification example.\n\npub protocol Disk {\n    pub fn wipe() limits irreversible(erase)\n} Disk\n\npub fn plain(mut out: sys::Encoded) {\n    sys::Wire[Disk].wipe(mut out)\n} plain\n\npub fn less(mut out: sys::Encoded) limits recorded {\n    sys::Wire[Disk].wipe(mut out)\n} less\n\npub fn more(mut out: sys::Encoded) limits irreversible(emit, erase) {\n    sys::Wire[Disk].wipe(mut out)\n} more\n";

#[test]
fn encoding_a_call_has_its_class_or_a_lesser_one_under_a_premise() {
    let paths = ["example::plain", "example::less", "example::more"];
    let found = read(ENCODINGS, &paths, |checker, item| {
        let premises = checker.class_premises(item).into_iter();
        (
            checker.digest(item).class,
            premises.map(|(_, class)| class).collect(),
        )
    });
    let erase = Class::Irreversible(4);
    assert_eq!(
        found,
        [
            (erase, vec![]),
            (Class::Recorded, vec![Class::Recorded]),
            (erase, vec![]),
        ]
    );
}
