//! The program harness: builds each program of `tests/programs` and compares what its image
//! writes with the program's `expected` file, whose first line states the exit status. A program
//! whose `expected` is a directory is built and run for each target a file of it is named after,
//! its manifest declaring that target, and expects that file's text. A host program runs as a
//! process, writing standard output then standard error: a Windows program off Windows as
//! `nan run` launches it under Wine, in a Wine prefix of its own held in a session set up first.
//! One for another architecture or system than this machine's, or a Windows program where Wine
//! does not run, is only built. A machine program boots under its emulator, on Linux or macOS,
//! writing the serial port until it ends the emulator through the exit port; on a UEFI target the
//! firmware writes first, so its output only ends with the expected text. A machine program with an
//! `emulator` file boots once per line of it, the line's words added to the emulator's arguments.
//! A machine program's `monitor` file holds a line, a tab and a command of QEMU's machine protocol
//! per line, which each boot makes on the run's monitor once the program writes the line.
//! A host program with a `codegen` file is also built and run at each codegen level it lists, one
//! per line, writing what it expects where this machine has the level's extensions and refusing
//! to run otherwise. A kernel's `bundles` directory holds libraries and nanos programs that the
//! harness builds against the kernel's interface, signed by the principal `tester`, and passes to
//! each boot as the fw_cfg file `opt/nan/<package>`. Each package's dependencies are synced before its build. The builds
//! use the harnesses' home directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use datatest_stable::Utf8Path;

#[cfg(unix)]
mod machine;
#[cfg(not(windows))]
mod wine;

datatest_stable::harness! {
    { test = program, root = "tests/programs", pattern = r"^[a-z0-9_]+/expected(/[a-z0-9_]+-[a-z]+)?$" },
}

/// Copies a directory's files and directories into another, made anew.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        fs::remove_dir_all(to)?;
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if ["expected", "emulator", "monitor", "codegen"]
            .iter()
            .any(|kept| entry.file_name() == *kept)
        {
            continue;
        }
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// The one target a program's manifest declares.
fn target(package: &Path) -> std::io::Result<String> {
    let manifest = fs::read_to_string(package.join("package.nan"))?;
    let target = manifest
        .lines()
        .find_map(|line| line.trim().strip_prefix("targets "))
        .expect("a program's targets directive");
    Ok(target.to_owned())
}

/// Builds a program, failing with what the build reports when it does not build.
fn build(root: &Path, name: &str) -> datatest_stable::Result<()> {
    let build = nan::run(&["build".to_owned(), name.to_owned()], root);
    if build.status != 0 {
        return Err(format!(
            "nan build {name} exits with {} and reports\n{}",
            build.status, build.output
        )
        .into());
    }
    Ok(())
}

/// Rewrites a program's manifest to declare `target`.
fn retarget(package: &Path, target: &str) -> std::io::Result<()> {
    let path = package.join("package.nan");
    let manifest = fs::read_to_string(&path)?;
    let retargeted: String = manifest
        .lines()
        .map(|line| match line.trim().starts_with("targets ") {
            true => format!("    targets {target}\n"),
            false => format!("{line}\n"),
        })
        .collect();
    fs::write(path, retargeted)
}

/// The status a run ends with: its exit code, or the negated number of the signal ending it.
#[cfg(unix)]
fn status_of(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0))
}

/// The status a run ends with: its exit code.
#[cfg(windows)]
fn status_of(status: ExitStatus) -> i32 {
    status.code().expect("a Windows process's exit code")
}

/// Runs a host program's image, giving its exit status and what it writes.
fn run_host(root: &Path, target: &str, name: &str) -> std::io::Result<(i32, String)> {
    let image = match target.ends_with("-windows") {
        true => format!("{name}.exe"),
        false => name.to_owned(),
    };
    let run = Command::new(root.join(".nan/images").join(target).join(image))
        .current_dir(root)
        .output()?;
    let mut written = String::from_utf8_lossy(&run.stdout).into_owned();
    written.push_str(&String::from_utf8_lossy(&run.stderr));
    Ok((status_of(run.status), written))
}

