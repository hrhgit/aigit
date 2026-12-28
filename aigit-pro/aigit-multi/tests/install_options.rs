//! 接入选项能先预览、重跑不变，后台被杀后由底座叫一声就接手。
use crate::common::{Cluster, WAIT_LIMIT, wait_until};

#[test]
fn options_preview_install_repeat_and_a_killed_daemon_is_brought_back() {
    let c = Cluster::new("options", &["a", "b"]);
    let a = &c.machines[0];
    let lan = c.machines[1].repo().to_str().unwrap();
    a.inner.git(a.repo(), &["remote", "add", "lan", lan]);
    let mut args = vec![
        "install",
        "origin",
        "--json",
        "--notify",
        "--also",
        "lan",
        "--also",
        "lan",
        "--dry-run",
    ];
    let dry = a.multi(&args);
    assert_eq!(dry.code, 0, "{dry:?}");
    assert_eq!(dry.json["notify"], true);
    assert_eq!(dry.json["also"], serde_json::json!(["lan"]));
    args.pop();
    let installed = a.multi(&args);
    assert_eq!(installed.code, 0, "{installed:?}");
    assert_eq!(installed.json["also"], dry.json["also"]);
    let again = a.multi(&args);
    assert_eq!(again.code, 0, "{again:?}");
    assert_eq!(again.json["changed"], false);

    let running = || a.status_json()["running"] == true;
    let old = a.daemon_pid().unwrap();
    assert!(aigit_plugin_kit::platform::kill_pid(old));
    wait_until("旧同步程序放锁", WAIT_LIMIT, || !running());
    assert_eq!(a.multi(&["_resume"]).code, 0);
    wait_until("新的接手", WAIT_LIMIT, || {
        a.daemon_pid().is_some_and(|pid| pid != old)
    });
    // 人停下的不自己起来。
    a.stop_sync();
    assert_eq!(a.multi(&["_resume"]).code, 0);
    assert!(!running());
    c.stop_and_assert_clean();
}
