//! 外部工具：配了先交给它；它失败、找不到时退回内置规则。用假的工具脚本。

mod common;
use common::Lab;
use std::fs;
use std::path::Path;
use std::process::Command;

const BASE: &str = "a\nb\n";

/// 在 PATH 上放一个 sh 脚本。
fn script(lab: &Lab, name: &str, body: &str) {
    let path = lab.bin().join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    Command::new("chmod").arg("+x").arg(&path).status().unwrap();
}

/// 两个目录在同一处各插一行，a 先落地，b 再落地。返回主干上的文件。
fn race(lab: &Lab) -> String {
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "f.txt", "a\nfrom a\nb\n");
    lab.publish(&b, "f.txt", "a\nfrom b\nb\n");
    lab.land(&a);
    lab.land(&b);
    lab.on_main("f.txt")
}

fn tool_calls(lab: &Lab) -> Vec<String> {
    fs::read_to_string(lab.root.join("tool.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn tool_first_when_it_merges() {
    let lab = Lab::new("tool-ok", "f.txt", BASE);
    lab.install();
    let log = lab.root.join("tool.log");
    script(
        &lab,
        "tool-ok",
        &format!(
            "echo \"$@\" >> '{}'\nprintf 'from the tool\\n' > \"$2\"",
            log.display()
        ),
    );
    lab.config("merge.aigit-mergedriver.tool", "tool-ok %O %A %B %P");
    assert_eq!(race(&lab), "from the tool");
    let calls = tool_calls(&lab);
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|c| c.ends_with(" f.txt")), "{calls:?}");
    let st = lab.status();
    assert_eq!(st["by_tool"], 1, "{st}");
    assert_eq!(st["by_inserts"], 0, "{st}");
    assert_eq!(st["tool"], "tool-ok %O %A %B %P");
    assert_eq!(st["alarms"].as_array().unwrap().len(), 0);
}

#[test]
fn builtin_when_the_tool_fails() {
    let lab = Lab::new("tool-bad", "f.txt", BASE);
    lab.install();
    // 失败之前往 %A 里写了半截：驱动要放回原样再用内置规则。
    script(
        &lab,
        "tool-bad",
        "printf 'half done\\n' > \"$1\"\necho 'cannot merge' >&2\nexit 1",
    );
    lab.config("merge.aigit-mergedriver.tool", "tool-bad %A");
    assert_eq!(race(&lab), "a\nfrom a\nfrom b\nb");
    let st = lab.status();
    assert_eq!(st["by_tool"], 0, "{st}");
    assert_eq!(st["by_inserts"], 1, "{st}");
    let log = fs::read_to_string(lab.repo().join(".git/aigit/mergedriver/log.jsonl")).unwrap();
    assert!(log.contains("\"result\":\"failed\""), "{log}");
    assert!(log.contains("cannot merge"), "{log}");
}

#[test]
fn builtin_and_an_alarm_when_the_tool_is_missing() {
    let lab = Lab::new("tool-missing", "f.txt", BASE);
    lab.install();
    lab.config(
        "merge.aigit-mergedriver.tool",
        "no-such-merge-tool %O %A %B",
    );
    assert_eq!(race(&lab), "a\nfrom a\nfrom b\nb");
    let st = lab.status();
    assert_eq!(st["by_inserts"], 1, "{st}");
    let alarms = st["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st}");
    assert_eq!(alarms[0]["kind"], "tool_missing");
    assert!(alarms[0]["since"].as_i64().unwrap() > 0);
    assert!(lab.driver(&["status"]).out.contains("警报"));

    // 安装好缺失的工具（无需再经历一次冲突）：粘滞警报应立刻消除。
    script(&lab, "no-such-merge-tool", "exit 0");
    let st_fixed = lab.status();
    assert!(
        st_fixed["alarms"].as_array().unwrap().is_empty(),
        "工具装好后 tool_missing 警报应立刻清掉：{st_fixed}"
    );
}