/// Runs a Windows program's image as `nan run` launches it, under Wine in a prefix of its own
/// `prefix` held in a session set up first, giving its exit status and what it writes; none when
/// `nan run` launches nothing, the program being for another architecture or Wine not running.
#[cfg(not(windows))]
fn run_windows(
    prefix: &Path,
    root: &Path,
    name: &str,
) -> datatest_stable::Result<Option<(i32, String)>> {
    let run = nan::run(&["run".to_owned(), name.to_owned()], root);
    let Some(launch) = run.launch else {
        if !run.output.is_empty() {
            return Err(format!("nan run {name} reports\n{}", run.output).into());
        }
        return Ok(None);
    };
    let _session = wine::Session::start(&launch, prefix)?;
    let run = Command::new(&launch.program)
        .args(&launch.args)
        .envs(launch.env.iter().copied())
        .env("WINEPREFIX", prefix)
        .current_dir(root)
        .output()?;
    let mut written = String::from_utf8_lossy(&run.stdout).into_owned();
    written.push_str(&String::from_utf8_lossy(&run.stderr));
    Ok(Some((status_of(run.status), written)))
}

/// Whether this machine has the extensions of a codegen level.
fn runs_level(level: &str) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let v2 = is_x86_feature_detected!("cmpxchg16b")
            && is_x86_feature_detected!("popcnt")
            && is_x86_feature_detected!("sse3")
            && is_x86_feature_detected!("ssse3")
            && is_x86_feature_detected!("sse4.1")
            && is_x86_feature_detected!("sse4.2");
        let v3 = v2
            && is_x86_feature_detected!("avx")
            && is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("bmi1")
            && is_x86_feature_detected!("bmi2")
            && is_x86_feature_detected!("fma")
            && is_x86_feature_detected!("lzcnt");
        let v4 = v3
            && is_x86_feature_detected!("avx512f")
            && is_x86_feature_detected!("avx512dq")
            && is_x86_feature_detected!("avx512vl");
        match level {
            "x86_64-v2" => v2,
            "x86_64-v3" => v3,
            "x86_64-v4" => v4,
            _ => false,
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        level == "aarch64-dotprod"
            && std::arch::is_aarch64_feature_detected!("lse")
            && std::arch::is_aarch64_feature_detected!("dotprod")
    }
}

/// Builds each package of a kernel's `bundles` directory against the kernel's interface, signed
/// by `tester`, and gives the emulator arguments passing each bundle to the kernel.
#[cfg(unix)]
fn bundles(root: &Path, name: &str, target: &str) -> datatest_stable::Result<Vec<String>> {
    let Ok(entries) = fs::read_dir(root.join(name).join("bundles")) else {
        return Ok(Vec::new());
    };
    let mut packages: Vec<String> = entries
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    packages.sort();
    sign_as_tester()?;
    let images = format!(".nan/images/{target}");
    let interface = format!("{images}/{name}.nlif");
    let nanos = format!(".nan/images/{}", target.replace("-bare", "-nanos"));
    let mut args = Vec::new();
    for package in packages {
        synced(root, &package)?;
        let build = ["build", &package, "--against", &interface, "--as", "tester"];
        let built = nan::run(&build.map(str::to_owned), root);
        if built.status != 0 {
            return Err(format!(
                "building {package} exits with {} and reports\n{}",
                built.status, built.output
            )
            .into());
        }
        let bundle = [&images, &nanos]
            .map(|images| root.join(images).join(format!("{package}.nbun")))
            .into_iter()
            .find(|bundle| bundle.exists())
            .ok_or_else(|| format!("building {package} writes no bundle"))?;
        args.push("-fw_cfg".to_owned());
        args.push(format!("name=opt/nan/{package},file={}", bundle.display()));
    }
    Ok(args)
}

/// Syncs the dependencies of a package of the program's workspace, which puts each path release
/// it locks in the local store.
fn synced(root: &Path, package: &str) -> datatest_stable::Result<()> {
    let sync = nan::run(&["dep", "sync", package].map(str::to_owned), root);
    match sync.status {
        0 => Ok(()),
        status => Err(format!(
            "syncing {package} exits with {status} and reports\n{}",
            sync.output
        )
        .into()),
    }
}

