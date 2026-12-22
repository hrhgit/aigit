//! 提醒 agent：撑过上限、本来就超又变长、只过提醒线、请求落地时插话、没装 aigit-agent。

mod common;
use common::{Lab, lines, text_of};
use std::path::Path;

const NOTICE_BIG: &str = "aigit-bigfile:notice:src/big.rs";
const NOTICE_MORE: &str = "aigit-bigfile:notice:src/more.rs";
const SPLIT: &str = "aigit-bigfile:split:src/big.rs";

fn small_limits(lab: &Lab) {
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "10");
    lab.config("aigit-bigfile.docWarnLines", "3");
    lab.config("aigit-bigfile.docMaxLines", "6");
}

#[test]
fn crossing_the_max_is_told_updated_and_taken_back() {
    let lab = Lab::new("cross");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    let calls = lab.tells(NOTICE_BIG);
    assert_eq!(calls.len(), 1, "{calls:?}");
    let call = &calls[0];
    assert_eq!(&call[..3], ["tell", "--key", NOTICE_BIG]);
    assert!(
        !call.contains(&"--todo".to_string()),
        "附注，不加 --todo：{call:?}"
    );
    assert!(
        call.windows(2).any(|w| w == ["--paths-from", "-"])
            && call.iter().any(|a| a == "stdin=src/big.rs"),
        "附注要挂在文件上：{call:?}"
    );
    let agent_cwd = lab.agent_cwds().pop().expect("agent command was run");
    assert!(
        aigit_plugin_kit::fsutil::same_dir(Path::new(&agent_cwd), &a),
        "经 -C 切到工作目录：expected {}, got {agent_cwd}",
        a.display()
    );
    let text = text_of(call).unwrap();
    assert!(text.starts_with("aigit-bigfile："), "{text}");
    assert!(
        text.contains("`src/big.rs`") && text.contains("现在 12 行，上限 10 行"),
        "{text}"
    );
    assert!(text.contains("按事情拆成几个文件"), "{text}");

    // 别的文件变了，要说的话没变：不再交。
    lab.publish(&a, "src/other.rs", "fn other() {}\n");
    assert_eq!(lab.tells(NOTICE_BIG).len(), 1);

    // 又一个文件撑过：按文件独立发新键，不重发 src/big.rs。
    lab.publish(&a, "src/more.rs", &lines("m", 11));
    assert_eq!(
        lab.tells(NOTICE_BIG).len(),
        1,
        "新增别的文件不应重发 src/big.rs"
    );
    let more_calls = lab.tells(NOTICE_MORE);
    assert_eq!(more_calls.len(), 1, "{more_calls:?}");
    assert!(
        more_calls[0].windows(2).any(|w| w == ["--paths-from", "-"])
            && more_calls[0].iter().any(|a| a == "stdin=src/more.rs"),
        "{:?}",
        more_calls[0]
    );
    let text = text_of(&more_calls[0]).unwrap();
    assert!(
        text.contains("`src/more.rs`") && text.contains("现在 11 行"),
        "{text}"
    );

    // 都降回上限以内：各自撤掉。
    lab.write(&a, "src/more.rs", "short\n");
    lab.publish(&a, "src/big.rs", &lines("x", 8));
    let big_calls = lab.tells(NOTICE_BIG);
    assert_eq!(big_calls.len(), 2, "{big_calls:?}");
    assert!(
        big_calls[1].contains(&"--clear".to_string()),
        "{big_calls:?}"
    );
    let more_calls = lab.tells(NOTICE_MORE);
    assert_eq!(more_calls.len(), 2, "{more_calls:?}");
    assert!(
        more_calls[1].contains(&"--clear".to_string()),
        "{more_calls:?}"
    );
    // 只过提醒线（8 > 5）不跟 agent 说，只进 status。
    let st = lab.status();
    let row = st["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "src/big.rs");
    assert!(row.is_none(), "主干上还没有它：{st}");
}

#[test]
fn already_over_and_growing_asks_not_to_add() {
    let lab = Lab::new("grown");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.land(&a);
    let b = lab.connect("b");
    lab.publish(&b, "src/big.rs", &format!("{}y\ny\n", lines("x", 12)));
    let calls = lab.tells(NOTICE_BIG);
    let last = calls.last().unwrap();
    let text = text_of(last).unwrap();
    assert!(text.contains("本来就超过上限，这次又变长了"), "{text}");
    assert!(
        text.contains("`src/big.rs`") && text.contains("现在 14 行，原来 12 行，上限 10 行"),
        "{text}"
    );
    assert!(text.contains("请别再往里加"), "{text}");
    assert!(!last.contains(&"--todo".to_string()));
    assert!(
        last.windows(2).any(|w| w == ["--paths-from", "-"])
            && last.iter().any(|a| a == "stdin=src/big.rs"),
        "{last:?}"
    );
    // 不催它拆：请求落地时也不插话。
    let before = lab.tells("aigit-bigfile:split:src/big.rs").len();
    // 变短了（还超，但不比基线长）：撤掉。
    lab.publish(&b, "src/big.rs", &lines("x", 11));
    let calls = lab.tells(NOTICE_BIG);
    assert!(
        calls.last().unwrap().contains(&"--clear".to_string()),
        "{calls:?}"
    );
    lab.publish(&b, "src/big.rs", &format!("{}z\n", lines("x", 12)));
    lab.land(&b);
    assert_eq!(lab.tells("aigit-bigfile:split:src/big.rs").len(), before);
    // 主干上的大文件进了 status：过了上限，没撞过。
    let st = lab.status();
    let row = &st["files"][0];
    assert_eq!(row["path"], "src/big.rs");
    assert_eq!(row["lines"], 13);
    assert_eq!(row["over"], "max");
    assert_eq!(row["conflicts"], 0);
}

#[test]
fn landing_interrupts_once_per_file() {
    let lab = Lab::new("split");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    assert!(lab.tells(SPLIT).is_empty(), "记版本时只夹带");
    lab.land(&a);
    let splits = lab.tells(SPLIT);
    assert_eq!(splits.len(), 1, "{splits:?}");
    assert!(splits[0].contains(&"--todo".to_string()));
    assert!(
        splits[0].windows(2).any(|w| w == ["--paths-from", "-"])
            && splits[0].iter().any(|a| a == "stdin=src/big.rs"),
        "{:?}",
        splits[0]
    );
    let text = text_of(&splits[0]).unwrap();
    assert!(
        text.contains("`src/big.rs` 现在 12 行，过了上限 10 行"),
        "{text}"
    );
    // 改动全部落地关掉了：夹带那一条撤掉，插话留着。
    let main_key = lab.tells(NOTICE_BIG);
    assert!(
        main_key.last().unwrap().contains(&"--clear".to_string()),
        "{main_key:?}"
    );
    assert!(
        !lab.tells(SPLIT)
            .iter()
            .any(|c| c.contains(&"--clear".to_string()))
    );
    // 接着在同一个文件上加：本来就超了，只请它别再加，不再插话。
    lab.publish(&a, "src/big.rs", &lines("x", 13));
    lab.land(&a);
    assert_eq!(lab.tells(SPLIT).len(), 1);
}

#[test]
fn split_interrupt_is_taken_back_when_file_is_split() {
    let lab = Lab::new("split-back");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.publish(&a, "keep.txt", "keep\n");
    lab.land(&a);
    let n = lab.tells(SPLIT).len();
    assert_eq!(n, 1);
    // 改动全部落地关掉了；之后把文件拆开、降到上限以内：插的话撤掉。
    lab.write(&a, "src/big2.rs", &lines("y", 6));
    lab.publish(&a, "src/big.rs", &lines("x", 6));
    let calls = lab.tells(SPLIT);
    assert!(
        calls.last().unwrap().contains(&"--clear".to_string()),
        "{calls:?}"
    );
}

#[test]
fn split_interrupt_is_taken_back_when_file_is_deleted() {
    let lab = Lab::new("split-deleted");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    lab.land(&a);
    assert_eq!(lab.tells(SPLIT).len(), 1);
    std::fs::remove_file(a.join("src/big.rs")).unwrap();
    lab.aigit(&a, &["publish"]);
    lab.deliver();
    let calls = lab.tells(SPLIT);
    assert!(
        calls.last().unwrap().contains(&"--clear".to_string()),
        "{calls:?}"
    );
}

#[test]
fn docs_exclude_lock_and_binary() {
    let lab = Lab::new("kinds");
    lab.mock_agent();
    small_limits(&lab);
    lab.config("aigit-bigfile.exclude", "gen/");
    lab.config("aigit-bigfile.exclude", "*.csv");
    let a = lab.connect("a");
    lab.write(&a, "gen/out.rs", &lines("g", 50));
    lab.write(&a, "data.csv", &lines("d", 50));
    lab.write(&a, "Cargo.lock", &lines("l", 50));
    lab.write(&a, "blob.bin", &format!("\0{}", lines("b", 50)));
    lab.publish(&a, "notes.md", &lines("n", 7));
    let notes_key = "aigit-bigfile:notice:notes.md";
    let story_key = "aigit-bigfile:notice:story.txt";
    let calls = lab.tells(notes_key);
    assert_eq!(calls.len(), 1, "{calls:?}");
    let text = text_of(&calls[0]).unwrap();
    assert!(
        text.contains("`notes.md`") && text.contains("现在 7 行，上限 6 行"),
        "{text}"
    );
    for skipped in ["gen/out.rs", "data.csv", "Cargo.lock", "blob.bin"] {
        assert!(
            lab.tells(&format!("aigit-bigfile:notice:{skipped}"))
                .is_empty(),
            "{skipped} 该跳过"
        );
    }
    // 换了文档的通配：.md 不再算文档，按源码的上限 10 行，notes.md 撤掉、story.txt 发新键。
    lab.config("aigit-bigfile.docs", "*.txt");
    lab.publish(&a, "story.txt", &lines("s", 7));
    assert!(
        lab.tells(notes_key)
            .last()
            .unwrap()
            .contains(&"--clear".to_string())
    );
    let story_calls = lab.tells(story_key);
    let text = text_of(story_calls.last().unwrap()).unwrap();
    assert!(
        text.contains("`story.txt`") && text.contains("现在 7 行，上限 6 行"),
        "{text}"
    );
    // 上限写 0 关掉那一项。
    lab.config("aigit-bigfile.docMaxLines", "0");
    lab.publish(&a, "story.txt", &lines("s", 8));
    assert!(
        lab.tells(story_key)
            .last()
            .unwrap()
            .contains(&"--clear".to_string())
    );
}

#[test]
fn without_aigit_agent_words_stay_in_status() {
    let lab = Lab::new("no-agent");
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    let st = lab.status();
    let held = st["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], NOTICE_BIG);
    assert_eq!(held[0]["reason"], "no_agent");
    assert_eq!(held[0]["todo"], false);
    assert_eq!(held[0]["paths"], serde_json::json!(["src/big.rs"]));
    assert!(held[0]["text"].as_str().unwrap().contains("src/big.rs"));
    lab.land(&a);
    let st = lab.status();
    let held = st["held"].as_array().unwrap();
    assert_eq!(held.len(), 1, "{st}");
    assert_eq!(held[0]["key"], SPLIT);
    assert_eq!(held[0]["todo"], true);
    assert_eq!(held[0]["paths"], serde_json::json!(["src/big.rs"]));
    assert!(lab.bigfile(&["status"]).out.contains("没交出去的话"));
}

#[test]
fn remote_machine_dir_is_not_told_locally() {
    let lab = Lab::new("remote-dir");
    lab.mock_agent();
    small_limits(&lab);
    let a = lab.connect("a");
    let main = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    lab.write(&a, "src/big.rs", &lines("x", 12));
    lab.git(&a, &["add", "-A"]);
    let tree = lab.git(&a, &["write-tree"]);
    let change = "0123456789abcdef0123456789abcdef";
    let msg = format!("from afar\n\nAigit-Change: {change}\n");
    let commit = lab.git(&a, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let far = serde_json::json!({
        "machine": "other-machine",
        "path": a.to_str().unwrap(),
        "git_dir": "worktrees/a",
        "id": "remote-id"
    });
    let req = serde_json::json!({
        "protocol": 2, "op": "publish", "change": change, "commit": commit, "dir": far
    })
    .to_string();
    let r = lab.run(&lab.repo(), &["request"], Some(&req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    lab.deliver();

    assert!(
        lab.agent_calls().is_empty(),
        "远端目录不应往本机 agent 交话：{:?}",
        lab.agent_calls()
    );
    let st = lab.status();
    let held = st["held"].as_array().unwrap();
    assert!(
        held.is_empty(),
        "远端目录 dir_remote 不应污染本机 held：{st}"
    );
}

#[test]
fn older_base_edit_does_not_clear_split_until_main_drops() {
    let lab = Lab::new("older-base-split");
    lab.mock_agent();
    // 初始主干上 src/big.rs 有 950 行（默认上限 1000 行）。
    let base_content = lines("line", 950);
    lab.write(&lab.repo(), "src/big.rs", &base_content);
    lab.git(&lab.repo(), &["add", "src/big.rs"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "seed 950 lines"]);
    lab.aigit(&lab.repo(), &["--json", "status"]);
    lab.deliver();
    let seed_main = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);

    let a = lab.connect("a");
    let b = lab.connect("b");
    // B 在 950 行的基线上先改了 src/big.rs（开头加一行变成 951 行），
    // 所以 A 落地时 B 会停在 950 行的旧基线上。
    let b_content = format!("top 0\n{base_content}");
    lab.write(&b, "src/big.rs", &b_content);

    // A 把文件从 950 行撑到 1050 行并落地，收到拆分 --todo。
    let a_content = format!("{base_content}{}", lines("extra", 100));
    lab.publish(&a, "src/big.rs", &a_content);
    lab.land(&a);
    let splits = lab.tells(SPLIT);
    assert_eq!(splits.len(), 1, "A 应收到拆分任务：{splits:?}");
    assert!(splits[0].contains(&"--todo".to_string()), "{splits:?}");

    // 确认 B 仍在 950 行的旧基线上，发布 951 行：A 的拆分任务不能被撤掉。
    assert_eq!(
        lab.git(&b, &["rev-parse", "HEAD"]),
        seed_main,
        "B 应停在 950 行的旧基线上"
    );
    lab.aigit(&b, &["--json", "publish"]);
    lab.deliver();
    let splits = lab.tells(SPLIT);
    assert_eq!(
        splits.len(),
        1,
        "旧基线上的 951 行发布不应撤掉 A 的拆分任务：{splits:?}"
    );

    // B 的 951 行改动落地合上主干后，主干是 1051 行，A 的拆分任务仍应保留。
    lab.land(&b);
    let splits = lab.tells(SPLIT);
    assert_eq!(
        splits.len(),
        1,
        "主干仍是 1051 行，A 的拆分任务仍应保留：{splits:?}"
    );

    // 主干降到 1000 行以内（这里通过外部 git 提交触发 main_advanced）：此时才撤掉 A 的拆分任务。
    lab.write(&lab.repo(), "src/big.rs", &lines("line", 900));
    lab.git(&lab.repo(), &["add", "src/big.rs"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "shrink on main"]);
    lab.settle();
    lab.deliver();
    let splits = lab.tells(SPLIT);
    assert_eq!(
        splits.len(),
        2,
        "主干降回上限以内后应撤掉拆分任务：{splits:?}"
    );
    assert!(
        splits[1].contains(&"--clear".to_string()),
        "应发 --clear：{splits:?}"
    );
}

#[test]
fn preexisting_change_gets_split_on_land() {
    let lab = Lab::new("preexisting-enqueue");
    lab.mock_agent();
    small_limits(&lab);
    // 改动先发布，再清空 bigfile 状态（等价于安装前或状态损坏后已有的改动）。
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    assert!(lab.tells(SPLIT).is_empty());
    let state_file = lab.repo().join(".git/aigit/bigfile/state.json");
    let _ = std::fs::remove_file(&state_file);

    lab.land(&a);
    let splits = lab.tells(SPLIT);
    assert_eq!(
        splits.len(),
        1,
        "状态缺失时 enqueued 仍应补齐并提醒拆分：{splits:?}"
    );
    assert!(splits[0].contains(&"--todo".to_string()), "{splits:?}");
}

#[test]
fn held_split_is_cleared_when_file_shrinks() {
    let lab = Lab::new("held-split-clear");
    // 不装 mock_agent，拆分提醒留在 held。
    small_limits(&lab);
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    // 用真实的 land --no-wait（关闭后台 runner）发出 enqueued 事件，让拆分提醒挂在 held 上。
    let enq = lab.aigit_env(
        &a,
        &["--json", "land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
    );
    let entry_id = enq["entry"]["entry"]
        .as_i64()
        .unwrap_or_else(|| panic!("missing entry id: {enq}"));
    lab.deliver();
    let st = lab.status();
    let held = st["held"].as_array().unwrap();
    assert!(
        held.iter().any(|h| h["key"] == SPLIT),
        "应有挂起的拆分提醒：{st}"
    );

    // 保留未落地文件防止 sync 关闭改动，再把 v1 落到主干并同步；随后把 src/big.rs 涨到 13 行
    // （此时相对主干落入 grown 而非 crossed，rec.crossed 清空，但文件仍超限），held 必须保留。
    lab.write(&a, "src/other.rs", "fn other() {}\n");
    lab.run_queue_until_landed(entry_id);
    lab.aigit(&a, &["--json", "sync"]);
    lab.publish(&a, "src/big.rs", &lines("x", 13));
    let st = lab.status();
    let held = st["held"].as_array().unwrap();
    assert!(
        held.iter().any(|h| h["key"] == SPLIT),
        "文件仍超限时，挂起的拆分提醒不能因 crossed 清空而从 held 消失：{st}"
    );

    // 同一改动随后把文件缩回上限以内：挂起的拆分提醒应被标为 cleared 并从 held 消失。
    lab.publish(&a, "src/big.rs", &lines("x", 6));
    let st = lab.status();
    let held = st["held"].as_array().unwrap();
    assert!(
        held.iter().all(|h| h["key"] != SPLIT),
        "文件缩回上限后挂起的拆分提醒应清除：{st}"
    );
    let raw = std::fs::read_to_string(lab.repo().join(".git/aigit/bigfile/state.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let reasons: Vec<_> = saved["changes"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(|c| c["splits"]["src/big.rs"]["reason"].as_str())
        .collect();
    assert_eq!(
        reasons,
        vec!["cleared"],
        "state.json 应标明 cleared：{saved}"
    );
}

#[test]
fn stale_enqueued_version_does_not_overwrite_latest_change_state() {
    let lab = Lab::new("stale-enqueue");
    small_limits(&lab);
    let a = lab.connect("a");
    // v1：把 src/big.rs 撑过上限。
    lab.publish(&a, "src/big.rs", &lines("x", 12));
    let st_a = lab.aigit(&a, &["--json", "status"]);
    let change = st_a["status"]["change"]["id"].as_str().unwrap().to_string();
    let show1 = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let v1 = show1["version"]["commit"].as_str().unwrap().to_string();

    // v2：把 src/big.rs 缩回上限以内，同时新增 src/other.rs。
    lab.write(&a, "src/other.rs", "fn ok() {}\n");
    lab.publish(&a, "src/big.rs", &lines("x", 5));
    let show2 = lab.aigit(&lab.repo(), &["--json", "show", &change]);
    let v2 = show2["version"]["commit"].as_str().unwrap().to_string();
    assert_ne!(v1, v2);

    // 对旧版本 v1 发出 enqueued 事件：不能把 state.json 里已经记好的 v2 回退覆盖成 v1。
    lab.on_event(&[serde_json::json!({
        "seq": 999_999,
        "time": 1_700_000_000,
        "kind": "enqueued",
        "change": change,
        "data": {"version": v1}
    })]);

    let raw = std::fs::read_to_string(lab.repo().join(".git/aigit/bigfile/state.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let rec = &saved["changes"][&change];
    assert_eq!(
        rec["version"], v2,
        "旧版 enqueued 不能把 version 覆盖回 v1：{rec}"
    );
    let paths = rec["paths"].as_array().unwrap();
    assert!(
        paths.iter().any(|p| p == "src/other.rs"),
        "旧版 enqueued 不能抹掉 v2 的 paths：{rec}"
    );
    assert!(
        rec["crossed"].as_object().unwrap().is_empty(),
        "旧版 enqueued 不能把 crossed 回退成 v1 的超限集合：{rec}"
    );
}
