//! The self-check harness: builds the NaN toolchain of `toolchain/` for the host target of this
//! machine's architecture, which its copies of the toolchain workspace declare, once per state of
//! its files and of this harness, with a root file of its own, then runs it beside the bootstrap
//! and compares what both print, their exit statuses and the files they write: for every `nan`
//! example of each specification chapter, the commands the conformance harness runs and those of
//! its section's `text` blocks, with the canonical NIR, the text of each function a final build
//! lowers and what each host program of this machine's architecture writes; for every std
//! package, `nan check` with its NIR and `nan verify`, which must pass outside any git working
//! tree; for every program of `tests/programs`, its
//! final build and lowering and what it writes, a machine program's under its emulator, a
//! kernel's with the bundles each toolchain builds of its `bundles` directory; and for
//! the toolchain workspace, which must check without a diagnostic and pass `nan verify` with
//! both. The toolchain test then checks the self-built toolchain by diverse
//! double-compiling: the toolchain the bootstrap built builds the toolchain, which builds it again
//! into the same bytes, and the bootstrap's stage comparison accepts it. The signing test compares
//! both on the key commands, signed seals and a signed release, with the same secret keys in the
//! user directories of both. The NaN OS test builds the toolchain for `x86_64-nanos` and compares
//! its `check` and `build` commands, `build --against` included, in a kernel's isolated spaces
//! under the emulator with the bootstrap's. The NaN toolchain runs beside the bootstrap on a copy
//! of the workspace and local store the bootstrap runs in, on one processor, or on every one when
//! it builds itself, under an address-space cap, with a user directory of its own.

use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use datatest_stable::Utf8Path;

mod common;
mod machine;
mod wine;

use common::{Example, examples, nan, unmark};

datatest_stable::harness! {
    { test = chapter, root = "../../docs/spec", pattern = r"^\d\d-[a-z-]+\.md$" },
    { test = std_package, root = "../../std", pattern = r"^[a-z_]+/package\.nan$" },
    { test = program, root = "tests/programs", pattern = r"^[a-z0-9_]+/expected(/[a-z0-9_]+-[a-z]+)?$" },
    { test = toolchain, root = "../../toolchain", pattern = r"^nan/package\.nan$" },
    { test = internal_error, root = "../../toolchain", pattern = r"^nan/nan\.nan$" },
    { test = signing, root = "../../docs/spec", pattern = r"^31-trust\.md$" },
    { test = language_server, root = "../../docs/spec", pattern = r"^33-toolchain\.md$" },
    { test = nanos_toolchain, root = "tests/nanos_toolchain", pattern = r"^space_host/package\.nan$" },
}

/// The root file the toolchain is built with: the command line with the user directory and local
/// store the harness gives, or, when it asks for NIR, the canonical NIR stream of each package of
/// the workspace, or of the one it names, each after a line holding its name and length, or, when
/// it asks for a program's lowering, each function its final build lowers, its text after a line
/// holding its symbol name and the text's length.
const DRIVER: &str = r#"//! The entry of the NaN toolchain under the self-check harness.

/// What the harness gives through the environment: the user directory and local store, the
/// package whose NIR it asks for, empty for every package, and the program whose lowering it asks
/// for.
struct Harness {
    home: Option[cache::HomeOverride]
    nir: Option[text::String]
    lowered: Option[text::String]
} Harness

fn main(take world: host::World) -> u8 fails task::Cancelled uses wait {
    let alloc = world.alloc
    let given = harness(world.environment, alloc)
    if given.nir.is_none() and given.lowered.is_none() {
        return try await command::entry(take world, home: given.home)
    }
    let Ok(directory) = attempt platform::os::current_dir(alloc) else {
        return 101
    }
    let Ok(current) = attempt text::String.try_from_utf8(directory.view(), alloc) else {
        return 101
    }
    let root = workspace::root_of(current.as_str(), alloc)
    let grammar = syntax::Grammar.load(alloc)
    let read = mem::Arena[text::String].empty(alloc)
    let Ok(loaded) = attempt workspace::Workspace.load(root.as_str(), read, given: given.home, grammar, alloc) else {
        return 101
    }
    let session = check::Session.of(mem::Shared.of(take loaded, alloc: alloc), std: workspace::CarriedStd.unloaded(parsing: mem::Shared.of(workspace::Parsing.empty(served: false, alloc), alloc: alloc), alloc), grammar: mem::Shared.of(take grammar, alloc: alloc), home: cache::copied_override(given.home, alloc), alloc)
    match given.nir {
        Some(wanted) => {
            discard attempt platform::os::write_stdout(session.nir_streams(wanted.as_str()).view())
        }
        None => {}
    }
    let Some(program) = given.lowered else {
        return 0
    }
    discard attempt platform::os::write_stdout(final_build::lowered_functions(session, package_name: program.as_str(), alloc).view())
    return 0
} main

validator fn harness(raw: Untrusted[mem::Map[mem::Bytes, mem::Bytes]], alloc: mem::Alloc) -> Harness {
    let variables = raw.inspect()
    var given = Harness(home: None, nir: None, lowered: None)
    match variables.get_by(fn(key: mem::Bytes) => key.view().cmp(b"NAN_SELF_CHECK_NIR")) {
        Some(name) => {
            given.nir = Some(output::lossy(name.view(), alloc))
        }
        None => {}
    }
    match variables.get_by(fn(key: mem::Bytes) => key.view().cmp(b"NAN_SELF_CHECK_LOWERED")) {
        Some(name) => {
            given.lowered = Some(output::lossy(name.view(), alloc))
        }
        None => {}
    }
    let Some(home) = variables.get_by(fn(key: mem::Bytes) => key.view().cmp(b"NAN_SELF_CHECK_HOME")) else {
        return given
    }
    var store: Option[text::String] = None
    match variables.get_by(fn(key: mem::Bytes) => key.view().cmp(b"NAN_SELF_CHECK_STORE")) {
        Some(path) => {
            store = Some(output::lossy(path.view(), alloc))
        }
        None => {}
    }
    given.home = Some(cache::HomeOverride(home: output::lossy(home.view(), alloc), store: take store))
    return given
} harness
"#;

/// The grant of the toolchain's manifest that the driver widens to its root module.
const GRANT: &str = "allow validate in platform, command\n";

/// The targets directive of the toolchain's manifest, which its copies replace with the host
/// target of this machine's architecture.
const DECLARED_TARGET: &str = "targets x86_64-linux\n";

/// How long one run of a program or of the NaN toolchain may take, and one of the NaN toolchain
/// over its own workspace, which checks, tests or builds the whole toolchain.
const RUN_LIMIT: Duration = Duration::from_secs(900);
const SELF_LIMIT: Duration = Duration::from_secs(5_400);

/// The address space, in KiB, a run of the NaN toolchain may take, and one over its own workspace.
const RUN_SPACE: u64 = 6_000_000;
const SELF_SPACE: u64 = 8_000_000;

/// An address space, in KiB, in which the NaN toolchain starts but cannot check its workspace.
const STARVED_SPACE: u64 = 800_000;

/// The repository's root.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The harness's directory under the harnesses' temporary directory.
fn base() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("self-check")
}

/// Makes this process use the harnesses' home directory and the local store named `store`,
/// emptied, and gives that store's directory.
fn fresh_store(store: &str) -> std::io::Result<PathBuf> {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = tmp.join("stores").join(store);
    match fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    fs::create_dir_all(tmp.join("home"))?;
    fs::create_dir_all(tmp.join("stores"))?;
    nan::use_home(tmp.join("home"), Some(dir.clone()));
    Ok(dir)
}

/// Copies a directory tree into another, made anew, without the `.nan` directory at its top
/// when `machine_root` is false, and without the sockets an emulator left in a machine directory.
fn copy_tree(from: &Path, to: &Path, machine_root: bool) -> std::io::Result<()> {
    if to.exists() {
        fs::remove_dir_all(to)?;
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if !machine_root && entry.file_name() == ".nan" {
            continue;
        }
        let target = to.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, true)?;
        } else if !kind.is_socket() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Feeds every file under `dir` but its top `.nan` directory, by path, to `hasher`.
fn hash_tree(dir: &Path, prefix: &str, hasher: &mut DefaultHasher) -> std::io::Result<()> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if prefix.is_empty() && name == ".nan" {
            continue;
        }
        let path = format!("{prefix}{name}");
        if entry.file_type()?.is_dir() {
            hash_tree(&entry.path(), &format!("{path}/"), hasher)?;
        } else {
            path.hash(hasher);
            fs::read(entry.path())?.hash(hasher);
        }
    }
    Ok(())
}

/// The host target of this machine's architecture.
fn host_target() -> String {
    format!("{}-linux", std::env::consts::ARCH)
}

/// The image of the toolchain that `nan build nan` writes in the workspace `dir`.
fn built_image(dir: &Path) -> PathBuf {
    dir.join(".nan/images").join(host_target()).join("nan")
}

