//! 唯一编号：按文件名、按行；命中、不命中；先加的一方落地前、落地后。

mod common;
use common::Lab;

fn migrations_rule(lab: &Lab) {
    let r = lab.repo();
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.migration.paths",
            "migrations/*.sql",
        ],
    );
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.migration.pattern",
            r"^migrations/(\d+)_",
        ],
    );
    lab.git(
        &r,
        &["config", "aigit-crosscheck.unique.migration.in", "path"],
    );
}

fn errors_rule(lab: &Lab) {
    let r = lab.repo();
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.error.paths",
            "errors.txt",
        ],
    );
    lab.git(
        &r,
        &[
            "config",
            "aigit-crosscheck.unique.error.pattern",
            r"^(E\d+) ",
        ],
    );
}

/// 版本记下的时间按秒算，隔开一秒好分先后。
fn tick() {
    common::next_second();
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
    lab.git(&r, &["config", "aigit-crosscheck.unique.bad.paths", "x/*"]);
    lab.git(&r, &["config", "aigit-crosscheck.unique.bad.pattern", "("]);
    let res = lab.check();
    let p = res["problems"].as_array().unwrap();
    assert_eq!(p.len(), 1, "{res}");
    assert!(p[0].as_str().unwrap().contains("bad"));
    let st = lab.status();
    assert_eq!(st["problems"], res["problems"]);
    assert!(st["rules"].as_array().unwrap().is_empty());
    let alarms = st["alarms"].as_array().expect("top-level alarms");
    assert_eq!(alarms.len(), 1, "{st}");
    assert_eq!(alarms[0]["kind"], "config", "{st}");
    assert_eq!(alarms[0]["text"], res["problems"][0], "{st}");
    assert!(alarms[0]["since"].is_i64(), "{st}");
    assert_eq!(st["held"], serde_json::json!([]), "{st}");
}

#[test]
fn landed_migration_does_not_collide_with_itself() {
    let lab = Lab::new("uniq-self-landed");
    migrations_rule(&lab);
    let a = lab.connect("a");
    let c = lab.connect("c");
    // c 在 a 落地前就已开着工作（记下起点基线）。
    lab.write(&c, "work.txt", "wip\n");
    lab.publish(&c);

    // a 加了 migrations/0003_x.sql，落地但尚未关闭（模拟 landed 事件触发检查的窗口）。
    lab.write(&a, "migrations/0003_x.sql", "create table x;\n");
    let ca = lab.publish(&a);
    lab.aigit(&a, &["land", "--no-wait"]);
    lab.aigit(&lab.repo(), &["queue", "run"]);
    lab.check();
    let st = lab.status();
    assert!(
        st["hits"].as_array().unwrap().is_empty(),
        "落地后不应和自己重号：{st}"
    );

    // 即使 a 在同步主干前又发了新一版（仍以旧基线为父，diff 里还带着 0003_x.sql），也不应和自己重号。
    lab.write(&a, "notes.txt", "follow-up\n");
    lab.publish(&a);
    lab.check();
    let st = lab.status();
    assert!(
        st["hits"].as_array().unwrap().is_empty(),
        "同改动未同步再发版不应和主干上自己的文件重号：{st}"
    );

    // 装上 onEvent 后正常落地新编号（0004），事件触发检查同样不产生和自己的重号。
    lab.crosscheck(&["install"]);
    let b = lab.connect("b");
    lab.write(&b, "migrations/0004_y.sql", "create table y;\n");
    lab.publish(&b);
    lab.land(&b);
    lab.wait_until("crosscheck on-event delivered", || {
        lab.aigit(&lab.repo(), &["plugin", "run"]);
        let ls = lab.aigit(&lab.repo(), &["plugin", "ls"]);
        ls["plugins"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["name"] == "crosscheck")
            .is_some_and(|p| p["behind"] == 0)
    });
    let st = lab.status();
    assert!(
        st["hits"].as_array().unwrap().is_empty(),
        "正常落地后不应产生自撞命中：{st}"
    );

    // 另一个改动 c 真重了 0003，照旧报。
    lab.write(&c, "migrations/0003_other.sql", "create table other;\n");
    let cc = lab.publish(&c);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    let h = &hits[0];
    assert_eq!(h["kind"], "unique");
    assert_eq!(h["key"], "0003");
    assert_eq!(h["change"], cc.as_str());
    assert_eq!(h["other"], ca.as_str());
    assert_eq!(h["other_landed"], true);
    assert_eq!(h["at"]["file"], "migrations/0003_other.sql");
    assert_eq!(h["other_at"]["file"], "migrations/0003_x.sql");
}

#[test]
fn line_unique_collision_not_hidden_by_unrelated_file_mention() {
    let lab = Lab::new("uniq-line-scope");
    errors_rule(&lab);
    let a = lab.connect("a");
    let b = lab.connect("b");
    // b 先发布一个版本固定 origin 在 a 落地之前。
    lab.write(&b, "README.md", "Documenting E300 here\n");
    lab.publish(&b);

    // a 在 errors.txt 里加了 E300 并落地。
    lab.write(
        &a,
        "errors.txt",
        "E100 not found\nE200 denied\nE300 from a\n",
    );
    let ca = lab.publish(&a);
    lab.land(&a);

    // b 把规则外的 README.md（含 E300）落地（不关改动），然后同步并在 errors.txt 里净增一条 E300：
    // who_on_main 必须限定在 errors.txt，不能被 README.md 里的提及误判成 b 自己加的而漏报。
    lab.aigit(&b, &["land", "--no-wait"]);
    lab.aigit(&lab.repo(), &["queue", "run"]);
    lab.aigit(&b, &["sync"]);

    lab.write(
        &b,
        "errors.txt",
        "E100 not found\nE200 denied\nE300 from a\nE300 from b\n",
    );
    let cb = lab.publish(&b);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "规则外文件提及不应隐藏重号：{hits:?}");
    assert_eq!(hits[0]["key"], "E300");
    assert_eq!(hits[0]["change"], cb.as_str());
    assert_eq!(hits[0]["other"], ca.as_str());
}

#[test]
fn by_path_unique_blames_creator_not_later_editor() {
    let lab = Lab::new("uniq-path-creator");
    migrations_rule(&lab);
    let a = lab.connect("a");
    let d = lab.connect("d");
    let b = lab.connect("b");
    // b 先开工作目录记下起点基线。
    lab.write(&b, "wip.txt", "wip\n");
    lab.publish(&b);

    // a 创建 migrations/0005_a.sql 并落地。
    lab.write(&a, "migrations/0005_a.sql", "create table a;\n");
    let ca = lab.publish(&a);
    lab.land(&a);

    // d 随后只修改了 migrations/0005_a.sql 内容并落地。
    lab.aigit(&d, &["sync"]);
    lab.write(&d, "migrations/0005_a.sql", "create table a (id int);\n");
    lab.publish(&d);
    lab.land(&d);

    // b 添加 migrations/0005_b.sql 撞号：other 应归因到创建者 a，而不是后来修改它的 d。
    lab.write(&b, "migrations/0005_b.sql", "create table b;\n");
    lab.publish(&b);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["other"], ca.as_str(), "应归因到创建者 a：{hits:?}");
}
