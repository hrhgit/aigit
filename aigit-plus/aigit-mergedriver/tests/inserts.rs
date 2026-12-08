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

#[test]
fn add_add_new_json_file_conflicts_instead_of_concatenating() {
    // 两边各自新建同名 JSON 文件（add/add 冲突，%O 为空）：不得静默拼接成两份 JSON。
    let lab = Lab::new("add-add-json", "README.md", "init\n");
    lab.install();
    let repo = lab.repo();
    let json_a = "{\n  \"a\": 1\n}\n";
    let json_b = "{\n  \"b\": 2\n}\n";

    lab.git(&repo, &["checkout", "-q", "-b", "side-a", "main"]);
    lab.write(&repo, "config.json", json_a);
    lab.git(&repo, &["add", "config.json"]);
    lab.git(&repo, &["commit", "-q", "-m", "add config a"]);

    lab.git(&repo, &["checkout", "-q", "-b", "side-b", "main"]);
    lab.write(&repo, "config.json", json_b);
    lab.git(&repo, &["add", "config.json"]);
    lab.git(&repo, &["commit", "-q", "-m", "add config b"]);

    let r = lab.git_try(&repo, &["merge-tree", "--write-tree", "side-a", "side-b"]);
    assert_ne!(r.code, 0, "add/add 必须报冲突：out={} err={}", r.out, r.err);

    let tree = r.out.lines().next().expect("merge-tree tree oid").trim();
    let merged = lab.git(&repo, &["show", &format!("{tree}:config.json")]);
    assert_ne!(
        merged,
        format!("{json_a}{json_b}").trim_end(),
        "不得把两份 JSON 首尾拼接：{merged}"
    );
    assert_ne!(
        merged,
        format!("{json_b}{json_a}").trim_end(),
        "不得把两份 JSON 首尾拼接：{merged}"
    );
    assert!(merged.contains("<<<<<<<"), "应保留冲突标记：{merged}");
    assert!(merged.contains("======="), "应保留冲突标记：{merged}");
    assert!(merged.contains(">>>>>>>"), "应保留冲突标记：{merged}");

    let st = lab.status();
    assert_eq!(st["solved"], 0, "{st}");
    assert!(st["left"].as_u64().unwrap() >= 1, "{st}");
}

#[test]
fn add_add_still_tries_configured_tool_and_keeps_conflict_if_tool_fails() {
    let lab = Lab::new("add-add-tool", "README.md", "init\n");
    lab.install();
    let repo = lab.repo();
    let json_a = "{\n  \"a\": 1\n}\n";
    let json_b = "{\n  \"b\": 2\n}\n";

    lab.git(&repo, &["checkout", "-q", "-b", "side-a", "main"]);
    lab.write(&repo, "config.json", json_a);
    lab.git(&repo, &["add", "config.json"]);
    lab.git(&repo, &["commit", "-q", "-m", "add config a"]);

    lab.git(&repo, &["checkout", "-q", "-b", "side-b", "main"]);
    lab.write(&repo, "config.json", json_b);
    lab.git(&repo, &["add", "config.json"]);
    lab.git(&repo, &["commit", "-q", "-m", "add config b"]);

    // 1. 配了外部工具且失败时，不回退到内置插入规则，保留冲突标记并退出 1。
    let bad = lab.bin().join("tool-fail-add-add");
    std::fs::write(&bad, "#!/bin/sh\necho 'nope' >&2\nexit 1\n").unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&bad)
        .status()
        .unwrap();
    lab.config("merge.aigit-mergedriver.tool", "tool-fail-add-add %O %A %B");

    let r = lab.git_try(&repo, &["merge-tree", "--write-tree", "side-a", "side-b"]);
    assert_ne!(r.code, 0, "工具失败后 add/add 仍应冲突：{}", r.out);
    let tree = r.out.lines().next().expect("tree oid").trim();
    let merged = lab.git(&repo, &["show", &format!("{tree}:config.json")]);
    assert!(merged.contains("<<<<<<<"), "{merged}");

    // 2. 配了外部工具且工具成功合并时，允许采用工具的结果。
    let ok = lab.bin().join("tool-ok-add-add");
    std::fs::write(
        &ok,
        "#!/bin/sh\nprintf '{\\n  \"a\": 1,\\n  \"b\": 2\\n}\\n' > \"$2\"\n",
    )
    .unwrap();
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&ok)
        .status()
        .unwrap();
    lab.config("merge.aigit-mergedriver.tool", "tool-ok-add-add %O %A %B");

    let r = lab.git_try(&repo, &["merge-tree", "--write-tree", "side-a", "side-b"]);
    assert_eq!(r.code, 0, "外部工具成功合并应返回 0：{} {}", r.out, r.err);
    let tree = r.out.lines().next().expect("tree oid").trim();
    let merged = lab.git(&repo, &["show", &format!("{tree}:config.json")]);
    assert_eq!(merged, "{\n  \"a\": 1,\n  \"b\": 2\n}");
}
