//! 仓库带着 `.aigit/warm` 时，`aigit run` 跑测试默认经它编译，别的命令照原样。
use crate::common::Lab;
use std::fs;

#[test]
fn tests_go_through_the_repository_entry() {
    let lab = Lab::new("warm-entry");
    lab.link_bin(crate::common::aigit_bin(), "aigit");
    let root = lab.repo();
    let used = root.join("used");
    let run = |args: &[&str]| {
        let _ = fs::remove_file(&used);
        let result = lab.aigit_run(&[], args);
        assert_eq!(result.code, 0, "{args:?} {result:?}");
        fs::read_to_string(&used).ok()
    };
    // 没有入口时照原样跑。
    assert_eq!(run(&["cargo", "test", "--help"]), None);
    lab.write(&root, ".aigit/warm", "printf '%s ' \"$@\" > used\n");
    assert_eq!(
        run(&["cargo", "test", "-p", "x y"]).as_deref(),
        Some("cargo test -p x y ")
    );
    assert_eq!(
        run(&["go", "test", "./..."]).as_deref(),
        Some("go test ./... ")
    );
    assert_eq!(run(&["cargo", "--version"]), None);
}
