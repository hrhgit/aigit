use super::*;

#[derive(Debug, PartialEq)]
struct Kinds {
    on_pass: Vec<String>,
    on_fail: Option<String>,
}

// Keep the original command-classification tests independent of scope keys.
fn kinds(result: Option<CheckRun>) -> Option<Kinds> {
    let check = result?;
    let mut on_pass = vec![];
    for key in &check.scopes {
        let kind = key
            .split(" #")
            .next()?
            .split(" -p ")
            .next()?
            .trim_end_matches(" --workspace")
            .to_owned();
        if !on_pass.contains(&kind) {
            on_pass.push(kind);
        }
    }
    let on_fail = check.failure_proven.then(|| on_pass[0].clone());
    Some(Kinds { on_pass, on_fail })
}

fn analyze(command: &str, extra: &[String]) -> Option<Kinds> {
    kinds(analyze_lazy(command, || extra))
}

fn run(on_pass: &[&str], on_fail: Option<&str>) -> Option<Kinds> {
    Some(Kinds {
        on_pass: on_pass.iter().map(|s| s.to_string()).collect(),
        on_fail: on_fail.map(str::to_owned),
    })
}

#[test]
fn queue_preserves_shell_source_and_existing_scope() {
    let checks = [
        "lake build".to_owned(),
        "cargo-nextest nextest run".to_owned(),
    ];
    for (prefix, body) in [
        ("", "cargo test -p a -- --nocapture"),
        (
            "  AIGIT_NO_LIB=1\t",
            "cargo nextest run -E 'test(foo | bar)'",
        ),
        ("", "cargo-nextest nextest run --workspace --profile ci"),
        ("RUSTFLAGS=\"-D warnings\" ", "cargo build --release"),
        ("env FOO='two words' ", "cargo check --workspace"),
        ("", "cargo clippy -- -D warnings"),
        ("", "pytest -k 'a && b'"),
        ("", "python -m pytest -q"),
        ("", "python3 -m pytest 'tests/a b.py'"),
        ("", "npm test -- --runInBand"),
        ("", "npm run build -- --mode=dev"),
        ("", "go test -run '^TestFoo$' ./..."),
        ("", "lake build Foo"),
        ("", "pnpm test foo\\ "),
    ] {
        let original = format!("{prefix}{body}");
        let queued = queued_command(&original).unwrap();
        assert_eq!(queued, format!("{prefix}aigit run -- {body}"));
        assert_eq!(queued_command(&queued), None);
        let check = analyze_lazy(&original, || &checks).unwrap();
        assert_eq!(analyze_lazy(&queued, || &checks), Some(check));
    }
    assert!(analyze_lazy("aigit run -- lake build", || &[]).is_none());
    assert!(analyze_lazy("aigit run -- cargo-nextest nextest run", || &[]).is_none());
}

#[test]
fn queue_leaves_other_or_ambiguous_commands_alone() {
    for command in [
        "echo 'cargo test'",
        "git status",
        "cargo fmt",
        "cargo nextest list",
        "cargo-nextest nextest list",
        "cargo test --help",
        "npm test:unit",
        "python app.py",
        "go testdata",
        "lake env cargo test",
        "aigit test local",
        "aigit-run -- cargo build",
        "sh -c 'cargo test'",
        "timeout 60 cargo check",
        "time cargo test",
        "cd sub && cargo test",
        "cargo build && cargo test",
        "cargo test; pwd",
        "cargo test\nwhoami",
        "cargo test | tail",
        "cargo test > log",
        "cargo test &",
        "cargo test -- \"$(echo hi)\"",
        "cargo check 'oops",
        "pytest # comment",
        "env -C sub go test",
        "env -i cargo build",
        "env VAR=$words cargo check",
        "PATH=/other cargo test",
        "TMPDIR=/tmp cargo test",
        "AIGIT_RUN_PARENT=x cargo test",
    ] {
        assert_eq!(queued_command(command), None, "{command}");
    }
}

