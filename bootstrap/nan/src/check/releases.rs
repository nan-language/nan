//! Release checks: each locked release a workspace package reaches, checked whole from its source
//! tree with the schema trees its artefact records, its errors reported on the directive through
//! which the package reaches it.

use std::collections::{BTreeMap, BTreeSet};

use super::Checker;
use super::db::PackageId;
use crate::artefact;
use crate::diagnostic::{Class, Code, Diagnostic, Reason, Role};
use crate::workspace::{Member, Package, Target, Workspace, reaching_directive};

impl Checker<'_> {
    /// The packages a package of the checker's closure reaches through its `dep` aliases, itself
    /// first.
    pub fn reached(&self, root: PackageId) -> Vec<PackageId> {
        let mut found = vec![root];
        let mut index = 0;
        while index < found.len() {
            for dependency in self.db.package(found[index]).deps.values().flatten() {
                if !found.contains(dependency) {
                    found.push(*dependency);
                }
            }
            index += 1;
        }
        found
    }

    /// A `note` reason naming each type whose schema tree, and each protocol whose protocol
    /// schema, the code root of a release's artefact records differs from the one it has in the
    /// checker's closure.
    pub fn stale_schemas(&self, release: PackageId) -> Vec<Reason> {
        let Some(Member::Release(index)) = self.db.package(release).member else {
            return Vec::new();
        };
        let artefact = &self.db.workspace.releases[index].entry.artefact;
        let (trees, protocols) = artefact::decode(artefact)
            .map(|decoded| (decoded.schema_trees(), decoded.protocol_schemas()))
            .unwrap_or_default();
        let recorded: BTreeMap<String, Vec<u8>> =
            trees.into_iter().chain(protocols).flatten().collect();
        let mut derived: BTreeMap<String, Vec<u8>> =
            self.schema_trees(release).into_iter().collect();
        for protocol in self.pub_protocols(release) {
            let path = self.db.canonical(protocol);
            if recorded.contains_key(&path) {
                derived.insert(path, self.protocol_schema(protocol));
            }
        }
        let paths: BTreeSet<&String> = recorded.keys().chain(derived.keys()).collect();
        paths
            .into_iter()
            .filter(|path| recorded.get(*path) != derived.get(*path))
            .map(|path| Reason::note(path))
            .collect()
    }
}

/// The release checks of the releases a workspace package of a checker's closure reaches: one
/// `artefact.recheck-failed` per release whose check finds errors, each error a `diagnostic`
/// reason of its because-chain, followed by a `note` reason per stale schema tree.
pub fn release_errors(checker: &Checker, root: PackageId) -> Vec<Diagnostic> {
    let source = checker.db.package(root).source;
    let (Some(manifest), Some(lock)) = (&source.manifest, source.machine.lock()) else {
        return Vec::new();
    };
    let releases: Vec<PackageId> = checker
        .reached(root)
        .into_iter()
        .filter(|id| matches!(checker.db.package(*id).member, Some(Member::Release(_))))
        .collect();
    for id in &releases {
        checker.check_whole(*id);
    }
    let quiet = checker.quiet.borrow();
    releases
        .iter()
        .filter_map(|id| {
            let release = checker.db.package(*id);
            let mut because = errors(release.source, &quiet);
            if because.is_empty() {
                return None;
            }
            because.sort_by_key(|reason| {
                (
                    reason.at.is_none(),
                    reason.at.clone(),
                    reason.subject.clone(),
                )
            });
            because.dedup();
            because.extend(checker.stale_schemas(*id));
            let line = lock
                .deps
                .iter()
                .find(|line| line.package == release.name)
                .map_or(manifest.line, |line| reaching_directive(manifest, line));
            let path = format!("{}/package.nan", source.dir);
            Some(Diagnostic {
                because,
                ..Diagnostic::at(Code::ArtefactRecheckFailed, &path, line)
            })
        })
        .collect()
}

/// The `diagnostic` reasons of the errors on a release's files: those of loading it, of parsing
/// its files and of checking it.
fn errors(release: &Package, checked: &[Diagnostic]) -> Vec<Reason> {
    let prefix = format!("{}/", release.dir);
    let parsed = release.files.iter().flat_map(|file| {
        file.syntax.diagnostics.iter().map(|diagnostic| {
            (
                diagnostic.code,
                Some(file.path.as_str()),
                Some(diagnostic.line),
            )
        })
    });
    let reported = release
        .diagnostics
        .iter()
        .chain(checked.iter().filter(|diagnostic| {
            diagnostic
                .path
                .as_ref()
                .is_some_and(|path| path.starts_with(&prefix))
        }));
    reported
        .map(|diagnostic| (diagnostic.code, diagnostic.path.as_deref(), diagnostic.line))
        .chain(parsed)
        .filter(|(code, _, _)| code.class() == Class::Error)
        .map(|(code, path, line)| Reason {
            role: Role::Diagnostic,
            subject: code.name().to_owned(),
            at: path.zip(line).map(|(path, line)| (path.to_owned(), line)),
        })
        .collect()
}

/// Whether the closure checking a workspace package holds releases, which its release checks
/// check.
pub fn holds_releases(workspace: &Workspace, package: &Package) -> bool {
    workspace.closure_of(package).is_some_and(|closure| {
        closure
            .members
            .values()
            .any(|member| matches!(member, Member::Release(_)))
    })
}

/// The release checks of the releases a workspace package reaches, under each target it is
/// checked for, from the checkers of its check.
pub fn release_check(
    workspace: &Workspace,
    package: &Package,
    checkers: &[(Target, Checker)],
) -> Vec<Diagnostic> {
    if !holds_releases(workspace, package) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (_, checker) in checkers {
        let root = checker
            .package_named(package.name().unwrap_or_default())
            .expect("a checked package in its checker");
        found.extend(release_errors(checker, root));
    }
    found
}
