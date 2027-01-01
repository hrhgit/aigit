//! Change lifecycle (`new`, `close`, `abandon`, `cancel`), local commits,
//! snapshots, unsupported inputs, external subcommands, `git replace`, and
//! platform isolation (docs/core/workdir.md, docs/core/commands.md,
//! docs/core/platforms.md; docs/core/acceptance/README.md #21, #35, #77, #112).

use crate::common::{self, Lab, MAIN, landed, strings};
use serde_json::Value;
use std::fs;

// 目录里自己用 git 提交过：提交留着，没提交的还是没提交。
#[test]
fn own_commits_are_kept() {
    let lab = Lab::new("commits");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "committed");
    lab.git(&w1, &["commit", "-q", "-am", "own commit"]);
    let own = lab.git(&w1, &["rev-parse", "HEAD"]);
    lab.write(&w1, "g.txt", "uncommitted\n");
    lab.set_line(&w2, "f.txt", 9, "theirs");
    assert!(landed(&lab.ok(&w2, &["land"])));
    let main = lab.main();

    let r = lab.ok(&w1, &["sync"]);
    assert_eq!(r["merged"], true);
    assert_eq!(r["behind"], false);
    assert_eq!(
        lab.git(&w1, &["log", "-1", "--format=%P"]),
        format!("{own} {main}"),
        "joined by a merge commit"
    );
    assert_eq!(lab.branch(&w1), "refs/heads/aigit/w1");
    assert_eq!(
        lab.git(&w1, &["show", "HEAD:f.txt"]).lines().nth(1),
        Some("committed")
    );
    assert_eq!(
        lab.git(&w1, &["show", "HEAD:f.txt"]).lines().nth(8),
        Some("theirs")
    );
    assert_eq!(lab.git(&w1, &["show", "HEAD:g.txt"]), "g");
    assert_eq!(
        lab.status(&w1),
        " M g.txt",
        "what was uncommitted is still uncommitted"
    );

    // The version holds everything, committed or not, and lands as one commit.
    assert!(landed(&lab.ok(&w1, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "committed");
    assert_eq!(lab.on_main("g.txt"), "uncommitted");
    assert_eq!(
        lab.git(&lab.repo(), &["rev-list", "--count", "--merges", MAIN]),
        "0"
    );
    assert_eq!(lab.commits_on_main(), 3);
    assert_eq!(
        lab.status(&w1),
        "",
        "after landing the directory equals main"
    );
    assert_eq!(
        lab.git(&w1, &["rev-parse", "HEAD^{tree}"]),
        lab.git(&w1, &["rev-parse", "aigit/main^{tree}"])
    );
    assert_eq!(
        lab.git(&w1, &["merge-base", "--is-ancestor", &own, "HEAD"]),
        ""
    );
    assert_eq!(lab.ok(&w1, &["status"])["behind"], false);
}

// 放弃：文件回到主干的内容，原来的内容留了备份。
#[test]
fn abandoning_keeps_a_backup() {
    let lab = Lab::new("abandon");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "committed");
    lab.git(&w, &["commit", "-q", "-am", "own commit"]);
    let own = lab.git(&w, &["rev-parse", "HEAD"]);
    lab.set_line(&w, "f.txt", 9, "loose");
    lab.write(&w, "new.txt", "new\n");
    lab.ok(&w, &["sync"]);
    let change = lab.change(&w);

    let r = lab.ok(&w, &["abandon"]);
    assert_eq!(r["abandoned"], change.as_str());
    assert_eq!(lab.read(&w, "f.txt"), common::LINES);
    assert!(!w.join("new.txt").exists());
    assert_eq!(lab.status(&w), "");
    assert_eq!(lab.git(&w, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.branch(&w), "refs/heads/aigit/w1");

    let backup = r["backup"].as_str().unwrap();
    assert_eq!(lab.git(&w, &["show", &format!("{backup}:new.txt")]), "new");
    assert_eq!(
        lab.git(&w, &["show", &format!("{backup}:f.txt")])
            .lines()
            .nth(8),
        Some("loose")
    );
    assert_eq!(lab.git(&w, &["rev-parse", &format!("{backup}^")]), own);
    assert_eq!(
        lab.git(
            &w,
            &["rev-parse", &format!("refs/aigit/abandoned/{backup}")]
        ),
        backup
    );

    let shown = lab.ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["change"]["state"], "closed");
    assert_eq!(shown["change"]["close_reason"], "abandoned");
    assert_eq!(lab.ok(&w, &["status"])["status"], Value::Null);
    // The directory is usable again straight away.
    lab.write(&w, "g.txt", "again\n");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "again");
}

