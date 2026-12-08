//! Conflict refresh correctness tests (#4) and full-pairwise oracle checks:
//! cross-baseline renames, directory renames, `.gitattributes` rule changes,
//! asymmetric landing order (both directions), and phantom rename/delete.
mod common;

use common::Lab;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};

fn make_commit(
    lab: &Lab,
    repo: &Path,
    base: &str,
    change: &str,
    updates: &[(&str, Option<&str>)],
) -> String {
    let idx = lab.root.join("oracle-idx");
    let _ = std::fs::remove_file(&idx);
    let idx_str = idx.to_str().unwrap();
    let run_git = |args: &[&str], stdin: Option<&str>| -> String {
        let mut c = Command::new("git");
        c.current_dir(repo)
            .args(args)
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_INDEX_FILE", idx_str)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin.is_some() {
            c.stdin(Stdio::piped());
        } else {
            c.stdin(Stdio::null());
        }
        let mut child = c.spawn().unwrap();
        if let Some(text) = stdin {
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["read-tree", base], None);
    for &(path, content) in updates {
        match content {
            Some(text) => {
                let blob = run_git(&["hash-object", "-w", "--stdin"], Some(text));
                run_git(
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("100644,{blob},{path}"),
                    ],
                    None,
                );
            }
            None => {
                run_git(&["update-index", "--force-remove", path], None);
            }
        }
    }
    let tree = run_git(&["write-tree"], None);
    let _ = std::fs::remove_file(&idx);
    let msg = format!("change {}\n\nAigit-Change: {change}\n", &change[..8]);
    run_git(&["commit-tree", &tree, "-p", base], Some(&msg))
}

fn publish_raw(lab: &Lab, change: &str, commit: &str) -> Value {
    let r = lab.request(json!({"op": "publish", "change": change, "commit": commit}));
    assert_eq!(r.code, 0, "{}", r.out);
    r.json
}

fn conflict_partners(lab: &Lab, change: &str) -> BTreeSet<String> {
    let st = lab.ok(&lab.repo(), &["show", change]);
    st["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            c["with"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| "MAIN".to_string())
        })
        .collect()
}

// #4 (2a): 主干重命名 foo.txt -> bar.txt，落后于主干的 w1 改 foo.txt，新基线 w2 改 bar.txt。
// 无论谁先发、还是主干前进后全量重算，双方都必须报冲突（正反两个方向）。
#[test]
fn cross_baseline_rename_reports_pair_conflict_in_both_orders() {
    let body = (1..=12).map(|i| format!("row {i}\n")).collect::<String>();
    for scoped_order in ["w1_then_w2", "w2_then_w1", "full_refresh"] {
        let mut lab = Lab::new(&format!("cf4-rename-{scoped_order}"));
        lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
        let repo = lab.repo();
        lab.no_follow();

        lab.write(&repo, "foo.txt", &body);
        lab.git(&repo, &["add", "foo.txt"]);
        lab.git(&repo, &["commit", "-q", "-m", "add foo"]);
        let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
        lab.git(&repo, &["update-ref", "refs/aigit/main", &m0]);
        lab.quiet(&repo, &["ls"]);

        // Main renames foo.txt -> bar.txt.
        lab.git(&repo, &["mv", "foo.txt", "bar.txt"]);
        lab.git(&repo, &["commit", "-q", "-m", "rename foo to bar"]);
        let m1 = lab.git(&repo, &["rev-parse", "HEAD"]);

        let c1 = "11111111111111111111111111111111";
        let c2 = "22222222222222222222222222222222";
        let v1 = make_commit(
            &lab,
            &repo,
            &m0,
            c1,
            &[("foo.txt", Some(&body.replace("row 2\n", "from-c1\n")))],
        );
        let v2 = make_commit(
            &lab,
            &repo,
            &m1,
            c2,
            &[("bar.txt", Some(&body.replace("row 2\n", "from-c2\n")))],
        );

        match scoped_order {
            "w1_then_w2" => {
                lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
                lab.quiet(&repo, &["ls"]);
                publish_raw(&lab, c1, &v1);
                publish_raw(&lab, c2, &v2);
            }
            "w2_then_w1" => {
                lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
                lab.quiet(&repo, &["ls"]);
                publish_raw(&lab, c2, &v2);
                publish_raw(&lab, c1, &v1);
            }
            _ => {
                // Publish c1 on m0, advance main to m1, publish c2, then force full refresh.
                publish_raw(&lab, c1, &v1);
                lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
                lab.quiet(&repo, &["ls"]);
                publish_raw(&lab, c2, &v2);
                let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
                db.execute("INSERT INTO stale(change_id) VALUES('')", [])
                    .unwrap();
                drop(db);
                lab.quiet(&repo, &["ls"]);
            }
        }

        assert!(
            conflict_partners(&lab, c1).contains(c2),
            "{scoped_order}: c1 must report conflict with c2"
        );
        assert!(
            conflict_partners(&lab, c2).contains(c1),
            "{scoped_order}: c2 must report conflict with c1"
        );
    }
}

