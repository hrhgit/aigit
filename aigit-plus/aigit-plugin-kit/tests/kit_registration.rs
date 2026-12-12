//! `aigit_plugin_kit::registration` 在真实 git 仓库里核对插件点、git 配置、属性文件与公共目录文件。

use aigit_plugin_kit::aigit::{
    Point, RegistrationItem, RegistrationSpec, check_points, check_registration,
};
use aigit_plugin_kit::git::{Git, command, output};
use std::fs;

#[test]
fn check_registration_verifies_points_config_attributes_and_common_files() {
    let tmp = std::env::temp_dir().join(format!(
        "aigit-kit-reg-check-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let run_git = |args: &[&str]| {
        let mut cmd = command(&tmp);
        cmd.args(args);
        let out = output(&mut cmd, None).unwrap();
        assert_eq!(out.code, 0, "git {args:?} failed: {}", out.stderr);
    };
    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["config", "user.email", "test@example.com"]);
    fs::write(tmp.join("f.txt"), "hello\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-q", "-m", "init"]);

    let git = Git::discover(&tmp, false).unwrap();
    let merge_target = [
        RegistrationItem::ConfigEquals {
            key: "merge.default",
            value: "aigit-mergedriver",
        },
        RegistrationItem::GitAttr("merge=aigit-mergedriver"),
    ];
    let items = [
        RegistrationItem::Point(Point::Status),
        RegistrationItem::ConfigNonEmpty("merge.aigit-mergedriver.driver"),
        RegistrationItem::AnyOf {
            label: "merge.default 或 .gitattributes / info/attributes 中的 merge=aigit-mergedriver",
            options: &merge_target,
        },
    ];
    let spec = RegistrationSpec {
        plugin: "mergedriver",
        items: &items,
        fix: "aigit mergedriver install",
    };

    // 1. 什么都没配：全缺。
    let r0 = check_registration(&git, &spec).unwrap();
    assert!(!r0.complete && !r0.any);
    assert_eq!(r0.missing.len(), 3);

    // 2. 只有 driver 和 merge.default，少了 aigit.status（模拟 aigit plugin remove mergedriver）。
    run_git(&["config", "merge.aigit-mergedriver.driver", "cmd %O %A %B"]);
    run_git(&["config", "merge.default", "aigit-mergedriver"]);
    let r1 = check_registration(&git, &spec).unwrap();
    assert!(!r1.complete && r1.any);
    assert_eq!(r1.missing, vec!["aigit.status"]);

    // 3. 补上 aigit.status：全部到位。
    run_git(&["config", "--add", "aigit.status", "mergedriver"]);
    let r2 = check_registration(&git, &spec).unwrap();
    assert!(r2.complete && r2.missing.is_empty());

    // 4. 去掉 merge.default，改为在子目录 .gitattributes 启用：仍全部到位。
    run_git(&["config", "--unset", "merge.default"]);
    let r3 = check_registration(&git, &spec).unwrap();
    assert!(!r3.complete && r3.any);
    assert_eq!(r3.missing.len(), 1);
    assert!(r3.missing[0].contains("merge.default"));

    fs::create_dir_all(tmp.join("sub")).unwrap();
    fs::write(
        tmp.join("sub/.gitattributes"),
        "*.txt merge=aigit-mergedriver\n",
    )
    .unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-q", "-m", "attrs"]);
    let r4 = check_registration(&git, &spec).unwrap();
    assert!(r4.complete && r4.missing.is_empty(), "{r4:?}");

    // 5. `check_points` 核对双点插件：只写 onEvent 时报缺 aigit.status。
    run_git(&["config", "--add", "aigit.onEvent", "demo"]);
    let p1 = check_points(
        &git,
        "demo",
        &[Point::OnEvent, Point::Status],
        "aigit demo install",
    )
    .unwrap();
    assert!(!p1.complete && p1.any);
    assert_eq!(p1.missing, vec!["aigit.status"]);
    run_git(&["config", "--add", "aigit.status", "demo"]);
    let p2 = check_points(
        &git,
        "demo",
        &[Point::OnEvent, Point::Status],
        "aigit demo install",
    )
    .unwrap();
    assert!(p2.complete && p2.missing.is_empty());

    let _ = fs::remove_dir_all(&tmp);
}