// 放弃之后，目录在主干现在的位置，不是它当初分出来的位置。
#[test]
fn abandoning_ends_at_main_as_it_is_now() {
    let lab = Lab::new("abandon-behind");
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w1, "new.txt", "new\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    assert_ne!(
        lab.git(&w2, &["rev-parse", "HEAD"]),
        lab.main(),
        "w2 must actually be behind main before abandon"
    );
    lab.write(&w2, "mine.txt", "mine\n");
    lab.set_line(&w2, "f.txt", 3, "three");

    let r = lab.ok(&w2, &["abandon"]);
    assert_eq!(r["main"], lab.main());
    assert_eq!(lab.read(&w2, "new.txt"), "new\n");
    assert!(!w2.join("mine.txt").exists());
    assert_eq!(lab.line(&w2, "f.txt", 3), "3");
    assert_eq!(lab.git(&w2, &["rev-parse", "HEAD"]), lab.main());
    assert_eq!(lab.status(&w2), "");
    let st = lab.ok(&w2, &["status"]);
    assert_eq!(st["behind"], false, "{st}");
    assert_eq!(st["status"], Value::Null);

    // What was dropped can be taken back.
    let backup = r["backup"].as_str().unwrap();
    assert_eq!(
        lab.git(&w2, &["show", &format!("{backup}:mine.txt")]),
        "mine"
    );
}

// 另起一个改动；按改动号关闭；被别处关掉后这里的内容算新改动。
#[test]
fn new_and_close() {
    let lab = Lab::new("close");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["sync"]);
    let c1 = lab.change(&w);

    let r = lab.ok(&w, &["new", "第二个改动"]);
    assert_eq!(r["closed"], c1.as_str());
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c1])["change"]["close_reason"],
        "replaced"
    );
    lab.set_line(&w, "f.txt", 9, "nine");
    let st = lab.ok(&w, &["sync"]);
    let c2 = lab.change(&w);
    assert_ne!(c2, c1);
    assert_eq!(st["status"]["change"]["title"], "第二个改动");
    assert_eq!(st["status"]["versions"], 1);

    // Closed from somewhere else, by a prefix of its id.
    let r = lab.ok(&lab.repo(), &["close", &c2[..8]]);
    assert_eq!(r["change"]["id"], c2.as_str());
    assert_eq!(r["change"]["state"], "closed");
    assert_eq!(lab.line(&w, "f.txt", 9), "nine", "closing touches no file");
    let refused =
        lab.request(serde_json::json!({"op": "enqueue", "change": c2, "version": st["published"]}));
    assert_eq!(refused.json["error"], "closed");

    let st = lab.ok(&w, &["sync"]);
    let c3 = lab.change(&w);
    assert!(c3 != c2 && c3 != c1);
    assert_eq!(st["status"]["change"]["state"], "open");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "two");
    assert_eq!(lab.main_line("f.txt", 9), "nine");

    assert_eq!(lab.run(&w, &["close"], &[], None).json["error"], "nothing");
    assert_eq!(
        lab.run(&w, &["close", "ffffffff"], &[], None).json["error"],
        "not_found"
    );
}

