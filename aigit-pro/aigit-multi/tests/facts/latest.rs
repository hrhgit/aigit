//! 收的一方比发的一方慢时，也只等最新的一份，不逐份补齐中间的。
use super::{Cluster, Machine, fs, write_fact};
use serde_json::Value;

/// 每次收都慢，并把收到的请求按先后记下来。
fn slow_receiver(m: &Machine, name: &str, seconds: &str) -> std::path::PathBuf {
    let bin = m.inner.bin_dir.join(format!("aigit-{name}"));
    m.inner.write_exec(
        &bin,
        &format!(
            r#"#!/bin/sh
set -eu
{{ cat; echo; }} >> "$0.log"
sleep {seconds}
echo '{{"protocol":1,"op":"receive","ok":true,"result":{{}}}}'
"#
        ),
    );
    bin.with_file_name(format!("aigit-{name}.log"))
}

fn received(log: &std::path::Path, machine: &str) -> Vec<String> {
    let text = fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|v| v["sources"][machine].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn a_slow_receiver_skips_to_the_latest_fact() {
    let c = Cluster::new("latest", &["author", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    for m in [a, b] {
        m.install_origin();
    }
    let log = slow_receiver(b, "sample", "2");
    a.config("aigit-multi.fact.sample", "v1:publish");
    b.config("aigit-multi.fact.sample", "v1:receive");
    b.config("aigit-multi.notify", "true");
    b.config("aigit-multi.pollInterval", "180");
    b.start_sync();
    crate::common::wait_for("subscribed", || {
        b.status_json()["notification"] == "listening"
    });
    let id = a.machine_id();
    let mut last = String::new();
    for i in 0..16 {
        last = write_fact(a, "sample", format!("version {i}\n").as_bytes());
        a.run_once_ok();
    }
    let before = received(&log, &id).len();
    crate::common::wait_for("latest fact", || received(&log, &id).contains(&last));
    let got = received(&log, &id);
    let position = got.iter().position(|oid| *oid == last).unwrap();
    // 正在跑的那一轮可能还拿着旧的，下一轮就该是最新的。
    assert!(
        position <= before + 1,
        "发完时收过 {before} 次，第 {} 次才收到最新的",
        position + 1
    );
    c.stop_and_assert_clean();
}

#[test]
fn facts_are_handed_over_before_the_trunk_moves_and_again_after() {
    let c = Cluster::new("early", &["author", "reader"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    for m in [a, b] {
        m.install_origin();
    }
    let log = slow_receiver(b, "sample", "0");
    a.config("aigit-multi.fact.sample", "v1:publish");
    b.config("aigit-multi.fact.sample", "v1:receive");
    let old = b.main_commit();
    a.manual_commit_on_main("change", "one\n", "change");
    let fact = write_fact(a, "sample", b"card\n");
    a.run_once_ok();
    b.run_once_ok();
    let new = b.main_commit();
    assert_ne!(old, new);
    let text = fs::read_to_string(&log).unwrap();
    let calls: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let mains: Vec<_> = calls.iter().map(|v| v["main"].as_str().unwrap()).collect();
    assert_eq!(mains, [old.as_str(), new.as_str()]);
    assert_eq!(received(&log, &a.machine_id()), [fact.clone(), fact]);
    c.stop_and_assert_clean();
}
