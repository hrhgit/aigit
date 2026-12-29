use crate::common::{Lab, Sse};
use aigit_plugin_kit::{now, snapshot};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

fn stamp(path: &Path) -> (u64, u64) {
    let meta = path.metadata().unwrap();
    let modified = meta.modified().unwrap().duration_since(UNIX_EPOCH).unwrap();
    (modified.as_nanos() as u64, meta.len())
}

fn stub(lab: &Lab, name: &str, answer: &Value, keep_snapshot: bool) -> (PathBuf, PathBuf) {
    let data = lab.data_dir().join(name);
    fs::create_dir_all(&data).unwrap();
    let input = data.join("input.json");
    fs::write(&input, answer.to_string()).unwrap();
    let calls = data.join("calls");
    let program = lab.bin_dir.join(format!("aigit-{name}"));
    lab.write_exec(
        &program,
        &format!(
            "#!/bin/sh\necho call >> '{}'\ncat '{}'\n",
            calls.display(),
            input.display()
        ),
    );
    if keep_snapshot {
        let program = program.canonicalize().unwrap();
        let saved = json!({
            "format": 2,
            "read_at": now(),
            "basis": {
                "program": [&program, stamp(&program)],
                "env": {
                    "HOME": lab.root, "XDG_CONFIG_HOME": lab.root.join(".config"),
                    "GIT_CONFIG_GLOBAL": lab.gitconfig, "GIT_CONFIG_NOSYSTEM": "1"
                },
                "refs": {},
                "files": {(input.to_str().unwrap()): stamp(&input)},
                "locks": []
            },
            "answer": answer
        });
        fs::write(data.join(snapshot::FILE), saved.to_string()).unwrap();
    }
    (input, calls)
}

fn count(calls: &Path) -> usize {
    fs::read_to_string(calls).map_or(0, |s| s.lines().count())
}

#[test]
fn snapshot_poll_refreshes_only_the_changed_plugin_before_the_full_refresh() {
    let lab = Lab::new("snapshot-poll");
    lab.config("aigit-web.refresh", "5");
    let passing = json!({"ok": true, "installed": true, "configured": true,
        "last_tested": "m1", "last_passed": "m1", "running": null,
        "untested": {"count": 0}, "alarms": [], "held": [], "failures": []});
    let (test_input, test_calls) = stub(&lab, "test", &passing, true);
    let healthy = json!({"ok": true, "installed": true, "alarms": [], "held": []});
    let (_, crosscheck_calls) = stub(&lab, "crosscheck", &healthy, true);
    let (_, legacy_calls) = stub(&lab, "bigfile", &healthy, false);

    let addr = lab.start();
    let mut stream = Sse::open(addr, None);
    let limit = Duration::from_secs(2);
    assert!(
        stream
            .until(limit, |p| p.event == "state"
                && p.data["main"]["tests"]["state"] == "pass")
            .1
            .is_some(),
        "初始状态应来自快照"
    );
    assert_eq!(count(&test_calls), 0);
    assert_eq!(count(&crosscheck_calls), 0);
    assert_eq!(count(&legacy_calls), 1);

    let mut failing = passing.clone();
    failing["last_passed"] = Value::Null;
    failing["failures"] = json!([{"block": "all", "state": "failing", "updated_at": 1}]);
    let started = Instant::now();
    fs::write(test_input, failing.to_string()).unwrap();
    let (_, update) = stream.until(limit, |p| {
        p.event == "state" && p.data["main"]["tests"]["state"] == "fail"
    });
    assert!(
        update.is_some() && started.elapsed() < limit,
        "变化应在 2 秒内推送"
    );
    assert_eq!(count(&test_calls), 1);
    assert_eq!(count(&crosscheck_calls), 0);
    assert_eq!(count(&legacy_calls), 1);

    aigit_plugin_kit::testing::wait_until(
        "无快照插件仍按配置刷新",
        Duration::from_secs(7),
        || count(&legacy_calls) == 2,
    );
    assert_eq!(count(&crosscheck_calls), 0);
}
