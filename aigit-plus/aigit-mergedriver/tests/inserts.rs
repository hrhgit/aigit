//! 内置规则：两边在同一处各插了几行时两边都留，改同一行的照样冲突，插的一样只留一份。

mod common;
use common::Lab;

pub const REG: &str = "COMMANDS = {\n    \"add\": cmd_add,\n    \"list\": cmd_list,\n}\n\n\ndef cmd_add(args):\n    return 0\n\n\ndef cmd_list(args):\n    return 0\n";

/// 往登记表的同一处加一条命令，再在文件末尾加它的函数：跑三圈时撞上的就是这种。
pub fn add_command(name: &str, ret: u32) -> String {
    let entry = format!("    \"list\": cmd_list,\n    \"{name}\": cmd_{name},\n");
    format!(
        "{}\n\ndef cmd_{name}(args):\n    return {ret}\n",
        REG.replace("    \"list\": cmd_list,\n", &entry)
    )
}

#[test]
fn both_inserted_conflict_before_install_and_land_after() {
    let lab = Lab::new("inserts", "commands.py", REG);
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "commands.py", &add_command("done", 1));
    lab.publish(&b, "commands.py", &add_command("show", 2));
    assert_eq!(lab.conflicts(&b), ["commands.py"], "装上之前是冲突");

    lab.install();
    // 装上就生效：内核看到合并规则变了，扔掉记下的合并、重算冲突，不用哪一边再记一版。
    // 不用 git 库时，规则到下一次真要合并才比（core/merge.md）：b 再记一版。
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        lab.publish(&b, "notes.txt", "b\n");
    }
    assert!(lab.conflicts(&b).is_empty(), "装上之后不冲突");

    lab.land(&a);
    assert!(lab.conflicts(&b).is_empty(), "和新主干也不冲突");
    lab.land(&b);
    let main = lab.on_main("commands.py");
    // 先落地的 a 在前：落地时对方是主干，合进来的那一边在前。
    let want = format!(
        "{}\n\ndef cmd_show(args):\n    return 2\n",
        add_command("done", 1).replace(
            "    \"done\": cmd_done,\n",
            "    \"done\": cmd_done,\n    \"show\": cmd_show,\n"
        )
    );
    assert_eq!(main, want.trim_end());

    let st = lab.status();
    assert_eq!(st["installed"], true, "{st}");
    assert!(st["solved"].as_u64().unwrap() >= 1, "{st}");
    assert_eq!(st["solved"], st["by_inserts"], "{st}");
    assert_eq!(st["left"], 0, "{st}");
    let files = st["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{st}");
    assert_eq!(files[0]["path"], "commands.py");
    let text = lab.driver(&["status"]).out;
    assert!(text.contains("commands.py：解掉"), "{text}");
}

#[test]
fn same_line_changed_still_conflicts() {
    let lab = Lab::new("same-line", "commands.py", REG);
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(
        &a,
        "commands.py",
        &REG.replace("return 0\n\n\ndef cmd_list", "return 7\n\n\ndef cmd_list"),
    );
    lab.publish(
        &b,
        "commands.py",
        &REG.replace("return 0\n\n\ndef cmd_list", "return 8\n\n\ndef cmd_list"),
    );
    assert_eq!(lab.conflicts(&b), ["commands.py"]);
    lab.land(&a);
    let r = lab.run(&b, &["--json", "land"]);
    assert_ne!(r.json["entry"]["state"], "landed", "{}", r.out);
    assert!(lab.on_main("commands.py").contains("return 7"));

    let st = lab.status();
    assert_eq!(st["solved"], 0, "{st}");
    assert!(st["left"].as_u64().unwrap() >= 1, "{st}");
    assert_eq!(st["files"][0]["path"], "commands.py");
}

#[test]
fn insert_next_to_a_changed_line_still_conflicts() {
    // 一边改了一行，另一边紧挨着它插了一行：基础那一段不为空，不是两边都只插入。
    let lab = Lab::new("adjacent", "commands.py", REG);
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(
        &a,
        "commands.py",
        &REG.replace("\"list\": cmd_list", "\"list\": cmd_ls"),
    );
    lab.publish(&b, "commands.py", &add_command("show", 2));
    assert_eq!(lab.conflicts(&b), ["commands.py"]);
}

#[test]
fn same_insert_kept_once() {
    let lab = Lab::new("same-insert", "commands.py", REG);
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    // 两边在登记表里插了一样的一行；文件末尾各加了不一样的函数。
    let both = |extra: &str| {
        format!(
            "{}\n\n{extra}",
            REG.replace(
                "    \"list\": cmd_list,\n",
                "    \"list\": cmd_list,\n    \"help\": cmd_help,\n"
            )
        )
    };
    lab.publish(
        &a,
        "commands.py",
        &both("def cmd_help(args):\n    return 1\n"),
    );
    lab.publish(
        &b,
        "commands.py",
        &both("def cmd_help(args):\n    return 1\n\n\ndef cmd_x(args):\n    return 2\n"),
    );
    assert!(lab.conflicts(&b).is_empty());
    lab.land(&a);
    lab.land(&b);
    let main = lab.on_main("commands.py");
    assert_eq!(main.matches("\"help\": cmd_help").count(), 1, "{main}");
    assert_eq!(main.matches("def cmd_help").count(), 1, "{main}");
    assert!(main.contains("def cmd_x"), "{main}");
}
