//! 队列交错、取消与中断恢复（B08，docs/core/acceptance.md #1, #12, #15, #18, #110）、
//! 带号请求与格式版本（B09，#114, #115）、撤回与退回主干（B10，#139, #140）的属性测试。

mod common;

use common::{Lab, MAIN};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug)]
struct Job {
    line: usize,
    cancel_before_run: bool,
}

fn arb_job() -> impl Strategy<Value = Job> {
    // 选互不相邻的行（1/4/7/10），确保两个任务冲突当且仅当落在同一行。
    (prop::sample::select(vec![1usize, 4, 7, 10]), any::<bool>()).prop_map(
        |(line, cancel_before_run)| Job {
            line,
            cancel_before_run,
        },
    )
}

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B08：多工作目录交错入队、冲突、取消与故障点中断后，队列必收敛且每项最终状态与主干严格一致
    // （来源：215fc81、d4d3104、904bcdc、8307e62、386e1b0、2a42643 M8/M9）。
    // 不变量：
    // 1. 一个请求的冲突或取消绝不阻塞队列里后续合法请求的落地；
    // 2. 在 asking/landing 故障点中断后，只靠一次普通 status 就能拉起处理程序把队列收敛完；
    // 3. 收敛后，每一项的 state == "landed" 当且仅当其 version 出现在主干历史中；绝无 canceled 却进了主干。
    #[test]
    fn b08_queue_converges_under_interleaving_cancels_and_failpoints(
        first_line in prop::sample::select(vec![1usize, 4, 7, 10]),
        rest in prop::collection::vec(arb_job(), 1..=2),
        fp_idx in 0usize..3,
    ) {
        let lab = Lab::new("prop-b08");
        lab.no_follow();
        let mut jobs = Vec::with_capacity(1 + rest.len());
        // 至少保证第一个任务不被取消，使故障点必定触发。
        jobs.push(Job {
            line: first_line,
            cancel_before_run: false,
        });
        jobs.extend(rest);
        let mut tracked: Vec<(i64, String, usize, bool)> = Vec::new();

        for (i, job) in jobs.iter().enumerate() {
            let w = lab.root.join(format!("w{i}"));
            let conn = lab.run(
                &lab.repo(),
                &["connect", w.to_str().unwrap()],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            );
            prop_assert_eq!(conn.code, 0, "{} {}", conn.out, conn.err);
            lab.set_line(&w, "f.txt", job.line, &format!("job-{i}"));
            let enq = lab.quiet(&w, &["land", "--no-wait"]);
            let eid = enq["entry"]["entry"].as_i64().unwrap();
            let ver = enq["entry"]["version"].as_str().unwrap().to_string();
            if job.cancel_before_run {
                let c = lab.quiet(&lab.repo(), &["queue", "cancel", &eid.to_string()]);
                prop_assert_eq!(&c["state"], "canceled");
            }
            tracked.push((eid, ver, job.line, job.cancel_before_run));
        }

        // 在随机故障点中断一次 queue run，并断言确实触发了故障点。
        let fp = ["after_candidate", "before_land", "after_land"][fp_idx];
        let crashed = lab.run(
            &lab.repo(),
            &["queue", "run"],
            &[("AIGIT_FAILPOINT", fp), ("AIGIT_NO_RUNNER", "1")],
            None,
        );
        prop_assert_eq!(
            crashed.code,
            86,
            "{}: {} {}",
            fp,
            crashed.out,
            crashed.err
        );

        // 只运行一次普通 status（不带 NO_RUNNER），不调 settle/queue run，验证 status 自己拉起 runner 把队列收敛完。
        lab.ok(&lab.repo(), &["status"]);
        lab.wait_until("status-kicked runner to drain queue", || {
            let entries = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            tracked.iter().all(|(eid, _, _, _)| {
                entries
                    .iter()
                    .find(|e| e["entry"] == *eid)
                    .and_then(|e| e["state"].as_str())
                    .is_some_and(|s| matches!(s, "landed" | "rejected" | "canceled"))
            })
        });

        let log = lab.git(&lab.repo(), &["log", "--first-parent", "--format=%B", MAIN]);
        let entries = lab.quiet(&lab.repo(), &["queue", "ls", "--all"])["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut landed_lines: BTreeMap<usize, i64> = BTreeMap::new();

        for (eid, ver, line, was_canceled) in &tracked {
            let entry = entries.iter().find(|e| e["entry"] == *eid).unwrap();
            let state = entry["state"].as_str().unwrap();
            prop_assert!(
                matches!(state, "landed" | "rejected" | "canceled"),
                "entry {eid} did not converge: {entry}"
            );
            let on_main = log.contains(&format!("Aigit-Version: {ver}"));
            prop_assert_eq!(
                state == "landed",
                on_main,
                "entry {} state={} disagrees with main history (on_main={})",
                eid,
                state,
                on_main
            );
            if *was_canceled {
                prop_assert_eq!(state, "canceled");
                prop_assert!(!on_main);
            } else if state == "landed" {
                landed_lines.insert(*line, *eid);
            }
        }
        // 每个未取消且首次触及该行的请求，其对应行必须有某项成功落地（不被前面失败卡死）。
        for (_, _, line, was_canceled) in &tracked {
            if !*was_canceled {
                prop_assert!(
                    landed_lines.contains_key(line),
                    "non-canceled job on line {line} blocked from landing: {entries:?}"
                );
            }
        }
    }

    // B09：请求的格式版本和请求号（commands.md“请求的格式有版本号”“拒绝之前什么都不做”）：
    // 版本不认或不是整数、request_id 不是字符串时拒绝且什么都不做，回答里带着 protocol；
    // 同号重发（不写 protocol 和写 1 算同一个请求）只排一次、回答一致，同号换内容报 request_reused
    // （来源：52cfc97、16da0eb、2a42643 M6）。
    #[test]
    fn b09_request_id_idempotency_and_protocol_validation(
        req_id in "[a-z0-9]{4,12}",
        bad_proto in prop_oneof![
            Just(json!(0)),
            Just(json!(-1)),
            Just(json!(2)),
            Just(json!(999_999_999_999_999i64)),
            Just(json!("1")),
        ],
        replays in 2usize..=4,
    ) {
        let lab = Lab::new("prop-b09");
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "payload");
        let ver = lab.quiet(&w, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        let ch = lab.change(&w);

        let before_events = lab.events().len();
        let bad = lab.request(json!({
            "protocol": bad_proto,
            "request_id": format!("bad-{req_id}"),
            "op": "enqueue",
            "change": ch,
            "version": ver,
        }));
        prop_assert_ne!(bad.code, 0);
        let want = if bad_proto.is_string() { "usage" } else { "protocol" };
        prop_assert_eq!(&bad.json["error"], want, "{}", bad.json);
        prop_assert!(
            bad.json["protocol"].is_i64(),
            "error response must include protocol: {}",
            bad.json
        );
        prop_assert_eq!(lab.events().len(), before_events);
        prop_assert!(lab.entries().is_empty());

        let bad_id = lab.request(json!({
            "request_id": 12345,
            "op": "enqueue",
            "change": ch,
            "version": ver,
        }));
        prop_assert_ne!(bad_id.code, 0);
        prop_assert!(bad_id.json["protocol"].is_i64(), "{}", bad_id.json);
        prop_assert_eq!(lab.events().len(), before_events);
        prop_assert!(lab.entries().is_empty());

        let mut first_answer: Option<Value> = None;
        for i in 0..replays {
            let req = if i % 2 == 0 {
                json!({
                    "request_id": req_id,
                    "op": "enqueue",
                    "change": ch,
                    "version": ver,
                    "message": "m1",
                })
            } else {
                json!({
                    "message": "m1",
                    "version": ver,
                    "change": ch,
                    "op": "enqueue",
                    "protocol": 1,
                    "request_id": req_id,
                })
            };
            let r = lab.request(req);
            prop_assert_eq!(r.code, 0, "{} {}", r.out, r.err);
            match &first_answer {
                None => first_answer = Some(r.json),
                Some(prev) => prop_assert_eq!(&r.json, prev),
            }
        }
        prop_assert_eq!(lab.entries().len(), 1);

        let mismatch = lab.request(json!({
            "request_id": req_id,
            "op": "enqueue",
            "change": ch,
            "version": ver,
            "message": "different-message",
        }));
        prop_assert_ne!(mismatch.code, 0);
        prop_assert_eq!(&mismatch.json["error"], "request_reused", "{}", mismatch.json);
        prop_assert_eq!(lab.entries().len(), 1);
    }

    // B10：撤回和退回（merge.md“撤回一次落地”“退回到某个提交”、main-branch.md“带着这些内容的目录”）：
    // revert --to 后主干的树和那个提交一样；内容已被人改回时照样撤、改动重新打开；用 git 退回
    // 主干后，并过那些落地的目录在 status 的 carried 里说出来（来源：2a42643 M2/M3a/M4/M5、aee587d）。
    #[test]
    fn b10_revert_and_revert_to_restore_exact_tree_and_track_dropped(
        n_landings in 2usize..=3,
        pick_idx in 0usize..3,
        mode in 0u8..3,
    ) {
        let lab = Lab::new("prop-b10");
        lab.no_follow();
        let repo = lab.repo();
        let mut mains = vec![lab.main()];
        let mut changes = Vec::new();

        for i in 0..n_landings {
            let w = lab.connect(&format!("w{i}"));
            // 互不相邻的行（1/4/7），每次落地都能单独撤回。
            let line = i * 3 + 1;
            lab.set_line(&w, "f.txt", line, &format!("v{i}"));
            let r = lab.ok(&w, &["land"]);
            prop_assert_eq!(&r["entry"]["state"], "landed");
            changes.push(r["entry"]["change"].as_str().unwrap().to_string());
            lab.settle();
            mains.push(lab.main());
        }

        let target_i = pick_idx % n_landings;
        let target_line = target_i * 3 + 1;
        match mode {
            0 => {
                let target_commit = &mains[target_i];
                let want_tree = lab.git(&repo, &["rev-parse", &format!("{target_commit}^{{tree}}")]);
                let rev = lab.ok(&repo, &["revert", "--to", target_commit]);
                prop_assert_eq!(&rev["entry"]["state"], "landed", "{}", rev);
                let got_tree = lab.git(&repo, &["rev-parse", &format!("{MAIN}^{{tree}}")]);
                prop_assert_eq!(got_tree, want_tree);
                for ch in &changes[target_i..] {
                    let show = lab.ok(&repo, &["show", ch]);
                    prop_assert_eq!(&show["change"]["state"], "open", "{}", show);
                }
            }
            1 => {
                let landing_commit = &mains[target_i + 1];
                let ch = &changes[target_i];
                let w_manual = lab.connect("wmanual");
                lab.set_line(&w_manual, "f.txt", target_line, &target_line.to_string());
                prop_assert_eq!(&lab.ok(&w_manual, &["land"])["entry"]["state"], "landed");
                lab.settle();
                let before = lab.on_main("f.txt");

                let rev = lab.ok(&repo, &["revert", landing_commit]);
                prop_assert_eq!(&rev["entry"]["state"], "landed", "{}", rev);
                prop_assert_eq!(lab.on_main("f.txt"), before, "content already gone stays the same");
                let show = lab.ok(&repo, &["show", ch]);
                prop_assert_eq!(&show["change"]["state"], "open", "{}", show);
            }
            _ => {
                let w_carry = lab.connect("wcarry");
                lab.ok(&w_carry, &["sync"]);

                let back_to = &mains[target_i];
                lab.git(&repo, &["update-ref", MAIN, back_to]);
                lab.git(&repo, &["reset", "--hard", "-q", back_to]);

                let st = lab.ok(&w_carry, &["status"]);
                let carried = st["carried"].as_array().cloned().unwrap_or_default();
                let dropped: Vec<&String> = changes[target_i..].iter().collect();
                prop_assert_eq!(
                    carried.len(),
                    dropped.len(),
                    "workdir holding dropped landings must report each in carried: {}",
                    st
                );
                for c in &carried {
                    prop_assert!(
                        dropped.iter().any(|ch| c["change"] == ch.as_str()),
                        "carried names a dropped landing's change: {}",
                        st
                    );
                }
            }
        }
    }
}