// 排了队还没开始处理的请求可以取消；取消后不落地。
#[test]
fn a_queued_request_can_be_canceled() {
    let lab = Lab::new("cancel");
    lab.hook("cat > /dev/null; exit 0");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    let id = entry["entry"].as_i64().unwrap().to_string();
    assert_eq!(entry["state"], "queued");
    assert_eq!(
        lab.quiet(&w, &["status"])["status"]["queue"]["entry"],
        entry["entry"]
    );

    let r = lab.quiet(&lab.repo(), &["queue", "cancel", &id]);
    assert_eq!(r["state"], "canceled");
    assert_eq!(lab.ok(&lab.repo(), &["queue", "run"])["processed"], 0);
    assert_eq!(lab.commits_on_main(), 1);
    assert!(
        lab.ok(&lab.repo(), &["queue", "ls"])["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // The change is still there and can be asked for again.
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.entries().len(), 2);
}

// 忽略的文件不进版本；删除和改名照常。
#[test]
fn snapshots_follow_gitignore_and_see_deletions() {
    let lab = Lab::new("snapshot");
    lab.no_follow();
    let w = lab.connect("w1");
    lab.write(&w, ".gitignore", "*.log\nbuild/\n");
    lab.write(&w, "debug.log", "noise\n");
    lab.write(&w, "build/out.bin", "noise\n");
    lab.write(&w, "src/a.txt", "a\n");
    fs::remove_file(w.join("g.txt")).unwrap();
    lab.git(&w, &["add", "src/a.txt"]); // staged or not makes no difference
    assert!(landed(&lab.ok(&w, &["land"])));

    let files = lab.git(&lab.repo(), &["ls-tree", "-r", "--name-only", MAIN]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        [".gitignore", "f.txt", "src/a.txt"]
    );
    assert_eq!(
        lab.read(&w, "debug.log"),
        "noise\n",
        "ignored files are left alone"
    );
    assert_eq!(lab.read(&w, "build/out.bin"), "noise\n");
    assert_eq!(lab.status(&w), "");
    // Another directory gets the deletion with the rest when it syncs.
    lab.ok(&lab.repo(), &["sync"]);
    assert!(!lab.repo().join("g.txt").exists());
    assert_eq!(lab.read(&lab.repo(), "src/a.txt"), "a\n");
}

// 同一秒内改了内容、大小没变的文件也要进版本。git 比较文件时间只到秒，
// 这种改动要靠索引文件自己的时间才认得出来。
#[test]
fn same_second_same_size_edits_are_seen() {
    let lab = Lab::new("racy");
    let w = lab.connect("w1");
    let file = w.join("f.txt");
    let gitdir = w.join(lab.git(&w, &["rev-parse", "--git-dir"]));
    // Keep f.txt's mtime identical to the index entry's mtime (deterministic racy-git).
    let orig_mtime = fs::metadata(&file).unwrap().modified().unwrap();
    lab.set_line(&w, "f.txt", 2, "a");
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();
    fs::File::options()
        .write(true)
        .open(gitdir.join("index"))
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();
    common::next_second();
    let first = lab.ok(&w, &["sync"]);
    let v1 = first["published"]
        .as_str()
        .expect("the edit was seen")
        .to_string();
    assert_eq!(
        lab.git(&w, &["show", &format!("{v1}:f.txt")])
            .lines()
            .nth(1),
        Some("a")
    );

    // The same again, this time right after a snapshot was taken.
    lab.set_line(&w, "f.txt", 2, "b");
    lab.ok(&w, &["sync"]);
    let snap_mtime = fs::metadata(&file).unwrap().modified().unwrap();
    lab.set_line(&w, "f.txt", 2, "c");
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(snap_mtime)
        .unwrap();
    if let Ok(idx) = fs::File::options()
        .write(true)
        .open(gitdir.join("aigit-index"))
    {
        let _ = idx.set_modified(snap_mtime);
    }
    common::next_second();
    let third = lab.ok(&w, &["sync"]);
    let v3 = third["published"]
        .as_str()
        .expect("the edit was seen")
        .to_string();
    assert_eq!(
        lab.git(&w, &["show", &format!("{v3}:f.txt")])
            .lines()
            .nth(1),
        Some("c")
    );
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "c");
    assert_eq!(lab.status(&w), "");
}