#[test]
fn only_delegate_holds_when_aigit_run_owns_the_work() {
    for command in [
        "aigit run -- cargo test",
        "cd ../work && env FOO=1 aigit-run -- cargo test",
        "cd ../work; aigit run -- cargo test 2>&1",
        "cd ../work && aigit -C sub run --needs one -- cargo build",
        "aigit-run --json -- make",
        "aigit -C ../work test compare --baseline result.json --input src/main.rs -- cargo test",
    ] {
        assert!(holds_itself(command), "{command}");
    }
    for command in [
        "echo 'aigit run -- cargo test'",
        "cargo build && aigit run -- cargo test",
        "aigit run jobs --recent 10",
        "cargo build; aigit run -- cargo test",
        "aigit run -- cargo test && cargo build",
    ] {
        assert!(!holds_itself(command), "{command}");
    }
}

#[test]
fn check_scopes_respect_args_locations_and_aigit_run() {
    let scopes = |cmd| analyze_lazy(cmd, || &[]).unwrap().scopes;
    let a = scopes("cargo test -p a");
    assert_eq!(a, scopes("aigit run -- cargo test --package a"));
    assert_eq!(a, scopes("aigit --json run -- cargo test -p a"));
    assert_eq!(a, scopes("aigit run --full 'why not' -- cargo test -p a"));
    assert_eq!(
        a,
        scopes("aigit-run --json --full='why not' -- cargo test -p a")
    );
    for cmd in [
        "cargo test -p b",
        "cargo test --features x -p a",
        "cargo test -p a test_one",
        "cd sub && cargo test -p a",
        "cd sub; cargo test -p a",
        "aigit -C sub run -- cargo test -p a",
        "cargo test -p a --no-run",
        "env -C sub cargo test -p a",
    ] {
        assert_ne!(a, scopes(cmd), "{cmd}");
    }
    assert_eq!(
        scopes("cargo test -p a -p b"),
        scopes("cargo test -p a && cargo test -p b")
    );
    assert!(analyze("aigit test local --plan", &[]).is_none());
    assert!(analyze("aigit run -- echo cargo test", &[]).is_none());
    assert!(analyze("aigit run -- sh -c 'cargo test'", &[]).is_none());
}

