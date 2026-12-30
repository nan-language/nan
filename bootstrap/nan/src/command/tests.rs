use super::*;
use crate::workspace::tests::Scratch;

pub(crate) const MANIFEST: &str =
    "//! A package.\n\npackage app {\n    language 1\n    targets any\n} app\n";

fn args(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_owned).collect()
}

pub(super) fn run_in(dir: &Path, line: &str) -> Run {
    run(&args(line), dir)
}

#[test]
fn an_omitted_scope_is_the_package_holding_the_current_directory_or_the_workspace() {
    let scratch = Scratch::new(&[
        ("app/package.nan", MANIFEST),
        ("app/app.nan", "//! Root.\n\nconst X = 1\n"),
    ]);
    let inside = run_in(&scratch.0.join("app"), "check");
    assert_eq!(inside.status, 1);
    assert_eq!(
        inside.output,
        "failed check app: errors 1, incomplete 0\nerror item.const-untyped app/app.nan:3 app::X\n    const X = 1\nfailed check app: errors 1, incomplete 0\n"
    );
    assert!(
        run_in(&scratch.0, "check")
            .output
            .starts_with("failed check .: errors 1")
    );
}

#[test]
fn a_scope_keeps_the_diagnostics_reported_on_its_lines() {
    let scratch = Scratch::new(&[
        ("app/package.nan", MANIFEST),
        ("app/app.nan", "//! Root.\n\nconst X = 1\n\nconst Y = 2\n"),
        ("app/units/units.nan", "//! Units.\n\nconst Z = 3\n"),
    ]);
    let count = |scope: &str| {
        run_in(&scratch.0, &format!("check {scope}"))
            .output
            .lines()
            .filter(|line| line.starts_with("error"))
            .count()
    };
    assert_eq!(count("."), 3);
    assert_eq!(count("app"), 3);
    assert_eq!(count("app::units"), 1);
    assert_eq!(count("app::Y"), 1);
    assert_eq!(count("app/app.nan"), 2);
    assert_eq!(count("app/app.nan:5"), 1);
    let inside = run_in(&scratch.0.join("app"), "check units::Z").output;
    assert!(
        inside.contains("error item.const-untyped app/units/units.nan:3 units::Z"),
        "{inside}"
    );
}

#[test]
fn several_packages_write_canonical_paths() {
    let scratch = Scratch::new(&[
        ("app/package.nan", MANIFEST),
        ("app/units/units.nan", "//! Units.\n\nconst Z = 3\n"),
        ("lib/package.nan", &MANIFEST.replace("app", "lib")),
    ]);
    assert!(
        run_in(&scratch.0, "check")
            .output
            .contains(" app::units::Z\n")
    );
}

#[test]
fn command_lines_outside_the_synopsis_are_tool_usage() {
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST)]);
    for line in [
        "frobnicate",
        "check --affected",
        "check a b",
        "check --budget 99",
        "check --skip",
        "test app --replay sc/x86_64-linux/app::halves/0/aaaaaaaaaaaaaaa",
        "test --affected --replay sc/x86_64-linux/app::halves/0/aaaaaaaaaaaaaaa",
        "check app --prefix app/app.nan",
        "check --prefix app/app.nan --radius",
        "check --prefix app/app.nan --agent other",
    ] {
        let run = run_in(&scratch.0, line);
        assert_eq!(run.status, 2, "{line}");
        assert!(
            run.output.contains("\nerror tool.usage - -\n"),
            "{line}: {}",
            run.output
        );
    }
    assert_eq!(
        run_in(&scratch.0, "frobnicate").output,
        "invalid frobnicate: records 1\nerror tool.usage - -\n    expected: a command: check, verify, test, fix, fmt, holes, show, read, find, context, explain, expand, edit, merge, diff, seal, key, api, dep, publish, upgrade, build, run, primer, lsp\n    found: frobnicate\ninvalid frobnicate: records 1\n"
    );
    for (line, found) in [
        ("check --budget 99", "99"),
        ("check --skip", "end of line"),
        (
            "test app --replay sc/x86_64-linux/app::halves/0/aaaaaaaaaaaaaaa",
            "--replay",
        ),
        ("publish app --local app", "app"),
    ] {
        let lines: Vec<String> = run_in(&scratch.0, line)
            .output
            .lines()
            .filter_map(|text| text.strip_prefix("    "))
            .map(str::to_owned)
            .collect();
        let synopsis = read(&args(line))
            .err()
            .and(Name::read(&args(line)))
            .map(|(name, _)| name.synopsis());
        assert_eq!(
            lines,
            [
                format!("expected: {}", synopsis.unwrap_or_default()),
                format!("found: {found}")
            ],
            "{line}"
        );
    }
}

