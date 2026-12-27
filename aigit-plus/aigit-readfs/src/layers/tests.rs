use super::*;
#[cfg(target_os = "linux")]
use crate::cow::changes;
use crate::testutil::TempDir;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};

fn do_rename(a: &Path, b: &Path) -> Result<()> {
    std::fs::rename(a, b)
}

fn do_link(a: &Path, b: &Path) -> Result<()> {
    std::fs::hard_link(a, b)
}

#[test]
#[cfg(target_os = "linux")]
fn failed_create_rename_exchange_link_do_not_pollute_upper() {
    let dir = TempDir::new("no-pollute");
    dir.write("lower/a.txt", "a\n");
    dir.write("lower/b.txt", "b\n");
    dir.write("lower/d1/x.txt", "x\n");
    dir.write("lower/d2/y.txt", "y\n");
    let lower = dir.0.join("lower");
    let layer = dir.0.join("layer");
    let layers = Layers::cow(&lower, &layer).unwrap();

    // 1. O_EXCL 对已存在的下层文件直接报 EEXIST，不 copy_up。
    let err = layers
        .prepare_create(Path::new("a.txt"), true, true)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);

    // 2. create 撞上已存在的下层目录直接报 EISDIR，不 copy_up。
    let err = layers
        .prepare_create(Path::new("d1"), false, true)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::IsADirectory);

    // 3. O_CREAT | O_RDONLY 对已存在的下层文件直接返回下层路径（on_upper=false），不 copy_up。
    let (p, existed, on_upper) = layers
        .prepare_create(Path::new("a.txt"), false, false)
        .unwrap();
    assert!(existed && !on_upper && p == lower.join("a.txt"));

    // 4. 各种失败的 rename 均在 copy_up 之前被拒绝。
    let err = layers
        .rename(Path::new("d1"), Path::new("d2"), false, false, do_rename)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::DirectoryNotEmpty);

    let err = layers
        .rename(Path::new("a.txt"), Path::new("d1"), false, false, do_rename)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::IsADirectory);

    let err = layers
        .rename(Path::new("d1"), Path::new("a.txt"), false, false, do_rename)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotADirectory);

    let err = layers
        .rename(
            Path::new("a.txt"),
            Path::new("b.txt"),
            true,
            false,
            do_rename,
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);

    // 同路径改名是无操作，不 copy_up。
    assert!(
        !layers
            .rename(
                Path::new("a.txt"),
                Path::new("a.txt"),
                false,
                false,
                do_rename,
            )
            .unwrap()
    );

    // 5. 对调目标不存在时先报 ENOENT，不把源目录复制上来。
    let err = layers
        .rename(
            Path::new("d1"),
            Path::new("missing"),
            false,
            true,
            do_rename,
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);

    // 6. 硬链接目标已存在或源是目录时先报错，不污染上层。
    let err = layers
        .link(Path::new("a.txt"), Path::new("b.txt"), do_link)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    let err = layers
        .link(Path::new("d1"), Path::new("d1_link"), do_link)
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);

    let c = changes(&layer).unwrap();
    assert!(c.changed.is_empty(), "失败调用不应留下上层副本：{c:?}");
    assert!(c.deleted.is_empty(), "失败调用不应留下白名单：{c:?}");
    assert!(c.opaque.is_empty(), "失败调用不应留下 opaque：{c:?}");
}

