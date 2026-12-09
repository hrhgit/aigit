//! `aigit-test` 退出码与修复落地后撤掉旧“请修”的属性测试（B23，docs/plus/test.md）。

mod common;

use common::Lab;
use proptest::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Pass,
    Fail,
    Timeout,
}

fn arb_outcome() -> impl Strategy<Value = Outcome> {
    prop_oneof![
        3 => Just(Outcome::Pass),
        3 => Just(Outcome::Fail),
        1 => Just(Outcome::Timeout),
    ]
}

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B23（退出码，test.md 的 `aigit test run`；来源：7a67f1e）：全部块通过退出 0；
    // 有一块真失败退出 1；没有真失败、失败的块都是超时退出 2。
    #[test]
    fn b23_exit_code_matches_block_outcomes(
        outcomes in prop::collection::vec(arb_outcome(), 1..=3),
    ) {
        let lab = Lab::new("prop-test-exit");
        let repo = lab.repo();
        lab.git(&repo, &["config", "aigit-test.timeout", "1"]);
        for (i, o) in outcomes.iter().enumerate() {
            let name = format!("b{i}");
            // 超时的块睡得远比时限长：到点被杀，不靠它自己醒。
            let cmd = match o {
                Outcome::Pass => "exit 0",
                Outcome::Fail => "exit 1",
                Outcome::Timeout => "sleep 60",
            };
            lab.git(&repo, &["config", &format!("aigit-test.block.{name}.cmd"), cmd]);
            lab.git(&repo, &["config", &format!("aigit-test.block.{name}.paths"), "*"]);
        }

        let r = lab.test_cmd(&["run", "--all", "--json"]);
        prop_assert_eq!(&r.json["ok"], true, "{} {}", r.out, r.err);
        let expected = if outcomes.iter().all(|o| *o == Outcome::Pass) {
            0
        } else if outcomes.contains(&Outcome::Fail) {
            1
        } else {
            2
        };
        prop_assert_eq!(r.code, expected, "outcomes={:?}, json={}", outcomes, r.json);
    }

    // B23（旧“请修”，test.md“‘请修’只对测的那个主干成立”；来源：e61435e）：测坏时给肇事目录
    // 挂带 --main 的待办；修复落地、开始测新主干时先对它说 --checking，测过了撤掉（--clear）。
    #[test]
    fn b23_fix_landing_marks_checking_and_clears_please_fix(
        marker in "[a-z]{3,8}",
    ) {
        let lab = Lab::new("prop-test-fix");
        let repo = lab.repo();
        lab.install_mock_agent();
        lab.git(&repo, &["config", "aigit-test.cmd", "grep -q '^ok$' a/file.txt"]);

        // Lab::new 里 a/file.txt 是 "ok"：基线通过。
        let r0 = lab.test_run(true);
        prop_assert_eq!(&r0["passed"], true, "{}", r0);

        // wa 落下弄坏测试的内容，改动还开着（像真 agent 那样）。
        let wa = lab.connect("wa");
        lab.land_keep_change(&wa, "a/file.txt", &format!("bad-{marker}\n"));
        let r1 = lab.test_run(false);
        prop_assert_eq!(&r1["passed"], false, "{}", r1);
        let log1 = lab.agent_log();
        prop_assert!(
            log1.contains("tell") && log1.contains("--main") && log1.contains("--todo"),
            "failure must send --main --todo tell to blamed dir: {}",
            log1
        );

        // 别的目录把修复落下去，再测主干。
        let wb = lab.connect("wb");
        lab.land_file(&wb, "a/file.txt", "ok\n");
        let r2 = lab.test_run(false);
        prop_assert_eq!(&r2["passed"], true, "{}", r2);
        let tail = &lab.agent_log()[log1.len()..];
        let checking = tail.find("--checking");
        let clear = tail.find("--clear");
        prop_assert!(checking.is_some(), "testing new main must mark told dir --checking first: {}", tail);
        prop_assert!(clear.is_some(), "passing test on fixed main must --clear old please-fix tell: {}", tail);
        prop_assert!(checking < clear, "--checking comes before --clear: {}", tail);
    }
}