#[test]
fn a_directory_without_packages_is_no_workspace_and_stays_untouched() {
    let scratch = Scratch::new(&[("notes/readme.txt", "")]);
    let run = run_in(&scratch.0, "check");
    assert_eq!(
        (run.status, run.output.as_str()),
        (
            2,
            "invalid check .: errors 1, incomplete 0\nerror tool.no-workspace - -\ninvalid check .: errors 1, incomplete 0\n"
        )
    );
    assert!(!scratch.0.join(".nan").exists());
}

#[test]
fn a_scope_naming_nothing_is_unknown() {
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST)]);
    let run = run_in(&scratch.0, "check app::Missing");
    assert_eq!(
        (run.status, run.output.lines().nth(1)),
        (2, Some("error tool.unknown-scope - -"))
    );
}

#[test]
fn a_stray_file_is_reported_on_its_first_line() {
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), ("stray.nan", "//! Stray.\n")]);
    let run = run_in(&scratch.0, "check");
    assert_eq!(
        run.output.lines().skip(1).take(2).collect::<Vec<_>>(),
        ["error manifest.missing stray.nan:1 -", "    //! Stray."]
    );
}

#[test]
fn a_command_writing_a_machine_file_that_is_not_valid_reports_it_and_writes_nothing() {
    let key = crate::command::key::tests::TestPrincipal::key_of([7; 32]);
    for (file, command) in [
        ("lock.nan", "dep sync app".to_owned()),
        ("api/app.nan", "api update app".to_owned()),
        ("principals.nan", format!("key trust keeper {key}")),
    ] {
        let path = format!("app/.nan/{file}");
        let invalid = "nan lock 1\ncheck \"a\"\n";
        let scratch = Scratch::new(&[
            ("app/package.nan", MANIFEST),
            ("app/app.nan", "//! Root.\n\npub const MAX: u32 = 1\n"),
            (&path, invalid),
        ]);
        let run = run_in(&scratch.0.join("app"), &command);
        assert_eq!(
            (run.status, run.output.lines().nth(1)),
            (
                1,
                Some(format!("error format.machine-invalid {path}:1 -").as_str())
            ),
            "{command}"
        );
        assert_eq!(
            fs::read_to_string(scratch.0.join(&path)).expect("the file"),
            invalid
        );
    }
}

#[test]
fn fmt_writes_through_the_journal_and_names_each_file() {
    let scratch = Scratch::new(&[
        ("app/package.nan", MANIFEST),
        ("app/app.nan", "//! Root.\npub const  MAX: u32 = 1\n"),
    ]);
    let run = run_in(&scratch.0, "fmt");
    assert_eq!(
        (run.status, run.output.as_str()),
        (
            0,
            "ok fmt .: files 1, errors 0, incomplete 0\nwrote app/app.nan\nok fmt .: files 1, errors 0, incomplete 0\n"
        )
    );
    assert_eq!(
        fs::read_to_string(scratch.0.join("app/app.nan")).expect("read the file"),
        "//! Root.\n\npub const MAX: u32 = 1\n"
    );
    assert!(!scratch.0.join(".nan/journal").exists());
}