/// Replaces a line of the manifest of the toolchain workspace copied into `dir`.
fn rewrite_manifest(dir: &Path, line: &str, with: &str) -> Result<(), String> {
    let fault = |error: std::io::Error| error.to_string();
    let path = dir.join("nan/package.nan");
    let manifest = fs::read_to_string(&path).map_err(fault)?;
    if !manifest.contains(line) {
        return Err(format!("the toolchain's manifest lacks `{}`", line.trim()));
    }
    fs::write(path, manifest.replace(line, with)).map_err(fault)
}

/// Copies the toolchain workspace into `dir`, its manifest declaring the host target of this
/// machine's architecture.
fn machine_copy(dir: &Path) -> Result<(), String> {
    copy_tree(&repository().join("toolchain"), dir, false).map_err(|error| error.to_string())?;
    rewrite_manifest(
        dir,
        DECLARED_TARGET,
        &format!("targets {}\n", host_target()),
    )
}

/// Copies the toolchain workspace into `dir` as `machine_copy` does, its root file replaced by
/// the driver.
fn driven_copy(dir: &Path) -> Result<(), String> {
    machine_copy(dir)?;
    rewrite_manifest(dir, GRANT, "allow validate in platform, command, nan\n")?;
    fs::write(dir.join("nan/nan.nan"), DRIVER).map_err(|error| error.to_string())
}

/// The toolchain image the bootstrap builds for the current state of `toolchain/`, this harness
/// and the bootstrap, built by the first harness process needing it while the others wait.
fn image() -> Result<PathBuf, String> {
    let fault = |error: std::io::Error| error.to_string();
    let source = repository().join("toolchain");
    let mut hasher = DefaultHasher::new();
    hash_tree(&source, "", &mut hasher).map_err(fault)?;
    DRIVER.hash(&mut hasher);
    let harness = fs::metadata(std::env::current_exe().map_err(fault)?).map_err(fault)?;
    (harness.len(), harness.modified().map_err(fault)?).hash(&mut hasher);
    let image = base()
        .join("images")
        .join(format!("{:016x}", hasher.finish()));
    fs::create_dir_all(base().join("images")).map_err(fault)?;
    let lock = fs::File::create(base().join("build.lock")).map_err(fault)?;
    lock.lock().map_err(fault)?;
    if image.exists() {
        return Ok(image);
    }
    let build = base().join("build");
    driven_copy(&build)?;
    let (output, status) = nan(&build, &["build", "nan"])?;
    if status != Some(0) {
        return Err(format!("the toolchain does not build:\n{output}"));
    }
    fs::copy(built_image(&build), &image).map_err(fault)?;
    Ok(image)
}

/// The processors of the harness's affinity set.
fn affinity() -> Vec<u32> {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .unwrap_or("0")
        .trim()
        .split(',')
        .flat_map(|range| {
            let (low, high) = range.split_once('-').unwrap_or((range, range));
            low.parse().unwrap_or(0)..=high.parse().unwrap_or(0)
        })
        .collect()
}

/// One processor of the harness's affinity set, the next one for each run this process starts,
/// from one its process id picks, so that runs beside each other do not share a processor. The
/// runtime of an image sets up an executor thread and an io_uring instance per processor of its
/// affinity set, and the kernel charges the instances' memory to the user's locked-memory limit,
/// which concurrent toolchain runs with every processor would exhaust.
fn processor() -> String {
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    let allowed = affinity();
    let run = std::process::id() as usize + STARTED.fetch_add(1, Ordering::Relaxed);
    allowed[run % allowed.len()].to_string()
}

/// A NaN toolchain image and the bounds of each of its runs.
struct Toolchain {
    image: PathBuf,
    space: u64,
    limit: Duration,
}

impl Toolchain {
    fn new(image: PathBuf) -> Toolchain {
        Toolchain {
            image,
            space: RUN_SPACE,
            limit: RUN_LIMIT,
        }
    }

    /// The image bounded for runs over its own workspace.
    fn over_itself(image: PathBuf) -> Toolchain {
        Toolchain {
            image,
            space: SELF_SPACE,
            limit: SELF_LIMIT,
        }
    }
}

/// What the harness gives a run of the NaN toolchain.
struct Given<'a> {
    /// The user directory and the local store.
    home: &'a Path,
    store: &'a Path,
    /// The variables asking for NIR or a lowering, with their values.
    asked: &'a [(&'a str, &'a str)],
    /// Whether the run takes every processor of the harness's affinity set, so that its tasks
    /// run in parallel on them, rather than one.
    spread: bool,
}

/// Starts a run of a NaN toolchain in `dir`, on the processors `given` spreads it on, under its
/// bounds, killed after its time limit.
fn front(toolchain: &Toolchain, dir: &Path, given: &Given, args: &[&str]) -> Result<Front, String> {
    Ok(Front {
        run: Supervised::start(fronted(toolchain, dir, given, args)?, toolchain.limit)?,
        limit: toolchain.limit,
        command: args.join(" "),
    })
}

/// The command running a NaN toolchain in `dir` as `front` starts it, its standard input empty.
fn fronted(
    toolchain: &Toolchain,
    dir: &Path,
    given: &Given,
    args: &[&str],
) -> Result<Command, String> {
    fs::create_dir_all(given.home).map_err(|error| error.to_string())?;
    let processors = match given.spread {
        true => affinity()
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(","),
        false => processor(),
    };
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(format!(
            "ulimit -v {}; exec taskset -c \"$0\" \"$@\"",
            toolchain.space
        ))
        .arg(processors)
        .arg(&toolchain.image)
        .args(args)
        .current_dir(dir)
        .env("NAN_SELF_CHECK_HOME", given.home)
        .env("NAN_SELF_CHECK_STORE", given.store)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (variable, value) in given.asked {
        command.env(variable, value);
    }
    Ok(command)
}

/// A started run of a NaN toolchain, with its time limit and command line.
struct Front {
    run: Supervised,
    limit: Duration,
    command: String,
}

impl Front {
    /// What the run prints and the status it exits with.
    fn output(self) -> Result<(Vec<u8>, Option<i32>), String> {
        let ran = self.run.finish()?;
        let Some(status) = ran.status else {
            return Err(format!(
                "the NaN toolchain runs over {:?}: nan {}",
                self.limit, self.command
            ));
        };
        if !ran.stderr.is_empty() {
            return Err(format!(
                "the NaN toolchain exits with {status:?} on nan {} and reports\n{}",
                self.command,
                String::from_utf8_lossy(&ran.stderr)
            ));
        }
        Ok((ran.stdout, status))
    }
}

/// What a supervised command writes to its standard output and error, and its exit status,
/// none when it was killed.
#[derive(Debug, PartialEq)]
struct Ran {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: Option<Option<i32>>,
}

/// A started command, its standard output and error read as it runs, killed once its deadline
/// passes or when dropped unfinished.
struct Supervised {
    child: Child,
    printed: Option<JoinHandle<Vec<u8>>>,
    reported: Option<JoinHandle<Vec<u8>>>,
    deadline: Instant,
}