#[test]
fn tool_with_spaces_in_path_and_args_runs_cleanly() {
    let lab = Lab::new("tool-spaces", "f.txt", BASE);
    lab.install();
    let spaced_dir = lab.root.join("my tools");
    fs::create_dir_all(&spaced_dir).unwrap();
    let tool_path = spaced_dir.join("merge tool.sh");
    let args_log = lab.root.join("spaced-args.log");
    fs::write(
        &tool_path,
        format!(
            "#!/bin/sh\nprintf '[%s]\\n' \"$1\" > '{}'\nprintf 'merged with spaces\\n' > \"$3\"\n",
            args_log.display()
        ),
    )
    .unwrap();
    Command::new("chmod")
        .arg("+x")
        .arg(&tool_path)
        .status()
        .unwrap();

    lab.config(
        "merge.aigit-mergedriver.tool",
        &format!("'{}' 'hello world' %O %A %B", tool_path.display()),
    );
    assert_eq!(race(&lab), "merged with spaces");
    assert_eq!(
        fs::read_to_string(&args_log).unwrap().trim(),
        "[hello world]"
    );
    let st = lab.status();
    assert_eq!(st["by_tool"], 1, "{st}");
    assert!(st["alarms"].as_array().unwrap().is_empty(), "{st}");
}

/// 真的 Mergiraf：PATH 上没有就跳过。
fn mergiraf() -> bool {
    let found = Command::new("mergiraf").arg("--version").output();
    if !matches!(&found, Ok(o) if o.status.success()) {
        eprintln!("跳过：PATH 上没有 mergiraf");
        return false;
    }
    true
}

const REG: &str = "COMMANDS = {\n    \"add\": cmd_add,\n    \"list\": cmd_list,\n}\n\n\ndef cmd_list(args):\n    return 0\n";

#[test]
fn real_mergiraf_and_the_builtin_rule_together() {
    if !mergiraf() {
        return;
    }
    let lab = Lab::new("mergiraf", "commands.py", REG);
    lab.write(&lab.repo(), "lib.rs", "fn a() {}\n");
    lab.git(&lab.repo(), &["add", "-A"]);
    lab.git(&lab.repo(), &["commit", "-q", "-m", "rs"]);
    lab.install();
    lab.config(
        "merge.aigit-mergedriver.tool",
        "mergiraf merge --git %O %A %B -p %P -l %L -s %S -x %X -y %Y",
    );
    let a = lab.connect("a");
    let b = lab.connect("b");
    // commands.py：a 改了一条登记，b 紧挨着它加了一条。基础那一段不为空，内置规则解不了，
    // Mergiraf 认得出是字典里的两项。
    lab.write(
        &a,
        "commands.py",
        &REG.replace("\"list\": cmd_list", "\"list\": cmd_ls"),
    );
    lab.write(
        &b,
        "commands.py",
        &REG.replace(
            "    \"list\": cmd_list,\n",
            "    \"list\": cmd_list,\n    \"show\": cmd_show,\n",
        ),
    );
    // lib.rs：两边在末尾各加一个函数。两边都解得了，先交给 Mergiraf。
    lab.write(&a, "lib.rs", "fn a() {}\nfn x() {}\n");
    lab.write(&b, "lib.rs", "fn a() {}\nfn y() {}\n");
    lab.aigit(&a, &["--json", "publish"]);
    lab.aigit(&b, &["--json", "publish"]);
    lab.land(&a);
    assert!(lab.conflicts(&b).is_empty(), "{:?}", lab.conflicts(&b));
    lab.land(&b);
    let main = lab.on_main("commands.py");
    assert!(
        main.contains("\"list\": cmd_ls,\n    \"show\": cmd_show,"),
        "{main}"
    );
    // Mergiraf 自己定顺序：我方（后落地的 b）在前，和内置规则相反。
    assert_eq!(lab.on_main("lib.rs"), "fn a() {}\nfn y() {}\nfn x() {}");
    let st = lab.status();
    assert_eq!(st["by_tool"], 2, "{st}");
    assert_eq!(st["left"], 0, "{st}");
}

#[test]
fn mergiraf_fails_on_python_functions_and_the_builtin_rule_solves_them() {
    if !mergiraf() {
        return;
    }
    let lab = Lab::new("mergiraf-py", "commands.py", REG);
    lab.install();
    lab.config(
        "merge.aigit-mergedriver.tool",
        "mergiraf merge --git %O %A %B -p %P -l %L -s %S -x %X -y %Y",
    );
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(
        &a,
        "commands.py",
        &format!("{REG}\n\ndef cmd_done(args):\n    return 1\n"),
    );
    lab.publish(
        &b,
        "commands.py",
        &format!("{REG}\n\ndef cmd_show(args):\n    return 2\n"),
    );
    lab.land(&a);
    lab.land(&b);
    let main = lab.on_main("commands.py");
    let done = main.find("def cmd_done").unwrap();
    let show = main.find("def cmd_show").unwrap();
    assert!(done < show, "{main}");
    let st = lab.status();
    assert_eq!(st["by_inserts"], 1, "{st}");
    let log = fs::read_to_string(Path::new(&lab.repo()).join(".git/aigit/mergedriver/log.jsonl"))
        .unwrap();
    assert!(
        log.contains("\"name\":\"mergiraf\",\"result\":\"failed\""),
        "{log}"
    );
}

