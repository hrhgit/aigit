//! 名字命中的 `within` 分类、`summary.by_within` 计数与旧状态兼容。
//!
//! 依赖图知道的文件（`.rs`、`.py`、`.ts`）只算代码里的名字，命中都是 `code`；注释、字符串的分类只在
//! 图不知道的文件（这里用 `.c`、`.sh`）上按文本切时用到，所以这些例子放在那样的文件里。

mod common;
use common::Lab;
use std::collections::HashMap;
use std::fs;

#[test]
fn within_classifies_all_contexts_end_to_end() {
    let lab = Lab::new("within-kinds");
    let r = lab.repo();
    lab.write(&r, "src/lib.c", "void old_helper(void);\n");
    lab.write(&r, "src/lib.sh", "old_helper() { :; }\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "seed c and sh"]);
    lab.aigit(&r, &["status"]);

    let deleter = lab.connect("del");
    lab.write(&deleter, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.write(&deleter, "src/lib.c", "void keep_me(void);\n");
    lab.write(&deleter, "src/lib.sh", "keep_me() { :; }\n");
    lab.publish(&deleter);

    let cases = [
        (
            "code",
            "src/u_code.rs",
            "fn f() {\n    old_helper();\n}\n",
            "code",
        ),
        ("slash", "src/u_slash.c", "// old_helper\n", "comment"),
        ("hash", "src/u_hash.sh", "# old_helper\n", "comment"),
        (
            "attr",
            "src/u_attr.c",
            "#[derive(old_helper)]\nstruct S;\n",
            "code",
        ),
        (
            "str",
            "src/u_str.c",
            "const S: &str = \"old_helper\";\n",
            "string",
        ),
        (
            "esc",
            "src/u_esc.c",
            "const S: &str = \"say \\\"old_helper\\\"\";\n",
            "string",
        ),
        (
            "star",
            "src/u_star.c",
            "/*\n * old_helper\n */\n",
            "comment",
        ),
    ];

    let mut expected = HashMap::new();
    for (name, file, content, want) in cases {
        let dir = lab.connect(name);
        lab.write(&dir, file, content);
        let chg = lab.publish(&dir);
        expected.insert(chg, (name, want));
    }

    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), cases.len(), "{st}");

    for h in hits {
        let chg = h["change"].as_str().unwrap();
        let (label, want) = expected[chg];
        assert_eq!(h["within"], want, "case {label}: {h}");
    }

    let by = &st["summary"]["by_within"];
    assert_eq!(by["code"]["hits"], 2, "{st}");
    assert_eq!(by["comment"]["hits"], 3, "{st}");
    assert_eq!(by["string"]["hits"], 2, "{st}");
}

#[test]
fn summary_by_within_tracks_tested_and_blamed_and_renders_text() {
    let lab = Lab::new("within-summary");
    let r = lab.repo();
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.migration.paths",
            "migrations/*.sql",
        ],
    );
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.migration.pattern",
            r"^migrations/(\d+)_",
        ],
    );
    lab.git(
        &r,
        &["config", "aigit-crosscheck.unique.migration.in", "path"],
    );

    lab.write(&r, "src/lib.c", "void old_helper(void);\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "seed c"]);
    lab.aigit(&r, &["status"]);

    let del = lab.connect("del");
    lab.write(&del, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.write(&del, "src/lib.c", "void keep_me(void);\n");
    lab.publish(&del);

    let c_code = lab.connect("c-code");
    lab.write(&c_code, "src/a.rs", "fn a() {\n    old_helper();\n}\n");
    lab.publish(&c_code);

    let c_comment = lab.connect("c-comment");
    lab.write(&c_comment, "src/b.c", "// old_helper\n");
    lab.publish(&c_comment);

    let c_string = lab.connect("c-string");
    lab.write(&c_string, "src/c.c", "const X: &str = \"old_helper\";\n");
    lab.publish(&c_string);

    // 再加一条唯一编号命中（within 为 null），不应计入 by_within。
    let c_uniq = lab.connect("c-uniq");
    lab.write(&c_uniq, "migrations/0001_dup.sql", "create table dup;\n");
    lab.publish(&c_uniq);

    lab.check();

    // del、c_code、c_comment 落地；c_string 和 c_uniq 不落地。
    lab.land(&del);
    let code_landing = lab.land(&c_code);
    let comment_landing = lab.land(&c_comment);

    let fail_note = format!(
        "tests: fail\n- all：失败，源自 {}\nculprit: {code_landing}",
        &code_landing[..8]
    );
    lab.git(
        &r,
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            &fail_note,
            &code_landing,
        ],
    );
    lab.git(
        &r,
        &[
            "notes",
            "--ref=aigit",
            "append",
            "-m",
            "tests: pass",
            &comment_landing,
        ],
    );

    let st = lab.status();
    let s = &st["summary"];
    assert_eq!(s["hits"], 4, "{st}");
    assert_eq!(s["tested"], 2, "{st}");
    assert_eq!(s["blamed"], 1, "{st}");

    let by = &s["by_within"];
    assert_eq!(by["code"]["hits"], 1, "{st}");
    assert_eq!(by["code"]["tested"], 1, "{st}");
    assert_eq!(by["code"]["blamed"], 1, "{st}");

    assert_eq!(by["comment"]["hits"], 1, "{st}");
    assert_eq!(by["comment"]["tested"], 1, "{st}");
    assert_eq!(by["comment"]["blamed"], 0, "{st}");

    assert_eq!(by["string"]["hits"], 1, "{st}");
    assert_eq!(by["string"]["tested"], 0, "{st}");
    assert_eq!(by["string"]["blamed"], 0, "{st}");

    // 唯一编号命中 within 为 null。
    let uniq_hit = st["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["kind"] == "unique")
        .expect("unique hit");
    assert!(uniq_hit["within"].is_null(), "{uniq_hit}");

    // 给人看的 status 文字输出也列出按 within 的计数。
    let text = lab.crosscheck_text(&["-C", r.to_str().unwrap(), "status"]);
    assert!(text.contains("code 1（测 1 / 怪 1）"), "{text}");
    assert!(text.contains("comment 1（测 1 / 怪 0）"), "{text}");
    assert!(text.contains("string 1（测 0 / 怪 0）"), "{text}");
}

#[test]
fn legacy_state_without_within_reads_as_null() {
    let lab = Lab::new("within-legacy");
    let state_dir = lab.repo().join(".git/aigit/crosscheck");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(
        state_dir.join("state.json"),
        r#"{
  "format": 1,
  "hits": [
    {
      "kind": "name",
      "rule": null,
      "key": "old_helper",
      "change": "1111111111111111",
      "other": "2222222222222222",
      "other_landed": false,
      "at": {"file": "src/a.rs", "line": 1, "text": "old_helper();"},
      "other_at": {"file": "src/lib.rs", "line": 0, "text": ""},
      "first_seen": 100,
      "last_seen": 100,
      "active": true
    }
  ],
  "checked_main": null,
  "checked_at": null
}"#,
    )
    .unwrap();

    let st = lab.status();
    assert_eq!(st["recovered"], false, "{st}");
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{st}");
    assert!(hits[0]["within"].is_null(), "{st}");
    assert_eq!(st["summary"]["hits"], 1, "{st}");
    assert_eq!(st["summary"]["by_within"]["code"]["hits"], 0, "{st}");
    assert_eq!(st["summary"]["by_within"]["comment"]["hits"], 0, "{st}");
    assert_eq!(st["summary"]["by_within"]["string"]["hits"], 0, "{st}");
}