#[test]
fn an_internal_error_writes_a_reproducer() {
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), (".nan/repro/1/command", "")]);
    let line = args("check app");
    let invocation = read(&line).expect("a check command line");
    let trace = Trace {
        root: Some(scratch.0.clone()),
        scope: Some("app".to_owned()),
        read: vec!["app/package.nan".to_owned()],
    };
    let output = internal_error(
        &invocation,
        &line,
        &trace,
        "panic at nan/src/check.rs:7\nno type",
    )
    .render(&invocation.format);
    assert_eq!(
        output,
        "internal-error check app: records 1\ninternal internal.invariant - -\n    invariant panic at nan/src/check.rs:7\n        no type\n    reproducer .nan/repro/2\ninternal-error check app: records 1\n"
    );
    let reproducer = scratch.0.join(".nan/repro/2");
    assert_eq!(
        fs::read_to_string(reproducer.join("command")).expect("read the command"),
        "check\napp\n"
    );
    assert_eq!(
        fs::read_to_string(reproducer.join("toolchain")).expect("read the hashes"),
        format!("{}\n", toolchain::hash(1).full())
    );
    assert_eq!(
        fs::read_to_string(reproducer.join("app/package.nan")).expect("read the copy"),
        MANIFEST
    );
}

#[test]
fn a_panic_is_described_by_its_location_and_message() {
    let line = line!() + 1;
    let panicked = caught(|| panic!("an item {} has no type", 3)).expect_err("a panic");
    assert_eq!(
        panicked,
        format!("panic at nan/src/command/tests.rs:{line}\nan item 3 has no type")
    );
    assert_eq!(
        shown_path("/home/u/.cargo/registry/src/index/cranelift-codegen-1.0/src/isa/x64.rs"),
        "cranelift-codegen-1.0/src/isa/x64.rs"
    );
}

const HALVES: &str = "//! Root.\n\npub fn half(value: u32) -> u32 {\n    return value / 2\n} half\n\ntest halves for half {\n    expect half(4) == 2\n} halves\n";

#[test]
fn affected_tests_are_those_without_a_pass_of_their_reach() {
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), ("app/app.nan", HALVES)]);
    let verdict = |line: &str| {
        let run = run_in(&scratch.0, line);
        run.output
            .lines()
            .next()
            .expect("a verdict line")
            .to_owned()
    };
    assert_eq!(
        verdict("test"),
        "ok test .: files 0, errors 0, incomplete 0, tests 1, failed 0"
    );
    let unchanged = "ok test . --affected: files 0, errors 0, incomplete 0, tests 0, failed 0";
    assert_eq!(verdict("test --affected"), unchanged);
    fs::write(
        scratch.0.join("app/app.nan"),
        HALVES.replace("/ 2", "/ 2 + 0"),
    )
    .expect("an edit");
    let changed = "ok test . --affected: files 0, errors 0, incomplete 0, tests 1, failed 0";
    assert_eq!(verdict("test --affected"), changed);
}

#[test]
fn a_replay_token_reruns_its_run() {
    let failing = HALVES.replace("half(4) == 2", "half(5) == 3");
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), ("app/app.nan", &failing)]);
    let output = run_in(&scratch.0, "test").output;
    let token = output
        .lines()
        .find_map(|line| line.strip_prefix("    replay "))
        .expect("a replay token");
    let replayed = run_in(&scratch.0, &format!("test --replay {token}"));
    let verdict = format!(
        "failed test --replay {token}: files 0, errors 0, incomplete 0, tests 1, failed 1\n"
    );
    assert!(replayed.output.starts_with(&verdict), "{}", replayed.output);
    assert!(
        replayed
            .output
            .contains("\nfail app::halves app/app.nan:7 x86_64-linux trap.expect\n")
    );
    for wrong in [
        token.replacen("sc/", "hb/", 1),
        token.replacen("/0/", "/00/", 1),
        token.replacen("halves", "thirds", 1),
        token.replacen("x86_64-linux", "x86_64-uefi", 1),
        format!("{token}a"),
    ] {
        let run = run_in(&scratch.0, &format!("test --replay {wrong}"));
        assert!(
            run.output.contains("\nerror test.replay-token - -\n"),
            "{wrong}: {}",
            run.output
        );
    }
}

