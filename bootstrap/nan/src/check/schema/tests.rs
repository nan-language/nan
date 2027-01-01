use crate::check::schema::Node;
use crate::check::ty::{Arg, Scalar, Ty};
use crate::check::{checked, unchecked};
use crate::workspace::tests::Scratch;
use crate::workspace::{Target, Workspace};

const MANIFEST: &str =
    "//! Specification example.\n\npackage example {\n    language 1\n    targets any\n} example\n";

/// An exported record holding an option of a private record, a private record and a generic one.
const TYPES: &str = "//! Specification example.\n\npub closed struct Outer derives Encode {\n    pub inner: Option[Inner]\n    pub level: u8\n} Outer\n\nclosed struct Inner derives Encode {\n    pub count: Option[u16]\n} Inner\n\npub closed struct Pair[T] derives Encode {\n    pub left: T\n} Pair\n";

#[test]
fn code_roots_record_exported_trees_and_the_foreign_instantiations_outside_others() {
    let scratch = Scratch::new(&[
        ("example/package.nan", MANIFEST),
        ("example/example.nan", TYPES),
    ]);
    let workspace = Workspace::load(scratch.0.clone(), &mut Vec::new()).expect("a workspace");
    let checker = unchecked(
        &workspace,
        &workspace.closures[0],
        crate::stdlib::packages(),
        Target::Any,
    );
    let package = checker.package_named("example").expect("the package");
    let recorded = checker.recorded_schemas(package);
    assert_eq!(recorded.keys().collect::<Vec<_>>(), ["example::Outer"]);
    let foreign = checker.foreign_schemas(&recorded["example::Outer"], package);
    let [Ty::Item(option, args)] = &foreign[..] else {
        panic!("one foreign instantiation, not {foreign:?}");
    };
    assert_eq!(checker.db.canonical(*option), "core::Option");
    let entry = checker
        .requires_set(package, &|_| 0)
        .into_iter()
        .find(|entry| entry.path == "core::Option")
        .expect("an entry for Option");
    let hash = checker.schema(&Ty::Item(*option, args.clone())).hash();
    assert_eq!(entry.schemas.into_iter().collect::<Vec<_>>(), [hash]);
}

/// A protocol with a summary, whose `pub` operations exchange encoded values, a handle and a
/// handle record.
const LINES: &str = "//! Specification example.\n\npub closed struct Found derives Encode {\n    pub at: Option[u32]\n} Found\n\npub closed struct Opened {\n    pub log: sys::Log\n    pub level: Option[u8]\n} Opened\n\npub protocol Lines summary Option[u64] {\n    pub fn find(text: Option[u16]) -> Found limits traceless\n    pub fn open(log: sys::Log) -> Opened limits traceless\n    fn close(code: Option[i64]) limits traceless\n} Lines\n";

#[test]
fn code_roots_record_protocol_schemas_and_the_foreign_instantiations_they_hold() {
    let scratch = Scratch::new(&[
        ("example/package.nan", MANIFEST),
        ("example/example.nan", LINES),
    ]);
    let workspace = Workspace::load(scratch.0.clone(), &mut Vec::new()).expect("a workspace");
    let checker = checked(
        &workspace,
        &workspace.closures[0],
        crate::stdlib::packages(),
        Target::Any,
    );
    assert_eq!(checker.found.borrow().len(), 0);
    let package = checker.package_named("example").expect("the package");
    let [protocol] = checker.pub_protocols(package)[..] else {
        panic!("one protocol");
    };
    let roots = checker.protocol_roots(package);
    assert_eq!(roots[0].path, "example::Lines");
    assert_eq!(roots[0].schema, checker.protocol_schema(protocol));
    let option = checker.db.core_item("Option").expect("Option");
    let held = [Scalar::U8, Scalar::U16, Scalar::U32, Scalar::U64]
        .map(|scalar| Ty::item(option, vec![Arg::Ty(Ty::Scalar(scalar))]))
        .map(|ty| checker.schema(&ty).hash());
    let entry = checker
        .requires_set(package, &|_| 0)
        .into_iter()
        .find(|entry| entry.path == "core::Option")
        .expect("an entry for Option");
    assert_eq!(entry.schemas, held.into_iter().collect());
}

#[test]
fn a_tree_reads_back_from_its_encoding_without_its_names() {
    let scratch = Scratch::new(&[
        ("example/package.nan", MANIFEST),
        ("example/example.nan", TYPES),
    ]);
    let workspace = Workspace::load(scratch.0.clone(), &mut Vec::new()).expect("a workspace");
    let checker = unchecked(
        &workspace,
        &workspace.closures[0],
        crate::stdlib::packages(),
        Target::Any,
    );
    let package = checker.package_named("example").expect("the package");
    let tree = checker.schema(&checker.recorded_schemas(package)["example::Outer"]);
    let read = Node::read(&tree.wire()).expect("a tree");
    assert_eq!(read.wire(), tree.wire());
    assert!(read.accepts(&tree) && tree.accepts(&read));
    let mut wire = tree.wire();
    wire.push(0);
    assert_eq!(Node::read(&wire), None);
}
