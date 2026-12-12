use super::*;

fn analyze<'a>(command: &str, extra: &'a [String]) -> Option<CheckRun<'a>> {
    analyze_lazy(command, || extra)
}

fn run<'a>(on_pass: &[&'a str], on_fail: Option<&'a str>) -> Option<CheckRun<'a>> {
    Some(CheckRun {
        on_pass: on_pass.to_vec(),
        on_fail,
    })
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
        analyze_lazy("cargo test && cargo clippy", || {
            called = true;
            &[]
        }),
        run(&["cargo test", "cargo clippy"], None)
    );
    assert!(!called, "all built-in matches must not evaluate extra");

    let extra = vec!["./run-checks".to_string(), "./run-checks lint".to_string()];
    assert_eq!(
        analyze_lazy("./run-checks --fast", || {
            called = true;
            &extra
        }),
        run(&["./run-checks"], Some("./run-checks"))
    );
    assert!(called);
    assert_eq!(
        analyze("cargo test && ./run-checks lint --strict", &extra),
        run(&["cargo test", "./run-checks lint"], None)
    );
    assert_eq!(
        is_check("cargo test && ./run-checks lint --strict", &extra),
        Some("./run-checks lint")
    );
}
