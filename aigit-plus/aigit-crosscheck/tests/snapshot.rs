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
