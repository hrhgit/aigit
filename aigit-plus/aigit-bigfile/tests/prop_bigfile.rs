//! `aigit-bigfile` 拆分待办的去留属性测试（B22，docs/plus/bigfile.md“收尾时认请求落地”）。

mod common;

use common::{Lab, lines};
use proptest::prelude::*;

#[derive(Clone, Copy, Debug)]
enum FollowUp {
    KeepOver(usize),
    ShrinkUnder(usize),
    DeleteFile,
}

fn arb_followup() -> impl Strategy<Value = FollowUp> {
    prop_oneof![
        (1usize..=5).prop_map(FollowUp::KeepOver),
        (1usize..=5).prop_map(FollowUp::ShrinkUnder),
        Just(FollowUp::DeleteFile),
    ]
}

const SPLIT: &str = "aigit-bigfile:split:src/big.rs";

fn is_clear(call: &[String]) -> bool {
    call.iter().any(|a| a == "--clear")
}

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B22（来源：dabf6b6）：
    // 1. 文件本来在上限以内，被一个改动撑过上限并落地：请求落地时发拆分待办（--todo），
    //    改动落地关掉之后也不撤；
    // 2. 之后另一个改动相对它自己的基线把文件降回上限以内或删掉：撤掉（--clear）；
    //    还超着：留着。
    #[test]
    fn b22_split_todo_persists_after_close_and_clears_when_shrunk(
        max_lines in 12usize..=24,
        over_delta in 1usize..=8,
        follow in arb_followup(),
    ) {
        let lab = Lab::new("prop-bigfile");
        lab.mock_agent();
        let warn_lines = max_lines / 2;
        lab.config("aigit-bigfile.warnLines", &warn_lines.to_string());
        lab.config("aigit-bigfile.maxLines", &max_lines.to_string());

        let wa = lab.connect("wa");
        lab.publish(&wa, "src/big.rs", &lines("base", warn_lines));
        lab.land(&wa);

        // 改动 A 把文件撑过上限并落地（落地关掉这个改动）。
        lab.publish(&wa, "src/big.rs", &lines("grow", max_lines + over_delta));
        lab.land(&wa);
        let after_land = lab.tells(SPLIT);
        prop_assert!(
            after_land
                .iter()
                .any(|c| c.iter().any(|a| a == "--todo") && !is_clear(c)),
            "crossing max on land must issue split todo: {:?}",
            after_land
        );
        prop_assert!(
            !is_clear(after_land.last().unwrap()),
            "closing change must keep split todo alive: {:?}",
            after_land
        );

        // 另一个目录接着改这个文件。
        let wb = lab.connect("wb");
        match follow {
            FollowUp::KeepOver(extra) => {
                lab.publish(&wb, "src/big.rs", &lines("still", max_lines + extra));
            }
            FollowUp::ShrinkUnder(under) => {
                lab.publish(&wb, "src/big.rs", &lines("shrunk", max_lines - under));
            }
            FollowUp::DeleteFile => {
                std::fs::remove_file(wb.join("src/big.rs")).unwrap();
                lab.aigit(&wb, &["--json", "publish"]);
                lab.deliver();
            }
        }
        let calls = lab.tells(SPLIT);
        let cleared = is_clear(calls.last().unwrap());
        match follow {
            FollowUp::KeepOver(_) => prop_assert!(
                !cleared,
                "file still over max must not clear split todo: {:?}",
                calls
            ),
            _ => prop_assert!(
                cleared,
                "{:?} back within {} must clear split todo: {:?}",
                follow,
                max_lines,
                calls
            ),
        }
    }
}