// #4 (2b): 目录重命名冲突：c1 将 dir1/{a,b,c} 移至 dir2/{a,b,c}，c2 新增 dir1/new.txt。
#[test]
fn directory_rename_vs_add_reports_pair_conflict() {
    let mut lab = Lab::new("cf4-dirrename");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let repo = lab.repo();
    lab.no_follow();

    for name in ["a.txt", "b.txt", "c.txt"] {
        lab.write(&repo, &format!("dir1/{name}"), &format!("content {name}\n"));
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "seed dir1"]);
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m0]);
    lab.quiet(&repo, &["ls"]);

    let c1 = "11111111111111111111111111111111";
    let c2 = "22222222222222222222222222222222";
    let v1 = make_commit(
        &lab,
        &repo,
        &m0,
        c1,
        &[
            ("dir1/a.txt", None),
            ("dir1/b.txt", None),
            ("dir1/c.txt", None),
            ("dir2/a.txt", Some("content a.txt\n")),
            ("dir2/b.txt", Some("content b.txt\n")),
            ("dir2/c.txt", Some("content c.txt\n")),
        ],
    );
    let v2 = make_commit(&lab, &repo, &m0, c2, &[("dir1/new.txt", Some("new\n"))]);

    publish_raw(&lab, c1, &v1);
    publish_raw(&lab, c2, &v2);
    assert!(
        conflict_partners(&lab, c1).contains(c2),
        "dir rename vs add must report conflict on c1"
    );
    assert!(
        conflict_partners(&lab, c2).contains(c1),
        "dir rename vs add must report conflict on c2"
    );
}

