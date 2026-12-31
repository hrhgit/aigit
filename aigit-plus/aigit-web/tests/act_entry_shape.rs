//! `/api/do` 动作回答的条目形状：等（经 `aigit queue wait`）与不等两条路径均返回一致的命令行形状。

use crate::common::{Lab, get};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

const LONG: Duration = Duration::from_secs(150);

fn page_token(addr: SocketAddr) -> String {
    let (code, html) = get(addr, "/overview");
    assert_eq!(code, 200);
    let at = html
        .find("name=\"aigit-web-token\" content=\"")
        .expect("页面里有口令");
    let rest = &html[at + "name=\"aigit-web-token\" content=\"".len()..];
    rest[..rest.find('"').unwrap()].to_string()
}

fn post_do(addr: SocketAddr, token: &str, body: &Value) -> Value {
    let headers = [
        ("Origin", "http://127.0.0.1"),
        ("Content-Type", "application/json"),
        ("X-Aigit-Web-Token", token),
    ];
    let text = body.to_string();
    let (code, out) =
        aigit_test_kit::http::send(addr, "POST", "/api/do", &headers, text.as_bytes(), LONG)
            .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
    assert_eq!((code, v["ok"].clone()), (200, json!(true)), "{v}");
    v
}

fn entry_keys(out: &Value) -> BTreeSet<String> {
    out["entry"]
        .as_object()
        .unwrap_or_else(|| panic!("entry 应是对象：{out}"))
        .keys()
        .cloned()
        .collect()
}

fn install_toggle_gate(lab: &Lab) -> PathBuf {
    let mode_file = lab.root.join("gate-mode.txt");
    std::fs::write(&mode_file, "allow").unwrap();
    lab.write_exec(
        lab.root.join("bin").join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat > /dev/null; m=$(cat '{}'); \
             if [ \"$m\" = \"pending\" ]; then echo '{{\"decision\":\"pending\",\"reason\":\"等人工确认\"}}'; \
             else echo '{{\"decision\":\"allow\"}}'; fi ;;\n\
             *) echo '{{\"ok\":true,\"installed\":false}}' ;;\nesac\n",
            mode_file.display()
        ),
    );
    lab.aigit(&lab.repo(), &["plugin", "add", "gate", "--pre-land"]);
    mode_file
}

/// 等与不等两条路径回给页面的 `entry` 都是同一种命令行形状（字段键完全相同，含 `main_at`、`updated`、`detail`）。
#[test]
fn waited_and_immediate_action_entries_share_the_same_cli_keys() {
    let lab = Lab::new("entry-shape");
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "from a\n");
    let c1 = lab.publish(&a);
    let v1 = lab.aigit(&lab.repo(), &["show", &c1])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    let addr = lab.start();
    let token = page_token(addr);

    // 1. 不等路径：无 pre-land，enqueue 当场落地，entry 经命令行读成命令行形状。
    let imm = post_do(
        addr,
        &token,
        &json!({"op": "land", "change": c1, "version": v1}),
    );
    assert_eq!(imm["answer"]["state"], "landed", "{imm}");
    assert_eq!(imm["entry"]["state"], "landed", "{imm}");
    let imm_keys = entry_keys(&imm);
    for want in ["main_at", "updated", "detail"] {
        assert!(imm_keys.contains(want), "缺命令行字段 {want}：{imm}");
    }
    assert!(!imm_keys.contains("ok"), "entry 不应混入 ok：{imm}");

    // 2. 不等路径的 revert：与上面键完全相同。
    let landing1 = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    let rev_imm = post_do(addr, &token, &json!({"op": "revert", "landing": landing1}));
    assert_eq!(rev_imm["entry"]["state"], "landed", "{rev_imm}");
    assert_eq!(entry_keys(&rev_imm), imm_keys, "revert 不等路径键应一致");
    lab.settle();

    // 3. 等路径：装 pre-land 后 land 进队列并经 queue wait 等到 landed / waiting / retry landed。
    let mode_file = install_toggle_gate(&lab);

    lab.write(&a, "f.txt", "waited-allow\n");
    let c2 = lab.publish(&a);
    let waited = post_do(addr, &token, &json!({"op": "land", "change": c2}));
    assert_eq!(waited["answer"]["state"], "queued", "{waited}");
    assert_eq!(waited["entry"]["state"], "landed", "{waited}");
    assert_eq!(
        entry_keys(&waited),
        imm_keys,
        "等与不等路径 entry 键必须相同"
    );
    lab.settle();

    std::fs::write(&mode_file, "pending").unwrap();
    lab.write(&a, "f.txt", "waited-pending\n");
    let c3 = lab.publish(&a);
    let waiting = post_do(addr, &token, &json!({"op": "land", "change": c3}));
    assert_eq!(waiting["entry"]["state"], "waiting", "{waiting}");
    assert!(
        waiting["entry"]["detail"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("等人工确认")),
        "waiting 的 detail.message 应由命令行填好：{waiting}"
    );
    assert!(
        waiting["message"]
            .as_str()
            .is_some_and(|m| m.contains("等人工确认")),
        "{waiting}"
    );
    assert_eq!(
        entry_keys(&waiting),
        imm_keys,
        "waiting 路径 entry 键必须相同"
    );

    let wait_id = waiting["entry"]["entry"].as_i64().unwrap();
    std::fs::write(&mode_file, "allow").unwrap();
    let retried = post_do(addr, &token, &json!({"op": "retry", "entry": wait_id}));
    assert_eq!(retried["entry"]["state"], "landed", "{retried}");
    assert_eq!(
        entry_keys(&retried),
        imm_keys,
        "retry 路径 entry 键必须相同"
    );
}
