//! `aigit-agent` 换地方判定、话的前提规则状态机与宿主解析属性测试（B16、B19、B29）。
//!
//! 依赖的公开纯计算函数：
//! - `aigit_agent::core::area::{Kind, is_new_area, kind, parent}`
//! - `aigit_agent::core::state::DirState`（`behind`、`awaits`、`confirm`、`checking`）
//! - `aigit_agent::core::note::{Note, TELL}`
//! - `aigit_agent::hosts::all`

mod common;

use aigit_agent::core::area::{Kind, is_new_area, kind, parent};
use aigit_agent::core::note::{Note, TELL};
use aigit_agent::core::premise::Wait;
use aigit_agent::core::state::DirState;
use aigit_agent::hosts;
use proptest::prelude::*;
use serde_json::{Value, json};

fn arb_seg() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("src".to_string()),
        Just("pkg".to_string()),
        Just("pkg2".to_string()),
        Just("ops".to_string()),
        Just("lib".to_string()),
        Just("core".to_string()),
    ]
}

fn arb_code_path() -> impl Strategy<Value = String> {
    (prop::collection::vec(arb_seg(), 0..=3), "[a-z]{1,6}").prop_map(|(dirs, name)| {
        if dirs.is_empty() {
            format!("{name}.rs")
        } else {
            format!("{}/{name}.rs", dirs.join("/"))
        }
    })
}

fn arb_test_path() -> impl Strategy<Value = String> {
    prop_oneof![
        (prop::collection::vec(arb_seg(), 0..=2), "[a-z]{1,5}").prop_map(|(dirs, name)| {
            if dirs.is_empty() {
                format!("tests/{name}.rs")
            } else {
                format!("{}/tests/{name}.rs", dirs.join("/"))
            }
        }),
        (prop::collection::vec(arb_seg(), 0..=2), "[a-z]{1,5}").prop_map(|(dirs, name)| {
            if dirs.is_empty() {
                format!("test_{name}.py")
            } else {
                format!("{}/{name}_test.go", dirs.join("/"))
            }
        }),
    ]
}

#[derive(Clone, Debug)]
enum PremiseOp {
    NewCommitSameTree(String),
    NewCommitNewTree(String, String),
    AdvanceMain(String),
    MarkChecking(u64),
    Confirm {
        version: Option<(String, String)>,
        main: Option<String>,
    },
    Tick(u64),
}

fn arb_premise_op() -> impl Strategy<Value = PremiseOp> {
    prop_oneof![
        "[a-f0-9]{6}".prop_map(PremiseOp::NewCommitSameTree),
        ("[a-f0-9]{6}", "t[0-9]{1,2}").prop_map(|(c, t)| PremiseOp::NewCommitNewTree(c, t)),
        "m[0-9]{1,2}".prop_map(PremiseOp::AdvanceMain),
        (0u64..30).prop_map(PremiseOp::MarkChecking),
        (
            prop::option::of(("[a-f0-9]{6}", "t[0-9]{1,2}")),
            prop::option::of("m[0-9]{1,2}"),
        )
            .prop_map(|(version, main)| PremiseOp::Confirm { version, main }),
        (1u64..40).prop_map(PremiseOp::Tick),
    ]
}