// #4 (2c / 2f): .gitattributes 变更与随机 ID 序单向合并：
// (1) c1 靠主干 .gitattributes 的 merge=union 合到 M1，c2 删掉 .gitattributes -> 必须报冲突；
// (2) ID 更小的 c1 同时改 f.txt 并新增 .gitattributes (merge=union)，c2 只改 f.txt -> 必须双向检查报冲突。
#[test]
fn gitattributes_deletion_and_asymmetric_order_report_pair_conflicts() {
    // Case 2c: c1 relies on main's .gitattributes (merge=union); c2 deletes .gitattributes.
    {
        let mut lab = Lab::new("cf4-attrs-del");
        lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
        let repo = lab.repo();
        lab.no_follow();
        let m0 = lab.main();

        lab.write(&repo, ".gitattributes", "f.txt merge=union\n");
        lab.set_line(&repo, "f.txt", 2, "from-main");
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "main union + edit"]);
        let m1 = lab.git(&repo, &["rev-parse", "HEAD"]);
        lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
        lab.quiet(&repo, &["ls"]);

        let c1 = "11111111111111111111111111111111";
        let c2 = "22222222222222222222222222222222";
        let v1 = make_commit(
            &lab,
            &repo,
            &m0,
            c1,
            &[("f.txt", Some(&common::LINES.replace("2\n", "from-c1\n")))],
        );
        let v2 = make_commit(&lab, &repo, &m1, c2, &[(".gitattributes", None)]);
        publish_raw(&lab, c1, &v1);
        publish_raw(&lab, c2, &v2);
        assert!(
            conflict_partners(&lab, c1).contains(c2),
            "2c: deleting .gitattributes must report conflict on c1"
        );
        assert!(
            conflict_partners(&lab, c2).contains(c1),
            "2c: deleting .gitattributes must report conflict on c2"
        );
    }

    // Case 2f: smaller-id c1 adds .gitattributes (merge=union) + edits f.txt; larger-id c2 edits f.txt.
    // Landing c2 first makes c1 conflict on f.txt, so pair conflict MUST be reported regardless of ID order.
    for (id_union, id_plain) in [
        (
            "11111111111111111111111111111111",
            "22222222222222222222222222222222",
        ),
        (
            "99999999999999999999999999999999",
            "22222222222222222222222222222222",
        ),
    ] {
        let mut lab = Lab::new(&format!("cf4-asym-{}", &id_union[..4]));
        lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
        let repo = lab.repo();
        lab.no_follow();
        let m0 = lab.main();

        let v_u = make_commit(
            &lab,
            &repo,
            &m0,
            id_union,
            &[
                (".gitattributes", Some("f.txt merge=union\n")),
                ("f.txt", Some(&common::LINES.replace("2\n", "from-u\n"))),
            ],
        );
        let v_p = make_commit(
            &lab,
            &repo,
            &m0,
            id_plain,
            &[("f.txt", Some(&common::LINES.replace("2\n", "from-p\n")))],
        );
        publish_raw(&lab, id_union, &v_u);
        publish_raw(&lab, id_plain, &v_p);
        assert!(
            conflict_partners(&lab, id_union).contains(id_plain),
            "2f ({id_union} vs {id_plain}): asymmetric .gitattributes conflict missed"
        );
        assert!(
            conflict_partners(&lab, id_plain).contains(id_union),
            "2f ({id_union} vs {id_plain}): asymmetric .gitattributes conflict missed"
        );
    }
}

