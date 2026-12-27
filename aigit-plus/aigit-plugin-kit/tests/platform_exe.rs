//! `platform::ExeWatch`、`platform::invoked_exe`、`platform::stderr_is_file` 与同目录 `aigit` 查找测试。

use aigit_plugin_kit::platform::{ExeStatus, ExeWatch, stderr_is_file};
#[cfg(unix)]
use aigit_plugin_kit::platform::{invoked_exe, set_executable};
use std::fs::{self, File};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("aigit-kit-exe-{tag}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn exe_watch_detects_content_changes_and_tolerates_unreadable_or_identical_copy() {
    let root = temp_dir("watch");
    let target = root.join("prog");
    fs::write(&target, b"version-one-content").unwrap();

    let watch = ExeWatch::from_path(target.clone()).expect("capture watch");
    assert_eq!(watch.path(), target);
    assert_eq!(watch.check(), ExeStatus::Same);
    assert!(!watch.has_changed());

    // 换一份同长度但内容完全相同的新文件（换 inode）：摘要一致，不算变。
    let same = root.join("prog.same");
    fs::write(&same, b"version-one-content").unwrap();
    fs::rename(&same, &target).unwrap();
    assert_eq!(watch.check(), ExeStatus::Same);

    // 换一份同长度但内容不同的文件：走摘要比较，检出 Changed。
    let diff_same_len = root.join("prog.v2");
    fs::write(&diff_same_len, b"version-two-content").unwrap();
    fs::rename(&diff_same_len, &target).unwrap();
    assert_eq!(watch.check(), ExeStatus::Changed);
    assert!(watch.has_changed());

    // 换一份不同长度的文件：检出 Changed。
    let diff_len = root.join("prog.v3");
    fs::write(&diff_len, b"version-three-longer-binary").unwrap();
    fs::rename(&diff_len, &target).unwrap();
    assert_eq!(watch.check(), ExeStatus::Changed);

    // 删除文件（读不到）：返回 Unreadable，has_changed 为 false。
    fs::remove_file(&target).unwrap();
    assert_eq!(watch.check(), ExeStatus::Unreadable);
    assert!(!watch.has_changed());

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn exe_watch_follows_current_symlink_switch() {
    use std::os::unix::fs::symlink;

    let root = temp_dir("symlink-switch");
    let v1 = root.join("0.1.0").join("bin");
    let v2 = root.join("0.2.0").join("bin");
    fs::create_dir_all(&v1).unwrap();
    fs::create_dir_all(&v2).unwrap();
    fs::write(v1.join("aigit-multi"), b"binary-v1").unwrap();
    fs::write(v2.join("aigit-multi"), b"binary-v2").unwrap();

    let cur = root.join("current");
    symlink("0.1.0", &cur).unwrap();
    let via_cur = cur.join("bin").join("aigit-multi");

    let watch = ExeWatch::from_path(via_cur.clone()).expect("watch via current");
    assert_eq!(watch.check(), ExeStatus::Same);

    // 原子切换 current -> 0.2.0（0.1.0 仍在盘上，与 install.sh 保持一致）。
    let tmp_link = root.join(".current.tmp");
    symlink("0.2.0", &tmp_link).unwrap();
    fs::rename(&tmp_link, &cur).unwrap();
    assert_eq!(watch.check(), ExeStatus::Changed);

    // 切坏软链（读不到）：返回 Unreadable，不退出。
    let tmp_link2 = root.join(".current.tmp2");
    symlink("missing", &tmp_link2).unwrap();
    fs::rename(&tmp_link2, &cur).unwrap();
    assert_eq!(watch.check(), ExeStatus::Unreadable);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn invoked_exe_preserves_symlink_path_and_sibling_aigit_lookup() {
    use std::os::unix::fs::symlink;

    const CHILD: &str = "AIGIT_KIT_INVOKED_EXE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let expect_exe = PathBuf::from(std::env::var_os("AIGIT_KIT_EXPECT_EXE").unwrap());
        let expect_aigit = PathBuf::from(std::env::var_os("AIGIT_KIT_EXPECT_AIGIT").unwrap());
        assert_eq!(invoked_exe().unwrap(), expect_exe);
        assert_eq!(aigit_plugin_kit::aigit::exe(), expect_aigit.as_os_str());
        return;
    }

    let root = temp_dir("invoked-exe");
    let v1_bin = root.join("0.1.0").join("bin");
    fs::create_dir_all(&v1_bin).unwrap();
    let self_copy = v1_bin.join("test-plugin");
    aigit_plugin_kit::testing::copy_bin(std::env::current_exe().unwrap(), &self_copy);
    set_executable(&self_copy).unwrap();

    let fake_aigit = v1_bin.join("aigit");
    fs::write(&fake_aigit, "#!/bin/sh\nexit 0\n").unwrap();
    set_executable(&fake_aigit).unwrap();

    let cur = root.join("current");
    symlink("0.1.0", &cur).unwrap();
    let via_cur_plugin = cur.join("bin").join("test-plugin");
    let via_cur_aigit = cur.join("bin").join("aigit");

    let out = Command::new(&via_cur_plugin)
        .args([
            "platform_exe::invoked_exe_preserves_symlink_path_and_sibling_aigit_lookup",
            "--exact",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("AIGIT_KIT_EXPECT_EXE", &via_cur_plugin)
        .env("AIGIT_KIT_EXPECT_AIGIT", &via_cur_aigit)
        .env_remove("AIGIT_EXE")
        .env("PATH", "")
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&root);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "child failed: {text}");
    assert!(text.contains("1 passed"), "child did not run test: {text}");
}

#[test]
fn stderr_is_file_distinguishes_matching_and_other_targets() {
    const CHILD: &str = "AIGIT_KIT_STDERR_FILE_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let log = PathBuf::from(std::env::var_os("AIGIT_KIT_LOG_PATH").unwrap());
        let other = PathBuf::from(std::env::var_os("AIGIT_KIT_OTHER_PATH").unwrap());
        match mode.as_str() {
            "same" => {
                assert!(stderr_is_file(&log));
                assert!(!stderr_is_file(&other));
            }
            "pipe" => {
                assert!(!stderr_is_file(&log));
            }
            m => panic!("unknown mode {m}"),
        }
        return;
    }

    let root = temp_dir("stderr-file");
    let log = root.join("daemon.log");
    let other = root.join("other.log");
    File::create(&log).unwrap();
    File::create(&other).unwrap();

    let run = |mode: &str, stderr: Stdio| {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "platform_exe::stderr_is_file_distinguishes_matching_and_other_targets",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, mode)
            .env("AIGIT_KIT_LOG_PATH", &log)
            .env("AIGIT_KIT_OTHER_PATH", &other)
            .stderr(stderr)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "mode={mode} failed: {text}");
        assert!(text.contains("1 passed"), "mode={mode} did not run: {text}");
    };

    let f = fs::OpenOptions::new().append(true).open(&log).unwrap();
    run("same", Stdio::from(f));
    run("pipe", Stdio::piped());

    let _ = fs::remove_dir_all(&root);
}
