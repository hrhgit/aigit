//! 热点榜：同时在改的改动数、撞上几次、撞在哪一类、现在适不适合拆，和 `aigit-bigfile.days`。

mod common;
use common::Lab;
use serde_json::{Value, json};

fn row<'a>(st: &'a Value, path: &str) -> &'a Value {
    st["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == path)
        .unwrap_or_else(|| panic!("{path} 不在榜上：{st}"))
}

fn base(lab: &Lab, file: &str, content: &str) {
    let r = lab.repo();
    lab.write(&r, file, content);
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "base"]);
    lab.aigit(&r, &["--json", "status"]);
}

const CODE: &str = "fn a() {\n    1\n}\n\nfn b() {\n    2\n}\n\nfn c() {\n    3\n}\n";

#[test]
fn appends_at_the_end_count_once_per_pair_and_again_with_main() {
    let lab = Lab::new("tail");
    base(&lab, "CHANGES.txt", "one\ntwo\n");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "CHANGES.txt", "one\ntwo\nfrom a\n");
    lab.publish(&b, "CHANGES.txt", "one\ntwo\nfrom b\n");
    let st = lab.status();
    let r = row(&st, "CHANGES.txt");
    assert_eq!(r["conflicts"], 1, "两边各发一次，算一次：{st}");
    assert_eq!(r["with_main"], 0);
    assert_eq!(r["inserts"], 1);
    assert_eq!(r["kind"], "tail");
    assert!(r["advice"].as_str().unwrap().contains("merge=union"));
    assert_eq!(r["busy"], 2);
    assert_eq!(r["ready"], false);
    assert_eq!(r["touching"].as_array().unwrap().len(), 2);
    assert_eq!(r["lines"], 2);
    assert_eq!(r["over"], Value::Null);
    assert_eq!(st["conflicts"], 1);
    assert_eq!(st["inserts"], 1);

    lab.land(&a);
    let st = lab.status();
    let r = row(&st, "CHANGES.txt");
    assert_eq!(r["conflicts"], 2, "a 落地后 b 和主干撞：{st}");
    assert_eq!(r["with_main"], 1);
    assert_eq!(r["touching"].as_array().unwrap().len(), 1);
    let text = lab.bigfile(&["status"]).out;
    assert!(text.contains("CHANGES.txt"), "{text}");
    assert!(text.contains("撞上 2 次，多半撞在文件末尾"), "{text}");
    assert!(text.contains("正在改它的改动"), "{text}");

    // b 的改动关掉了：没有在途的改动碰它（ready=true），但 2 行小文件不建议按主题拆。
    lab.aigit(&b, &["--json", "close"]);
    lab.deliver();
    let st = lab.status();
    let r = row(&st, "CHANGES.txt");
    assert_eq!(r["ready"], true, "{st}");
    assert_eq!(r["suggest_split"], false, "2 行小文件不应推荐拆：{st}");
    let text_after = lab.bigfile(&["status"]).out;
    assert!(
        !text_after.contains("现在适合拆"),
        "小文件不应输出“现在适合拆”：\n{text_after}"
    );
    assert!(
        text_after.contains("merge=union"),
        "小清单文件仍应提示 merge=union：\n{text_after}"
    );
}

#[test]
fn same_section_again_and_again() {
    let lab = Lab::new("same");
    base(&lab, "src/lib.rs", CODE);
    let dirs: Vec<_> = ["a", "b", "c"].iter().map(|n| lab.connect(n)).collect();
    for (i, d) in dirs.iter().enumerate() {
        lab.publish(
            d,
            "src/lib.rs",
            &CODE.replace("    2\n", &format!("    2{i}\n")),
        );
    }
    let st = lab.status();
    let r = row(&st, "src/lib.rs");
    assert_eq!(r["conflicts"], 3, "三对：{st}");
    assert_eq!(r["busy"], 3);
    assert_eq!(r["inserts"], 0);
    assert_eq!(r["kind"], "same");
    assert!(r["advice"].as_str().unwrap().contains("拆文件没用"));
    assert_eq!(
        r["regions"],
        json!([{"region": "fn b() {", "conflicts": 3}])
    );
}