// #4 全量两两基准对照：构造多类混合改动（跨基线重命名、目录重命名、删 .gitattributes、
// 同文件冲突、同文件不相邻行无冲突、跨基线幽灵删改、完全无关文件），
// 分别计算真实全量两两（双向 merge3）冲突集合，断言索引版冲突刷新给出完全一致的集合。
#[test]
fn indexed_refresh_matches_full_pairwise_oracle() {
    let mut lab = Lab::new("cf4-oracle");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let repo = lab.repo();
    lab.no_follow();

    let body = (1..=20)
        .map(|i| format!("line-{i:02}\n"))
        .collect::<String>();
    lab.write(&repo, "foo.txt", &body);
    lab.write(&repo, "hot.txt", &body);
    lab.write(&repo, "vanish.txt", &body);
    lab.write(&repo, "sub/a.txt", "a\n");
    lab.write(&repo, "sub/b.txt", "b\n");
    lab.write(&repo, "sub/c.txt", "c\n");
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "m0"]);
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m0]);
    lab.quiet(&repo, &["ls"]);

    // Advance main to m1: rename foo.txt -> bar.txt, delete vanish.txt, edit hot.txt line 1.
    lab.git(&repo, &["mv", "foo.txt", "bar.txt"]);
    lab.git(&repo, &["rm", "-q", "vanish.txt"]);
    lab.write(&repo, "hot.txt", &body.replace("line-01\n", "main-01\n"));
    lab.git(&repo, &["commit", "-q", "-m", "m1"]);
    let m1 = lab.git(&repo, &["rev-parse", "HEAD"]);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
    lab.quiet(&repo, &["ls"]);

    // 9 diverse open changes spanning m0 and m1:
    type Spec<'a> = (&'a str, &'a str, Vec<(&'a str, Option<String>)>);
    let specs: Vec<Spec<'_>> = vec![
        // 1: m0 edits foo.txt line 5 (lands onto bar.txt!)
        (
            "01000000000000000000000000000001",
            &m0,
            vec![("foo.txt", Some(body.replace("line-05\n", "c1-05\n")))],
        ),
        // 2: m1 edits bar.txt line 5 (conflicts with c1 across rename!)
        (
            "02000000000000000000000000000002",
            &m1,
            vec![("bar.txt", Some(body.replace("line-05\n", "c2-05\n")))],
        ),
        // 3: m1 edits bar.txt line 15 (non-conflicting with c1 & c2!)
        (
            "03000000000000000000000000000003",
            &m1,
            vec![("bar.txt", Some(body.replace("line-15\n", "c3-15\n")))],
        ),
        // 4: m1 moves sub/ -> sub2/
        (
            "04000000000000000000000000000004",
            &m1,
            vec![
                ("sub/a.txt", None),
                ("sub/b.txt", None),
                ("sub/c.txt", None),
                ("sub2/a.txt", Some("a\n".into())),
                ("sub2/b.txt", Some("b\n".into())),
                ("sub2/c.txt", Some("c\n".into())),
            ],
        ),
        // 5: m1 adds sub/new.txt (dir-rename conflict with c4!)
        (
            "05000000000000000000000000000005",
            &m1,
            vec![("sub/new.txt", Some("new\n".into()))],
        ),
        // 6: m0 edits hot.txt line 10 (disjoint from main line 1)
        (
            "06000000000000000000000000000006",
            &m0,
            vec![("hot.txt", Some(body.replace("line-10\n", "c6-10\n")))],
        ),
        // 7: m0 edits hot.txt line 18 (disjoint from c6 & main)
        (
            "07000000000000000000000000000007",
            &m0,
            vec![("hot.txt", Some(body.replace("line-18\n", "c7-18\n")))],
        ),
        // 8: m0 deletes vanish.txt (double-deleted with m1) + unrelated file
        (
            "08000000000000000000000000000008",
            &m0,
            vec![("vanish.txt", None), ("y8.txt", Some("y8\n".into()))],
        ),
        // 9: m1 adds clone.txt with vanish.txt's exact content (phantom rename/delete with c8!)
        (
            "09000000000000000000000000000009",
            &m1,
            vec![("clone.txt", Some(body.clone()))],
        ),
    ];

    let mut commits: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (cid, base, updates) in &specs {
        let refs: Vec<(&str, Option<&str>)> =
            updates.iter().map(|(p, c)| (*p, c.as_deref())).collect();
        let v = make_commit(&lab, &repo, base, cid, &refs);
        publish_raw(&lab, cid, &v);
        commits.insert(cid.to_string(), (base.to_string(), v));
    }

    // Ground-truth full pairwise bidirectional oracle using real `aigit_core::Store::merge3`.
    let store = aigit_core::Store::open(&repo.join(".git")).unwrap();
    let main_tree = store.git.tree_of(&m1).unwrap();
    let mut onto: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    let mut oracle_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (cid, (base, v)) in &commits {
        let b_tree = store.git.tree_of(base).unwrap();
        let v_tree = store.git.tree_of(v).unwrap();
        let m = store.merge3(&b_tree, &v_tree, &main_tree).unwrap();
        assert!(m.clean(), "{cid} should be clean on m1");
        onto.insert(cid.clone(), (b_tree, v_tree, m.tree));
    }
    let ids: Vec<String> = commits.keys().cloned().collect();
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            let (a, b) = (&ids[i], &ids[j]);
            let (ab, at, ao) = &onto[a];
            let (bb, bt, bo) = &onto[b];
            let m_ba = store.merge3(bb, bt, ao).unwrap();
            let m_ab = store.merge3(ab, at, bo).unwrap();
            if !m_ba.clean() || !m_ab.clean() {
                oracle_pairs.insert((a.clone(), b.clone()));
            }
        }
    }
    assert!(
        oracle_pairs.len() >= 3,
        "oracle must find the 3 conflict classes: {oracle_pairs:?}"
    );

    // Compare actual DB conflicts after incremental scoped publishes AND after a full refresh.
    let read_actual = || -> BTreeSet<(String, String)> {
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let mut stmt = db
            .prepare("SELECT a, b FROM conflicts WHERE b<>''")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        read_actual(),
        oracle_pairs,
        "scoped publish conflicts diverged from full pairwise oracle"
    );

    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute("INSERT INTO stale(change_id) VALUES('')", [])
        .unwrap();
    drop(db);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        read_actual(),
        oracle_pairs,
        "full refresh conflicts diverged from full pairwise oracle"
    );
}