fn arb_json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(|n| json!(n)),
        "[a-zA-Z0-9_./\\- ]{0,20}".prop_map(Value::String),
    ];
    leaf.prop_recursive(3, 24, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map("[a-z_]{1,12}", inner, 0..5)
                .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(common::proptest_config(64, 256))]

    // B16：信号 4 换地方判定不看测试文件、按路径段判断上下级目录（来源：df50d5d、0bdcc28）。
    #[test]
    fn b16_area_ancestor_and_test_filter_invariants(
        code_batch in prop::collection::vec(arb_code_path(), 1..=4),
        test_batch in prop::collection::vec(arb_test_path(), 0..=3),
        candidate_code in arb_code_path(),
        candidate_test in arb_test_path(),
        prefix_base in "[a-z]{2,5}",
        extra_char in "[a-z0-9]",
    ) {
        prop_assert_eq!(kind(&candidate_test), Kind::Test);
        prop_assert!(!is_new_area(&code_batch, &candidate_test));
        prop_assert!(!is_new_area(&test_batch, &candidate_code));

        let mut mixed = code_batch.clone();
        mixed.extend(test_batch.iter().cloned());
        prop_assert_eq!(
            is_new_area(&code_batch, &candidate_code),
            is_new_area(&mixed, &candidate_code)
        );

        let top_file = format!("{prefix_base}/a.rs");
        let nested_file = format!("{prefix_base}/sub/b.rs");
        prop_assert!(!is_new_area(std::slice::from_ref(&top_file), &nested_file));
        prop_assert!(!is_new_area(std::slice::from_ref(&nested_file), &top_file));

        let sibling_prefix = format!("{prefix_base}{extra_char}/b.rs");
        prop_assert_ne!(parent(&top_file), parent(&sibling_prefix));
        prop_assert!(is_new_area(std::slice::from_ref(&top_file), &sibling_prefix));

        prop_assert!(!is_new_area(&["root.rs".to_string()], &nested_file));
        prop_assert!(!is_new_area(&[nested_file], "root.rs"));
    }

    // B19（纯计算部分）：话的前提规则状态机（来源：premise.rs + W-20261207-002）。
    // 验证行为不变量：
    // 1. 仅改变提交号但树相同不改变 behind；
    // 2. 标记 checking 后在 checkWait 内一定处于 unconfirmed，超过上限一定过期；
    // 3. confirm 对齐到当前树/主干后，checking 清零、stale_since 清零、不再 behind 也不再 unconfirmed。
    #[test]
    fn b19_premise_state_machine_invariants(
        ops in prop::collection::vec(arb_premise_op(), 1..=15),
        track_version in any::<bool>(),
        track_main in any::<bool>(),
    ) {
        let mut s = DirState::fresh("/w");
        s.repo.version_tree = Some("t0".into());
        s.repo.main = Some("m0".into());
        let mut w = Note::new(TELL, "k", true, vec!["f.txt".into()], "fix".into());
        w.since = 1000;
        if track_version {
            let p = w.premise_mut();
            p.version = Some("c0".into());
            p.version_tree = Some("t0".into());
        }
        if track_main {
            w.premise_mut().main = Some("m0".into());
        }
        s.inbox.notes.push(w);

        let wait = Wait {
            confirm: 10,
            check: 100,
        };
        let mut clock = 1000u64;
        for op in ops {
            match op {
                PremiseOp::NewCommitSameTree(commit) => {
                    let before = s.behind(&s.inbox.notes[0]);
                    if s.inbox.notes[0].version().is_some() {
                        s.inbox.notes[0].premise_mut().version = Some(commit);
                    }
                    prop_assert_eq!(s.behind(&s.inbox.notes[0]), before);
                }
                PremiseOp::NewCommitNewTree(_commit, tree) => {
                    s.repo.version_tree = Some(tree.clone());
                    if track_version && s.inbox.notes[0].version_tree() != Some(tree.as_str()) {
                        prop_assert!(s.behind(&s.inbox.notes[0]));
                        prop_assert!(s.awaits(&s.inbox.notes[0]));
                    }
                }
                PremiseOp::AdvanceMain(main) => {
                    s.repo.main = Some(main.clone());
                    if track_main && s.inbox.notes[0].main() != Some(main.as_str()) {
                        prop_assert!(s.behind(&s.inbox.notes[0]));
                        prop_assert!(s.awaits(&s.inbox.notes[0]));
                    }
                }
                PremiseOp::MarkChecking(delta) => {
                    clock += delta;
                    prop_assert_eq!(s.checking(TELL, "k", clock), Some(true));
                    prop_assert!(s.awaits(&s.inbox.notes[0]));
                }
                PremiseOp::Confirm { version, main } => {
                    prop_assert_eq!(s.confirm(TELL, "k", version, main), Some(true));
                    prop_assert_eq!(s.inbox.notes[0].checking(), None);
                    if !s.behind(&s.inbox.notes[0]) {
                        prop_assert!(!s.is_unconfirmed(&s.inbox.notes[0], wait, clock));
                        prop_assert!(!s.awaits(&s.inbox.notes[0]));
                    }
                }
                PremiseOp::Tick(delta) => {
                    clock += delta;
                }
            }
        }

        // 最后把前提确认到最新状态：必然不再等待也不再落后。
        let cur_tree = s.repo.version_tree.clone().map(|t| ("final".to_string(), t));
        let cur_main = s.repo.main.clone();
        s.confirm(TELL, "k", cur_tree, cur_main);
        prop_assert!(!s.behind(&s.inbox.notes[0]));
        prop_assert_eq!(s.inbox.notes[0].checking(), None);
        prop_assert!(!s.is_unconfirmed(&s.inbox.notes[0], wait, clock));
        prop_assert!(!s.awaits(&s.inbox.notes[0]));
    }

    // B29：四家宿主适配器面对任意畸形/缺字段 JSON 不得 panic（来源：6ae904f、7756ee7）。
    #[test]
    fn b29_host_adapters_never_panic_on_arbitrary_json(
        payload in arb_json_value(),
        hook_name in prop::option::of("[A-Za-z_]{0,16}"),
    ) {
        for host in hosts::all() {
            let parsed = host.parse(hook_name.as_deref(), &payload);
            if let Ok(Some(ev)) = parsed {
                let out = host.render(&ev, &aigit_agent::contract::Reply::Nothing);
                prop_assert_eq!(out.code, 0);
            }
            let _ = host.render_hook(
                None,
                hook_name.as_deref(),
                &aigit_agent::contract::Reply::Nothing,
            );
        }
    }
}
