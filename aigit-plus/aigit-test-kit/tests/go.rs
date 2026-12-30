//! 检查其他包用的 build_bin 和直接调用的 cargo_bin! 是否选中同一个 Go 入口。
#[test]
fn go_entry_is_available_to_other_packages() {
    let path = std::path::Path::new(aigit_test_kit::cargo_bin!("aigit-files"));
    let built = aigit_test_kit::build_bin(path, "aigit-files", "aigit-files");
    assert_eq!(built, path);
    let out = std::process::Command::new(built)
        .args(["settings", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["settings"][0]["key"], "aigit-setup.files.enabled");
}
