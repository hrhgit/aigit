//! 多机共有主干合并提交测试：`aigit-crosscheck` 的 `who_on_main*` 与 `main_log`
//! 看够得着的全部历史（含合并提交第二父一侧的落地）。

mod common;

use common::{Lab, MAIN};
use serde_json::json;

fn make_tree(lab: &Lab, base: &str, files: &[(&str, &str)]) -> String {
    let wt = lab.root.join("scratch-tree");
    if !wt.exists() {
        lab.git(
            &lab.repo(),
            &["worktree", "add", "--detach", wt.to_str().unwrap(), base],
        );
    } else {
        lab.git(&wt, &["checkout", "-q", "--detach", "--force", base]);
        lab.git(&wt, &["clean", "-fdx", "-q"]);
    }
    for (path, content) in files {
        lab.write(&wt, path, content);
    }
    lab.git(&wt, &["add", "-A"]);
    lab.git(&wt, &["write-tree"])
}

fn commit_side_landing(
    lab: &Lab,
    parent: &str,
    files: &[(&str, &str)],
    change: &str,
    title: &str,
) -> (String, String) {
    let tree = make_tree(lab, parent, files);
    let ver_msg = format!("{title}\n\nAigit-Change: {change}\n");
    let ver = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", parent, "-m", &ver_msg],
    );
    lab.git(
        &lab.repo(),
        &["update-ref", &format!("refs/aigit/v/{ver}"), &ver],
    );
    let land_msg = format!("{title}\n\nAigit-Change: {change}\nAigit-Version: {ver}\n");
    let land = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", parent, "-m", &land_msg],
    );
    (ver, land)
}

fn advance_shared_merge(
    lab: &Lab,
    p1: &str,
    p2: &str,
    files: &[(&str, &str)],
    msg: &str,
    publish: &[(&str, &str)],
) -> String {
    let m_tree = make_tree(lab, p1, files);
    let m = lab.git(
        &lab.repo(),
        &["commit-tree", &m_tree, "-p", p1, "-p", p2, "-m", msg],
    );
    let adv_req = json!({"protocol": 2, "op": "advance", "commit": m, "shared": true});
    let r = lab.aigit_raw(
        &lab.repo(),
        &["request"],
        &[],
        Some(adv_req.to_string().as_bytes()),
    );
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    for (ch, ver) in publish {
        let req = json!({"protocol": 2, "op": "publish", "change": ch, "commit": ver});
        let r = lab.aigit_raw(
            &lab.repo(),
            &["request"],
            &[],
            Some(req.to_string().as_bytes()),
        );
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
    }
    m
}

