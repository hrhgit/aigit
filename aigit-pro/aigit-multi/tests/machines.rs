//! `aigit multi machines` 只答机器列表，每行和 `status` 里的一样。

use crate::common::Cluster;
use std::fs;

#[test]
fn machines_match_status_without_reading_history_or_work_trees() {
    let cluster = Cluster::new("machines", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    let before = a.multi(&["machines", "--json"]);
    assert_eq!(before.code, 0, "{} {}", before.out, before.err);
    assert_eq!(before.json["installed"], false);
    assert_eq!(before.json["machines"], serde_json::json!([]));

    for m in [a, b] {
        m.install_origin();
        m.run_once_ok();
    }
    a.run_once_ok();
    let trace = cluster.root.join("git-trace");
    let said = a.multi_env(
        &["machines", "--json"],
        &[("GIT_TRACE", trace.to_str().unwrap())],
    );
    assert_eq!(said.code, 0, "{} {}", said.out, said.err);
    let status = a.status_json();
    assert_eq!(said.json["machines"].as_array().unwrap().len(), 2);
    for key in [
        "installed",
        "remote",
        "versions",
        "fact_aliases",
        "machines",
    ] {
        assert_eq!(said.json[key], status[key], "{key}");
    }
    // 内置 Git 直接读取时没有子进程，也就没有跟踪文件。
    let ran = match fs::read_to_string(&trace) {
        Ok(log) => log,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => panic!("{e}"),
    };
    for command in [" log ", " add ", " diff-index ", " ls-files "] {
        assert!(!ran.contains(command), "多读了{command}：{ran}");
    }
}