#[test]
fn a_test_head_names_a_function_and_takes_generated_values() {
    let tests = "\npub const LIMIT: u32 = 4\n\ntest limit for LIMIT {\n    expect LIMIT == 4\n} limit\n\ntest any_half for half (mut value: u32) {\n    expect half(value) <= value\n} any_half\n\ntest view_half for half (values: Slice[u32]) {\n    expect half(values.len().truncate()) <= 4\n} view_half\n\nstruct Pair derives Copy {\n    left: u64\n} Pair\n\nimpl Pair: Generate\n\ntest unknown_function for halve {\n    expect half(2) == 1\n} unknown_function\n\ntest unknown_owner for Pear.left {\n    expect half(2) == 1\n} unknown_owner\n\ntest unknown_member for Pair.right {\n    expect half(2) == 1\n} unknown_member\n";
    let source = format!("{HALVES}{tests}");
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), ("app/app.nan", &source)]);
    let output = run_in(&scratch.0, "check").output;
    for record in [
        "error test.target-kind app/app.nan:13 app::limit",
        "error test.parameter-form app/app.nan:17 app::any_half",
        "error test.parameter-type app/app.nan:21 app::view_half",
        "error test.generate-manual-impl app/app.nan:29 app::impl[app::Pair: core::Generate]",
        "error name.unknown app/app.nan:31 app::unknown_function",
        "error name.unknown app/app.nan:35 app::unknown_owner",
        "error name.unknown app/app.nan:39 app::unknown_member",
    ] {
        assert!(
            output.contains(&format!("\n{record}\n")),
            "{record}: {output}"
        );
    }
}

#[test]
fn a_changed_path_dependency_runs_the_affected_tests_of_a_sync_and_refuses_runs_once_broken() {
    let dial = |notch: &str| {
        format!(
            "//! Dials.\n\n/// The notch.\npub fn notch() -> u32 {{\n    return {notch}\n}} notch\n"
        )
    };
    let scratch = Scratch::new(&[
        (
            "dial/package.nan",
            "//! Dials.\n\npackage dial {\n    language 1\n    targets any\n} dial\n",
        ),
        ("dial/dial.nan", &dial("7")),
        (
            "app/package.nan",
            "//! Apps.\n\npackage app {\n    language 1\n    targets any\n    dep dial \"../dial\"\n} app\n",
        ),
        (
            "app/app.nan",
            "//! Apps.\n\n/// The notch.\npub fn notch() -> u32 {\n    return dial::notch()\n} notch\n\ntest seventh for notch {\n    expect notch() == 7\n} seventh\n",
        ),
    ]);
    let dir = &scratch.0;
    run_in(&dir.join("app"), "dep sync");
    fs::write(dir.join("dial/dial.nan"), dial("8")).expect("a changed dial");
    let synced = run_in(&dir.join("app"), "dep sync").output;
    for record in [
        "error dep.unresolved app/package.nan:3 app",
        "fail app::seventh app/app.nan:8 x86_64-linux trap.expect",
    ] {
        assert!(
            synced.contains(&format!("\n{record}\n")),
            "{record}: {synced}"
        );
    }
    assert!(synced.contains(" errors 1, "), "{synced}");
    fs::write(dir.join("dial/dial.nan"), dial("true")).expect("a broken dial");
    let tested = run_in(dir, "test app").output;
    assert!(
        tested.contains("\nerror type.mismatch dial/dial.nan:5 dial::notch\n"),
        "{tested}"
    );
}

#[test]
fn a_path_source_outside_the_workspace_is_unresolved_on_its_directive() {
    let scratch = Scratch::new(&[
        (
            "ws/dial/package.nan",
            "//! Dials.\n\npackage dial {\n    language 1\n    targets any\n} dial\n",
        ),
        (
            "other/app/package.nan",
            "//! Apps.\n\npackage app {\n    language 1\n    targets any\n    dep dial \"../../ws/dial\"\n} app\n",
        ),
    ]);
    let synced = run_in(&scratch.0.join("other"), "dep sync app").output;
    assert!(
        synced.contains(
            "\nerror dep.unresolved app/package.nan:6 app\n        dep dial \"../../ws/dial\"\n    because note - - ../ws/dial\n"
        ),
        "{synced}"
    );
}

