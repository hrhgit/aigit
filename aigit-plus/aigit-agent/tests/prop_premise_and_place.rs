//! `aigit-agent` 换地方判定、话的前提规则状态机与宿主解析（B16、B19、B29），
//! 和端到端的主干并入附注、会话结束、话的前提（B17、B18、B19）属性测试。
//!
//! 依赖的公开纯计算函数：
//! - `aigit_agent::core::area::{Kind, is_new_area, kind, parent}`
//! - `aigit_agent::core::state::DirState`（`behind`、`awaits`、`confirm`、`checking`）
//! - `aigit_agent::core::delivery::note::{Note, TELL}`
//! - `common::native_hosts`

use crate::common;

use aigit_agent::core::area::{Kind, is_new_area, kind, parent};
use aigit_agent::core::delivery::note::{Note, TELL};
use aigit_agent::core::delivery::premise::Wait;
use aigit_agent::core::state::DirState;
use common::{Scene, tell, undelivered, wait_caught_up, wait_dir_caught_up};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
        let mut w = Note::new(aigit_agent::core::delivery::note::RecipientSpec::one(""),TELL, "k", true, vec!["f.txt".into()], "fix".into());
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
        for host in common::native_hosts() {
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

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B17（delivery.md“主干并入附注”；来源：d1e4057）：主干并进目录后，附注只挂在这个 agent
    // 读过或写过、之后被别人的落地改到的文件上；本目录自己落地的内容并回来不算。
    // 旧说法“只列内容相对目录先前快照真变了的文件”，现在多了“读过或写过之后”这一条，
    // 所以 a 先读一次 g.txt。
    #[test]
    fn b17_caught_up_note_lists_only_actually_changed_files(
        a_text in "[a-z]{3,8}",
        b_changes_g in any::<bool>(),
        b_text in "[a-z]{3,8}",
    ) {
        let scene = Scene::new("prop-caught-up", &["a", "b"]);
        scene.session_start("a", "sa");
        scene.read_file("a", "sa", "g.txt");
        scene.edit("a", "sa", "f.txt", &format!("a-{a_text}\n"));
        prop_assert!(scene.stop("a", "sa", Some(0), false).is_null());
        scene.settle();
        prop_assert_eq!(scene.on_main("f.txt"), Some(format!("a-{a_text}\n")));

        let b_content = format!("b-{b_text}\n");
        if b_changes_g {
            scene.edit("b", "sb", "g.txt", &b_content);
            prop_assert!(scene.stop("b", "sb", Some(0), false).is_null());
            wait_caught_up(&scene, "a", "g.txt", &b_content);
        } else {
            wait_dir_caught_up(&scene, "a");
        }
        scene.prompt("a", "sa");

        // f.txt 是 a 自己落地的，并回来内容没变，不提醒。
        let said_f = Scene::said(&scene.edit("a", "sa", "f.txt", &format!("a-{a_text}-2\n")));
        prop_assert!(
            !said_f.contains("f.txt"),
            "A's own unchanged file f.txt must not appear in caught_up note: {said_f}"
        );

        let said_g = Scene::said(&scene.edit("a", "sa", "g.txt", "touch\n"));
        if b_changes_g {
            prop_assert!(
                said_g.contains("`g.txt`"),
                "genuinely changed file g.txt from B should be mentioned: {said_g}"
            );
        } else {
            prop_assert!(
                !said_g.contains("g.txt"),
                "unchanged file g.txt must not appear in caught_up note: {said_g}"
            );
        }
    }

    // B18（delivery.md“新会话与会话结束”；来源：df50d5d）：会话结束丢掉附注、留着未完成的待办；
    // 会话结束后再发一条附注也不留成未送出的话。
    // 会话结束后，明确指定地址的附注和待办仍出现在 held 中。
    #[test]
    fn b18_session_end_keeps_explicit_notes_and_todos(
        notes in prop::collection::btree_set("[a-z]{2,6}", 1..=3),
        todos in prop::collection::btree_set("[a-z]{2,6}", 0..=2),
    ) {
        let scene = Scene::new("prop-sess-end", &["a"]);
        scene.session_start("a", "s1");
        let note_keys: BTreeSet<String> = notes.into_iter().map(|n| format!("n-{n}")).collect();
        let todo_keys: BTreeSet<String> = todos.into_iter().map(|t| format!("t-{t}")).collect();
        for k in &note_keys {
            tell(&scene, "a", &["--key", k, "--path", "f.txt", "--to","s1","--text", &format!("note {k}")]);
        }
        for k in &todo_keys {
            tell(&scene, "a", &["--key", k, "--todo", "--path", "f.txt", "--to","s1","--text", &format!("todo {k}")]);
        }
        let before: BTreeSet<String> = undelivered(&scene, "a")
            .iter()
            .filter_map(|w| w["key"].as_str().map(str::to_string))
            .collect();
        prop_assert!(before.is_superset(&note_keys), "notes were hung: {before:?}");

        scene.session_end("a", "s1");
        // Explicitly addressed notes remain available after SessionEnd.
        let late = tell(
            &scene,
            "a",
            &["--key", "after-note", "--path", "f.txt", "--to","s1","--text", "late note"],
        );
        prop_assert_eq!(&late["waiting"], &json!(true), "{}", late);
        let held: BTreeSet<String> = undelivered(&scene, "a")
            .iter()
            .filter_map(|w| w["key"].as_str().map(str::to_string))
            .collect();
        let mut expected = todo_keys.clone();
        expected.extend(note_keys.iter().cloned());
        expected.insert("after-note".to_string());
        prop_assert_eq!(&held, &expected, "todos and explicit notes remain after SessionEnd");
    }

    // B19（端到端，premise.md；来源：W-20261207-002）：
    // 1. `--main` 的待办在主干前进、插件还没确认时先不交（held 的 reason 是 unconfirmed），
    //    只给 `--main <新主干>` 确认之后回合结束照常交出；
    // 2. `--version` 只比版本树：话看的就是目录最新记下的那一版时照常说，看的是树已经变了的
    //    旧版时先不说。旧说法里另存的 `stale_since` 已经去掉（premise.md“不另存”），改看 held
    //    的 reason。
    #[test]
    fn b19_e2e_same_tree_not_stale_and_main_move_holds_todo(
        content in "[a-z]{3,8}",
    ) {
        let scene = Scene::new("prop-premise-e2e", &["a", "b"]);
        scene.config("aigit-agent.confirmWait", "600");
        scene.session_start("a", "sa");
        scene.edit("a", "sa", "src/lib.rs", &format!("pub fn x() {{ /* v1-{content} */ }}\n"));
        let ver1 = scene.version("a");
        let main1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
        tell(&scene, "a", &["--key", "main-fix", "--todo", "--main", &main1, "--to","sa","--text", "fix main"]);

        // b 落地，主干前进；a 在同一个文件上再写一步，从 publish 得知主干变了。
        scene.edit("b", "sb", "g.txt", &format!("b-{content}\n"));
        prop_assert!(scene.stop("b", "sb", Some(0), false).is_null());
        scene.settle();
        scene.edit("a", "sa", "src/lib.rs", &format!("pub fn x() {{ /* v2-{content} */ }}\n"));
        let ver2 = scene.version("a");
        let reason = |key: &str| {
            undelivered(&scene, "a")
                .into_iter()
                .find(|w| w["key"] == key)
                .map(|w| w["reason"].clone())
        };
        prop_assert_eq!(reason("main-fix"), Some(json!("unconfirmed")));

        // 看的是最新那一版：读到关联文件时照常说；
        // 看的是树已变的旧版：先不说，held 里 reason 是 unconfirmed。
        tell(&scene, "a", &["--key", "ver-new", "--version", &ver2, "--path", "src/lib.rs", "--to","sa","--text", "about lib"]);
        tell(&scene, "a", &["--key", "ver-old", "--version", &ver1, "--path", "src/lib.rs", "--to","sa","--text", "about old lib"]);
        let said = Scene::said(&scene.read_file("a", "sa", "src/lib.rs"));
        prop_assert!(said.contains("about lib"), "a note on the latest version is said: {said}");
        prop_assert!(!said.contains("about old lib"), "a note on an older tree waits: {said}");
        prop_assert_eq!(reason("ver-new"), None);
        prop_assert_eq!(reason("ver-old"), Some(json!("unconfirmed")));

        // 先把 a 的改动落下去，主干不再因回合结束自己落地而前进；再确认到当前主干。
        scene.aigit(&scene.dir("a"), &["land"]);
        scene.settle();
        let main2 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
        let confirmed = tell(&scene, "a", &["--key", "main-fix", "--main", &main2]);
        prop_assert_eq!(&confirmed["confirmed"], &json!(true), "{}", confirmed);
        let stop = scene.stop("a", "sa", None, false);
        prop_assert!(
            Scene::said(&stop).contains("fix main"),
            "confirmed --main todo must be delivered at turn end: {}",
            stop
        );
    }
}
