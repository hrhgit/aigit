//! `status --json` 复用上次的回答：每样依据变了都和现算一致，没变时不起 git。

use crate::common::{Lab, MAIN};
use serde_json::Value;
use std::fs;
use std::time::Duration;

/// 等依据都过了“刚改过”的一秒，这次的回答才会存下来。
fn settle() {
    std::thread::sleep(Duration::from_millis(1100));
}

fn ask(lab: &Lab, env: &[(&str, &str)]) -> Value {
    lab.crosscheck_with_env(&lab.repo(), &["status", "--json"], env)
}

/// 现算的回答。
fn fresh(lab: &Lab) -> Value {
    ask(lab, &[("AIGIT_NO_SNAPSHOT", "1")])
}

/// 单独丢掉整份回答，核对重算时读了哪段历史。
fn refresh_logs(lab: &Lab) -> Vec<String> {
    let trace = lab.root.join("git-trace");
    let _ = fs::remove_file(lab.data_dir().join("crosscheck/status-snapshot.json"));
    let _ = fs::remove_file(&trace);
    let refreshed = ask(lab, &[("GIT_TRACE", trace.to_str().unwrap())]);
    assert_eq!(refreshed, fresh(lab));
    fs::read_to_string(&trace)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(" git log "))
        .map(str::to_string)
        .collect()
}

#[test]
fn recomputing_status_only_reads_new_history() {
    let lab = Lab::new("snapshot-history");
    lab.check();
    let before = lab.main_commit();
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "add", "-m", "tests: pass", &before],
    );
    let _ = ask(&lab, &[]);
    lab.config("aigit-crosscheck.tell", "false");
    assert!(refresh_logs(&lab).is_empty());

    let after = lab.git(
        &lab.repo(),
        &["commit-tree", "HEAD^{tree}", "-p", &before, "-m", "new"],
    );
    lab.git(&lab.repo(), &["update-ref", MAIN, &after]);
    let logs = refresh_logs(&lab);
    assert_eq!(logs.len(), 1, "{logs:?}");
    assert!(logs[0].contains(&format!("{before}..{after}")), "{logs:?}");

    // 旧步重跑测试会改变归因，即使主干没有前进。
    let fail = format!("tests: fail\nculprit: {before}");
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", &fail, &before],
    );
    assert_eq!(refresh_logs(&lab).len(), 1);
    assert_eq!(ask(&lab, &[])["summary"]["missed"][0], before);
    lab.git(&lab.repo(), &["notes", "--ref=aigit", "remove", &before]);
    assert_eq!(refresh_logs(&lab).len(), 1);
    assert_eq!(ask(&lab, &[])["summary"]["blamed_landings"], 0);
    fs::write(lab.data_dir().join("crosscheck/history.json"), b"{").unwrap();
    assert_eq!(refresh_logs(&lab).len(), 1);
}

#[test]
fn shifting_the_window_retains_whole_merge_steps() {
    let lab = Lab::new("snapshot-groups");
    lab.check();
    let repo = aigit_crosscheck::git::Repo::discover(&lab.repo()).unwrap();
    let base = lab.main_commit();
    let commit = |name: &str, parents: &[&str]| {
        let mut args = vec!["commit-tree", "HEAD^{tree}", "-m", name];
        for parent in parents {
            args.extend(["-p", *parent]);
        }
        lab.git(&lab.repo(), &args)
    };
    let check = |tip: &str, limit: usize, expected: &[&str]| {
        lab.git(&lab.repo(), &["update-ref", MAIN, tip]);
        let log = repo.main_log(limit).unwrap();
        assert_eq!(
            log.iter().map(|c| c.commit.as_str()).collect::<Vec<_>>(),
            expected
        );
    };
    let side = commit("side", &[&base]);
    let merge = commit("merge", &[&base, &side]);
    let next = commit("next", &[&merge]);
    let last = commit("last", &[&next]);
    check(&base, 0, &[]);
    check(&base, 2, &[&base]);
    check(&merge, 2, &[&merge, &side, &base]);
    check(&next, 2, &[&next, &merge, &side]);
    check(&last, 2, &[&last, &next]);
    check(&merge, 2, &[&merge, &side, &base]);
    // 改从另一条父链进来，旧端点成了第二父提交，不能把它当作接续点。
    let other = commit("other", &[&base]);
    let swapped = commit("swapped", &[&other, &merge]);
    check(&swapped, 2, &[&swapped, &merge, &side, &other]);
    check(&swapped, 1, &[&swapped, &merge, &side]);
}

/// 存下现在的回答，确认下一次一个 git 都不起。
fn store(lab: &Lab) -> Value {
    settle();
    let stored = ask(lab, &[]);
    let trace = lab.root.join("git-trace");
    let _ = fs::remove_file(&trace);
    let again = ask(lab, &[("GIT_TRACE", trace.to_str().unwrap())]);
    assert_eq!(again, stored);
    let ran = fs::read_to_string(&trace).unwrap_or_default();
    assert!(ran.is_empty(), "依据没变还起了 git：{ran}");
    stored
}

#[test]
fn each_changed_input_gives_the_same_answer_as_recomputing() {
    let lab = Lab::new("snapshot-inputs");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    lab.publish(&b);
    lab.check();
    let mut last = store(&lab);
    assert_eq!(last["hits"].as_array().unwrap().len(), 1, "{last}");
    let mut differs = |what: &str| {
        let now = ask(&lab, &[]);
        assert_eq!(now, fresh(&lab), "{what}");
        assert_ne!(now, last, "{what}：应当看得出变化");
        last = store(&lab);
    };

    let landing = lab.land(&a);
    differs("主干前进");
    let note = format!("tests: fail\n- all：失败\nculprit: {landing}");
    let args = ["notes", "--ref=aigit", "append", "-m", &note, MAIN];
    lab.git(&lab.repo(), &args);
    differs("主干上的测试说明");
    lab.config("aigit-crosscheck.tell", "false");
    differs("git 配置");
    lab.write(&b, "src/extra.rs", "fn extra() {}\n");
    lab.publish(&b);
    lab.check();
    differs("记下的命中");
}
