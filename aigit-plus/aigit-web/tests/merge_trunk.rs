//! 多机共有主干合并提交测试：`aigit-web` 的 `main.landings` 按第一父步序排先后，
//! 同一步里合并提交第二父一侧带进来的落地跟在那一步下面。

mod common;

use common::{Lab, get_json};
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
    extra_trailers: &str,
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
    let land_msg =
        format!("{title}\n\nAigit-Change: {change}\nAigit-Version: {ver}\n{extra_trailers}");
    let land = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", parent, "-m", &land_msg],
    );
    (ver, land)
}

#[test]
fn landings_include_side_branch_commits_under_their_merge_step() {
    let lab = Lab::new("merge-landings");
    let base = lab.main_commit();

    // 第一父步：a 落地 A1。
    let a = lab.connect("a");
    lab.write(&a, "f.txt", "from-a1\n");
    let land_a = lab.aigit(&a, &["land"]);
    assert_eq!(land_a["entry"]["state"], "landed", "{land_a}");
    lab.settle();
    let a1 = lab.main_commit();

    // 侧边分支（自 base 分叉）：S1 -> S2。
    let ch_s1 = "11111111111111111111111111111111";
    let ch_s2 = "22222222222222222222222222222222";
    let (v_s1, s1) = commit_side_landing(
        &lab,
        &base,
        &[("s1.txt", "s1\n")],
        ch_s1,
        "side s1",
        "Aigit-Machine: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa peerbox\nAigit-Agent: codex/1234abcd\n",
    );
    let (v_s2, s2) = commit_side_landing(&lab, &s1, &[("s2.txt", "s2\n")], ch_s2, "side s2", "");

    // 合并提交 M(p1=A1, p2=S2)，经 advance(shared: true) 并入主干。
    let m_tree = make_tree(&lab, &a1, &[("s1.txt", "s1\n"), ("s2.txt", "s2\n")]);
    let m = lab.git(
        &lab.repo(),
        &[
            "commit-tree",
            &m_tree,
            "-p",
            &a1,
            "-p",
            &s2,
            "-m",
            "并入 peerbox 的 2 次落地",
        ],
    );
    let adv_req = json!({"protocol": 2, "op": "advance", "commit": m, "shared": true});
    let (ok, r) = lab.try_aigit(&lab.repo(), &["request"], Some(&adv_req.to_string()));
    assert!(ok, "{r}");
    for (ch, v) in [(ch_s1, &v_s1), (ch_s2, &v_s2)] {
        let req = json!({"protocol": 2, "op": "publish", "change": ch, "commit": v});
        let (ok, r) = lab.try_aigit(&lab.repo(), &["request"], Some(&req.to_string()));
        assert!(ok, "{r}");
    }

    // M 之后再落一步 C1。
    let c = lab.connect("c");
    lab.write(&c, "g.txt", "from-c1\n");
    let land_c = lab.aigit(&c, &["land"]);
    assert_eq!(land_c["entry"]["state"], "landed", "{land_c}");
    lab.settle();
    let c1 = lab.main_commit();

    let addr = lab.start();
    let state = get_json(addr, "/api/state");
    let landings = state["main"]["landings"]
        .as_array()
        .expect("main.landings 应为数组");
    let commits: Vec<&str> = landings
        .iter()
        .filter_map(|l| l["commit"].as_str())
        .collect();

    assert_eq!(
        commits,
        vec![
            c1.as_str(),
            m.as_str(),
            s2.as_str(),
            s1.as_str(),
            a1.as_str(),
            base.as_str(),
        ],
        "落地列表应按第一父步序排先后，侧边落地 S2/S1 跟在合并步 M 下面：{state}"
    );

    let s1_row = landings
        .iter()
        .find(|l| l["commit"] == s1.as_str())
        .unwrap();
    assert_eq!(s1_row["change"], ch_s1, "{s1_row}");
    assert_eq!(s1_row["who"]["machine"], "peerbox", "{s1_row}");
    assert_eq!(s1_row["who"]["agent"], "codex/1234abcd", "{s1_row}");
}
