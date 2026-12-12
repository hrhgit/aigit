//! 发话前与 `status` 列 `held` 前按文件此刻的内容复核：
//! 先改超上限随后又 `git checkout` 回原样（或缩回）时不报、已挂着的警报撤掉；没改回的照报。

mod common;
use common::{Lab, lines, text_of};

const NOTICE_BIG: &str = "aigit-bigfile:notice:src/big.rs";
const NOTICE_STAY: &str = "aigit-bigfile:notice:src/stay.rs";
const SPLIT_BIG: &str = "aigit-bigfile:split:src/big.rs";

fn small_limits(lab: &Lab) {
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "10");
}

fn seed_file(lab: &Lab, path: &str, content: &str) {
    let repo = lab.repo();
    lab.write(&repo, path, content);
    lab.git(&repo, &["add", path]);
    lab.git(&repo, &["commit", "-q", "-m", &format!("seed {path}")]);
    lab.aigit_env(&repo, &["--json", "status"], &[("AIGIT_NO_RUNNER", "1")]);
    lab.deliver();
}

#[test]
fn checked_out_before_version_event_is_not_told_while_unreverted_is_told() {
    let lab = Lab::new("checkout-before-version");
    lab.mock_agent();
    small_limits(&lab);
    seed_file(&lab, "src/big.rs", &lines("base", 4));
    seed_file(&lab, "src/stay.rs", &lines("base", 4));

    let a = lab.connect("a");
    lab.write(&a, "src/big.rs", &lines("over", 15));
    lab.write(&a, "src/stay.rs", &lines("over", 15));
    // 用 AIGIT_NO_RUNNER=1 延迟事件投递，模拟 on-event 跑起来之前 agent 已 git checkout 回原样。
    lab.aigit_env(&a, &["--json", "publish"], &[("AIGIT_NO_RUNNER", "1")]);
    lab.git(&a, &["checkout", "--", "src/big.rs"]);

    lab.deliver();

    assert!(
        lab.tells(NOTICE_BIG).is_empty(),
        "已 git checkout 回原样的文件不应发超限附注：{:?}",
        lab.tells(NOTICE_BIG)
    );
    let stay = lab.tells(NOTICE_STAY);
    assert_eq!(stay.len(), 1, "仍超限的文件必须照报：{stay:?}");
    let text = text_of(&stay[0]).unwrap();
    assert!(
        text.contains("`src/stay.rs`") && text.contains("现在 15 行，上限 10 行"),
        "{text}"
    );
    let st = lab.status();
    assert!(st["held"].as_array().unwrap().is_empty(), "{st}");
}

#[test]
fn checked_out_after_alert_clears_hanging_notice_and_hides_held_in_status() {
    // 1. 已发给 agent 的附注：文件 git checkout 回原样后，后续 on-event 核对并撤掉（--clear）。
    let lab = Lab::new("checkout-after-tell");
    lab.mock_agent();
    small_limits(&lab);
    seed_file(&lab, "src/big.rs", &lines("base", 4));

    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("over", 15));
    assert_eq!(lab.tells(NOTICE_BIG).len(), 1);

    lab.git(&a, &["checkout", "--", "src/big.rs"]);
    // 即使没有针对 src/big.rs 的新 version（例如别的目录有事件触发 on-event），也应撤掉已过期的附注。
    let b = lab.connect("b");
    lab.publish(&b, "other.txt", "hi\n");
    let calls = lab.tells(NOTICE_BIG);
    assert_eq!(calls.len(), 2, "应补发 --clear 撤掉旧附注：{calls:?}");
    assert!(
        calls[1].contains(&"--clear".to_string()),
        "第二次应是 --clear：{calls:?}"
    );

    // 2. 无 aigit-agent 时留在 status held：不触发新事件直接 status，已改回的不列、没改回的照列。
    let lab2 = Lab::new("checkout-hides-held");
    small_limits(&lab2);
    seed_file(&lab2, "src/big.rs", &lines("base", 4));
    seed_file(&lab2, "src/stay.rs", &lines("base", 4));

    let a2 = lab2.connect("a");
    lab2.write(&a2, "src/big.rs", &lines("over", 15));
    lab2.publish(&a2, "src/stay.rs", &lines("over", 15));
    let st1 = lab2.status();
    let held1 = st1["held"].as_array().unwrap();
    assert_eq!(held1.len(), 2, "两个文件都超限时都应留在 held：{st1}");

    lab2.git(&a2, &["checkout", "--", "src/big.rs"]);
    let st2 = lab2.status();
    let held2 = st2["held"].as_array().unwrap();
    assert_eq!(
        held2.len(),
        1,
        "改回原样的文件不应继续出现在 status held：{st2}"
    );
    assert_eq!(held2[0]["key"], NOTICE_STAY, "仍超限的应照常保留：{st2}");
}