// 子模块（或者目录里套着的另一个仓库）的指向，aigit 不带：明说，不悄悄记下。
#[test]
fn a_change_to_a_submodule_pointer_is_refused() {
    let lab = Lab::new("gitlink");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let inner = w.join("vendor");
    fs::create_dir_all(&inner).unwrap();
    lab.git(&inner, &["init", "-q", "-b", "main"]);
    lab.write(&inner, "lib.txt", "lib\n");
    lab.git(&inner, &["add", "-A"]);
    lab.git(&inner, &["commit", "-q", "-m", "inner"]);

    let r = lab.run(&w, &["sync"], &[], None);
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "submodule", "{} {}", r.out, r.err);
    assert_eq!(strings(&r.json["data"]["paths"]), ["vendor"]);
    assert!(
        lab.ok(&lab.repo(), &["ls"])["changes"]
            .as_array()
            .unwrap()
            .is_empty(),
        "nothing was recorded"
    );

    // As plain files it is a change like any other.
    fs::remove_dir_all(inner.join(".git")).unwrap();
    let r = lab.ok(&w, &["land"]);
    assert!(landed(&r), "{r}");
    assert_eq!(lab.on_main("vendor/lib.txt"), "lib");
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 标签、标题和落地说明按写的记，不改写。
#[test]
fn labels_titles_and_messages_are_kept_as_written() {
    let lab = Lab::new("labels");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.ok(
        &w,
        &[
            "sync",
            "--title",
            "Aigit-next 的第一步",
            "--label",
            "Aigit-key=Aigit-value",
            "--label",
            "url=a=b",
        ],
    );
    assert_eq!(r["status"]["change"]["title"], "Aigit-next 的第一步");
    let labels = &r["status"]["version"]["labels"];
    assert_eq!(labels["Aigit-key"], "Aigit-value", "{r}");
    assert_eq!(labels["url"], "a=b");

    let bad = lab.run(&w, &["sync", "--label", "a=one\ntwo"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
    let bad = lab.run(&w, &["sync", "--label", "=x"], &[], None);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);

    // A line in the message that looks like the kernel's own is text, and stays.
    let r = lab.ok(&w, &["land", "-m", "说明\n\nAigit-Version: 不是真的\n"]);
    assert!(landed(&r), "{r}");
    let body = lab.git(&lab.repo(), &["log", "-1", "--format=%B", MAIN]);
    assert!(body.contains("Aigit-Version: 不是真的"), "{body}");
    assert!(
        body.contains("Aigit-Label: Aigit-key=Aigit-value"),
        "{body}"
    );
    let change = r["entry"]["change"].as_str().unwrap();
    let shown = lab.ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["landed"].as_array().unwrap().len(), 1, "{shown}");
    assert_eq!(shown["landed"][0]["version"], r["entry"]["version"]);
}

// 路径里带换行的仓库：明说不支持，不做一半。
#[cfg(unix)]
#[test]
fn a_path_with_a_line_break_is_refused() {
    let lab = Lab::empty("odd-path");
    let dir = lab.root.join("odd\nname");
    fs::create_dir_all(&dir).unwrap();
    lab.git(&dir, &["init", "-q", "-b", "main"]);
    let r = lab.run(&dir, &["init"], &[], None);
    assert_eq!(r.json["error"], "path", "{} {}", r.out, r.err);
    assert!(!dir.join(".git").join("aigit").exists());
}

// 文件名不是 UTF-8：明说不支持，什么都不记；把那个文件拿走就照常。
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_file_name_that_is_not_text_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let lab = Lab::new("odd-name");
    let w = lab.connect("w1");
    let odd = w.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    fs::write(&odd, "x\n").unwrap();
    let r = lab.run(&w, &["sync"], &[], None);
    assert_eq!(r.json["error"], "path", "{} {}", r.out, r.err);
    let all = lab.ok(&lab.repo(), &["ls", "--all"]);
    assert!(all["changes"].as_array().unwrap().is_empty(), "{all}");

    fs::remove_file(&odd).unwrap();
    lab.set_line(&w, "f.txt", 2, "two");
    assert!(landed(&lab.ok(&w, &["land"])));
    assert_eq!(lab.main_line("f.txt", 2), "two");
}