#[test]
fn scattered_hunks_and_the_split_task() {
    let lab = Lab::new("scattered");
    lab.config("aigit-bigfile.warnLines", "5");
    base(&lab, "src/lib.rs", CODE);
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(
        &a,
        "src/lib.rs",
        &CODE
            .replace("    1\n", "    1a\n")
            .replace("    3\n", "    3a\n"),
    );
    lab.publish(
        &b,
        "src/lib.rs",
        &CODE
            .replace("    1\n", "    1b\n")
            .replace("    3\n", "    3b\n"),
    );
    let st = lab.status();
    let r = row(&st, "src/lib.rs");
    assert_eq!(r["kind"], "scattered", "{st}");
    assert_eq!(r["advice"], "按主题拆文件");
    assert_eq!(r["over"], "warn");

    let t = lab.bigfile(&["task", "src/lib.rs", "--json"]).json;
    assert_eq!(t["ok"], true, "{t}");
    assert_eq!(t["lines"], 11);
    assert_eq!(t["conflicts"], 1);
    assert_eq!(t["kind"], "scattered");
    assert_eq!(t["ready"], false);
    let outline: Vec<&str> = t["outline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["text"].as_str().unwrap())
        .collect();
    assert_eq!(outline, ["fn a() {", "fn b() {", "fn c() {"]);
    assert_eq!(t["outline"][1]["line"], 5);
    let text = lab.bigfile(&["task", "./src/lib.rs"]).out;
    assert!(text.starts_with("# 拆分任务：`src/lib.rs`"), "{text}");
    assert!(text.contains("现在 11 行，上限 1000 行"), "{text}");
    assert!(text.contains("撞上 1 次，多半散在各处"), "{text}");
    assert!(text.contains("- 5：fn b() {"), "{text}");
    assert!(text.contains("只挪代码不改行为"), "{text}");
    assert!(text.contains("还有 2 个改动在改它"), "{text}");
}

#[test]
fn docs_task_outline_and_hot_sections() {
    let lab = Lab::new("doc-task");
    let doc = "# 标题\n\n## 一\n\n甲\n\n## 二\n\n乙\n";
    base(&lab, "docs/x.md", doc);
    let dirs: Vec<_> = ["a", "b", "c"].iter().map(|n| lab.connect(n)).collect();
    for (i, d) in dirs.iter().enumerate() {
        lab.publish(d, "docs/x.md", &doc.replace("乙", &format!("乙{i}")));
    }
    let t = lab.bigfile(&["task", "docs/x.md", "--json"]).json;
    assert_eq!(t["doc"], true);
    assert_eq!(t["max"], 300);
    let outline: Vec<i64> = t["outline"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["line"].as_i64().unwrap())
        .collect();
    assert_eq!(outline, [1, 3, 7]);
    assert_eq!(t["regions"], json!([{"region": "## 二", "conflicts": 3}]));
    let text = lab.bigfile(&["task", "docs/x.md"]).out;
    assert!(text.contains("撞得多的段落：\n- ## 二：3 次"), "{text}");
}

#[test]
fn days_window_and_repeated_events() {
    let lab = Lab::new("days");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let old = now - 30 * 86_400;
    let ev = |seq: i64, time: i64, change: &str, with: Value| {
        json!({"seq": seq, "time": time, "kind": "conflict_found", "change": change,
               "data": {"with": with, "paths": ["old.txt"]}})
    };
    let batch = [
        ev(1_000_001, old, "c1", Value::Null),
        ev(1_000_002, old, "c2", json!("c3")),
        ev(1_000_003, old, "c3", json!("c2")),
        json!({"seq": 1_000_004, "time": old, "kind": "something_new", "change": null, "data": {}}),
    ];
    lab.on_event(&batch);
    // 同一批再给一次：按序号认出来，不多数。
    lab.on_event(&batch);
    let st = lab.status();
    assert!(
        st["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["path"] != "old.txt"),
        "14 天以前的不算：{st}"
    );
    lab.config("aigit-bigfile.days", "60");
    let st = lab.status();
    assert_eq!(st["days"], 60);
    let r = row(&st, "old.txt");
    assert_eq!(r["conflicts"], 2, "{st}");
    assert_eq!(r["with_main"], 1);
    assert_eq!(r["lines"], Value::Null);
    assert_eq!(r["kind"], Value::Null);
    assert!(r["advice"].as_str().unwrap().contains("归不了类"));
}

#[test]
fn prepared_conflict_paths_follow_pair_changes_in_order() {
    let lab = Lab::new("conflict-batch");
    let found = |seq: i64, a: &str, b: &str, paths: Value| {
        json!({"seq": seq, "kind": "conflict_found", "change": a,
               "data": {"with": b, "paths": paths}})
    };
    let batch = [
        found(100, "a", "b", json!(["x", null, "x", 1, "y"])),
        found(101, "b", "a", json!(["y", "x"])),
        found(102, "a", "b", json!(["x", "z"])),
        json!({"seq": 103, "kind": "conflict_cleared", "change": "b", "data": {"with": "a"}}),
        found(104, "b", "a", json!(["x", "x"])),
    ];
    lab.on_event(&batch);
    lab.on_event(&batch);
    let repo = aigit_bigfile::git::Repo::discover(&lab.repo()).unwrap();
    let state = aigit_bigfile::state::read(&repo).unwrap();
    assert_eq!(state.seq, 104);
    assert_eq!(state.pairs["a|b"], ["x".to_string()].into());
    assert_eq!(state.files.len(), 3);
    assert_eq!(state.files["x"].hits.len(), 2);
    assert_eq!(state.files["y"].hits.len(), 1);
    assert_eq!(state.files["z"].hits.len(), 1);
}

#[test]
fn unreadable_state_starts_over() {
    let lab = Lab::new("recover");
    let dir = lab.repo().join(".git/aigit/bigfile");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("state.json"), "{trunc").unwrap();

    // 只读 status 不能改动磁盘，也不能让下一次读丢掉 recovered。
    let st1 = lab.status();
    assert!(st1["recovered"].is_i64(), "{st1}");
    assert!(
        dir.join("state.json").exists(),
        "只读 status 不应移走 state.json"
    );
    assert!(
        !dir.join("state.json.bad").exists(),
        "只读 status 不应创建 state.json.bad"
    );
    let st2 = lab.status();
    assert!(
        st2["recovered"].is_i64(),
        "重复只读不应丢失 recovered：{st2}"
    );
    assert!(!dir.join("state.json.bad").exists());

    // 只有持 state.lock 的写路径（on-event）才隔离坏文件并落盘 recovered。
    lab.on_event(&[]);
    assert!(dir.join("state.json.bad").exists());
    assert!(dir.join("state.json").exists());
    let st3 = lab.status();
    assert!(
        st3["recovered"].is_i64(),
        "写路径落盘后 status 仍应看到 recovered：{st3}"
    );
}

#[test]
fn past_the_warn_line_is_only_listed() {
    let lab = Lab::new("warn");
    lab.mock_agent();
    lab.config("aigit-bigfile.docWarnLines", "3");
    lab.config("aigit-bigfile.warnLines", "4");
    let a = lab.connect("a");
    lab.publish(&a, "guide.md", "1\n2\n3\n4\n");
    lab.publish(&a, "src/x.rs", "1\n2\n3\n4\n5\n");
    lab.publish(&a, "src/y.rs", "1\n2\n3\n4\n5\n6\n7\n");
    assert!(lab.agent_calls().is_empty(), "只过提醒线不跟 agent 说");
    lab.land(&a);
    let st = lab.status();
    let paths: Vec<&str> = st["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["src/y.rs", "src/x.rs", "guide.md"],
        "没撞过的按行数排：{st}"
    );
    assert_eq!(row(&st, "guide.md")["over"], "warn");
    assert_eq!(row(&st, "guide.md")["warn"], 3);
    assert_eq!(row(&st, "src/x.rs")["advice"], "还没撞过，行数只当早期信号");
    assert_eq!(st["limits"]["docWarnLines"], 3);
    // 两条线都写 0：什么都不列。
    for key in ["warnLines", "maxLines", "docWarnLines", "docMaxLines"] {
        lab.config(&format!("aigit-bigfile.{key}"), "0");
    }
    assert!(lab.status()["files"].as_array().unwrap().is_empty());
}

#[test]
fn preexisting_open_change_marks_file_not_ready() {
    let lab = Lab::new("reconcile-touching");
    lab.config("aigit-bigfile.warnLines", "3");
    base(&lab, "src/big.rs", "1\n2\n3\n4\n5\n");
    let a = lab.connect("a");
    lab.publish(&a, "src/big.rs", "1\n2\n3\n4\n5\n6\n");

    // 抹掉插件状态文件（模拟先有改动后装插件或状态重建），status/task 仍须经 aigit ls 认出在途改动。
    let _ = std::fs::remove_file(lab.repo().join(".git/aigit/bigfile/state.json"));
    let st = lab.status();
    let r = row(&st, "src/big.rs");
    assert_eq!(r["ready"], false, "在途改动仍在改它，不能误报 ready：{st}");
    assert_eq!(r["touching"].as_array().unwrap().len(), 1, "{st}");

    let t = lab.bigfile(&["task", "src/big.rs", "--json"]).json;
    assert_eq!(t["ready"], false, "{t}");
    assert_eq!(t["touching"].as_array().unwrap().len(), 1, "{t}");
}

#[test]
fn rst_heading_conflict_not_misclassified_as_inserts() {
    let lab = Lab::new("rst-conflict");
    // 让 `=======` 本身成为文件末尾冲突块 base 段的唯一一行并被双方改掉：
    // 旧版固定 7 字符标记会把 `=======` 当成分隔符、把 base_len 切为 0 并误判为 tail/inserts。
    let doc = "Intro\n=====\n\nSection\n=======\n";
    base(&lab, "docs/guide.rst", doc);
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "docs/guide.rst", "Intro\n=====\n\nSection\n-------\n");
    lab.publish(&b, "docs/guide.rst", "Intro\n=====\n\nSection\n~~~~~~~\n");
    let st = lab.status();
    let r = row(&st, "docs/guide.rst");
    assert_eq!(r["conflicts"], 1, "{st}");
    assert_eq!(
        r["inserts"], 0,
        "含 7 个 `=` RST 下划线的修改冲突不能误判成纯插入：{st}"
    );
    assert_ne!(r["kind"], "tail", "{st}");
}