#[test]
fn tool_config_change_invalidates_kernel_merge_cache_and_updates_merge_rules() {
    let lab = Lab::new("tool-cache-inval", "f.txt", "a\nold\nb\n");
    lab.install();
    let a = lab.connect("a");
    let b = lab.connect("b");
    // 两边改同一行：内置规则解不了，内核把冲突结果记进 merges 缓存。
    lab.publish(&a, "f.txt", "a\nfrom a\nb\n");
    lab.publish(&b, "f.txt", "a\nfrom b\nb\n");
    assert_eq!(lab.conflicts(&b), ["f.txt"]);
    let rules_before = lab.aigit(&b, &["--json", "status"])["merge_rules"]
        .as_str()
        .unwrap()
        .to_string();

    // 配置 merge.aigit-mergedriver.tool：进入 merge.* 指纹，内核自动失效旧合并缓存。
    script(&lab, "tool-solve", "printf 'a\\nfrom tool\\nb\\n' > \"$2\"");
    lab.config("merge.aigit-mergedriver.tool", "tool-solve %O %A %B");
    let rules_after = lab.aigit(&b, &["--json", "status"])["merge_rules"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        rules_before, rules_after,
        "修改 merge.aigit-mergedriver.tool 必须改变内核 merge_rules 指纹"
    );

    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        lab.publish(&b, "notes.txt", "touch\n");
    }
    assert!(
        lab.conflicts(&b).is_empty(),
        "不重装也不重发，内核应按新工具重算冲突"
    );
    lab.land(&a);
    lab.land(&b);
    assert_eq!(lab.on_main("f.txt"), "a\nfrom tool\nb");
}

#[test]
fn legacy_tool_key_fallback_and_new_key_precedence() {
    let lab = Lab::new("tool-legacy", "f.txt", BASE);
    lab.install();
    script(&lab, "tool-legacy", "printf 'from legacy\\n' > \"$2\"");
    script(&lab, "tool-new", "printf 'from new\\n' > \"$2\"");

    // 1. 只配旧键 aigit-mergedriver.tool：过渡回退照常生效。
    lab.config("aigit-mergedriver.tool", "tool-legacy %O %A %B");
    assert_eq!(lab.status()["tool"], "tool-legacy %O %A %B");
    let a = lab.connect("a");
    let b = lab.connect("b");
    lab.publish(&a, "f.txt", "a\nfrom a\nb\n");
    lab.publish(&b, "f.txt", "a\nfrom b\nb\n");
    lab.land(&a);
    lab.land(&b);
    assert_eq!(lab.on_main("f.txt"), "from legacy");

    // 2. 同时存在新旧两键：merge.aigit-mergedriver.tool 优先。
    lab.config("merge.aigit-mergedriver.tool", "tool-new %O %A %B");
    assert_eq!(lab.status()["tool"], "tool-new %O %A %B");
    let c = lab.connect("c");
    let d = lab.connect("d");
    lab.publish(&c, "f.txt", "from legacy\nfrom c\n");
    lab.publish(&d, "f.txt", "from legacy\nfrom d\n");
    lab.land(&c);
    lab.land(&d);
    assert_eq!(lab.on_main("f.txt"), "from new");

    // 3. 新键显式设为空串时视为禁用工具，不再回退旧键。
    lab.config("merge.aigit-mergedriver.tool", "");
    assert_eq!(lab.status()["tool"], serde_json::Value::Null);
    let e = lab.connect("e");
    let f = lab.connect("f");
    lab.publish(&e, "f.txt", "from new\nfrom e\n");
    lab.publish(&f, "f.txt", "from new\nfrom f\n");
    lab.land(&e);
    lab.land(&f);
    assert_eq!(lab.on_main("f.txt"), "from new\nfrom e\nfrom f");
}
