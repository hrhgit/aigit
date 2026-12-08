//! 写时复制：读先上层后下层、写先复制、删记白名单、改名、下层不动、重挂还在、同一层只挂一次、
//! `cow mount` 收到信号卸载、`cow status`。没有 FUSE 时跳过。

mod common;

use aigit_readfs::Mount;
use common::{Scratch, fuse_or_skip, mounted, readfs};
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// 下层：`a.txt`、`d/b.txt`、`e/c.txt`、`e/sub/x.txt`、空目录 `empty/`。
fn lab(tag: &str) -> Scratch {
    let lab = Scratch::new(tag);
    lab.write("lower/a.txt", "a\n");
    lab.write("lower/d/b.txt", "b\n");
    lab.write("lower/e/c.txt", "c\n");
    lab.write("lower/e/sub/x.txt", "x\n");
    std::fs::create_dir_all(lab.path("lower/empty")).unwrap();
    lab
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn lower_untouched(lab: &Scratch) {
    assert_eq!(lab.read("lower/a.txt"), "a\n");
    assert_eq!(lab.read("lower/d/b.txt"), "b\n");
    assert_eq!(lab.read("lower/e/c.txt"), "c\n");
    assert_eq!(names(&lab.path("lower")), ["a.txt", "d", "e", "empty"]);
}

#[test]
fn reads_fall_through_and_writes_copy_up() {
    if !fuse_or_skip("reads_fall_through_and_writes_copy_up") {
        return;
    }
    let lab = lab("cow-rw");
    let old_mtime = std::fs::metadata(lab.path("lower/d/b.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint().to_path_buf();
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "a\n");
    assert_eq!(names(&mp), ["a.txt", "d", "e", "empty"]);

    // 写：复制上来再改，下层不动。
    std::fs::write(mp.join("a.txt"), "A\n").unwrap();
    assert_eq!(std::fs::read_to_string(mp.join("a.txt")).unwrap(), "A\n");
    assert_eq!(lab.read("layer/tree/a.txt"), "A\n");
    // 只改权限也要复制上来，修改时间照原来的（构建工具靠它判断要不要重编）。
    let mut perm = std::fs::metadata(mp.join("d/b.txt")).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(mp.join("d/b.txt"), perm).unwrap();
    let up = std::fs::metadata(lab.path("layer/tree/d/b.txt")).unwrap();
    assert!(up.permissions().readonly());
    assert_eq!(up.modified().unwrap(), old_mtime);
    assert!(
        !std::fs::metadata(lab.path("lower/d/b.txt"))
            .unwrap()
            .permissions()
            .readonly()
    );
    // 新建的只在上层；目录里上下两层合起来看。
    std::fs::write(mp.join("d/new.txt"), "n\n").unwrap();
    assert_eq!(names(&mp.join("d")), ["b.txt", "new.txt"]);
    // 追加写：先有下层的内容。
    std::fs::OpenOptions::new()
        .append(true)
        .open(mp.join("e/c.txt"))
        .and_then(|mut f| std::io::Write::write_all(&mut f, b"more\n"))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(mp.join("e/c.txt")).unwrap(),
        "c\nmore\n"
    );

    let done = m.unmount().unwrap();
    assert!(done.record.written.contains("a.txt"));
    assert!(done.record.read.contains("a.txt"));
    lower_untouched(&lab);
    let changes = aigit_readfs::changes(&lab.path("layer")).unwrap();
    assert_eq!(
        changes.changed,
        ["a.txt", "d/b.txt", "d/new.txt", "e/c.txt"]
    );
    assert!(changes.deleted.is_empty());
}

#[test]
fn deletes_are_whiteouts_and_survive_remount() {
    if !fuse_or_skip("deletes_are_whiteouts_and_survive_remount") {
        return;
    }
    let lab = lab("cow-rm");
    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint().to_path_buf();
    std::fs::remove_file(mp.join("a.txt")).unwrap();
    assert_eq!(
        std::fs::metadata(mp.join("a.txt")).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    // 只有下层有内容的目录也不能当空目录删。
    let err = std::fs::remove_dir(mp.join("d")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::DirectoryNotEmpty);
    // 删空再删目录，再建一个同名的：里面看不到下层原来的。
    std::fs::remove_file(mp.join("d/b.txt")).unwrap();
    std::fs::remove_dir(mp.join("d")).unwrap();
    std::fs::create_dir(mp.join("d")).unwrap();
    assert!(names(&mp.join("d")).is_empty());
    // 删掉的文件再建出来，是新内容。
    std::fs::write(mp.join("a.txt"), "again\n").unwrap();
    std::fs::remove_dir(mp.join("empty")).unwrap();
    drop(m);

    // 重挂：上层和白名单都还在。
    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint().to_path_buf();
    assert_eq!(names(&mp), ["a.txt", "d", "e"]);
    assert_eq!(
        std::fs::read_to_string(mp.join("a.txt")).unwrap(),
        "again\n"
    );
    assert!(names(&mp.join("d")).is_empty());
    drop(m);
    lower_untouched(&lab);
    let changes = aigit_readfs::changes(&lab.path("layer")).unwrap();
    assert_eq!(changes.changed, ["a.txt"]);
    assert_eq!(changes.deleted, ["empty"]);
    assert_eq!(changes.opaque, ["d"]);
}

#[test]
fn rename_moves_whole_tree_and_hides_source() {
    if !fuse_or_skip("rename_moves_whole_tree_and_hides_source") {
        return;
    }
    let lab = lab("cow-mv");
    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint().to_path_buf();
    std::fs::remove_file(mp.join("e/sub/x.txt")).unwrap();
    std::fs::rename(mp.join("e"), mp.join("f")).unwrap();
    assert_eq!(names(&mp), ["a.txt", "d", "empty", "f"]);
    assert_eq!(names(&mp.join("f")), ["c.txt", "sub"]);
    assert!(
        names(&mp.join("f/sub")).is_empty(),
        "删掉的不该搬过去又露出来"
    );
    // 改名到下层已有的空目录上：搬过去的目录里只有搬过去的东西。
    std::fs::rename(mp.join("f"), mp.join("empty")).unwrap();
    assert_eq!(names(&mp.join("empty")), ["c.txt", "sub"]);
    // 编辑器的存法：写临时文件再改名盖掉原来的。
    std::fs::write(mp.join("d/.b.tmp"), "B\n").unwrap();
    std::fs::rename(mp.join("d/.b.tmp"), mp.join("d/b.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(mp.join("d/b.txt")).unwrap(), "B\n");
    assert_eq!(names(&mp.join("d")), ["b.txt"]);
    // 目录盖不了不空的目录（不空的只在下层）。
    std::fs::create_dir(mp.join("g")).unwrap();
    let err = std::fs::rename(mp.join("g"), mp.join("empty")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::DirectoryNotEmpty);
    // 硬链接：源复制上来。
    std::fs::hard_link(mp.join("a.txt"), mp.join("a2.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(mp.join("a2.txt")).unwrap(), "a\n");
    drop(m);
    lower_untouched(&lab);

    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint();
    assert_eq!(names(mp), ["a.txt", "a2.txt", "d", "empty", "g"]);
    assert_eq!(names(&mp.join("empty")), ["c.txt", "sub"]);
}

#[test]
fn one_layer_mounts_once_and_lower_must_not_nest() {
    if !fuse_or_skip("one_layer_mounts_once_and_lower_must_not_nest") {
        return;
    }
    let lab = lab("cow-busy");
    let first = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let err = Mount::cow(lab.path("lower"), lab.path("layer"))
        .err()
        .unwrap();
    assert_eq!(err.code, "busy");
    let mp = first.mountpoint().to_path_buf();
    drop(first);
    // 同一层每次挂到同一个地方。
    let again = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    assert_eq!(again.mountpoint(), mp);
    drop(again);
    let err = Mount::cow(lab.path("lower"), lab.path("lower/layer"))
        .err()
        .unwrap();
    assert_eq!(err.code, "mount");
}

/// `cow mount` 挂着不退，打出挂载点；收到 SIGTERM 卸载、输出记录。量一下挂上要多久。
#[test]
fn cow_mount_waits_for_signal_and_status_reads_while_mounted() {
    if !fuse_or_skip("cow_mount_waits_for_signal_and_status_reads_while_mounted") {
        return;
    }
    let lab = lab("cow-daemon");
    let start = Instant::now();
    let mut child = readfs()
        .args(["cow", "mount", "--lower"])
        .arg(lab.path("lower"))
        .arg("--layer")
        .arg(lab.path("layer"))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap();
    eprintln!(
        "cow mount 挂上：进程里 {} 毫秒，从起进程算 {} 毫秒",
        ready["mount_ms"],
        start.elapsed().as_millis()
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    let mp = std::path::PathBuf::from(ready["mountpoint"].as_str().unwrap());
    std::fs::write(mp.join("a.txt"), "A\n").unwrap();

    let status = readfs()
        .args(["cow", "status", "--layer"])
        .arg(lab.path("layer"))
        .output()
        .unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["changed"], serde_json::json!(["a.txt"]));

    let pid = child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut out, &mut rest).unwrap();
    assert!(child.wait().unwrap().success());
    let done: serde_json::Value = serde_json::from_str(rest.trim()).unwrap();
    assert_eq!(done["unmounted"], true);
    assert_eq!(done["written"], serde_json::json!(["a.txt"]));
    assert!(!mounted(&mp));
    lower_untouched(&lab);
}

/// `cow run`：输出 `lower` 与 `layer`（不混用 `source`）；环境里有 `AIGIT_READFS_LOWER` 与 `AIGIT_READFS_LAYER`。
#[test]
fn cow_run_reports_like_run() {
    if !fuse_or_skip("cow_run_reports_like_run") {
        return;
    }
    let lab = lab("cow-run");
    let out = lab.path("out.json");
    let output = readfs()
        .args(["cow", "run", "--lower"])
        .arg(lab.path("lower"))
        .arg("--layer")
        .arg(lab.path("layer"))
        .arg("--out")
        .arg(&out)
        .args([
            "--",
            "sh",
            "-c",
            "cat a.txt > copy.txt; test -n \"$AIGIT_READFS_LOWER\"; test -n \"$AIGIT_READFS_LAYER\"; test -z \"${AIGIT_READFS_SOURCE:-}\"; exit 3",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["exit_code"], 3);
    assert!(json["lower"].as_str().unwrap().ends_with("lower"));
    assert!(json["layer"].as_str().unwrap().ends_with("layer"));
    assert!(
        json["source"].is_null(),
        "cow run 不应再输出 source：{json}"
    );
    assert_eq!(json["written"], serde_json::json!(["copy.txt"]));
    assert_eq!(lab.read("layer/tree/copy.txt"), "a\n");
    assert!(!lab.path("lower/copy.txt").exists());
}

/// 原子保存（rename 覆写下层文件）不产生假 deleted；失败的 O_EXCL / rename 不污染上层。
#[test]
fn atomic_save_and_failed_ops_keep_changes_clean() {
    if !fuse_or_skip("atomic_save_and_failed_ops_keep_changes_clean") {
        return;
    }
    let lab = lab("cow-contract");
    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint().to_path_buf();

    // O_CREAT | O_EXCL 撞上下层已有文件：报 EEXIST 且不复制到上层。
    let err = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(mp.join("a.txt"))
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);

    // 改名失败（目标是非空下层目录）：报 ENOTEMPTY 且不把源目录复制上来。
    let err = std::fs::rename(mp.join("e"), mp.join("d")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::DirectoryNotEmpty);

    // 编辑器原子保存：写临时文件再 rename 覆写下层文件。
    std::fs::write(mp.join("d/.b.tmp"), "atomic\n").unwrap();
    std::fs::rename(mp.join("d/.b.tmp"), mp.join("d/b.txt")).unwrap();
    assert_eq!(
        std::fs::read_to_string(mp.join("d/b.txt")).unwrap(),
        "atomic\n"
    );

    drop(m);
    let changes = aigit_readfs::changes(&lab.path("layer")).unwrap();
    assert_eq!(changes.changed, ["d/b.txt"]);
    assert!(
        changes.deleted.is_empty(),
        "原子保存不应出现 deleted：{changes:?}"
    );
    assert!(
        changes.opaque.is_empty(),
        "文件覆写不应出现 opaque：{changes:?}"
    );
    lower_untouched(&lab);
}

/// 写时复制里已打开并删掉的上层文件，继续 ftruncate / fchmod / futimens / fstat 不报 ENOENT。
#[cfg(unix)]
#[test]
fn unlinked_open_file_supports_ftruncate_fchmod_futimens_in_cow() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::time::UNIX_EPOCH;

    if !fuse_or_skip("unlinked_open_file_supports_ftruncate_fchmod_futimens_in_cow") {
        return;
    }
    let lab = lab("cow-unlinked");
    let m = Mount::cow(lab.path("lower"), lab.path("layer")).unwrap();
    let mp = m.mountpoint().to_path_buf();

    // 场景 1：下层文件以写模式打开（触发 copy_up 到上层）后 unlink，再改大小/权限/时间。
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(mp.join("a.txt"))
        .unwrap();
    f.seek(SeekFrom::Start(0)).unwrap();
    f.write_all(b"hello world").unwrap();
    std::fs::remove_file(mp.join("a.txt")).unwrap();

    f.set_len(5).unwrap();
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .unwrap();
    let target_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    f.set_times(std::fs::FileTimes::new().set_modified(target_time))
        .unwrap();

    let meta = f.metadata().unwrap();
    assert_eq!(meta.len(), 5);
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(meta.modified().unwrap(), target_time);
    f.seek(SeekFrom::Start(0)).unwrap();
    let mut buf = String::new();
    f.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "hello");
    drop(f);

    // 场景 2：上层新建的匿名临时文件（创建后立即 unlink）也一样可用。
    let mut anon = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(mp.join("anon.tmp"))
        .unwrap();
    std::fs::remove_file(mp.join("anon.tmp")).unwrap();
    anon.write_all(b"1234567890").unwrap();
    anon.set_len(4).unwrap();
    anon.set_permissions(std::fs::Permissions::from_mode(0o640))
        .unwrap();
    let meta = anon.metadata().unwrap();
    assert_eq!(meta.len(), 4);
    assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    drop(anon);

    drop(m);
    lower_untouched(&lab);
}