#[test]
fn a_test_reaching_a_rejected_item_reports_its_errors_and_runs_nothing() {
    let broken = HALVES.replace("value / 2", "value / true");
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), ("app/app.nan", &broken)]);
    let run = run_in(&scratch.0, "test app::halves");
    assert!(
        run.output.starts_with(
            "failed test app::halves: files 0, errors 1, incomplete 0, tests 0, failed 0\nerror type.mismatch app/app.nan:4 app::half\n"
        ),
        "{}",
        run.output
    );
}

#[test]
fn a_test_reaching_an_abandoned_method_or_type_reports_its_syntax_failure_and_runs_nothing() {
    let source = "//! Root.\n\nstruct Level {\n    held: u32\n} Level\n\nfn Level.half(self) -> u32 {\n    let = 2\n} Level.half\n\nfn half(held: u32) -> u32 = Level(held: held).half()\n\ntest halves for half {\n    expect half(4) == 2\n} halves\n";
    let unit = "//! Marks.\n\npkg struct Mark derives Eq {\n    held u32\n} Mark\n\npkg fn held(mark: Mark) -> bool = true\n\ntest any_mark_is_held for held (mark: Mark) {\n    expect held(mark)\n} any_mark_is_held\n";
    let scratch = Scratch::new(&[
        ("app/package.nan", MANIFEST),
        ("app/app.nan", source),
        ("app/marks/marks.nan", unit),
    ]);
    for (test, record) in [
        ("app::halves", "error syntax.unexpected-token app/app.nan:8"),
        (
            "app::marks::any_mark_is_held",
            "error syntax.unexpected-token app/marks/marks.nan:4",
        ),
    ] {
        let run = run_in(&scratch.0, &format!("test {test}"));
        assert_eq!(records(&run.output), [record], "{}", run.output);
    }
}

#[test]
fn a_test_prints_the_errors_it_reaches_among_those_of_its_scope_by_line() {
    let broken = HALVES
        .replace("value / 2", "value / true")
        .replace("== 2", "== todo \"more\"");
    let scratch = Scratch::new(&[("app/package.nan", MANIFEST), ("app/app.nan", &broken)]);
    let run = run_in(&scratch.0, "test app::halves");
    assert_eq!(
        records(&run.output),
        [
            "error type.mismatch app/app.nan:4",
            "incomplete todo.hole app/app.nan:8"
        ]
    );
}

#[test]
fn a_final_link_root_syncs_under_its_approvals_and_names_the_widening_left_to_approve() {
    let length = "//! Lengths.\n\n/// A length.\npub fn length(count: u32, alloc: mem::Alloc) -> u32 {\n    var bytes = mem::List[u8].empty(alloc)\n    mut bytes.push(1)\n    return count + u32.truncate(bytes.len())\n} length\n";
    let main = |logged: &str| {
        format!(
            "//! Entry of the app.\n\nfn main(take world: host::World) -> u8 fails task::Cancelled uses wait {{\n{logged}    return u8.truncate(lib::length(2, alloc: world.alloc))\n}} main\n"
        )
    };
    let scratch = Scratch::new(&[
        (
            "lib/package.nan",
            "//! Lengths.\n\npackage lib {\n    language 1\n    targets any\n} lib\n",
        ),
        ("lib/lib.nan", length),
        (
            "app/package.nan",
            "//! Apps.\n\npackage app {\n    language 1\n    targets x86_64-linux\n    entry main\n    dep lib \"../lib\"\n} app\n",
        ),
        ("app/app.nan", &main("")),
    ]);
    let dir = &scratch.0;
    let verdict = |line: &str| {
        let run = run_in(dir, line);
        run.output.lines().next().expect("a verdict").to_owned()
    };
    assert_eq!(
        verdict("dep sync app"),
        "ok dep sync app: files 1, errors 0, incomplete 0"
    );
    assert_eq!(
        verdict("dep sync app"),
        "ok dep sync app: files 0, errors 0, incomplete 0"
    );
    let logged = "\n/// Logs a length.\npub fn logged(log: sys::Log, count: u32) {\n    log.info(\"length\", value: count)\n} logged\n";
    fs::write(dir.join("lib/lib.nan"), format!("{length}{logged}")).expect("a widened lib");
    fs::write(
        dir.join("app/app.nan"),
        main("    lib::logged(world.log, count: 1)\n"),
    )
    .expect("an app logging");
    let synced = run_in(dir, "dep sync app").output;
    assert!(
        synced.contains(" additive\n    widening capability \"sys::Log\"\nerror authority.widening-unapproved app/package.nan:3 app\n    package app {\n    because command - - nan dep approve app\n    because note - - lib capability \"sys::Log\"\nwrote app/.nan/lock.nan\n"),
        "{synced}"
    );
    assert_eq!(
        verdict("dep approve app"),
        "ok dep approve app: files 1, errors 0, incomplete 0"
    );
    assert_eq!(
        verdict("dep sync app"),
        "ok dep sync app: files 0, errors 0, incomplete 0"
    );
}