#[test]
fn rename_failure_after_whiteout_keeps_source_intact_across_reload() {
    let dir = TempDir::new("crash-rename");
    dir.write("lower/e/c.txt", "c\n");
    dir.write("lower/e/sub/x.txt", "x\n");
    let lower = dir.0.join("lower");
    let layer = dir.0.join("layer");
    let layers = Layers::cow(&lower, &layer).unwrap();

    // 注入失败：模拟白名单已落盘但 renameat2 前崩溃/失败。
    let err = layers
        .rename(Path::new("e"), Path::new("f"), false, false, |_, _| {
            Err(Error::other("injected crash before rename"))
        })
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Other);
    drop(layers);

    // 重载后 `e` 及子树必须完整可读（已复制在上层，不被白名单误杀），`f` 仍不存在。
    let reloaded = Layers::cow(&lower, &layer).unwrap();
    let (p, _) = reloaded.locate(Path::new("e/c.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(p).unwrap(), "c\n");
    let (p, _) = reloaded.locate(Path::new("e/sub/x.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(p).unwrap(), "x\n");
    assert_eq!(
        reloaded.locate(Path::new("f")).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

#[test]
fn concurrent_remove_and_rename_never_resurrect_lower_files() {
    let dir = TempDir::new("no-resurrect");
    const COUNT: usize = 60;
    for i in 0..COUNT {
        dir.write(&format!("lower/rm-{i}.txt"), "LOWER");
        dir.write(&format!("lower/mv-{i}/f.txt"), "LOWER");
    }
    let lower = dir.0.join("lower");
    let layer = dir.0.join("layer");
    let layers = Arc::new(Layers::cow(&lower, &layer).unwrap());

    // 先把所有文件改写到上层，内容变成 "UPPER"；并发删/改名期间，读线程绝不能读到 "LOWER"。
    for i in 0..COUNT {
        let up = layers.copy_up(Path::new(&format!("rm-{i}.txt"))).unwrap();
        std::fs::write(&up, "UPPER").unwrap();
        let up = layers.copy_up(Path::new(&format!("mv-{i}/f.txt"))).unwrap();
        std::fs::write(&up, "UPPER").unwrap();
    }

    let start = Arc::new(Barrier::new(5));
    let done = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let (layers, start, done) = (Arc::clone(&layers), Arc::clone(&start), Arc::clone(&done));
        readers.push(std::thread::spawn(move || {
            start.wait();
            while !done.load(Ordering::Relaxed) {
                for i in 0..COUNT {
                    for rel in [format!("rm-{i}.txt"), format!("mv-{i}/f.txt")] {
                        if let Ok((p, _, on_upper)) = layers.locate_with_layer(Path::new(&rel)) {
                            assert!(
                                on_upper,
                                "并发删除/改名窗口内穿透复活了下层文件 {rel} -> {}",
                                p.display()
                            );
                        }
                    }
                }
            }
        }));
    }

    start.wait();
    for i in 0..COUNT {
        layers
            .remove_file(Path::new(&format!("rm-{i}.txt")))
            .unwrap();
        layers
            .rename(
                Path::new(&format!("mv-{i}")),
                Path::new(&format!("dst-{i}")),
                false,
                false,
                do_rename,
            )
            .unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for r in readers {
        r.join().unwrap();
    }
}

#[test]
fn upper_file_blocks_not_a_directory_fallthrough_to_lower_dir() {
    let dir = TempDir::new("notdir");
    dir.write("lower/d/child.txt", "lower-child\n");
    let lower = dir.0.join("lower");
    let layer = dir.0.join("layer");
    let layers = Layers::cow(&lower, &layer).unwrap();
    // 直接在上层放同名普通文件（模拟未走白名单或 RENAME_EXCHANGE 后的文件覆盖目录）。
    std::fs::write(layer.join(TREE).join("d"), "file-now\n").unwrap();

    let err = layers.locate(Path::new("d/child.txt")).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotADirectory);
}

#[test]
fn m26_large_directory_merge_dedups_and_applies_whiteouts_in_linear_time() {
    let dir = TempDir::new("m26-list");
    let lower = dir.0.join("lower");
    let layer = dir.0.join("layer");
    let lower_sub = lower.join("big");
    std::fs::create_dir_all(&lower_sub).unwrap();
    for i in 0..2000 {
        std::fs::write(lower_sub.join(format!("f-{i:04}.txt")), "l\n").unwrap();
    }
    let layers = Layers::cow(&lower, &layer).unwrap();
    let upper_sub = layer.join(TREE).join("big");
    std::fs::create_dir_all(&upper_sub).unwrap();
    // 上层覆盖 1000 个、新增 500 个，并对 200 个下层项写白名单。
    for i in 0..1000 {
        std::fs::write(upper_sub.join(format!("f-{i:04}.txt")), "u\n").unwrap();
    }
    for i in 0..500 {
        std::fs::write(upper_sub.join(format!("u-{i:04}.txt")), "new\n").unwrap();
    }
    for i in 1000..1200 {
        layers
            .remove_file(Path::new(&format!("big/f-{i:04}.txt")))
            .unwrap();
    }

    let start = std::time::Instant::now();
    let entries = layers.list(Path::new("big")).unwrap();
    let elapsed = start.elapsed();

    // 期望：1000 覆盖 + 500 新增 + (2000 - 1000 覆盖 - 200 白名单) = 2300 项，无重复。
    assert_eq!(entries.len(), 2300);
    let names: std::collections::HashSet<_> = entries.iter().map(|e| e.file_name()).collect();
    assert_eq!(names.len(), 2300, "合并目录项不能有重复");
    assert!(!names.contains(std::ffi::OsStr::new("f-1000.txt")));
    assert!(!names.contains(std::ffi::OsStr::new("f-1199.txt")));
    assert!(names.contains(std::ffi::OsStr::new("f-1200.txt")));
    assert!(names.contains(std::ffi::OsStr::new("u-0499.txt")));
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "大目录合并应为线性时间，实际耗时 {elapsed:?}"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn crash_rollforward_preserves_chmodded_empty_upper_dir() {
    let dir = TempDir::new("rollforward-chmod");
    dir.write("old/d/a.txt", "v1\n");
    dir.write("new/d/a.txt", "v2\n");
    let old = dir.0.join("old");
    let new = dir.0.join("new");
    let layer = dir.0.join("layer");
    let layers = Layers::cow(&old, &layer).unwrap();
    let up_d = layer.join(TREE).join("d");
    std::fs::create_dir_all(&up_d).unwrap();
    std::fs::write(up_d.join("a.txt"), "v1\n").unwrap();
    // 用户显式改过上层目录权限（与下层不同），崩溃前滚必须保留该目录（C8）。
    crate::imp::set_mode(&up_d, 0o700).unwrap();
    let plan = Swapped {
        dropped: vec![PathBuf::from("d/a.txt")],
        unwhited: vec![],
    };
    swap::write_record(&layer.join(LOWER), &old).unwrap();
    // 模拟在刚写完 swap.pending（尚未 rename lower_tmp -> lower、尚未删 tree/d/a.txt）时崩溃。
    let mut pending = Vec::new();
    pending.extend(b"O ");
    pending.extend(crate::linefile::escape(&crate::imp::path_bytes(&old)));
    pending.push(b'\n');
    pending.extend(b"L ");
    pending.extend(crate::linefile::escape(&crate::imp::path_bytes(&new)));
    pending.push(b'\n');
    pending.extend(b"D d/a.txt\n");
    std::fs::write(layer.join(SWAP_PENDING), pending).unwrap();
    drop(layers);

    let reloaded = Layers::cow(&new, &layer).unwrap();
    assert!(!layer.join(SWAP_PENDING).exists());
    assert_eq!(swap::read_record(&layer).unwrap(), Some(new.clone()));
    assert!(!up_d.join("a.txt").exists(), "待扔副本应被前滚删掉");
    assert!(
        up_d.is_dir(),
        "C8：用户 chmod 过的空上层目录崩溃前滚后必须保留"
    );
    assert_eq!(
        crate::imp::file_mode(&std::fs::symlink_metadata(&up_d).unwrap()),
        0o700
    );
    let _ = (reloaded, plan);
}

#[test]
fn swap_waits_for_delayed_active_write_release_without_holding_op_write_lock() {
    let dir = TempDir::new("swap-settle");
    dir.write("old/a.txt", "v1\n");
    dir.write("new/a.txt", "v2\n");
    let old = dir.0.join("old");
    let new = dir.0.join("new");
    let layer = dir.0.join("layer");
    let layers = Arc::new(Layers::cow(&old, &layer).unwrap());
    layers.copy_up(Path::new("a.txt")).unwrap();

    // 1. 模拟异步 `FUSE_RELEASE` 延迟 60ms 才移除写句柄：等待期间 `cow.op` 读锁必须保持可用，释放后立刻换层成功。
    let open = Arc::new(AtomicBool::new(true));
    let open_rel = Arc::clone(&open);
    let layers_rd = Arc::clone(&layers);
    let reader_ok = Arc::new(AtomicBool::new(false));
    let reader_flag = Arc::clone(&reader_ok);
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        // 若 `swap` 持写锁睡眠，这里 `locate`（取 `cow.op.read()`）会被卡住到释放后。
        if layers_rd.locate(Path::new("a.txt")).is_ok() {
            reader_flag.store(true, Ordering::SeqCst);
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        open_rel.store(false, Ordering::SeqCst);
    });

    let (swapped, ()) = layers
        .swap_lower_with(
            &new,
            None,
            &[PathBuf::from("a.txt")],
            &[],
            SwapHooks {
                active_writes: || {
                    let mut set = std::collections::HashSet::new();
                    if open.load(Ordering::SeqCst) {
                        set.insert(PathBuf::from("a.txt"));
                    }
                    set
                },
                on_switched: |_: &Layers, _: &Cow, _: &Path, _: &Swapped| {},
            },
        )
        .unwrap();
    releaser.join().unwrap();
    assert!(
        reader_ok.load(Ordering::SeqCst),
        "收尾等待期间不能持写锁阻塞读"
    );
    assert_eq!(swapped.dropped, vec![PathBuf::from("a.txt")]);
    assert_eq!(layers.current_lower(), Some(new.clone()));

    // 2. 句柄一直未释放时，到收尾上限返回仍带该路径的 `active_writes`（纯内存短超时验证）。
    layers.copy_up(Path::new("a.txt")).unwrap();
    let cow = layers.cow.as_ref().unwrap();
    let mut polls = 0usize;
    let (_guard, active) = swap::lock_for_swap_within(
        &layers,
        cow,
        &[PathBuf::from("a.txt")],
        &mut || {
            polls += 1;
            std::collections::HashSet::from([PathBuf::from("a.txt")])
        },
        std::time::Duration::from_millis(90),
        std::time::Duration::from_millis(15),
        std::time::Duration::from_millis(60),
    );
    assert!(active.contains(Path::new("a.txt")));
    assert!((3..=7).contains(&polls), "翻倍退避不应忙等：polls={polls}");
}
