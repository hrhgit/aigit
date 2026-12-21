//! The remembered merges stay within bounds (M2, docs/core/storage.md):
//! trimmed after a conflict refresh in a short write of its own, expired
//! rows first, then the least recently used over the cap, a step at a time;
//! a merge that is used again is kept.
mod common;
mod merging;

use common::{LINES, Lab};
use merging::{make_commit, publish_raw};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

const C1: &str = "11111111111111111111111111111111";
const C3: &str = "33333333333333333333333333333333";
const CAP: i64 = 50_000;
const STEP: i64 = 2_000;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

// M2：重算之后裁剪缓存：过期的先删，超出 5 万条时按最近用过的时间删最旧的，
// 一次最多 2000 条；重算时又用到的合并刷新了时间，不被删。
#[test]
fn trimmed_after_refresh_keeping_what_was_used() {
    let mut lab = Lab::new("merge-cache-trim");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.no_follow();
    let repo = lab.repo();
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    let edit = |line: &str, to: &str| LINES.replacen(line, to, 1);
    let m1 = make_commit(
        &lab,
        &repo,
        &m0,
        C3,
        &[("f.txt", Some(&edit("1\n", "one\n")))],
    );
    lab.git(&repo, &["update-ref", "refs/aigit/main", &m1]);
    lab.quiet(&repo, &["ls"]);
    // Both edit f.txt: the change is merged onto main, and that is remembered.
    let v = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("f.txt", Some(&edit("10\n", "ten\n")))],
    );
    publish_raw(&lab, C1, &v);

    let t = now();
    let tree = lab.git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let (real, _rules) = {
        let existing = common::native_json_rows(&lab, 30);
        let real = existing.len() as i64;
        assert!(real >= 1, "the merge onto main is remembered");
        let rules = common::native_json(
            &lab,
            &common::native_key(1, &[common::NativeKeyPart::Text("merge_rules")]),
        )
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap();
        let mut rows = Vec::new();
        for (key, _) in existing {
            let texts = common::native_key_texts(&key, 4);
            let merge_key = common::native_key(
                30,
                &[
                    common::NativeKeyPart::Text(&texts[0]),
                    common::NativeKeyPart::Text(&texts[1]),
                    common::NativeKeyPart::Text(&texts[2]),
                    common::NativeKeyPart::Text(&texts[3]),
                ],
            );
            rows.push((merge_key.clone(), json!([tree, [], t - 7200])));
            rows.push((
                common::native_key(
                    32,
                    &[
                        common::NativeKeyPart::Number(t - 7200),
                        common::NativeKeyPart::Raw(&merge_key),
                    ],
                ),
                json!(null),
            ));
        }
        for i in 0..CAP + STEP {
            let base = format!("fill{i:06}");
            let merge_key = common::native_key(
                30,
                &[
                    common::NativeKeyPart::Text(&rules),
                    common::NativeKeyPart::Text(&base),
                    common::NativeKeyPart::Text("o"),
                    common::NativeKeyPart::Text("t"),
                ],
            );
            let time = t - 7100 + i / 1000;
            rows.push((merge_key.clone(), json!([tree, [], time])));
            rows.push((
                common::native_key(
                    32,
                    &[
                        common::NativeKeyPart::Number(time),
                        common::NativeKeyPart::Raw(&merge_key),
                    ],
                ),
                json!(null),
            ));
        }
        for i in 0..5 {
            let base = format!("expired{i}");
            let merge_key = common::native_key(
                30,
                &[
                    common::NativeKeyPart::Text(&rules),
                    common::NativeKeyPart::Text(&base),
                    common::NativeKeyPart::Text("o"),
                    common::NativeKeyPart::Text("t"),
                ],
            );
            let time = t - 3 * 86400;
            rows.push((merge_key.clone(), json!([tree, [], time])));
            rows.push((
                common::native_key(
                    32,
                    &[
                        common::NativeKeyPart::Number(time),
                        common::NativeKeyPart::Raw(&merge_key),
                    ],
                ),
                json!(null),
            ));
        }
        common::native_batch_put_json(&lab, rows);
        common::native_put_json(
            &lab,
            common::native_key(1, &[common::NativeKeyPart::Text("merges")]),
            &json!(real + CAP + STEP + 5),
        );
        common::native_put_json(
            &lab,
            common::native_key(29, &[common::NativeKeyPart::Text("")]),
            &json!(["", 0]),
        );
        (real, rules)
    };

    lab.quiet(&repo, &["ls"]);

    let rows = common::native_json_rows(&lab, 30);
    let count = |kind: &str| -> i64 {
        rows.iter()
            .filter(|(key, value)| {
                let base = common::native_key_texts(key, 4)[1].clone();
                match kind {
                    "expired" => base.starts_with("expired"),
                    "kept" => !base.starts_with("fill"),
                    "touched" => !base.starts_with("fill") && value[2].as_i64().unwrap() > t - 60,
                    "total" => true,
                    "old_fill" => base.starts_with("fill") && base.as_str() < "fill002000",
                    _ => false,
                }
            })
            .count() as i64
    };
    {
        assert_eq!(count("expired"), 0);
        assert_eq!(count("kept"), real);
        assert_eq!(count("touched"), real);
        assert_eq!(count("total"), CAP + real);
        assert_eq!(count("old_fill"), 0);
    }
    // Used again by the refresh, so touched, so kept.
    // Over the cap by real + 5 + STEP: the expired, then at most STEP of
    // the least recently used.
}

// A cached comparison outlives its (unreferenced) result tree. The very
// first reader needing that tree must rebuild it, including when landing.
#[test]
fn pruned_result_is_recomputed_before_return_or_land() {
    use serde_json::json;
    let mut lab = Lab::new("merge-cache-pruned");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.no_follow();
    let repo = lab.repo();
    let base = lab.main();
    let edited = |line, text: &str, id| {
        let contents = LINES.replacen(line, text, 1);
        make_commit(&lab, &repo, &base, id, &[("f.txt", Some(&contents))])
    };
    let peer = edited("1\n", "one\n", C3);
    let ours = edited("10\n", "ten\n", C1);
    lab.git(&repo, &["update-ref", "refs/aigit/main", &peer]);
    publish_raw(&lab, C1, &ours);
    let merge = || {
        let r = lab.request(json!({"op":"merge", "base":base, "tree":ours}));
        assert_eq!(r.code, 0, "{}", r.out);
        r.json["tree"].as_str().unwrap().to_owned()
    };
    let tree = merge();
    let present = || lab.git_code(&repo, &["cat-file", "-e", &tree]).0 == 0;
    let prune = || {
        assert!(present());
        lab.git(&repo, &["prune", "--expire=now"]);
        assert!(!present());
    };
    prune();
    assert_eq!(merge(), tree);
    assert!(present(), "merge returned an absent tree");
    assert_eq!(merge(), tree);
    prune();
    let r = lab.request(json!({"op":"enqueue","change":C1,"version":ours}));
    assert_eq!(r.code, 0, "{}", r.out);
    assert_eq!(
        lab.git(&repo, &["rev-parse", "refs/aigit/main^{tree}"]),
        tree
    );
    let file = lab.git(&repo, &["show", "refs/aigit/main:f.txt"]);
    assert!(file.starts_with("one\n") && file.ends_with("ten"), "{file}");
}