#[test]
fn checked_out_grown_file_before_event_is_not_told_while_grown_is_told() {
    let lab = Lab::new("checkout-grown");
    lab.mock_agent();
    small_limits(&lab);
    // 主干上本来就超过上限（12 > 10）。
    seed_file(&lab, "src/big.rs", &lines("base", 12));

    let a = lab.connect("a");
    lab.write(
        &a,
        "src/big.rs",
        &format!("{}more\nmore\n", lines("base", 12)),
    );
    lab.aigit_env(&a, &["--json", "publish"], &[("AIGIT_NO_RUNNER", "1")]);
    // 立刻 checkout 回 12 行（仍 > 10，但不再比基线 12 行更长）。
    lab.git(&a, &["checkout", "--", "src/big.rs"]);
    lab.deliver();

    assert!(
        lab.tells(NOTICE_BIG).is_empty(),
        "本来就超但已 checkout 回原行数的文件不应报 grown：{:?}",
        lab.tells(NOTICE_BIG)
    );

    // 真的变长且不改回：照常报 grown。
    lab.publish(
        &a,
        "src/big.rs",
        &format!("{}extra\nextra\n", lines("base", 12)),
    );
    let calls = lab.tells(NOTICE_BIG);
    assert_eq!(calls.len(), 1, "未改回时应照常报 grown：{calls:?}");
    let text = text_of(&calls[0]).unwrap();
    assert!(
        text.contains("本来就超过上限，这次又变长了") && text.contains("现在 14 行，原来 12 行"),
        "{text}"
    );
}

#[test]
fn checked_out_before_enqueued_does_not_emit_split_todo_and_clears_old_notice() {
    let lab = Lab::new("checkout-before-enqueued");
    lab.mock_agent();
    small_limits(&lab);
    seed_file(&lab, "src/big.rs", &lines("base", 4));

    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("over", 15));
    assert_eq!(lab.tells(NOTICE_BIG).len(), 1);

    // 请求入队但不立刻投递事件，随后在工作目录把文件 checkout 回原样。
    lab.aigit_env(
        &a,
        &["--json", "land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
    );
    lab.git(&a, &["checkout", "--", "src/big.rs"]);
    lab.deliver();

    assert!(
        lab.tells(SPLIT_BIG).is_empty(),
        "入队后、发话前已 checkout 回原样，不应发拆分 --todo：{:?}",
        lab.tells(SPLIT_BIG)
    );
    let notices = lab.tells(NOTICE_BIG);
    assert!(
        notices
            .last()
            .is_some_and(|c| c.contains(&"--clear".to_string())),
        "原先挂着的附注应一并撤掉：{notices:?}"
    );
}

#[test]
fn stale_enqueued_version_after_shrink_does_not_emit_split_todo() {
    let lab = Lab::new("stale-enqueue-no-split");
    lab.mock_agent();
    small_limits(&lab);
    seed_file(&lab, "src/big.rs", &lines("base", 4));

    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("over", 15));
    let st_a = lab.aigit(&a, &["--json", "status"]);
    let change = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let show1 = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let v1 = show1["version"]["commit"].as_str().unwrap().to_string();

    lab.write(&a, "src/other.rs", "fn ok() {}\n");
    lab.publish(&a, "src/big.rs", &lines("base", 4));

    lab.on_event(&[serde_json::json!({
        "seq": 999_999,
        "time": 1_700_000_000,
        "kind": "enqueued",
        "change": change,
        "data": {"version": v1}
    })]);

    assert!(
        lab.tells(SPLIT_BIG).is_empty(),
        "旧版 v1 的 enqueued 迟到时不应为已缩回的文件发拆分 --todo：{:?}",
        lab.tells(SPLIT_BIG)
    );
    let st = lab.status();
    assert!(st["held"].as_array().unwrap().is_empty(), "{st}");
}

#[test]
fn closed_without_landing_clears_hanging_split_todo() {
    let lab = Lab::new("close-clears-unlanded-split");
    lab.mock_agent();
    small_limits(&lab);
    seed_file(&lab, "src/big.rs", &lines("base", 4));

    // 用不放行的 pre-land 钩子拦住落地，确保改动入队但未落到主干。
    let hook = lab.data_dir().join("hooks/pre-land");
    lab.write_exec(
        &hook,
        "#!/bin/sh\necho '{\"decision\":\"deny\",\"reason\":\"blocked\"}'\n",
    );

    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("over", 15));
    let enq = lab.aigit_env(
        &a,
        &["--json", "land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
    );
    let entry_id = enq["entry"]["entry"].as_i64().unwrap();
    lab.aigit_env(
        &lab.repo(),
        &["--json", "queue", "run"],
        &[("AIGIT_NO_RUNNER", "1")],
    );
    let ls = lab.aigit_env(
        &lab.repo(),
        &["--json", "queue", "ls", "--all"],
        &[("AIGIT_NO_RUNNER", "1")],
    );
    let state = ls["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["entry"].as_i64() == Some(entry_id))
        .and_then(|e| e["state"].as_str());
    assert_eq!(state, Some("rejected"), "{ls}");
    lab.deliver();
    assert_eq!(lab.tells(SPLIT_BIG).len(), 1, "未改回时入队应发拆分 --todo");

    // git checkout 回原样后 publish 自动把空改动关掉（未落地主干）：挂着的拆分 --todo 必须撤掉。
    lab.git(&a, &["checkout", "--", "src/big.rs"]);
    lab.aigit_env(&a, &["--json", "publish"], &[("AIGIT_NO_RUNNER", "1")]);
    lab.deliver();

    let splits = lab.tells(SPLIT_BIG);
    assert_eq!(
        splits.len(),
        2,
        "未落地就关闭且已改回时应撤掉拆分待办：{splits:?}"
    );
    assert!(
        splits[1].contains(&"--clear".to_string()),
        "第二次调用应为 --clear：{splits:?}"
    );
}