// #11：热点文件上多改动编辑互不相邻行时，全量刷新（主干无关推进与热点文件自身推进）
// 经进程内文本行区间筛查零 git merge-tree 完成，同时相邻行仍准确报出冲突。
#[test]
fn hotspot_disjoint_lines_avoid_merge_tree_storm_while_adjacent_still_conflicts() {
    let lab = Lab::new("conflict-hotspot-fast");
    let repo = lab.repo();
    let base_hot = (0..40)
        .map(|i| format!("row-{i:02} content\n"))
        .collect::<String>();
    lab.write(&repo, "hot.txt", &base_hot);
    lab.git(&repo, &["add", "hot.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "seed hot"]);
    lab.quiet(&repo, &["ls"]);
    let m0 = lab.main();

    // 6 open changes editing strictly separated lines (0, 5, 10, 15, 20, 25) plus
    // 1 change editing line 1 (adjacent to line 0 -> must still conflict!).
    let edit_line = |line: usize, tag: &str| {
        base_hot.replace(
            &format!("row-{line:02} content\n"),
            &format!("row-{line:02} {tag}\n"),
        )
    };
    for (idx, line) in [0usize, 5, 10, 15, 20, 25].into_iter().enumerate() {
        let cid = format!("{:032x}", idx + 1);
        let body = edit_line(line, &format!("chg-{idx}"));
        let v = make_commit(&lab, &repo, &m0, &cid, &[("hot.txt", Some(&body))]);
        publish_raw(&lab, &cid, &v);
    }

    let traced_mt = |name: &str, args: &[&str]| -> usize {
        let trace = lab.root.join(name);
        std::fs::create_dir_all(&trace).unwrap();
        let env = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
        let r = lab.run(&repo, args, &env, None);
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        std::fs::read_dir(&trace)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .flat_map(|s| s.lines().map(str::to_string).collect::<Vec<_>>())
            .filter(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .is_some_and(|ev| {
                        ev["event"] == "start"
                            && ev["argv"]
                                .as_array()
                                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("merge-tree")))
                    })
            })
            .count()
    };

    // Unrelated landing and disjoint hotspot landing on main -> full refresh with 0 merge-tree.
    lab.write(&repo, "other.txt", "unrelated\n");
    lab.git(&repo, &["add", "other.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "unrelated"]);
    let mt_unrel = traced_mt("t-unrel", &["ls"]);

    let main_hot = edit_line(35, "MAIN");
    lab.write(&repo, "hot.txt", &main_hot);
    lab.git(&repo, &["add", "hot.txt"]);
    lab.git(&repo, &["commit", "-q", "-m", "main hotspot edit"]);
    let mt_hot = traced_mt("t-hot", &["ls"]);

    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        assert_eq!(mt_unrel, 0, "unrelated landing should spawn 0 merge-tree");
        assert_eq!(
            mt_hot, 0,
            "disjoint hotspot landing should spawn 0 merge-tree"
        );
    }

    // Add an adjacent-line change (line 1 vs change 1's line 0) -> must conflict!
    let adj_cid = format!("{:032x}", 99);
    let adj_body = edit_line(1, "ADJ");
    let adj_v = make_commit(&lab, &repo, &m0, &adj_cid, &[("hot.txt", Some(&adj_body))]);
    publish_raw(&lab, &adj_cid, &adj_v);
    let pairs: Vec<(String, String)> = {
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let mut s = db
            .prepare("SELECT a, b FROM conflicts WHERE b<>'' ORDER BY a, b")
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(
        pairs,
        vec![(format!("{:032x}", 1), adj_cid)],
        "adjacent edit must still report conflict with line-0 change"
    );
}
