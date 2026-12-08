//! 队列交错、取消与中断恢复的属性测试（B08，docs/core/acceptance.md #1, #12, #15, #18, #110）。

mod common;

use common::{Lab, MAIN};
use proptest::prelude::*;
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
}