#[test]
fn a_sync_names_the_epoch_bumps_of_each_release_it_locks() {
    let mean = |body: &str| {
        format!(
            "//! Totals of samples.\n\n/// The mean.\npub fn mean(total: u64, count: u64) -> u64 {{\n    return {body}\n}} mean\n"
        )
    };
    let scratch = Scratch::new(&[
        (
            "meter/package.nan",
            "//! Running totals.\n\npackage meter {\n    language 1\n    targets any\n} meter\n",
        ),
        ("meter/meter.nan", &mean("total / count.max(1)")),
        (
            "app/package.nan",
            "//! Apps.\n\npackage app {\n    language 1\n    targets x86_64-linux\n    entry main\n    dep meter \"meter\"\n} app\n",
        ),
        (
            "app/app.nan",
            "//! Entry of the app.\n\nfn main(take world: host::World) fails task::Cancelled uses wait {\n    world.log.info(\"mean\", value: meter::mean(7, count: 2))\n} main\n",
        ),
    ]);
    let dir = &scratch.0;
    for line in ["api update meter", "publish --local meter", "dep sync app"] {
        assert_eq!(run_in(dir, line).status, 0, "{line}");
    }
    fs::write(
        dir.join("meter/meter.nan"),
        mean("(total + count.max(1) / 2) / count.max(1)"),
    )
    .expect("a rounding mean");
    for line in [
        "api update meter",
        "publish --local meter --breaking meter::mean rounds",
    ] {
        assert_eq!(run_in(dir, line).status, 0, "{line}");
    }
    let synced = run_in(dir, "dep sync app").output;
    assert!(
        synced.contains(" breaking\n    epoch meter::mean 1\nerror dep.epoch-unapproved "),
        "{synced}"
    );
}

#[test]
fn a_command_without_a_current_directory_is_an_internal_error_naming_it() {
    let run = without_directory(&args("check app"));
    assert_eq!(
        (run.output.as_str(), run.status),
        (
            "internal-error check app: records 1\ninternal internal.invariant - -\n    invariant the current directory does not read\ninternal-error check app: records 1\n",
            3
        )
    );
}

/// A workspace of `meter` and `app`, which depends on it by path, with the lock of `app`.
fn meter_and_app() -> Scratch {
    let meter = "//! A package.\n\npackage meter {\n    language 1\n    targets any\n} meter\n";
    let app = "//! A package.\n\npackage app {\n    language 1\n    targets any\n    dep meter \"../meter\"\n} app\n";
    let scratch = Scratch::new(&[
        ("meter/package.nan", meter),
        (
            "meter/meter.nan",
            "//! Meters.\n\n/// One.\npub fn one() -> u32 = 1\n",
        ),
        ("app/package.nan", app),
        (
            "app/app.nan",
            "//! Apps.\n\n/// Two.\npub fn two() -> u32 = meter::one() + 1\n",
        ),
    ]);
    assert_eq!(run_in(&scratch.0, "dep sync app").status, 0);
    scratch
}