#[test]
fn small_files_and_same_section_do_not_give_contradictory_split_advice() {
    let lab = Lab::new("small-consistent");
    // 1. 11 行文件反复撞在同一段（same）：说“拆文件没用”，且绝不再说“现在适合拆”。
    // 2. 11 行文件只撞过 1 次（单段单次）：不标“散在各处”，不建议“按主题拆文件”，也不说“现在适合拆”。
    base(&lab, "src/greet.py", CODE);
    base(&lab, "src/app.py", CODE);
    let dirs: Vec<_> = ["a", "b", "c"].iter().map(|n| lab.connect(n)).collect();
    for (i, d) in dirs.iter().enumerate() {
        lab.publish(
            d,
            "src/greet.py",
            &CODE.replace("    2\n", &format!("    2{i}\n")),
        );
    }
    lab.publish(&dirs[0], "src/app.py", &CODE.replace("    1\n", "    1a\n"));
    lab.publish(&dirs[1], "src/app.py", &CODE.replace("    1\n", "    1b\n"));

    for d in &dirs {
        lab.aigit(d, &["--json", "close"]);
    }
    lab.deliver();

    let st = lab.status();
    let greet = row(&st, "src/greet.py");
    assert_eq!(greet["kind"], "same", "{st}");
    assert_eq!(greet["suggest_split"], false, "{st}");
    assert!(greet["advice"].as_str().unwrap().contains("拆文件没用"));

    let app = row(&st, "src/app.py");
    assert_eq!(app["conflicts"], 1, "{st}");
    assert!(app["kind"].is_null(), "单段单次撞上不应标 scattered：{st}");
    assert_eq!(app["suggest_split"], false, "{st}");
    assert!(
        !app["advice"].as_str().unwrap().contains("按主题拆文件"),
        "小文件不应建议按主题拆文件：{app}"
    );

    let text = lab.bigfile(&["status"]).out;
    assert!(
        !text.contains("现在适合拆"),
        "小文件与 same 都不应出现“现在适合拆”：\n{text}"
    );

    // 3. 真正需要拆的大文件（超过上限且无在途改动碰它）才显示“现在适合拆”。
    lab.config("aigit-bigfile.warnLines", "5");
    lab.config("aigit-bigfile.maxLines", "8");
    let big_text = lab.bigfile(&["status"]).out;
    let st_big = lab.status();
    let app_big = row(&st_big, "src/app.py");
    assert_eq!(app_big["over"], "max", "{st_big}");
    assert_eq!(app_big["suggest_split"], true, "{st_big}");
    assert!(
        big_text.contains("现在适合拆"),
        "超过必须拆上限且无在途改动时应显示“现在适合拆”：\n{big_text}"
    );
    // 而反复撞在同一段的 greet.py 即使过了 max，advice 仍说“拆文件没用”，suggest_split 仍为 false。
    let greet_big = row(&st_big, "src/greet.py");
    assert_eq!(greet_big["suggest_split"], false, "{st_big}");
}
