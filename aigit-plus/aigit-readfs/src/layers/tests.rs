use super::*;
use crate::cow::changes;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Barrier};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "aigit-readfs-layers-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn write(&self, rel: &str, body: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn do_rename(a: &Path, b: &Path) -> Result<()> {
    std::fs::rename(a, b)
}

fn do_link(a: &Path, b: &Path) -> Result<()> {
    std::fs::hard_link(a, b)
}

#[test]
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