impl Supervised {
    /// Starts a command that may run for `limit`.
    fn start(mut command: Command, limit: Duration) -> Result<Supervised, String> {
        let mut child = command.spawn().map_err(|error| error.to_string())?;
        let mut stdout = child.stdout.take().expect("the child's output");
        let mut stderr = child.stderr.take().expect("the child's diagnostics");
        let printed = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            drop(stdout.read_to_end(&mut bytes));
            bytes
        });
        let reported = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            drop(stderr.read_to_end(&mut bytes));
            bytes
        });
        Ok(Supervised {
            child,
            printed: Some(printed),
            reported: Some(reported),
            deadline: Instant::now() + limit,
        })
    }

    /// Writes `input` to the command's standard input, then closes it.
    fn feed(&mut self, input: &[u8]) -> Result<(), String> {
        let mut stdin = self.child.stdin.take().expect("the child's input");
        stdin.write_all(input).map_err(|error| error.to_string())
    }

    /// Waits for the command to end, or kills it once its deadline passes.
    fn finish(mut self) -> Result<Ran, String> {
        let status = loop {
            if let Some(status) = self.child.try_wait().map_err(|error| error.to_string())? {
                break Some(status.code());
            }
            if Instant::now() >= self.deadline {
                drop(self.child.kill());
                drop(self.child.wait());
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let read = |handle: Option<JoinHandle<Vec<u8>>>| {
            handle
                .expect("a stream read once")
                .join()
                .expect("the child's stream read")
        };
        Ok(Ran {
            stdout: read(self.printed.take()),
            stderr: read(self.reported.take()),
            status,
        })
    }
}

impl Drop for Supervised {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// The workspace and local store directories of the NaN toolchain's runs beside the
/// bootstrap's.
fn fronts(bootstrap: &Path, store: &Path) -> (PathBuf, PathBuf) {
    let mut front_dir = bootstrap.as_os_str().to_owned();
    front_dir.push("-front");
    let mut front_store = store.as_os_str().to_owned();
    front_store.push("-front");
    (PathBuf::from(front_dir), PathBuf::from(front_store))
}

/// The user directory of the NaN toolchain's runs.
fn front_home() -> PathBuf {
    base().join("home")
}

/// Makes the NaN toolchain's workspace and local store copies of the bootstrap's, but for the
/// workspace's `.nan/images`, which holds what each toolchain built itself.
fn resync(bootstrap: &Path, store: &Path) -> Result<(), String> {
    let fault = |error: std::io::Error| error.to_string();
    let (front_dir, front_store) = fronts(bootstrap, store);
    let images = front_dir.join(".nan/images");
    let mut kept = front_dir.as_os_str().to_owned();
    kept.push("-images");
    let kept = PathBuf::from(kept);
    drop(fs::remove_dir_all(&kept));
    if images.exists() {
        fs::rename(&images, &kept).map_err(fault)?;
    }
    copy_state((bootstrap, store), (&front_dir, &front_store))?;
    if images.exists() {
        fs::remove_dir_all(&images).map_err(fault)?;
    }
    if kept.exists() {
        fs::create_dir_all(front_dir.join(".nan")).map_err(fault)?;
        fs::rename(&kept, &images).map_err(fault)?;
    }
    Ok(())
}

/// Makes a workspace and local store copies of others.
fn copy_state(from: (&Path, &Path), to: (&Path, &Path)) -> Result<(), String> {
    let fault = |error: std::io::Error| error.to_string();
    copy_tree(from.0, to.0, true).map_err(fault)?;
    match from.1.exists() {
        true => copy_tree(from.1, to.1, true).map_err(fault),
        false => {
            drop(fs::remove_dir_all(to.1));
            Ok(())
        }
    }
}

/// The files under `dir`, by path, with their contents, but those of `.nan/images`.
fn tree(dir: &Path, prefix: &str, files: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if path == ".nan/images" {
            continue;
        }
        match entry.file_type()?.is_dir() {
            true => tree(&entry.path(), &format!("{path}/"), files)?,
            false => files.push((path, fs::read(entry.path())?)),
        }
    }
    Ok(())
}

/// The first path at which two trees differ, if any.
fn tree_difference(left: &Path, right: &Path) -> Result<Option<String>, String> {
    let fault = |error: std::io::Error| error.to_string();
    let (mut ours, mut theirs) = (Vec::new(), Vec::new());
    tree(left, "", &mut ours).map_err(fault)?;
    tree(right, "", &mut theirs).map_err(fault)?;
    for index in 0..ours.len().max(theirs.len()) {
        match (ours.get(index), theirs.get(index)) {
            (Some(one), Some(other)) if one == other => {}
            (Some((path, _)), _) | (None, Some((path, _))) => return Ok(Some(path.clone())),
            (None, None) => {}
        }
    }
    Ok(None)
}

/// Runs `nan <args>` with the bootstrap in its workspace and, at the same time, with the NaN
/// toolchain in a copy of it and of its local store, then compares what both print, the statuses
/// they exit with and the files they leave in the workspace and the local store. Gives what they
/// print and the status.
fn compare(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    args: &[&str],
) -> Result<(String, Option<i32>), String> {
    compare_within(toolchain, bootstrap, store, "", args)
}

/// Compares as `compare` does, both runs starting in the directory `within` of their workspace.
fn compare_within(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    within: &str,
    args: &[&str],
) -> Result<(String, Option<i32>), String> {
    resync(bootstrap, store)?;
    let (front_dir, front_store) = fronts(bootstrap, store);
    let home = front_home();
    let given = Given {
        home: &home,
        store: &front_store,
        asked: &[],
        spread: false,
    };
    let run = front(toolchain, &front_dir.join(within), &given, args)?;
    let (expected, status) = nan(&bootstrap.join(within), args)?;
    let (printed, code) = run.output()?;
    agree(args, (expected.as_bytes(), status), (&printed, code))?;
    same_files(args, (bootstrap, store), (&front_dir, &front_store))?;
    Ok((expected, status))
}

/// Compares what the bootstrap and the NaN toolchain print on `nan <args>` and the statuses they
/// exit with.
fn agree(
    args: &[&str],
    (expected, status): (&[u8], Option<i32>),
    (printed, code): (&[u8], Option<i32>),
) -> Result<(), String> {
    if printed == expected && code == status {
        return Ok(());
    }
    Err(format!(
        "nan {} exits with {status:?} and prints\n{}the NaN toolchain exits with {code:?} and prints\n{}",
        args.join(" "),
        String::from_utf8_lossy(expected),
        String::from_utf8_lossy(printed)
    ))
}

/// Compares the workspace and local store the bootstrap leaves after `nan <args>` with those the
/// NaN toolchain leaves.
fn same_files(args: &[&str], ours: (&Path, &Path), theirs: (&Path, &Path)) -> Result<(), String> {
    for (ours, theirs) in [(ours.0, theirs.0), (ours.1, theirs.1)] {
        if let Some(path) = tree_difference(ours, theirs)? {
            return Err(format!(
                "after nan {}, {path} differs in {}",
                args.join(" "),
                theirs.display()
            ));
        }
    }
    Ok(())
}

/// Compares the canonical NIR stream of each package of the workspace, or of the one `package`
/// names, with the NaN toolchain's, run on its copy of the workspace at the same time.
fn compare_nir(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    package: Option<&str>,
) -> Result<(), String> {
    resync(bootstrap, store)?;
    let (front_dir, front_store) = fronts(bootstrap, store);
    let home = front_home();
    let asked = [("NAN_SELF_CHECK_NIR", package.unwrap_or_default())];
    let given = Given {
        home: &home,
        store: &front_store,
        asked: &asked,
        spread: false,
    };
    let run = front(toolchain, &front_dir, &given, &[])?;
    let streams = nan::nir_streams(bootstrap).map_err(|error| error.to_string())?;
    let mut expected = Vec::new();
    for (name, stream) in &streams {
        if package.is_some_and(|package| package != name) {
            continue;
        }
        expected.extend(format!("{name} {}\n", stream.len()).bytes());
        expected.extend(stream);
    }
    let (printed, code) = run.output()?;
    if printed != expected || code != Some(0) {
        return Err(format!(
            "the NaN toolchain exits with {code:?} and gives NIR differing from the bootstrap's at byte {}",
            printed
                .iter()
                .zip(&expected)
                .position(|(given, wanted)| given != wanted)
                .unwrap_or(printed.len().min(expected.len()))
        ));
    }
    Ok(())
}

/// The functions a lowering dump holds: each symbol name with its text.
fn lowered(dump: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut functions = Vec::new();
    let mut at = 0;
    while at < dump.len() {
        let end = at
            + dump[at..]
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or("a lowering dump's line ends")?;
        let line = String::from_utf8_lossy(&dump[at..end]).into_owned();
        let (name, length) = line.rsplit_once(' ').ok_or("a name and a length")?;
        let length: usize = length.parse().map_err(|_| "a text's length")?;
        let text = dump
            .get(end + 1..end + 1 + length)
            .ok_or("a function's text")?;
        functions.push((name.to_owned(), String::from_utf8_lossy(text).into_owned()));
        at = end + 1 + length;
    }
    Ok(functions)
}

/// The support routines the NaN toolchain lowers its own way on a host target, whose programs the
/// harness compares by what they write instead.
const OWN_ROUTINES: [&str; 19] = [
    "_NScap_table_alloc",
    "_NScap_table_alloc_in",
    "_NScap_table_alloc_large",
    "_NScap_table_chunk_return",
    "_NScap_table_free",
    "_NScap_table_free_chunks",
    "_NScap_table_free_unpooled",
    "_NScap_table_lift",
    "_NScap_table_pool_add",
    "_NScap_table_pool_draw",
    "_NSstack_switch_init",
    "_NSstack_switch_lock",
    "_NSstack_switch_lock_wait",
    "_NSstack_switch_thread_main",
    "_NSstack_switch_unlock",
    "_NStrap_overflow",
    "_NStrap_preempt",
    "_NStrap_raise",
    "_NStrap_report",
];

/// Compares the text of each function the final build of `program` lowers with the bootstrap's,
/// for a host program those `comparable` keeps, as it gives them.
fn compare_lowered(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    program: &str,
    host: bool,
) -> Result<(), String> {
    resync(bootstrap, store)?;
    let (front_dir, front_store) = fronts(bootstrap, store);
    let home = front_home();
    let asked = [("NAN_SELF_CHECK_LOWERED", program)];
    let given = Given {
        home: &home,
        store: &front_store,
        asked: &asked,
        spread: false,
    };
    let run = front(toolchain, &front_dir, &given, &[])?;
    let mut expected =
        nan::lowered_functions(bootstrap, program).map_err(|error| error.to_string())?;
    let (printed, code) = run.output()?;
    if code != Some(0) {
        return Err(format!(
            "the NaN toolchain exits with {code:?} lowering {program}"
        ));
    }
    let mut given = lowered(&printed)?;
    if host {
        expected = comparable(expected);
        given = comparable(given);
    }
    for index in 0..expected.len().max(given.len()) {
        match (expected.get(index), given.get(index)) {
            (Some(wanted), Some(found)) if wanted == found => {}
            (wanted, found) => {
                let text = |function: Option<&(String, String)>| {
                    function.map_or_else(
                        || "nothing".to_owned(),
                        |(name, text)| format!("{name}\n{text}"),
                    )
                };
                return Err(format!(
                    "function {index} of {program}'s lowering is, in the bootstrap's,\n{}\nin the NaN toolchain's,\n{}",
                    text(wanted),
                    text(found)
                ));
            }
        }
    }
    Ok(())
}

/// The prefix of the symbols of std's `hw` package, whose synchronisation operations read the
/// line tables the NaN toolchain lays out its own way on `x86_64-linux`, so that the harness
/// compares the programs calling them by what they write instead.
const HW_FUNCTIONS: &str = "_N2hw_";

/// The functions of a lowering but `OWN_ROUTINES` and `HW_FUNCTIONS`, in the order of their
/// names: which routines and C library functions those call first, and so the numbers of the
/// names lowering declares after, differ. Each external name a text holds is numbered by its
/// first mention instead.
fn comparable(functions: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut kept: Vec<(String, String)> = functions
        .into_iter()
        .filter(|(name, _)| {
            !OWN_ROUTINES.contains(&name.as_str()) && !name.starts_with(HW_FUNCTIONS)
        })
        .collect();
    kept.sort_by(|left, right| left.0.cmp(&right.0));
    let mut numbers = std::collections::HashMap::new();
    kept.into_iter()
        .map(|(name, text)| {
            let text = renumbered(&text, &mut numbers);
            (name, text)
        })
        .collect()
}

/// A function's text with each external name `uN:M` written `uN:` and the number of its first
/// mention in `numbers`.
fn renumbered(text: &str, numbers: &mut std::collections::HashMap<String, usize>) -> String {
    let bytes = text.as_bytes();
    let digits_from = |from: usize| {
        from + bytes[from.min(bytes.len())..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        let starts = bytes[at] == b'u'
            && (at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_'));
        let colon = digits_from(at + 1);
        let end = digits_from(colon + 1);
        if starts && colon > at + 1 && bytes.get(colon) == Some(&b':') && end > colon + 1 {
            let next = numbers.len();
            let number = *numbers.entry(text[at..end].to_owned()).or_insert(next);
            out.push_str(&text[copied..=colon]);
            out.push_str(&number.to_string());
            copied = end;
            at = end;
        } else {
            at += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Runs the images of `program` for `target` that each toolchain built in its workspace and
/// compares what both write and the statuses they end with: a Linux program's standard streams
/// when this machine has its architecture, a Windows one's under Wine, a machine program's serial
/// port under its emulator; a macOS program runs on no machine the harness runs on.
fn compare_program(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    program: &str,
    target: &str,
) -> Result<(), String> {
    match target.split_once('-') {
        Some((arch, "linux" | "windows")) if arch != std::env::consts::ARCH => Ok(()),
        Some((_, "macos")) => Ok(()),
        Some((_, "linux")) => compare_processes(bootstrap, store, program, target),
        Some((_, "windows")) => compare_wine(toolchain, bootstrap, store, program),
        _ => compare_boots(toolchain, bootstrap, store, program),
    }
}

/// Runs the Windows image of `program` that each toolchain builds in its workspace with
/// `nan run`, under Wine in a prefix of its own held in a session set up first, and compares what both
/// write and the statuses they end with; nothing where Wine does not run.
fn compare_wine(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    program: &str,
) -> Result<(), String> {
    let run = nan::run(&["run".to_owned(), program.to_owned()], bootstrap);
    let Some(launch) = run.launch else {
        if run.output.is_empty() {
            return Ok(());
        }
        return Err(format!("nan run {program} reports\n{}", run.output));
    };
    let prefix = bootstrap.join(".wine");
    let _session = wine::Session::start(&launch, &prefix).map_err(|error| error.to_string())?;
    let mut command = Command::new(&launch.program);
    command
        .args(&launch.args)
        .envs(launch.env.iter().copied())
        .env("WINEPREFIX", &prefix)
        .current_dir(bootstrap)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let expected = Supervised::start(command, RUN_LIMIT)?.finish()?;
    let (front_dir, front_store) = fronts(bootstrap, store);
    let mut command = Command::new(&toolchain.image);
    command
        .args(["run", program])
        .current_dir(&front_dir)
        .env("NAN_SELF_CHECK_HOME", front_home())
        .env("NAN_SELF_CHECK_STORE", &front_store)
        .env("WINEPREFIX", &prefix)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let ran = Supervised::start(command, RUN_LIMIT)?.finish()?;
    if ran != expected {
        let written = |ran: &Ran| {
            format!(
                "{}{}exiting with {:?}",
                String::from_utf8_lossy(&ran.stdout),
                String::from_utf8_lossy(&ran.stderr),
                ran.status
            )
        };
        return Err(format!(
            "{program} built by the bootstrap writes\n{}\nbuilt by the NaN toolchain\n{}",
            written(&expected),
            written(&ran)
        ));
    }
    Ok(())
}

/// Runs the host image of `program` for `target` that each toolchain built in its workspace and
/// compares what both write to their standard streams and the statuses they exit with.
fn compare_processes(
    bootstrap: &Path,
    store: &Path,
    program: &str,
    target: &str,
) -> Result<(), String> {
    let (front_dir, _) = fronts(bootstrap, store);
    let mut runs = Vec::new();
    for dir in [bootstrap, front_dir.as_path()] {
        let mut command = Command::new(dir.join(".nan/images").join(target).join(program));
        command
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        runs.push(Supervised::start(command, RUN_LIMIT)?.finish()?);
    }
    if runs[0] != runs[1] {
        let written = |ran: &Ran| {
            format!(
                "{}{}exiting with {:?}",
                String::from_utf8_lossy(&ran.stdout),
                String::from_utf8_lossy(&ran.stderr),
                ran.status
            )
        };
        return Err(format!(
            "{program} built by the bootstrap writes\n{}\nbuilt by the NaN toolchain\n{}",
            written(&runs[0]),
            written(&runs[1])
        ));
    }
    Ok(())
}

/// Boots the machine image of `program` that each toolchain builds in its workspace with
/// `nan run` and compares what both write to the serial port and the statuses their runs end
/// with.
fn compare_boots(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    program: &str,
) -> Result<(), String> {
    let run = nan::run(&["run".to_owned(), program.to_owned()], bootstrap);
    let launch = run
        .launch
        .ok_or_else(|| format!("nan run {program} reports\n{}", run.output))?;
    let booted = machine::boot(&launch, Vec::new(), machine::BOOT_LIMIT)?;
    let (front_dir, front_store) = fronts(bootstrap, store);
    let mut command = Command::new(&toolchain.image);
    command
        .args(["run", program])
        .current_dir(&front_dir)
        .env("NAN_SELF_CHECK_HOME", front_home())
        .env("NAN_SELF_CHECK_STORE", &front_store)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let ran = Supervised::start(command, RUN_LIMIT)?.finish()?;
    let written = String::from_utf8_lossy(&ran.stdout);
    if ran.status != Some(Some(booted.status)) || written != booted.written {
        return Err(format!(
            "{program} built by the bootstrap writes\n{}exiting with {:?}\nbuilt by the NaN toolchain\n{written}exiting with {:?}{}",
            booted.written,
            Some(Some(booted.status)),
            ran.status,
            String::from_utf8_lossy(&ran.stderr)
        ));
    }
    Ok(())
}

/// Compares, for an example, every command the conformance harness runs: checking, NIR, tests,
/// the final build and lowering of each program with what each host one of this machine's
/// architecture writes, `nan verify`, the commands of its section's `text` blocks and `nan fmt`
/// of its files without their marker comments.
fn compare_example(
    toolchain: &Toolchain,
    example: &Example,
    dir: &Path,
    store: &Path,
) -> Result<(), String> {
    example
        .write(dir, false)
        .map_err(|error| error.to_string())?;
    example.prepare(dir)?;
    let (_, status) = compare(toolchain, dir, store, &["check"])?;
    compare_nir(toolchain, dir, store, None)?;
    if status == Some(0) {
        compare(toolchain, dir, store, &["test"])?;
        for program in programs(example) {
            let (_, status) = compare(toolchain, dir, store, &["build", &program.0])?;
            if status == Some(0) {
                let host = program.1.strip_suffix("-linux");
                let other = program.1.ends_with("-windows") || program.1.ends_with("-macos");
                compare_lowered(toolchain, dir, store, &program.0, host.is_some() || other)?;
                if host == Some(std::env::consts::ARCH) {
                    compare_processes(dir, store, &program.0, &program.1)?;
                }
            }
        }
    }
    compare(toolchain, dir, store, &["verify"])?;
    for (command, _) in &example.commands {
        let args: Vec<&str> = command.split(' ').skip(1).collect();
        if args.first() != Some(&"run") {
            compare(toolchain, dir, store, &args)?;
        }
    }
    example
        .write(dir, true)
        .map_err(|error| error.to_string())?;
    compare(toolchain, dir, store, &["fmt"])?;
    Ok(())
}

/// The concrete targets.
const TARGETS: [&str; 10] = [
    "x86_64-linux",
    "x86_64-windows",
    "x86_64-macos",
    "x86_64-uefi",
    "x86_64-bare",
    "aarch64-linux",
    "aarch64-windows",
    "aarch64-macos",
    "aarch64-uefi",
    "aarch64-bare",
];

/// The programs of an example: each package declaring an entry and a concrete target, by name and
/// target.
fn programs(example: &Example) -> Vec<(String, String)> {
    example
        .files
        .iter()
        .filter(|(path, _)| path.ends_with("/package.nan"))
        .filter_map(|(path, lines)| {
            let entry = lines.iter().any(|line| unmark(line).trim() == "entry main");
            let target = lines.iter().find_map(|line| {
                let target = line.trim().strip_prefix("targets ")?;
                TARGETS
                    .into_iter()
                    .find(|known| target.split(", ").any(|one| one == *known))
            })?;
            let package = path.split_once('/')?.0.to_owned();
            entry.then_some((package, target.to_owned()))
        })
        .collect()
}

fn chapter(path: &Utf8Path, text: String) -> datatest_stable::Result<()> {
    let chapter = path.file_stem().expect("a chapter file");
    let store = fresh_store(&format!("self-check-{chapter}"))?;
    let toolchain = Toolchain::new(image()?);
    let mut failures = Vec::new();
    for example in examples(&text) {
        match fs::remove_dir_all(&store) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let dir = base()
            .join("chapters")
            .join(chapter)
            .join(example.line.to_string());
        match compare_example(&toolchain, &example, &dir, &store) {
            Ok(()) => {
                fs::remove_dir_all(&dir)?;
                fs::remove_dir_all(fronts(&dir, &store).0)?;
            }
            Err(failure) => failures.push(format!("{path}:{}: {failure}", example.line)),
        }
    }
    match failures.is_empty() {
        true => Ok(()),
        false => Err(failures.join("\n\n").into()),
    }
}

fn std_package(path: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    let package = path
        .parent()
        .and_then(Utf8Path::file_name)
        .expect("a package directory");
    let store = fresh_store(&format!("self-check-std-{package}"))?;
    let toolchain = Toolchain::new(image()?);
    let outside = std::env::temp_dir().join(format!(
        "nan-self-check-std-{package}-{}",
        std::process::id()
    ));
    let dir = outside.join("std");
    copy_tree(&repository().join("std"), &dir, false)?;
    compare(&toolchain, &dir, &store, &["check", package])?;
    compare_nir(&toolchain, &dir, &store, Some(package))?;
    let (verified, status) = compare(&toolchain, &dir, &store, &["verify", package])?;
    if status != Some(0) {
        return Err(format!("nan verify {package} reports\n{verified}").into());
    }
    fs::remove_dir_all(outside)?;
    Ok(())
}

fn program(path: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    let parent = path.parent().expect("a program directory");
    let (source, given) = match parent.file_name() {
        Some("expected") => (
            parent.parent().expect("a program directory"),
            path.file_name(),
        ),
        _ => (parent, None),
    };
    let name = source.file_name().expect("a program name");
    let run = match given {
        Some(target) => format!("{name}-{target}"),
        None => name.to_owned(),
    };
    let store = fresh_store(&format!("self-check-program-{run}"))?;
    let toolchain = Toolchain::new(image()?);
    let dir = base().join("programs").join(&run);
    copy_tree(source.as_std_path(), &dir.join(name), true)?;
    match given {
        Some(target) => {
            fs::remove_dir_all(dir.join(name).join("expected"))?;
            let manifest = dir.join(name).join("package.nan");
            let declared = fs::read_to_string(&manifest)?;
            let line = declared
                .lines()
                .find(|line| line.trim().starts_with("targets "))
                .expect("a program's targets directive");
            fs::write(
                &manifest,
                declared.replace(line, &format!("    targets {target}")),
            )?;
        }
        None => fs::remove_file(dir.join(name).join("expected"))?,
    }
    drop(fs::remove_file(dir.join(name).join("emulator")));
    drop(fs::remove_file(dir.join(name).join("monitor")));
    let bundles = bundle_packages(&dir.join(name))?;
    if !bundles.is_empty() {
        for package in std::iter::once(name).chain(bundles.iter().map(String::as_str)) {
            compare_published(&toolchain, &dir, &store, &["dep", "sync", package])?;
        }
    }
    compare(&toolchain, &dir, &store, &["build", name])?;
    let manifest = fs::read_to_string(dir.join(name).join("package.nan"))?;
    let target = manifest
        .lines()
        .find_map(|line| line.trim().strip_prefix("targets "))
        .expect("a program's targets directive")
        .to_owned();
    if !bundles.is_empty() {
        compare_bundled(&toolchain, &dir, &store, name, &target, &bundles)?;
    }
    let host = ["-linux", "-windows", "-macos"]
        .iter()
        .any(|system| target.ends_with(system));
    compare_lowered(&toolchain, &dir, &store, name, host)?;
    if bundles.is_empty() {
        compare_program(&toolchain, &dir, &store, name, &target)?;
    }
    fs::remove_dir_all(&dir)?;
    fs::remove_dir_all(fronts(&dir, &store).0)?;
    Ok(())
}

/// The packages of a kernel's `bundles` directory, in order of name.
fn bundle_packages(kernel: &Path) -> std::io::Result<Vec<String>> {
    let Ok(entries) = fs::read_dir(kernel.join("bundles")) else {
        return Ok(Vec::new());
    };
    let mut packages: Vec<String> = entries
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    packages.sort();
    Ok(packages)
}

/// Builds each of the `bundles` of the kernel `program` against the interface file of the kernel
/// each toolchain built in its workspace, signed by `tester`, and compares what both print and
/// the interface files but the toolchain hash each names; then boots each kernel with its
/// toolchain's bundles and compares what both write to the serial port and the statuses their
/// runs end with.
fn compare_bundled(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    program: &str,
    target: &str,
    bundles: &[String],
) -> Result<(), String> {
    let (front_dir, front_store) = fronts(bootstrap, store);
    let images = format!(".nan/images/{target}");
    let interface = format!("{images}/{program}.nlif");
    let read = |dir: &Path, file: &str| {
        fs::read(dir.join(file)).map_err(|error| format!("{}: {error}", dir.join(file).display()))
    };
    if interface_compared(read(bootstrap, &interface)?)
        != interface_compared(read(&front_dir, &interface)?)
    {
        return Err(format!(
            "{interface} differs beyond its toolchain hash in {}",
            front_dir.display()
        ));
    }
    secret_key("tester", 7).map_err(|error| error.to_string())?;
    let home = front_home();
    let given = Given {
        home: &home,
        store: &front_store,
        asked: &[],
        spread: false,
    };
    let mut passed = [Vec::new(), Vec::new()];
    for package in bundles {
        let build = ["build", package, "--against", &interface, "--as", "tester"];
        let run = front(toolchain, &front_dir, &given, &build)?;
        let (expected, status) = nan(bootstrap, &build)?;
        let (printed, code) = run.output()?;
        agree(&build, (expected.as_bytes(), status), (&printed, code))?;
        let bundle = format!("{images}/{package}.nbun");
        for (dir, args) in [bootstrap, front_dir.as_path()].iter().zip(&mut passed) {
            args.push("-fw_cfg".to_owned());
            args.push(format!(
                "name=opt/nan/{package},file={}",
                dir.join(&bundle).display()
            ));
        }
    }
    let run = nan::run(&["run".to_owned(), program.to_owned()], bootstrap);
    let mut launch = run
        .launch
        .ok_or_else(|| format!("nan run {program} reports\n{}", run.output))?;
    let ours = format!("{}/", bootstrap.display());
    let theirs = format!("{}/", front_dir.display());
    let [own, front_bundles] = passed;
    let front_args: Vec<String> = launch
        .args
        .iter()
        .map(|arg| arg.replace(&ours, &theirs))
        .chain(front_bundles)
        .collect();
    launch.args.extend(own);
    let booted = machine::boot(&launch, Vec::new(), machine::BOOT_LIMIT)?;
    launch.args = front_args;
    let front_booted = machine::boot(&launch, Vec::new(), machine::BOOT_LIMIT)?;
    if (front_booted.status, &front_booted.written) != (booted.status, &booted.written) {
        return Err(format!(
            "{program} and its bundles built by the bootstrap write\n{}exiting with {}\nbuilt by the NaN toolchain\n{}exiting with {}",
            booted.written, booted.status, front_booted.written, front_booted.status
        ));
    }
    Ok(())
}

/// The uvar at `at` in `bytes`, moving `at` past it.
fn uvar_at(bytes: &[u8], at: &mut usize) -> Option<usize> {
    let mut value = 0;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= usize::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
}

/// An interface file, its magic and version followed by its record, with the toolchain hash of
/// the record's first field zeroed.
fn interface_compared(mut file: Vec<u8>) -> Option<Vec<u8>> {
    let mut at = 4;
    for _ in 0..3 {
        uvar_at(&file, &mut at)?;
    }
    let len = uvar_at(&file, &mut at)?;
    file.get_mut(at..at + len)?.fill(0);
    Some(file)
}

/// Starts building the toolchain workspace copied into `dir` with the NaN toolchain `builder`,
/// on every processor, as a release builds it, with a user directory and local store of its own.
fn self_build(builder: &Toolchain, dir: &Path) -> Result<SelfBuild, String> {
    driven_copy(dir)?;
    let home = dir.with_extension("home");
    let store = dir.with_extension("store");
    drop(fs::remove_dir_all(&home));
    let given = Given {
        home: &home,
        store: &store,
        asked: &[],
        spread: true,
    };
    Ok(SelfBuild {
        run: front(builder, dir, &given, &["build", "nan"])?,
        builder: builder.image.clone(),
        image: built_image(dir),
    })
}

/// A started build of the toolchain workspace by a NaN toolchain, and the image it writes.
struct SelfBuild {
    run: Front,
    builder: PathBuf,
    image: PathBuf,
}

impl SelfBuild {
    /// The toolchain the build writes.
    fn built(self) -> Result<Toolchain, String> {
        let (printed, code) = self.run.output()?;
        if code != Some(0) {
            return Err(format!(
                "{} does not build the toolchain:\n{}",
                self.builder.display(),
                String::from_utf8_lossy(&printed)
            ));
        }
        Ok(Toolchain::over_itself(self.image))
    }
}

/// The commands of the toolchain test, in order.
const STEPS: [&[&str]; 2] = [&["check"], &["verify"]];

/// What the bootstrap gave on a command of the toolchain test: what it printed, the status it
/// exited with and copies of the workspace and local store it left.
struct Taken {
    expected: String,
    status: Option<i32>,
    left: (PathBuf, PathBuf),
}

/// The copies, named after `kind`, of the workspace and local store of a command of the toolchain
/// test.
fn step_copies(outside: &Path, kind: &str, step: usize) -> (PathBuf, PathBuf) {
    let dir = outside.join(format!("{kind}-{step}"));
    let store = dir.with_extension("store");
    (dir, store)
}

/// Checks the toolchain workspace with both, which must agree and report no diagnostic, compares
/// their NIR of the checked workspace and verifies it with both, in a copy outside every git
/// working tree. The bootstrap runs `nan check` then `nan verify` from the start, and the
/// toolchain it built runs each on a copy of the workspace and local store the bootstrap made
/// before running it. Meanwhile the toolchain the bootstrap built builds the toolchain, the
/// toolchain so built builds it again into the same bytes, and the bootstrap's stage comparison
/// accepts the first self-built toolchain.
fn toolchain(_: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    let store = fresh_store("self-check-toolchain")?;
    let outside = std::env::temp_dir().join(format!("nan-self-check-{}", std::process::id()));
    let dir = outside.join("toolchain");
    machine_copy(&dir)?;
    let (copied_to, copied) = mpsc::channel();
    let (taken_to, taken) = mpsc::channel();
    let (bootstrapped, fronted) = std::thread::scope(|scope| {
        let bootstrapped =
            scope.spawn(|| bootstrap_steps((&dir, &store), &outside, copied_to, taken_to));
        let fronted = front_side(&outside, copied, taken);
        (
            bootstrapped.join().expect("the bootstrap's commands end"),
            fronted,
        )
    });
    bootstrapped?;
    fronted?;
    fs::remove_dir_all(outside)?;
    Ok(())
}

/// Runs each command of the toolchain test with the bootstrap in the workspace and local store
/// `state`, which it copies for the NaN toolchain before the command and as it left them after.
/// Stops once nothing waits for its commands.
fn bootstrap_steps(
    state: (&Path, &Path),
    outside: &Path,
    copied: Sender<()>,
    taken: Sender<Taken>,
) -> Result<(), String> {
    for (step, args) in STEPS.iter().enumerate() {
        let (front_dir, front_store) = step_copies(outside, "front", step);
        copy_state(state, (&front_dir, &front_store))?;
        if copied.send(()).is_err() {
            return Ok(());
        }
        let (expected, status) = nan(state.0, args)?;
        let (left_dir, left_store) = step_copies(outside, "left", step);
        copy_state(state, (&left_dir, &left_store))?;
        let given = Taken {
            expected,
            status,
            left: (left_dir, left_store),
        };
        if taken.send(given).is_err() {
            return Ok(());
        }
    }
    Ok(())
}

/// Builds the toolchain image, then runs the double-compiling check beside the NaN toolchain's
/// side of the toolchain test's commands.
fn front_side(outside: &Path, copied: Receiver<()>, taken: Receiver<Taken>) -> Result<(), String> {
    let first = Toolchain::over_itself(image()?);
    let second = self_build(&first, &outside.join("second"))?;
    std::thread::scope(|scope| {
        let staged = scope.spawn(|| double_compiled(second, outside));
        let compared = front_steps(&first, outside, copied, taken);
        let staged = staged.join().expect("the double-compiling check ends");
        compared.and(staged)
    })
}

/// Runs each command of the toolchain test with the NaN toolchain, once the bootstrap has copied
/// the workspace and local store for it, and compares it with the bootstrap's; after `nan check`,
/// compares their NIR of the workspace the bootstrap's check left.
fn front_steps(
    first: &Toolchain,
    outside: &Path,
    copied: Receiver<()>,
    taken: Receiver<Taken>,
) -> Result<(), String> {
    let home = front_home();
    let ended = |_| "the bootstrap's side of the toolchain test ends early".to_owned();
    for (step, args) in STEPS.iter().enumerate() {
        copied.recv().map_err(ended)?;
        let (front_dir, front_store) = step_copies(outside, "front", step);
        let given = Given {
            home: &home,
            store: &front_store,
            asked: &[],
            spread: false,
        };
        let run = front(first, &front_dir, &given, args)?;
        let bootstrap = taken.recv().map_err(ended)?;
        let (printed, code) = run.output()?;
        let (left_dir, left_store) = &bootstrap.left;
        agree(
            args,
            (bootstrap.expected.as_bytes(), bootstrap.status),
            (&printed, code),
        )?;
        same_files(args, (left_dir, left_store), (&front_dir, &front_store))?;
        let output = &bootstrap.expected;
        let accepted = match *args {
            ["check"] => output.lines().all(|line| line.starts_with("ok check ")),
            _ => output.starts_with("ok "),
        };
        if !accepted {
            return Err(format!("nan {} reports\n{output}", args.join(" ")));
        }
        if *args == ["check"] {
            compare_nir(first, left_dir, left_store, None)?;
        }
    }
    Ok(())
}

/// Waits for the first self-built toolchain, then builds the toolchain again with it, under
/// `outside`, into the same bytes, while the bootstrap's stage comparison against it must report
/// no error.
fn double_compiled(second: SelfBuild, outside: &Path) -> Result<(), String> {
    let fault = |error: std::io::Error| error.to_string();
    let second = second.built()?;
    let third = self_build(&second, &outside.join("third"))?;
    let compared = outside.join("compared");
    driven_copy(&compared)?;
    let second_path = second.image.to_str().expect("a UTF-8 path");
    let (output, status) = nan(&compared, &["build", "nan", "--compare-with", second_path])?;
    if status != Some(0) {
        return Err(format!("the stage comparison reports\n{output}"));
    }
    let third = third.built()?;
    if fs::read(&second.image).map_err(fault)? != fs::read(&third.image).map_err(fault)? {
        return Err("the toolchain it built builds a toolchain of other bytes".to_owned());
    }
    Ok(())
}

/// A trap of the NaN toolchain's own code is an internal error: checking its workspace with an
/// empty user directory in too little address space exhausts the memory of the domain the command
/// runs in, which it reports
/// as `internal.resource-exhausted` with a reproducer holding the command line and the files the
/// command read, writing nothing to standard error.
/// Writes the secret key of a principal from a seed into the user directories of the bootstrap's
/// runs and of the NaN toolchain's.
fn secret_key(principal: &str, seed: u8) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    for home in [tmp.join("home"), front_home()] {
        let keys = home.join(".nan/keys");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&keys)?;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(keys.join(format!("{principal}.key")))?
            .write_all(&[seed; 32])?;
    }
    Ok(())
}

/// The public key `nan key show <principal>` prints, compared between both toolchains.
fn shown_key(
    toolchain: &Toolchain,
    dir: &Path,
    store: &Path,
    principal: &str,
) -> Result<String, String> {
    let (shown, _) = compare(toolchain, dir, store, &["key", "show", principal])?;
    shown
        .lines()
        .nth(1)
        .and_then(|line| line.strip_prefix(&format!("key {principal} ")))
        .map(str::to_owned)
        .ok_or_else(|| format!("nan key show {principal} prints\n{shown}"))
}

/// Compares as `compare` does a run of a command putting releases in the local store, `nan
/// publish` or `nan dep sync` over path dependencies, but the local stores, whose artefacts each
/// toolchain attests with its own toolchain hash; the next comparison copies the bootstrap's store
/// for both.
fn compare_published(
    toolchain: &Toolchain,
    bootstrap: &Path,
    store: &Path,
    args: &[&str],
) -> Result<(String, Option<i32>), String> {
    resync(bootstrap, store)?;
    let (front_dir, front_store) = fronts(bootstrap, store);
    let home = front_home();
    let given = Given {
        home: &home,
        store: &front_store,
        asked: &[],
        spread: false,
    };
    let run = front(toolchain, &front_dir, &given, args)?;
    let (expected, status) = nan(bootstrap, args)?;
    let (printed, code) = run.output()?;
    agree(args, (expected.as_bytes(), status), (&printed, code))?;
    if let Some(path) = tree_difference(bootstrap, &front_dir)? {
        return Err(format!(
            "after nan {}, {path} differs in {}",
            args.join(" "),
            front_dir.display()
        ));
    }
    Ok((expected, status))
}

/// A package holding a trust escape, and a package reading it from a release.
const SIGNED_FILES: [(&str, &str); 4] = [
    (
        "procinfo/package.nan",
        "//! Process facts.\n\npackage procinfo {\n    language 1\n    targets x86_64-linux\n    allow trusted in procinfo\n} procinfo\n",
    ),
    (
        "procinfo/procinfo.nan",
        "//! Reads process facts.\n\n/// The process id.\npub foreign fn getpid() -> i32 limits notrap, terminates, noalloc convention \"sysv\"\n",
    ),
    (
        "app/package.nan",
        "//! Apps.\n\npackage app {\n    language 1\n    targets x86_64-linux\n    dep procinfo \"self-check-signing\"\n    allow trusted in procinfo\n} app\n",
    ),
    (
        "app/app.nan",
        "//! Apps.\n\npub fn id() -> i32 {\n    return procinfo::getpid()\n} id\n",
    ),
];

fn signing(_: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    let store = fresh_store("self-check-signing")?;
    let toolchain = Toolchain::new(image()?);
    // Outside every git working tree, the author rule reads only the author principals.
    let dir = std::env::temp_dir().join(format!("nan-self-check-signing-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    for (path, text) in &SIGNED_FILES[..2] {
        fs::create_dir_all(dir.join(path).parent().expect("a package directory"))?;
        fs::write(dir.join(path), text)?;
    }
    secret_key("signing-sealer", 7)?;
    secret_key("signing-publisher", 4)?;
    compare(&toolchain, &dir, &store, &["api", "update"])?;
    let sealer = shown_key(&toolchain, &dir, &store, "signing-sealer")?;
    let publisher = shown_key(&toolchain, &dir, &store, "signing-publisher")?;
    compare(&toolchain, &dir, &store, &["key", "show", "signing-absent"])?;
    let trust = |key: &str| -> Result<(), String> {
        let args = ["key", "trust", "signing-sealer", key];
        compare_within(&toolchain, &dir, &store, "procinfo", &args).map(drop)
    };
    trust("notakey")?;
    trust(&sealer)?;
    let seal = ["seal", "procinfo::getpid", "--as", "signing-sealer"];
    compare(&toolchain, &dir, &store, &seal)?;
    compare(&toolchain, &dir, &store, &["verify"])?;
    let publish = [
        "publish",
        "--local",
        "procinfo",
        "--name",
        "self-check-signing",
        "--as",
    ];
    compare_published(
        &toolchain,
        &dir,
        &store,
        &[&publish[..], &["signing-sealer"]].concat(),
    )?;
    let authored = [
        &publish[..],
        &["signing-publisher", "--author", "signing-author"],
    ]
    .concat();
    let (published, _) = compare_published(&toolchain, &dir, &store, &authored)?;
    if !published.contains("\npublished self-check-signing ") {
        return Err(format!("nan {} prints\n{published}", authored.join(" ")).into());
    }
    for (path, text) in &SIGNED_FILES[2..] {
        fs::create_dir_all(dir.join(path).parent().expect("a package directory"))?;
        fs::write(dir.join(path), text)?;
    }
    compare_within(&toolchain, &dir, &store, "app", &["dep", "sync"])?;
    compare(&toolchain, &dir, &store, &["check"])?;
    let app_trust = ["key", "trust", "signing-publisher", publisher.as_str()];
    compare_within(&toolchain, &dir, &store, "app", &app_trust)?;
    compare(&toolchain, &dir, &store, &["check"])?;
    trust(&publisher)?;
    compare(&toolchain, &dir, &store, &["verify", "procinfo"])?;
    compare(&toolchain, &dir, &store, &seal)?;
    fs::remove_dir_all(&dir)?;
    fs::remove_dir_all(fronts(&dir, &store).0)?;
    Ok(())
}

fn internal_error(_: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    let store = fresh_store("self-check-internal-error")?;
    let starved = Toolchain {
        space: STARVED_SPACE,
        ..Toolchain::new(image()?)
    };
    let outside =
        std::env::temp_dir().join(format!("nan-self-check-starved-{}", std::process::id()));
    let dir = outside.join("toolchain");
    machine_copy(&dir)?;
    let home = outside.join("home");
    let given = Given {
        home: &home,
        store: &store,
        asked: &[],
        spread: false,
    };
    let (printed, code) = front(&starved, &dir, &given, &["check"])?.output()?;
    let expected = "internal-error check .: records 1\ninternal internal.resource-exhausted - -\n    reproducer .nan/repro/1\ninternal-error check .: records 1\n";
    if code != Some(3) || printed != expected.as_bytes() {
        return Err(format!(
            "the starved NaN toolchain exits with {code:?} and prints\n{}",
            String::from_utf8_lossy(&printed)
        )
        .into());
    }
    let reproducer = dir.join(".nan/repro/1");
    if fs::read_to_string(reproducer.join("command"))? != "check\n"
        || !reproducer.join("nan/package.nan").is_file()
    {
        return Err("the reproducer lacks the command line or the files the command read".into());
    }
    fs::remove_dir_all(outside)?;
    Ok(())
}

/// The package the language server session runs over.
const SERVED: [(&str, &str); 2] = [
    (
        "app/package.nan",
        "//! A package.\n\npackage app {\n    language 1\n    targets any\n} app\n",
    ),
    (
        "app/app.nan",
        "//! Gauges.\n\npub const STEP: u32 = 5\n\n/// A gauge, raised by [STEP].\npub closed struct Gauge {\n    pub level: u32\n    pub limit: u32\n} Gauge\n\n/// Something with a level.\npub interface Leveled {\n    fn level_of(self) -> u32\n} Leveled\n\nimpl Gauge: Leveled\n\npub fn Gauge.level_of(self) -> u32 {\n    return self.level\n} Gauge.level_of\n\npub fn Gauge.raised(self, by: u32) -> u32 {\n    let next = self.level.saturating_add(by)\n    return next\n} Gauge.raised\n\npub fn total(gauge: Gauge) -> u32 {\n    let raised = gauge.raised(STEP)\n    return raised + gauge.level_of()\n} total\n",
    ),
];

/// A text as a JSON string.
fn quoted(text: &str) -> String {
    let mut written = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => written.push_str("\\\""),
            '\\' => written.push_str("\\\\"),
            '\n' => written.push_str("\\n"),
            other => written.push(other),
        }
    }
    written.push('"');
    written
}

/// The messages of a session over the package of `SERVED` in the workspace at `uri`: a request
/// of each method the server serves, with the document changes its diagnostics, completions and
/// signature help read, then a method it does not serve, `shutdown` and `exit`.
fn session(uri: &str) -> Vec<u8> {
    let text = SERVED[1].1;
    let file = format!("{uri}/app/app.nan");
    let document = format!(r#""textDocument":{{"uri":"{file}"}}"#);
    let at = |line: u32, character: u32| {
        format!(r#"{document},"position":{{"line":{line},"character":{character}}}"#)
    };
    let changed = |text: &str| {
        format!(
            r#"{{"method":"textDocument/didChange","params":{{{document},"contentChanges":[{{"text":{}}}]}}}}"#,
            quoted(text)
        )
    };
    let written = |line: &str| text.replace("raised(STEP)\n", &format!("raised(STEP)\n{line}\n"));
    let broken = text
        .replace("raised(STEP)", "raised(STEP)?")
        .replace("level_of()\n", "level_of()  \n");
    let range = r#""range":{"start":{"line":0,"character":0},"end":{"line":40,"character":0}}"#;
    let item = |name: &str, kind: u32, lines: (u32, u32), selection: (u32, u32)| {
        format!(
            r#""item":{{"name":"{name}","kind":{kind},"uri":"{file}","range":{{"start":{{"line":{},"character":0}},"end":{{"line":{},"character":0}}}},"selectionRange":{{"start":{{"line":{},"character":{}}},"end":{{"line":{},"character":{}}}}}}}"#,
            lines.0,
            lines.1,
            selection.0,
            selection.1,
            selection.0,
            selection.1 + 1
        )
    };
    let mut messages = vec![
        format!(
            r#"{{"id":0,"method":"initialize","params":{{"rootUri":"{uri}","capabilities":{{}}}}}}"#
        ),
        r#"{"method":"initialized","params":{}}"#.to_owned(),
        format!(
            r#"{{"method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{file}","text":{}}}}}}}"#,
            quoted(&broken)
        ),
        format!(r#"{{"id":1,"method":"textDocument/codeAction","params":{{{document},{range}}}}}"#),
        changed(text),
        format!(r#"{{"id":2,"method":"textDocument/formatting","params":{{{document}}}}}"#),
    ];
    let positioned = [
        ("textDocument/definition", 27, 24),
        ("textDocument/definition", 18, 16),
        ("textDocument/definition", 23, 11),
        ("textDocument/definition", 4, 25),
        ("textDocument/references", 2, 10),
        ("textDocument/references", 22, 8),
        ("textDocument/hover", 27, 24),
        ("textDocument/hover", 23, 11),
        ("textDocument/hover", 26, 21),
        ("textDocument/implementation", 11, 15),
        ("textDocument/implementation", 12, 8),
        ("textDocument/prepareCallHierarchy", 21, 15),
    ];
    for (id, (method, line, character)) in (3..).zip(positioned) {
        messages.push(format!(r#"{{"id":{id},"method":"{method}","params":{{{},"context":{{"includeDeclaration":true}}}}}}"#, at(line, character)));
    }
    messages.extend([
        format!(r#"{{"id":20,"method":"textDocument/documentSymbol","params":{{{document}}}}}"#),
        r#"{"id":21,"method":"workspace/symbol","params":{"query":"level"}}"#.to_owned(),
        format!(
            r#"{{"id":22,"method":"callHierarchy/incomingCalls","params":{{{}}}}}"#,
            item("Gauge.raised", 6, (21, 24), (21, 13))
        ),
        format!(
            r#"{{"id":23,"method":"callHierarchy/outgoingCalls","params":{{{}}}}}"#,
            item("total", 12, (26, 29), (26, 7))
        ),
    ]);
    let partial = [
        ("textDocument/completion", "    let x = gauge."),
        ("textDocument/completion", "    let y = ra"),
        ("textDocument/completion", "    let z = app::"),
        ("textDocument/signatureHelp", "    let w = gauge.raised("),
        (
            "textDocument/signatureHelp",
            "    let v = gauge.raised(1, by: ",
        ),
    ];
    for (id, (method, line)) in (24..).zip(partial) {
        messages.push(changed(&written(line)));
        messages.push(format!(
            r#"{{"id":{id},"method":"{method}","params":{{{}}}}}"#,
            at(28, line.len() as u32)
        ));
    }
    messages.extend([
        changed(text),
        format!(r#"{{"id":30,"method":"textDocument/inlayHint","params":{{{document},{range}}}}}"#),
        format!(
            r#"{{"id":31,"method":"textDocument/semanticTokens/full","params":{{{document}}}}}"#
        ),
        r#"{"id":32,"method":"textDocument/unknown","params":{}}"#.to_owned(),
        r#"{"id":33,"method":"shutdown"}"#.to_owned(),
        r#"{"method":"exit"}"#.to_owned(),
    ]);
    let mut input = Vec::new();
    for message in messages {
        input.extend(format!("Content-Length: {}\r\n\r\n{message}", message.len()).bytes());
    }
    input
}

/// Compares the bootstrap's and the NaN toolchain's language servers on one session, both run in
/// the same workspace, which neither writes.
fn language_server(_: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    let store = fresh_store("self-check-language-server")?;
    let toolchain = Toolchain::new(image()?);
    let dir = std::env::temp_dir().join(format!(
        "nan-self-check-language-server-{}",
        std::process::id()
    ));
    drop(fs::remove_dir_all(&dir));
    for (path, text) in SERVED {
        fs::create_dir_all(dir.join(path).parent().expect("a package directory"))?;
        fs::write(dir.join(path), text)?;
    }
    let input = session(&format!("file://{}", dir.display()));
    let mut expected = Vec::new();
    let status = nan::serve_language(&dir, &mut &input[..], &mut expected);
    let home = front_home();
    let given = Given {
        home: &home,
        store: &store,
        asked: &[],
        spread: false,
    };
    let mut command = fronted(&toolchain, &dir, &given, &["lsp"])?;
    command.stdin(Stdio::piped());
    let mut run = Supervised::start(command, toolchain.limit)?;
    run.feed(&input)?;
    let ran = run.finish()?;
    if !ran.stderr.is_empty() {
        return Err(String::from_utf8_lossy(&ran.stderr).into_owned().into());
    }
    agree(
        &["lsp"],
        (&expected, Some(status)),
        (&ran.stdout, ran.status.flatten()),
    )?;
    fs::remove_dir_all(dir)?;
    Ok(())
}

/// The commands the toolchain's job runs in turn in the kernel `space_host`.
const NANOS_COMMANDS: [&str; 4] = [
    "check hello",
    "build space_host",
    "build hello --against .nan/images/x86_64-bare/space_host.nlif",
    "test halves",
];

/// How long the kernel `space_host` may take to run those commands, emulated.
const NANOS_LIMIT: Duration = Duration::from_secs(240);

/// The packages the toolchain's job checks, builds and tests.
const NANOS_PACKAGES: [&str; 3] = ["hello", "halves", "space_host"];

/// Builds the NaN toolchain for `x86_64-nanos` against the kernel `space_host`, boots the kernel
/// with a boot module holding the toolchain's bundle, its tree file, its commands and the packages
/// it checks, builds and tests, and compares what the toolchain's commands write and exit with in the
/// kernel's isolated spaces with what the bootstrap's do.
fn nanos_toolchain(path: &Utf8Path, _: String) -> datatest_stable::Result<()> {
    if std::env::consts::ARCH != "x86_64" {
        return Ok(());
    }
    fresh_store("self-check-nanos-toolchain")?;
    let source = path
        .parent()
        .and_then(Utf8Path::parent)
        .expect("the kernel's test directory")
        .as_std_path();
    let dir = base().join("nanos");
    copy_tree(&repository().join("toolchain"), &dir, false)?;
    rewrite_manifest(&dir, DECLARED_TARGET, "targets x86_64-nanos\n")?;
    copy_tree(&source.join("space_host"), &dir.join("space_host"), false)?;
    let interface = ".nan/images/x86_64-bare/space_host.nlif";
    for args in [
        &["build", "space_host"][..],
        &["build", "nan", "--against", interface],
    ] {
        let (output, status) = nan(&dir, args)?;
        if status != Some(0) {
            return Err(format!("nan {} reports\n{output}", args.join(" ")).into());
        }
    }
    let images = dir.join(".nan/images/x86_64-nanos");
    let mut files = vec![
        ("nan.nbun".to_owned(), fs::read(images.join("nan.nbun"))?),
        (
            "image.ntree".to_owned(),
            fs::read(images.join("nan.ntree"))?,
        ),
        (
            "commands".to_owned(),
            format!("{}\n", NANOS_COMMANDS.join("\n")).into_bytes(),
        ),
    ];
    for package in NANOS_PACKAGES {
        tree(&source.join(package), &format!("{package}/"), &mut files)?;
    }
    let mut module = Vec::new();
    for (name, contents) in &files {
        module.extend((name.len() as u32).to_le_bytes());
        module.extend(name.as_bytes());
        module.extend((contents.len() as u64).to_le_bytes());
        module.extend(contents);
    }
    let module_path = dir.join("module");
    fs::write(&module_path, module)?;
    let checked = base().join("nanos-checked");
    for package in NANOS_PACKAGES {
        copy_tree(&source.join(package), &checked.join(package), false)?;
    }
    let mut expected = String::new();
    let mut status = Some(0);
    for command in NANOS_COMMANDS {
        let args: Vec<&str> = command.split(' ').collect();
        let (output, ended) = nan(&checked, &args)?;
        expected.push_str(&output);
        status = ended;
        if status != Some(0) {
            break;
        }
    }
    let run = nan::run(&["run".to_owned(), "space_host".to_owned()], &dir);
    let launch = run
        .launch
        .ok_or_else(|| format!("nan run space_host reports\n{}", run.output))?;
    // QEMU's firmware stalls loading a boot module this large while a TPM is attached.
    let mut args = Vec::new();
    let mut given = launch.args.iter();
    while let Some(arg) = given.next() {
        match given.as_slice().first() {
            Some(value) if arg.starts_with('-') && value.contains("tpm") => drop(given.next()),
            _ => args.push(arg.clone()),
        }
    }
    args.extend(["-initrd", &module_path.display().to_string(), "-m", "2G"].map(str::to_owned));
    let launch = nan::Launch { args, ..launch };
    let booted = machine::boot(&launch, Vec::new(), NANOS_LIMIT)?;
    if (Some(booted.status), booted.written.as_str()) != (status, expected.as_str()) {
        return Err(format!(
            "the NaN toolchain in an isolated space writes\n{}exiting with {}\nthe bootstrap\n{expected}exiting with {status:?}",
            booted.written, booted.status
        )
        .into());
    }
    fs::remove_dir_all(dir)?;
    fs::remove_dir_all(checked)?;
    Ok(())
}