#[test]
fn recognizes_single_and_repeated_checks_with_env_wrappers_and_redirs() {
    for (cmd, expected) in [
        ("cargo test", run(&["cargo test"], Some("cargo test"))),
        (
            "RUST_LOG=debug cargo test --workspace",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "RUSTFLAGS=\"-D warnings\" cargo clippy --all-targets",
            run(&["cargo clippy"], Some("cargo clippy")),
        ),
        (
            "CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-/tmp/t} cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "env -u AIGIT_AGENT CARGO_NET_OFFLINE=true cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "env -i -C sub FOO=1 cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "env --chdir=sub --unset=AIGIT_AGENT cargo clippy",
            run(&["cargo clippy"], Some("cargo clippy")),
        ),
        (
            "cargo test &>/tmp/out.log",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "2>&1 </dev/null cargo test > /tmp/out.log",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "timeout 60 cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "timeout 60 env VAR=1 cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "timeout -s KILL -k 5 60 cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "env FOO=1 timeout --signal=KILL 30 cargo check",
            run(&["cargo check"], Some("cargo check")),
        ),
        (
            "nice -n 10 time -p command -- cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        ("exec cargo test", run(&["cargo test"], Some("cargo test"))),
        (
            "cargo test -p a && cargo test -p b",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "cargo test -- --nocapture; cargo check",
            run(&["cargo check"], Some("cargo check")),
        ),
        (
            "export RUST_LOG=debug; cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "cd sub; cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "FOO=\"a && cargo clippy\" cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "FOO=\"中文 && cargo clippy\" cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "echo ok >$(mktemp); cargo test",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "cargo test # && cargo clippy",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "cargo test\n# trailing comment",
            run(&["cargo test"], Some("cargo test")),
        ),
        (
            "cargo test foo#bar",
            run(&["cargo test"], Some("cargo test")),
        ),
    ] {
        assert_eq!(analyze(cmd, &[]), expected, "unexpected result for: {cmd}");
    }
}

#[test]
fn recognizes_compound_and_chains_symmetrically_with_ambiguous_failure() {
    for (cmd, expected_pass) in [
        (
            "cargo test && cargo clippy",
            &["cargo test", "cargo clippy"][..],
        ),
        (
            "cargo clippy && cargo test",
            &["cargo clippy", "cargo test"][..],
        ),
        (
            "cargo test && cargo clippy && cargo test",
            &["cargo test", "cargo clippy"][..],
        ),
        ("cd sub && cargo test 2>&1", &["cargo test"][..]),
        (
            "cd \"dir with spaces\" && RUST_LOG=info cargo test && cargo clippy",
            &["cargo test", "cargo clippy"][..],
        ),
        (
            "export CARGO_NET_OFFLINE=true\ncargo test && cargo clippy",
            &["cargo test", "cargo clippy"][..],
        ),
        (
            "cargo test \\\n&& cargo clippy",
            &["cargo test", "cargo clippy"][..],
        ),
        ("cargo test 2>&1 && echo done", &["cargo test"][..]),
        ("echo 'foo || bar' && cargo clippy", &["cargo clippy"][..]),
        ("echo 'foo\\' && cargo test", &["cargo test"][..]),
        ("echo \"a & b | c\" && cargo test", &["cargo test"][..]),
        ("cargo fmt && cargo test", &["cargo test"][..]),
        (
            "cargo test && cargo clippy && echo ok",
            &["cargo test", "cargo clippy"][..],
        ),
        ("FOO=1 && cargo test", &["cargo test"][..]),
        ("set -e; cargo test; cargo clippy", &["cargo clippy"][..]),
        ("set -euo pipefail\ncargo test", &["cargo test"][..]),
        ("set -o errexit; cargo clippy", &["cargo clippy"][..]),
    ] {
        assert_eq!(
            analyze(cmd, &[]),
            run(expected_pass, None),
            "expected pass={expected_pass:?}, on_fail=None for: {cmd}"
        );
    }
    // Order-equivalence: both orders yield the same proved set and ambiguous failure.
    let a = analyze("cargo test && cargo clippy", &[]).unwrap();
    let b = analyze("cargo clippy && cargo test", &[]).unwrap();
    assert_eq!(a.on_fail, None);
    assert_eq!(b.on_fail, None);
    let mut sa = a.on_pass;
    let mut sb = b.on_pass;
    sa.sort();
    sb.sort();
    assert_eq!(sa, sb);
}

#[test]
fn rejects_background_pipes_conditionals_quotes_subshells_and_bad_syntax() {
    for cmd in [
        "cargo test &",
        "cargo test >/dev/null 2>&1 &",
        "cd . && cargo test &",
        "cargo test & ",
        "cargo test && echo ok &",
        "cargo test & cargo clippy",
        "sleep 1 & cargo test",
        "cargo test 2>&1 | tail -20",
        "cargo test |& tee out.log",
        "cargo test | tail -20 && cargo clippy",
        "cargo test && cargo clippy | tail -20",
        "cargo test || true",
        "cargo test && cargo clippy || true",
        "true || cargo test",
        "cargo test || cargo clippy",
        "cargo test; echo after",
        "cargo test && cargo clippy; echo after",
        "echo \"a; cargo test\"",
        "echo 'a; cargo test'",
        "echo \"cargo test && cargo clippy\"",
        "echo \"foo\\\" && cargo test\"",
        "echo a\\; cargo test",
        "echo a\\&\\& cargo test",
        "sh -c \"cargo test && cargo clippy\"",
        "\"cargo test\"",
        "\"FOO=1\" cargo test",
        "echo ok # && cargo test",
        "echo ok # ; cargo test",
        "# cargo test",
        "! cargo test",
        "! cargo test && cargo clippy",
        "(cargo test && cargo clippy)",
        "cargo test && (cargo clippy)",
        "true || (echo a; cargo test )",
        "false && (echo a; cargo test )",
        "echo $(echo a; cargo test )",
        "echo \"$(echo \"a\"; cargo test )\"",
        "echo `echo a; cargo test `",
        "{ cargo test; }",
        "true || { echo a; cargo test ; }",
        "if false; then cargo test; fi",
        "if false; then\ncargo test",
        "for x in 1; do cargo test; done",
        "while false; do cargo test; done",
        "case x in y) cargo test ;; esac",
        "exit 0; cargo test",
        "exit 0 && cargo test",
        "true && exit 0; cargo test",
        "exec true; cargo test",
        "exec cargo test && cargo clippy",
        "command -v cargo test",
        "env -S \"cargo test\"",
        "nohup cargo test",
        "cargo test &&",
        "&& cargo test",
        "; cargo test",
        "cargo test >",
        "cargo test \"unclosed",
        "cat <<EOF\ncargo test\nEOF",
    ] {
        assert_eq!(analyze(cmd, &[]), None, "must NOT be check: {cmd}");
    }
}

#[test]
fn lazy_extra_only_evaluated_when_builtin_misses() {
    let mut called = false;
    assert_eq!(
        kinds(analyze_lazy("cargo test && cargo clippy", || {
            called = true;
            &[]
        })),
        run(&["cargo test", "cargo clippy"], None)
    );
    assert!(!called, "all built-in matches must not evaluate extra");

    let extra = vec!["./run-checks".to_string(), "./run-checks lint".to_string()];
    assert_eq!(
        kinds(analyze_lazy("./run-checks --fast", || {
            called = true;
            &extra
        })),
        run(&["./run-checks"], Some("./run-checks"))
    );
    assert!(called);
    assert_eq!(
        analyze("cargo test && ./run-checks lint --strict", &extra),
        run(&["cargo test", "./run-checks lint"], None)
    );
}

#[test]
fn public_test_reports_cannot_be_configured_as_foreground_verification() {
    let extra = ["aigit".into(), "aigit-test".into()];
    for command in [
        "aigit test fast --commit abc --block @all",
        "aigit --json test run",
        "aigit-test _review --json",
    ] {
        assert!(is_public_check(command));
        assert!(analyze_lazy(command, || &extra).is_none());
    }
}

#[test]
fn a_narrowed_command_takes_the_place_of_the_one_asked_for() {
    let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
    let asked = words("cargo test --workspace");
    let ran = words("cargo test -p a -- x*");
    for (command, expected) in [
        (
            "A=1 aigit run -- cargo test --workspace 2>&1",
            Some("A=1 aigit run -- cargo test -p a -- 'x*' 2>&1"),
        ),
        (
            "cd . && cargo test '--workspace'; pwd",
            Some("cd . && cargo test -p a -- 'x*'; pwd"),
        ),
        ("aigit run -- cargo test --workspace -q", None),
        ("cargo test --workspace && cargo test --workspace", None),
    ] {
        assert_eq!(
            with_words_replaced(command, &asked, &ran).as_deref(),
            expected
        );
    }
}

#[test]
fn a_run_of_more_packages_answers_for_each_of_them() {
    let scopes = |command: &str| analyze_lazy(command, || &[]).unwrap().scopes;
    let one = scopes("cargo test -p a --offline");
    let both = scopes("cargo test -p a -p b --offline");
    assert_eq!((one.len(), both.len()), (1, 2));
    assert!(both.contains(&one[0]));
    assert!(!scopes("cargo test -p a").contains(&one[0]));
    assert!(!covers("cargo test --workspace", &one[0]));
}

#[test]
fn the_command_given_to_aigit_run_keeps_its_own_bytes() {
    for (command, inner) in [
        (
            "aigit run -- cargo  check 'a b' 2>&1",
            "cargo  check 'a b' 2>&1",
        ),
        (" aigit-run --json -- sh x.sh ", "sh x.sh"),
        ("aigit run --full 'a -- b' -- cargo test", "cargo test"),
        ("aigit run --full='why' --json -- cargo test", "cargo test"),
    ] {
        assert_eq!(without_run(command), inner, "{command}");
    }
    for command in [
        "cargo check",
        "aigit -C sub run -- cargo check",
        "A=1 aigit run -- cargo check",
        "aigit run --timeout 5 -- cargo check",
        "aigit run jobs",
        "aigit test run",
    ] {
        assert_eq!(without_run(command), command);
    }
}
