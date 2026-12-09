//! 回归 Lean `upformal4`（`formal/README.md` 第 21、22、23 条）的三处多机同步防线：
//! - 第 21 条：取消一个请求号是最终的；客户端取消发 `cancel {if_request}`，旧连接的晚写（含绕过
//!   会话检查的残留 `aigit request --stream` 子进程）到达服务器也被内核以 `withdrawn` 拒收；
//! - 第 23 条：同一台机器的写操作和 `hello` 换会话由每机写锁串行化，不交错；
//! - 第 22 条：有 `denials` 记录的请求在阶段 B 不再重送，四处判定共用同一函数。

mod common;

use common::World;
use serde_json::json;

/// 第 21 条（`late_write_lands_unseen`）：
/// 取消未排到服务器的请求后，即使旧连接/残留子进程把同一 `request_id` 的 `enqueue` 晚送到内核，
/// 也必须被内核以 `withdrawn` 拒收，服务器队里不会出现它，更不会无人知晓地落地。
#[test]
fn counterexample_21_late_write_after_cancel_is_blocked_as_withdrawn() {
    let w = World::new("upformal4-21");
    let a = w.machine("alpha");
    w.sync(&a);
    let mid = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    let v1 = w.edit(&a, "f0.txt", 1, "cancel-fence-v1")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let change = w.change(&a);
    // 先把版本推到服务器，但请求尚未在服务器入队。
    w.sync(&a);

    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e1 = w.local_entries(&a)[0]["entry"].as_i64().unwrap();
    let rid = format!("up/{mid}/{e1}/land/{v1}");

    // 在线取消本机条目：`confirm_cancel_on_link` 必须发 `cancel {if_request}` 永久撤回该请求号。
    let c = w.aigit(&a.repo, &["queue", "cancel", &e1.to_string(), "--json"]);
    assert_eq!(c.code, 0, "在线取消应成功：{} {}", c.out, c.err);
    assert_eq!(w.local_entries(&a)[0]["state"], "canceled");

    // 模拟已过会话检查或旧 `serve` 被杀后残留 `aigit request --stream` 子进程的晚到 `enqueue`：
    // 直接写服务器内核，必须被 `withdrawn` 拒绝、不进队列、不落地。
    let late = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": change,
                "version": v1,
                "request_id": rid,
            })
            .to_string(),
        ),
    );
    assert_ne!(
        late.code, 0,
        "第 21 条：已取消请求号的晚到 enqueue 必须被内核拒收：{}",
        late.out
    );
    assert_eq!(late.json["error"], "withdrawn", "{}", late.out);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"],
        json!([]),
        "服务器队列不得出现已撤回的晚写"
    );
    w.server_queue_run();
    assert!(w.server_landings().is_empty(), "已取消请求绝不能落地");

    // 过渡兼容：服务器上仍留着旧格式请求号 `up/<mid>/<entry>/<ver>` 时，在线取消照样能找到并取消。
    let v2 = w.edit(&a, "f1.txt", 1, "legacy-cancel-v2")["published"]
        .as_str()
        .unwrap()
        .to_string();
    let ch2 = w.change(&a);
    w.sync(&a);
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    let e2 = w.local_entries(&a).last().unwrap()["entry"]
        .as_i64()
        .unwrap();
    let legacy_rid = format!("up/{mid}/{e2}/{v2}");
    let enq_legacy = w.aigit_in(
        &w.server,
        &["request"],
        Some(
            &json!({
                "op": "enqueue",
                "change": ch2,
                "version": v2,
                "request_id": legacy_rid,
            })
            .to_string(),
        ),
    );
    assert_eq!(enq_legacy.code, 0, "{}", enq_legacy.out);

    let c2 = w.aigit(&a.repo, &["queue", "cancel", &e2.to_string(), "--json"]);
    assert_eq!(c2.code, 0, "旧格式请求号取消应成功：{} {}", c2.out, c2.err);
    assert_eq!(
        w.ok(&w.server, &["queue", "ls", "--all"])["entries"][0]["state"],
        "canceled",
        "旧格式请求号对应的服务器条目也必须被取消"
    );
}
