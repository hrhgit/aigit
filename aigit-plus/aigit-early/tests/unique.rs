//! 唯一编号：按文件名、按行；命中、不命中；先加的一方落地前、落地后。

mod common;
use common::Lab;
use std::time::Duration;

fn migrations_rule(lab: &Lab) {
    let r = lab.repo();
    lab.git(
        &r,
        &[
            "config",
            "aigit-early.unique.migration.paths",
            "migrations/*.sql",
        ],
    );
    lab.git(
        &r,
        &[
            "config",
            "aigit-early.unique.migration.pattern",
            r"^migrations/(\d+)_",
        ],
    );
    lab.git(&r, &["config", "aigit-early.unique.migration.in", "path"]);
}

fn errors_rule(lab: &Lab) {
    let r = lab.repo();
    lab.git(
        &r,
        &["config", "aigit-early.unique.error.paths", "errors.txt"],
    );
    lab.git(
        &r,
        &["config", "aigit-early.unique.error.pattern", r"^(E\d+) "],
    );
}

/// 版本记下的时间按秒算，隔开一秒好分先后。
fn tick() {
    std::thread::sleep(Duration::from_millis(1100));
}

#[test]
fn same_migration_number_told_to_later_one() {
    let lab = Lab::new("uniq-path");
    migrations_rule(&lab);
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "migrations/0002_add_users.sql", "create table users;\n");
    let ca = lab.publish(&a);
    tick();
    lab.write(&b, "migrations/0002_add_posts.sql", "create table posts;\n");
    let cb = lab.publish(&b);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["kind"], "unique");
    assert_eq!(h["rule"], "migration");
    assert_eq!(h["key"], "0002");
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], false);
    assert_eq!(h["at"]["file"], "migrations/0002_add_posts.sql");
    assert_eq!(h["other_at"]["file"], "migrations/0002_add_users.sql");

    // 先加的一方落地之后，还是同一条，标成落地了。
    lab.land(&a);
    lab.check();
    let st = lab.status();
    let hits = st["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{st}");
    assert_eq!(hits[0]["active"], true);
    assert_eq!(hits[0]["other"], ca.as_str());
    assert_eq!(hits[0]["other_landed"], true);
}

#[test]
fn different_migration_numbers_do_not_hit() {
    let lab = Lab::new("uniq-path-miss");
    migrations_rule(&lab);
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.write(&a, "migrations/0002_add_users.sql", "create table users;\n");
    lab.publish(&a);
    lab.write(&b, "migrations/0003_add_posts.sql", "create table posts;\n");
    lab.publish(&b);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
}

#[test]
fn error_code_already_on_main() {
    let lab = Lab::new("uniq-line-main");
    errors_rule(&lab);
    let a = lab.connect("a");
    let b = lab.connect("b");
    // b 在另一个位置加了同一个码，a 先落地。
    lab.write(
        &b,
        "errors.txt",
        "E300 timeout\nE100 not found\nE200 denied\n",
    );
    let cb = lab.publish(&b);
    lab.write(
        &a,
        "errors.txt",
        "E100 not found\nE200 denied\nE300 too big\n",
    );
    let ca = lab.publish(&a);
    lab.land(&a);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["key"], "E300");
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], true);
    assert_eq!(h["at"]["file"], "errors.txt");
    assert_eq!(h["at"]["line"], 1);
    assert_eq!(h["other_at"]["line"], 3);
}

#[test]
fn new_or_reworded_error_codes_do_not_hit() {
    let lab = Lab::new("uniq-line-miss");
    errors_rule(&lab);
    let a = lab.connect("a");
    let b = lab.connect("b");
    // a 改了 E100 那一行的话，b 加了一个新码。
    lab.write(&a, "errors.txt", "E100 no such thing\nE200 denied\n");
    lab.publish(&a);
    lab.write(&b, "errors.txt", "E100 not found\nE200 denied\nE400 gone\n");
    lab.publish(&b);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
}

#[test]
fn broken_rule_is_reported_not_used() {
    let lab = Lab::new("uniq-bad-rule");
    let r = lab.repo();
    lab.git(&r, &["config", "aigit-early.unique.bad.paths", "x/*"]);
    lab.git(&r, &["config", "aigit-early.unique.bad.pattern", "("]);
    let res = lab.check();
    let p = res["problems"].as_array().unwrap();
    assert_eq!(p.len(), 1, "{res}");
    assert!(p[0].as_str().unwrap().contains("bad"));
    let st = lab.status();
    assert_eq!(st["problems"], res["problems"]);
    assert!(st["rules"].as_array().unwrap().is_empty());
}