#[test]
fn who_on_main_attributes_name_deletion_on_second_parent() {
    let lab = Lab::new("cc-merge-name");
    let base = lab.main_commit();

    // u 在途，使用 old_helper。
    let u = lab.connect("u");
    lab.write(&u, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let ch_u = lab.publish(&u);

    // 第一父：a 落地无关改动。
    let a = lab.connect("a");
    lab.write(&a, "notes.txt", "a1\n");
    let a1 = lab.land(&a);

    // 第二父：侧边落地 S1 删掉了 old_helper。
    let ch_s1 = "11111111111111111111111111111111";
    let (v_s1, s1) = commit_side_landing(
        &lab,
        &base,
        &[("src/lib.rs", "pub fn keep_me() {}\n")],
        ch_s1,
        "side delete old_helper",
    );
    let m = advance_shared_merge(
        &lab,
        &a1,
        &s1,
        &[("src/lib.rs", "pub fn keep_me() {}\n")],
        "merge side deletion",
        &[(ch_s1, &v_s1)],
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["change"], ch_u.as_str(), "{h}");
    assert_eq!(h["other_landed"], true, "{h}");
    assert_eq!(
        h["other"], ch_s1,
        "应归因到侧边落地改动 {ch_s1}（而非合并提交 {m} 丢掉改动号）：{h}"
    );
    assert_eq!(
        h["other_commit"],
        s1.as_str(),
        "应指向侧边落地提交 S1（而非合并提交 {m}）：{h}"
    );
}

#[test]
fn who_added_on_main_attributes_unique_path_on_second_parent() {
    let lab = Lab::new("cc-merge-unique");
    lab.config("aigit-crosscheck.unique.mig.paths", "migrations/*.sql");
    lab.config("aigit-crosscheck.unique.mig.pattern", r"^migrations/(\d+)_");
    lab.config("aigit-crosscheck.unique.mig.in", "path");
    let base = lab.main_commit();

    // u 新增 0002_u.sql。
    let u = lab.connect("u");
    lab.write(&u, "migrations/0002_u.sql", "select 1;\n");
    let ch_u = lab.publish(&u);

    // 第一父：无关落地。
    let a = lab.connect("a");
    lab.write(&a, "notes.txt", "a1\n");
    let a1 = lab.land(&a);

    // 第二父：侧边落地新增 0002_side.sql。
    let ch_s1 = "22222222222222222222222222222222";
    let (v_s1, s1) = commit_side_landing(
        &lab,
        &base,
        &[("migrations/0002_side.sql", "select 2;\n")],
        ch_s1,
        "side add mig 0002",
    );
    let m = advance_shared_merge(
        &lab,
        &a1,
        &s1,
        &[("migrations/0002_side.sql", "select 2;\n")],
        "merge side migration",
        &[(ch_s1, &v_s1)],
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["kind"], "unique", "{h}");
    assert_eq!(h["change"], ch_u.as_str(), "{h}");
    assert_eq!(
        h["other"], ch_s1,
        "唯一路径归因应认出侧边落地改动 {ch_s1}（而非合并提交 {m}）：{h}"
    );
    assert_eq!(h["other_commit"], s1.as_str(), "{h}");
}

#[test]
fn self_landing_on_second_parent_does_not_false_positive() {
    let lab = Lab::new("cc-merge-self");
    lab.config("aigit-crosscheck.unique.err.paths", "errors.txt");
    lab.config("aigit-crosscheck.unique.err.pattern", r"^(E\d+)\b");
    let base = lab.main_commit();

    // u 先发第一版加了 E300。
    let u = lab.connect("u");
    let content_v1 = "E100 not found\nE200 denied\nE300 mine\n";
    lab.write(&u, "errors.txt", content_v1);
    let ch_u = lab.publish(&u);
    let u_ver = lab.aigit(&lab.repo(), &["show", &ch_u])["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    // 模拟 u 早先这一版在另一侧落地 S_me，随后并入主干 M(p1=A1, p2=S_me)。
    let a = lab.connect("a");
    lab.write(&a, "notes.txt", "a1\n");
    let a1 = lab.land(&a);

    let s_tree = make_tree(&lab, &base, &[("errors.txt", content_v1)]);
    let land_msg = format!("self early landing\n\nAigit-Change: {ch_u}\nAigit-Version: {u_ver}\n");
    let s_me = lab.git(
        &lab.repo(),
        &["commit-tree", &s_tree, "-p", &base, "-m", &land_msg],
    );
    advance_shared_merge(
        &lab,
        &a1,
        &s_me,
        &[("errors.txt", content_v1)],
        "merge self landing on p2",
        &[],
    );

    // u 继续改别的文件（改动仍开着，相对 origin 仍净增了 E300）。
    lab.write(&u, "readme.txt", "extra\n");
    lab.publish(&u);

    lab.check();
    let hits = lab.active();
    assert!(
        hits.is_empty(),
        "自己在第二父一侧的早先落地不应误报为重号冲突：{hits:?}"
    );
}

#[test]
fn main_log_correlates_side_branch_landing_and_ignores_pre_merge_pass_note() {
    let lab = Lab::new("cc-merge-main-log");
    let base = lab.main_commit();

    // a 删 old_helper，b 用 old_helper；先检查记下命中（first_seen）。
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ch_a = lab.publish(&a);
    let extra_src = "fn extra() {\n    old_helper();\n}\n";
    lab.write(&b, "src/extra.rs", extra_src);
    let ch_b = lab.publish(&b);
    lab.check();

    // 第一父：a 先落地并测过 tests: pass。
    let a1 = lab.land(&a);
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", "tests: pass", &a1],
    );

    // 第二父：b 的落地 S_b 在侧边（时间戳确保 >= first_seen），经合并提交 M(p1=A1, p2=S_b) 并入主干。
    let (v_b, s_b) = commit_side_landing(
        &lab,
        &base,
        &[("src/extra.rs", extra_src)],
        &ch_b,
        "side b landing",
    );
    let m = advance_shared_merge(
        &lab,
        &a1,
        &s_b,
        &[("src/extra.rs", extra_src)],
        "merge b on p2",
        &[(&ch_b, &v_b)],
    );

    // 测试在合并提交 M 上失败，并归因到侧边提交 S_b。
    let note = format!(
        "tests: fail\n- all：失败，源自 {}\nculprit: {s_b}",
        &s_b[..8]
    );
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &note, MAIN],
    );
    assert_eq!(lab.main_commit(), m);

    let st = lab.status();
    let h = &st["hits"][0];
    assert_eq!(h["change"], ch_b.as_str(), "{st}");
    assert_eq!(h["other"], ch_a.as_str(), "{st}");
    assert_eq!(
        h["landing"],
        s_b.as_str(),
        "main_log 应找到侧边落地 S_b：{st}"
    );
    assert_eq!(
        h["tests"], "fail",
        "侧边落地应对应合并步 M 的 tests: fail，不能误取合并前 A1 的 tests: pass：{st}"
    );
    assert_eq!(h["blamed"], true, "{st}");
    assert_eq!(st["summary"]["blamed"], 1, "{st}");
    assert_eq!(st["summary"]["blamed_landings"], 1, "{st}");
    assert!(
        st["summary"]["missed"].as_array().unwrap().is_empty(),
        "{st}"
    );
}