#[test]
fn a_sync_classes_each_new_path_release_against_the_locked_one() {
    let scratch = meter_and_app();
    let synced = |meter: &str| {
        fs::write(scratch.0.join("meter/meter.nan"), meter).expect("write meter");
        let output = run_in(&scratch.0, "dep sync app").output;
        let record = output
            .lines()
            .find(|line| line.starts_with("release meter "));
        record
            .and_then(|line| line.rsplit(' ').next())
            .map(str::to_owned)
    };
    let changed =
        "//! Meters.\n\n/// One.\npub fn one() -> u64 = 1\n\n/// Two.\npub fn two() -> u32 = 2\n";
    assert_eq!(
        synced("//! Meters.\n\n/// One.\npub fn one() -> u64 = 1\n").as_deref(),
        Some("breaking")
    );
    assert_eq!(synced(changed).as_deref(), Some("additive"));
    assert_eq!(
        synced(&format!("{changed}\npkg const THREE: u32 = 3\n")).as_deref(),
        Some("identical")
    );
}

/// The code and location of each diagnostic record of an output.
pub(super) fn records(output: &str) -> Vec<String> {
    (output.lines())
        .filter(|line| line.starts_with("error ") || line.starts_with("incomplete "))
        .map(|line| line.split(' ').take(3).collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn a_locked_release_neither_its_path_nor_the_store_holds_is_missing() {
    let scratch = meter_and_app();
    fs::remove_dir_all(crate::workspace::tests::home().join(".nan/store")).expect("the store");
    fs::remove_dir_all(scratch.0.join("meter")).expect("meter");
    let checked = run_in(&scratch.0, "check app");
    assert_eq!(
        records(&checked.output),
        ["error dep.release-missing app/package.nan:6"]
    );
}

#[test]
fn a_package_its_own_closure_holds_closes_a_cycle() {
    let scratch = meter_and_app();
    let path = scratch.0.join("app/.nan/lock.nan");
    let Ok(mut lock) = crate::machine::lock::Lock::read(&fs::read(&path).expect("the lock")) else {
        panic!("an invalid lock");
    };
    let mut own = lock.deps[0].clone();
    own.package = "app".to_owned();
    own.alias = None;
    own.source = ".".to_owned();
    lock.deps.insert(0, own);
    fs::write(&path, lock.bytes().expect("a lock")).expect("write the lock");
    let meter = "//! A package.\n\npackage meter {\n    language 1\n    targets any\n    dep app \"../app\"\n} meter\n";
    fs::write(scratch.0.join("meter/package.nan"), meter).expect("write the manifest");
    let checked = run_in(&scratch.0, "check app");
    assert!(
        records(&checked.output).contains(&"error dep.cycle app/package.nan:6".to_owned()),
        "{}",
        checked.output
    );
}

#[test]
fn a_user_directory_others_may_write_is_exposed() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = meter_and_app();
    let user = crate::workspace::tests::home().join(".nan");
    let mode = |mode| fs::set_permissions(&user, fs::Permissions::from_mode(mode));
    mode(0o777).expect("open the user directory");
    let synced = run_in(&scratch.0, "dep sync app");
    mode(0o700).expect("close the user directory");
    assert_eq!(
        records(&synced.output),
        ["error build.cache-exposed ~/.nan"]
    );
}

#[test]
fn a_path_rewrite_to_another_interface_form_does_not_preserve() {
    let meter = "//! A package.\n\npackage meter {\n    language 1\n    targets any\n} meter\n";
    let scratch = Scratch::new(&[
        ("meter/package.nan", meter),
        (
            "meter/meter.nan",
            "//! Meters.\n\n/// The mean.\npub fn mean(x: u32) -> u32 = x\n",
        ),
    ]);
    let publish = || {
        assert_eq!(run_in(&scratch.0, "api update meter").status, 0);
        run_in(&scratch.0, "publish --local meter")
    };
    assert_eq!(publish().status, 0);
    let retired = "//! Meters.\n\n/// The average.\npub fn average(x: u64) -> u64 = x\n\nretired mean => average preserves\n";
    fs::write(scratch.0.join("meter/meter.nan"), retired).expect("write the source");
    assert_eq!(
        records(&publish().output),
        ["error retired.not-preserved meter/meter.nan:6"]
    );
}
