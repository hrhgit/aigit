//! 名字交叉检查：命中、不命中；删的一方落地前、落地后。

mod common;
use common::Lab;

/// a 删掉 `old_helper`，b 在别的文件里新写了对它的调用。
fn setup(lab: &Lab) -> (String, String, std::path::PathBuf, std::path::PathBuf) {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    let ca = lab.publish(&a);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    (ca, cb, a, b)
}

#[test]
fn hit_while_deleter_not_landed() {
    let lab = Lab::new("name-open");
    let (ca, cb, _, _) = setup(&lab);
    let r = lab.check();
    assert_eq!(r["changes"], 2, "{r}");
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["kind"], "name");
    assert_eq!(h["key"], "old_helper");
    assert_eq!(h["within"], "code");
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], false);
    assert_eq!(h["at"]["file"], "src/extra.rs");
    assert_eq!(h["at"]["line"], 2);
    assert_eq!(h["other_at"]["file"], "src/lib.rs");
    assert!(h["landing"].is_null());
}

#[test]
fn same_hit_after_deleter_lands() {
    let lab = Lab::new("name-landed");
    let (ca, cb, a, b) = setup(&lab);
    lab.check();
    let main = lab.land(&a);
    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{st}");
    let h = &hits[0];
    assert_eq!(h["active"], true);
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], true);
    assert_eq!(h["at"]["file"], "src/extra.rs");

    // b 跟上主干、又记了一版：基线里已经没有 old_helper 了，还是同一条。
    lab.aigit(&b, &["sync"]);
    lab.write(
        &b,
        "src/extra.rs",
        "fn extra() {\n    old_helper();\n    keep_me();\n}\n",
    );
    lab.publish(&b);
    let v = &lab.aigit(&b, &["status"])["status"]["version"];
    assert_eq!(v["base"], main.as_str(), "{v}");
    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{st}");
    assert_eq!(hits[0]["active"], true);
    assert_eq!(hits[0]["other_landed"], true);
}

#[test]
fn no_hit_when_name_still_somewhere_or_new() {
    let lab = Lab::new("name-miss");
    let a = lab.connect("a");
    let b = lab.connect("b");
    // a 把 old_helper 挪到另一个文件：树里还有它。
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.write(&a, "src/moved.rs", "pub fn old_helper() {}\n");
    lab.publish(&a);
    // b 用的是还在的名字，和一个自己新起的名字。
    lab.write(
        &b,
        "src/extra.rs",
        "fn brand_new() {}\nfn extra() {\n    old_helper();\n    keep_me();\n    brand_new();\n}\n",
    );
    lab.publish(&b);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
}

#[test]
fn hit_goes_away_when_user_stops_using_it() {
    let lab = Lab::new("name-gone");
    let (_, _, _, b) = setup(&lab);
    lab.check();
    assert_eq!(lab.active().len(), 1);
    lab.write(&b, "src/extra.rs", "fn extra() {\n    keep_me();\n}\n");
    lab.publish(&b);
    lab.check();
    let st = lab.status();
    assert!(lab.active().is_empty(), "{st}");
    // 记录留着，只是不在了。
    assert_eq!(st["hits"].as_array().unwrap().len(), 1);
    assert_eq!(st["summary"]["hits"], 1);
}
