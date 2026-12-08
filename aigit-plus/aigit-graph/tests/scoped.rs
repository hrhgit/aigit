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
