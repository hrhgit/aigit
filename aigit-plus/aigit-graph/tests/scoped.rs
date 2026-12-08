//! 只在一个包里走的传递依赖（`Graph::transitive_dependencies_in_package`）：
//! 两个包各定义同名的函数，从一个包的测试走下去不会走到另一个包。

mod common;

use aigit_graph::Graph;
use common::Lab;

#[test]
fn walks_only_inside_the_package() {
    let lab = Lab::bare_repo("scoped");
    let repo = lab.repo();
    lab.write(&repo, "Cargo.toml", "[workspace]\n");
    lab.write(&repo, "a/Cargo.toml", "[package]\nname = \"a\"\n");
    lab.write(
        &repo,
        "a/src/lib.rs",
        "pub fn helper() -> i32 {\n    deep()\n}\n",
    );
    lab.write(&repo, "a/src/deep.rs", "pub fn deep() -> i32 {\n    1\n}\n");
    lab.write(
        &repo,
        "a/tests/t.rs",
        "#[test]\nfn t() {\n    helper();\n}\n",
    );
    lab.write(&repo, "b/Cargo.toml", "[package]\nname = \"b\"\n");
    lab.write(
        &repo,
        "b/src/lib.rs",
        "pub fn helper() -> i32 {\n    2\n}\n",
    );
    lab.write(&repo, "tools/x.rs", "pub fn deep() -> i32 {\n    3\n}\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);
    let commit = lab.git(&repo, &["rev-parse", "HEAD"]);
    let g = Graph::build(&lab.graph_repo(), &commit).unwrap();

    let roots = g.package_roots();
    let want: Vec<&str> = vec!["", "a", "b"];
    assert_eq!(roots.iter().map(String::as_str).collect::<Vec<_>>(), want);
    assert_eq!(Graph::package_of(&roots, "a/tests/t.rs"), "a");
    assert_eq!(Graph::package_of(&roots, "tools/x.rs"), "");

    // By name alone, `helper` and `deep` are defined in two packages each.
    let all = g.transitive_dependencies(&["a/tests/t.rs"]);
    assert!(all.contains(&"b/src/lib.rs".to_string()), "{all:?}");
    let inside = g.transitive_dependencies_in_package(&["a/tests/t.rs"]);
    assert_eq!(
        inside,
        ["a/src/deep.rs", "a/src/lib.rs", "a/tests/t.rs"],
        "{inside:?}"
    );
}

#[test]
fn dependencies_and_scoped_walk_do_not_cross_language_families() {
    let lab = Lab::bare_repo("lang-family");
    let repo = lab.repo();
    lab.write(&repo, "Cargo.toml", "[package]\nname = \"mix\"\n");
    lab.write(&repo, "src/lib.rs", "pub fn shared_fn() -> i32 { 1 }\n");
    lab.write(&repo, "src/app.rs", "pub fn call_rs() { shared_fn(); }\n");
    lab.write(&repo, "src/script.py", "def shared_fn():\n    return 2\n");
    lab.write(
        &repo,
        "src/runner.py",
        "def run():\n    return shared_fn()\n",
    );
    lab.write(
        &repo,
        "src/fmt.ts",
        "export function shared_fn(): string { return 'ts'; }\n",
    );
    lab.write(
        &repo,
        "src/view.tsx",
        "export function View() { return shared_fn(); }\n",
    );
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "init"]);
    let commit = lab.git(&repo, &["rev-parse", "HEAD"]);
    let g = Graph::build(&lab.graph_repo(), &commit).unwrap();

    // Rust 只连 Rust，不连 Python / TypeScript。
    assert_eq!(g.dependencies_of("src/app.rs"), vec!["src/lib.rs"]);
    assert_eq!(g.dependents_of("src/lib.rs"), vec!["src/app.rs"]);
    assert_eq!(
        g.transitive_dependencies_in_package(&["src/app.rs"]),
        vec!["src/app.rs", "src/lib.rs"]
    );

    // Python 只连 Python。
    assert_eq!(g.dependencies_of("src/runner.py"), vec!["src/script.py"]);
    assert_eq!(
        g.transitive_dependencies_in_package(&["src/runner.py"]),
        vec!["src/runner.py", "src/script.py"]
    );

    // TypeScript 与 TSX 属于同一家族，互相连通，不连 Rust / Python。
    assert_eq!(g.dependencies_of("src/view.tsx"), vec!["src/fmt.ts"]);
    assert_eq!(g.dependents_of("src/fmt.ts"), vec!["src/view.tsx"]);
    let q = g.query(&[], &["src/view.tsx".into()]);
    let def_paths: Vec<&str> = q.paths[0]
        .defined_in
        .iter()
        .map(|d| d.path.as_str())
        .collect();
    assert_eq!(def_paths, vec!["src/fmt.ts"]);
}