// 不认识的命令名去找 aigit-<名字> 这个程序：功能可以长在内核外面。
#[test]
fn unknown_commands_run_outside_programs() {
    let mut lab = Lab::new("external");
    let bin = lab.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let script = "#!/bin/sh\necho \"hello $1 from $(basename \"$AIGIT_EXE\") in $(basename \"$PWD\")\"\nexit 7\n";
    fs::write(bin.join("aigit-hello"), script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(bin.join("aigit-hello"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = common::test_path([bin]);
    lab.env
        .push(("PATH".into(), path.to_string_lossy().into_owned()));

    // Without `--json`: that, written before the name, goes to the program too.
    let out = lab.text(&lab.repo(), &["hello", "world"]);
    assert_eq!(out.trim(), "hello world from aigit in repo");
    let r = lab.run(&lab.repo(), &["hello", "world"], &[], None);
    assert_eq!(r.out.trim(), "hello --json from aigit in repo");
    assert_eq!(r.code, 7, "the outside program's exit code is ours");

    let r = lab.run(&lab.repo(), &["no-such-thing"], &[], None);
    assert_eq!(r.code, 1);
    assert_eq!(r.json["error"], "plugin_not_found");

    // Only a plain word is looked for as a program: not a way to somewhere else.
    // (`<bin>/aigit-x/../hello` is a program that is there.)
    let bin = lab.root.join("bin");
    fs::create_dir_all(bin.join("aigit-x")).unwrap();
    fs::copy(bin.join("aigit-hello"), bin.join("hello")).unwrap();
    let r = lab.run(&lab.repo(), &["x/../hello", "world"], &[], None);
    assert_eq!(
        (r.code, &r.json["error"]),
        (1, &serde_json::json!("usage")),
        "{}",
        r.out
    );
}

// 系统调用只放在各库的平台模块里。命令行、通用遍历和 Git 库也要检查。
#[test]
fn platform_code_lives_in_one_file() {
    let crates = aigit_test_kit::manifest_dir()
        .parent()
        .unwrap()
        .to_path_buf();
    let platform_files = [
        crates.join("aigit-core/src/platform.rs"),
        crates.join("aigit-store/src/journal/platform.rs"),
        crates.join("aigit-fs/src/platform/disk_entries.rs"),
        crates.join("aigit-fs/src/platform/disk_entries/macos.rs"),
        crates.join("aigit-fs/src/platform/space.rs"),
        crates.join("aigit-fs/src/platform/watch.rs"),
    ];
    let mut dirs = vec![];
    for krate in fs::read_dir(&crates).unwrap().flatten() {
        let src = krate.path().join("src");
        if src.is_dir() {
            dirs.push(src);
        }
    }
    let mut checked = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                dirs.push(path);
                continue;
            }
            if platform_files.contains(&path) || path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for word in [
                "std::os::",
                "libc::",
                "cfg(unix",
                "cfg(windows",
                "cfg!(",
                "cfg(target_os",
                "nix::",
                "/bin/sh",
                "extern \"",
                ".exe\"",
            ] {
                assert!(!text.contains(word), "{} mentions {word}", path.display());
            }
            checked += 1;
        }
    }
    assert!(checked >= 21, "looked at {checked} files");
}

// 仓库里设了 git replace：aigit 不看替换，记下的、取出来的都是对象本来的内容。
#[test]
fn replaced_objects_are_not_looked_at() {
    let lab = Lab::new("replace");
    lab.no_follow();
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.write(&w1, "new.txt", "real\n");
    assert!(landed(&lab.ok(&w1, &["land"])));
    let real = lab.git(&repo, &["rev-parse", "aigit/main:new.txt"]);
    lab.write(&lab.root, "fake", "fake\n");
    let fake = lab.git(
        &repo,
        &["hash-object", "-w", lab.root.join("fake").to_str().unwrap()],
    );
    lab.git(&repo, &["replace", &real, &fake]);
    assert_eq!(lab.git(&repo, &["cat-file", "-p", &real]), "fake");

    let r = lab.ok(&w2, &["sync"]);
    assert_eq!(r["merged"], true, "{r}");
    assert_eq!(lab.read(&w2, "new.txt"), "real\n");
}

#[test]
fn r07_abandon_resets_staged_add_delete_modify_even_on_same_head() {
    let lab = Lab::new("r07");
    let w = lab.connect("w");
    lab.write(&w, "new", "new\n");
    lab.set_line(&w, "f.txt", 3, "staged");
    lab.git(&w, &["rm", "g.txt"]);
    lab.git(&w, &["add", "-A"]);
    let staged = lab.git(&w, &["write-tree"]);
    let result = lab.ok(&w, &["abandon"]);
    assert_eq!(
        lab.git(&w, &["write-tree"]),
        lab.git(&w, &["rev-parse", "HEAD^{tree}"])
    );
    assert_eq!(lab.status(&w), "");
    let backup = result["backup"].as_str().unwrap();
    assert_eq!(
        lab.git(&w, &["rev-parse", &format!("{backup}^{{tree}}")]),
        staged
    );
}
