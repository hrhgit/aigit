//! 一个改动分几次落地：它自己早先落地的版本不当成“别人的改动”。

mod common;
use common::Lab;

/// 落地当前这一版，但目录不跟上主干、改动还开着（像 aigit-agent 在回合中间落地、目录接着改那样）。
fn land_keep_open(lab: &Lab, dir: &std::path::Path) {
    lab.aigit(dir, &["land", "--no-wait"]);
    lab.aigit(&lab.repo(), &["queue", "run"]);
}

/// 没有一条命中的两方是同一个改动。
fn assert_no_self_hits(lab: &Lab, change: &str) {
    let st = lab.status();
    for h in st["hits"].as_array().unwrap() {
        assert!(
            !(h["change"] == change && h["other"] == change),
            "自己的落地被当成了别人的改动：{h}"
        );
    }
    assert!(lab.active().is_empty(), "{st}");
}

#[test]
fn own_landing_that_added_a_use_is_not_main_using_it() {
    let lab = Lab::new("self-mainuse");
    let c = lab.connect("c");
    // 第一次落地：新写了对 old_helper 的调用。
    lab.write(&c, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let id = lab.publish(&c);
    land_keep_open(&lab, &c);
    // 接着改：把 old_helper 改名成 new_helper，连自己落地的那处调用一起改。
    lab.write(
        &c,
        "src/lib.rs",
        "pub fn new_helper() {}\npub fn keep_me() {}\n",
    );
    lab.write(&c, "src/extra.rs", "fn extra() {\n    new_helper();\n}\n");
    assert_eq!(lab.publish(&c), id, "还是同一个改动");
    lab.check();
    assert_no_self_hits(&lab, &id);
}

#[test]
fn own_landing_that_deleted_a_name_is_not_someone_else() {
    let lab = Lab::new("self-deleter");
    let c = lab.connect("c");
    // 第一次落地：删掉 old_helper。
    lab.write(&c, "src/lib.rs", "pub fn keep_me() {}\n");
    let id = lab.publish(&c);
    land_keep_open(&lab, &c);
    // 接着改：在说明里（图不知道的文件，按文本查）提到了旧名字。
    lab.write(&c, "NOTES.txt", "old_helper was renamed\n");
    assert_eq!(lab.publish(&c), id, "还是同一个改动");
    lab.check();
    assert_no_self_hits(&lab, &id);
}