/// Gives the principal `tester` the key of the seed of 32 bytes 7 in the harnesses' home
/// directory.
#[cfg(unix)]
fn sign_as_tester() -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let keys = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("home/.nan/keys");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&keys)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(keys.join("tester.key"))?;
    std::io::Write::write_all(&mut file, &[7; 32])
}

fn program(path: &Utf8Path, expected: String) -> datatest_stable::Result<()> {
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
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let root = tmp.join("programs").join(&run);
    copy_dir(source.as_std_path(), &root.join(name))?;
    if let Some(target) = given {
        retarget(&root.join(name), target)?;
    }
    fs::create_dir_all(tmp.join("home"))?;
    nan::use_home(tmp.join("home"), None);
    synced(&root, name)?;
    build(&root, name)?;
    let (wanted_status, wanted) = expected.split_once('\n').expect("an expected status line");
    let target = target(&root.join(name))?;
    let mut runs = Vec::new();
    let (arch, kind) = target.rsplit_once('-').expect("a concrete target");
    let native = arch == std::env::consts::ARCH && kind == std::env::consts::OS;
    match kind {
        "linux" | "macos" | "windows" if native => {
            let (status, written) = run_host(&root, &target, name)?;
            runs.push((
                String::new(),
                status,
                written,
                wanted_status,
                wanted.to_owned(),
            ));
            let manifest = root.join(name).join("package.nan");
            let base = fs::read_to_string(&manifest)?;
            let levels = fs::read_to_string(source.join("codegen")).unwrap_or_default();
            for level in levels.lines() {
                let directive = format!("    entry main\n    codegen {level}\n");
                fs::write(&manifest, base.replace("    entry main\n", &directive))?;
                build(&root, name)?;
                let (status, written) = run_host(&root, &target, name)?;
                let (status_line, text) = match runs_level(level) {
                    true => (wanted_status, wanted.to_owned()),
                    false => ("status 71", format!("nan: codegen {level} unsupported\n")),
                };
                runs.push((format!(" at {level}"), status, written, status_line, text));
            }
        }
        #[cfg(not(windows))]
        "windows" => {
            let prefix = tmp.join("wine").join(&run);
            if let Some((status, written)) = run_windows(&prefix, &root, name)? {
                runs.push((
                    String::new(),
                    status,
                    written,
                    wanted_status,
                    wanted.to_owned(),
                ));
            }
        }
        #[cfg(windows)]
        "windows" => {}
        "linux" | "macos" => {}
        #[cfg(unix)]
        _ => {
            let bundles = bundles(&root, name, &target)?;
            let boots = match fs::read_to_string(source.join("emulator")) {
                Ok(lines) => lines.lines().map(str::to_owned).collect(),
                Err(_) => vec![String::new()],
            };
            let monitor = fs::read_to_string(source.join("monitor")).unwrap_or_default();
            for extra in boots {
                let requests = monitor
                    .lines()
                    .map(|line| {
                        let (after, command) = line.split_once('\t').expect("a tab in a request");
                        machine::Request {
                            after: after.to_owned(),
                            command: command.to_owned(),
                        }
                    })
                    .collect();
                let run = nan::run(&["run".to_owned(), name.to_owned()], &root);
                let Some(mut launch) = run.launch else {
                    return Err(format!("nan run {name} reports\n{}", run.output).into());
                };
                launch
                    .args
                    .extend(extra.split_whitespace().map(str::to_owned));
                launch.args.extend(bundles.iter().cloned());
                let booted = machine::boot(&launch, requests, machine::BOOT_LIMIT)?;
                let label = format!(" booted with `{extra}`");
                runs.push((
                    label,
                    booted.status,
                    booted.written,
                    wanted_status,
                    wanted.to_owned(),
                ));
            }
        }
        #[cfg(windows)]
        _ => return Err(format!("{name} boots only on Linux or macOS").into()),
    }
    for (label, status, written, wanted_status, wanted) in runs {
        let shown = match target.ends_with("-uefi") {
            true => written.ends_with(&wanted),
            false => written == wanted,
        };
        if format!("status {status}") != wanted_status || !shown {
            return Err(format!(
                "{name}{label} exits with {status} and writes\n{written}expected\n{wanted_status}\n{wanted}"
            )
            .into());
        }
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}
