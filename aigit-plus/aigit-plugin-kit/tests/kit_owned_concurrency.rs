//! 跨进程并发写 `aigit-generated.json` 集成测试：
//! 验证多进程并发 `save` / `update` 不丢条目、删除与新增互斥、同路径归属不互相覆盖、
//! 无锁并发读不看到半截文件，以及损坏清单、未知格式、未绑定清单与符号链接边界。

use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::git::{command, output};
use aigit_plugin_kit::owned::{self, Manifest, OwnedFile};
use aigit_plugin_kit::testing::wait_for_ok;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const MODE_ENV: &str = "AIGIT_KIT_OWNED_CONC_MODE";
const WT_ENV: &str = "AIGIT_KIT_OWNED_CONC_WT";
const COORD_ENV: &str = "AIGIT_KIT_OWNED_CONC_COORD";
const OWNER_ENV: &str = "AIGIT_KIT_OWNED_CONC_OWNER";
const PATH_ENV: &str = "AIGIT_KIT_OWNED_CONC_PATH";
const EXPECT_CHANGED_ENV: &str = "AIGIT_KIT_OWNED_CONC_EXPECT_CHANGED";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-owned-conc-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn init_repo_with_worktree(root: &Path) -> (PathBuf, PathBuf) {
    let repo = root.join("repo");
    let wt = root.join("wt1");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Kit Owned"][..],
        &["config", "user.email", "kit-owned@example.com"][..],
    ] {
        assert_eq!(output(command(&repo).args(args), None).unwrap().code, 0);
    }
    fs::write(repo.join("README.md"), "init\n").unwrap();
    assert_eq!(
        output(command(&repo).args(["add", "README.md"]), None)
            .unwrap()
            .code,
        0
    );
    assert_eq!(
        output(command(&repo).args(["commit", "-qm", "init"]), None)
            .unwrap()
            .code,
        0
    );
    assert_eq!(
        output(
            command(&repo).args(["worktree", "add", "-q", "-b", "wt1", wt.to_str().unwrap()]),
            None,
        )
        .unwrap()
        .code,
        0
    );
    (repo, wt)
}

fn entry(owner: &str, rel: &str, body: &[u8]) -> OwnedFile {
    OwnedFile {
        path: rel.to_string(),
        kind: "file".to_string(),
        digest: owned::bytes_digest(body),
        root: rel.to_string(),
        owner: owner.to_string(),
    }
}

fn wait_file(path: &Path, label: &str) {
    wait_for_ok(label, || {
        if path.exists() {
            Ok(())
        } else {
            Err(format!("waiting for {}", path.display()))
        }
    });
}

fn spawn_child(
    test_name: &str,
    mode: &str,
    wt: &Path,
    coord: &Path,
    extra: &[(&str, &str)],
) -> Child {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([test_name, "--exact", "--nocapture"])
        .env(MODE_ENV, mode)
        .env(WT_ENV, wt)
        .env(COORD_ENV, coord);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.spawn().unwrap()
}

fn assert_child_ok(child: Child) {
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "child failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn run_swarm_writer(wt: &Path, coord: &Path, owner: &str) {
    fs::write(coord.join(format!("ready.{owner}")), b"ok").unwrap();
    wait_file(&coord.join("go"), "swarm go barrier");
    for round in 0..5 {
        let rel_a = format!("gen/{owner}/a.json");
        let rel_b = format!("gen/{owner}/b.json");
        let body_a = format!("{owner}-a-r{round}");
        let body_b = format!("{owner}-b-r{round}");
        if round % 2 == 0 {
            owned::save(
                wt,
                owner,
                vec![
                    entry(owner, &rel_a, body_a.as_bytes()),
                    entry(owner, &rel_b, body_b.as_bytes()),
                ],
            )
            .unwrap();
        } else {
            let (changed, ()) = owned::update(wt, owner, |_, mine| {
                mine.retain(|f| f.path != rel_b);
                mine.push(entry(owner, &rel_b, body_b.as_bytes()));
                if let Some(a) = mine.iter_mut().find(|f| f.path == rel_a) {
                    a.digest = owned::bytes_digest(body_a.as_bytes());
                } else {
                    mine.push(entry(owner, &rel_a, body_a.as_bytes()));
                }
                Ok(())
            })
            .unwrap();
            assert!(changed, "round {round} for {owner} must record changes");
        }
    }
}

fn run_swarm_reader(wt: &Path, coord: &Path) {
    fs::write(coord.join("ready.reader"), b"ok").unwrap();
    wait_file(&coord.join("go"), "reader go barrier");
    let mut reads = 0usize;
    while !coord.join("done").exists() || reads < 10 {
        let loaded = owned::load(wt)
            .unwrap_or_else(|e| panic!("concurrent lockless load saw error on read {reads}: {e}"));
        if let Some(m) = loaded {
            assert_eq!(m.format, owned::FORMAT);
            assert!(m.bound_to(wt));
        }
        reads += 1;
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn cross_process_concurrent_saves_preserve_all_owners_and_paths() {
    if let Ok(mode) = std::env::var(MODE_ENV) {
        let wt = PathBuf::from(std::env::var(WT_ENV).unwrap());
        let coord = PathBuf::from(std::env::var(COORD_ENV).unwrap());
        match mode.as_str() {
            "writer" => {
                let owner = std::env::var(OWNER_ENV).unwrap();
                run_swarm_writer(&wt, &coord, &owner);
            }
            "reader" => run_swarm_reader(&wt, &coord),
            other => panic!("unexpected mode: {other}"),
        }
        return;
    }

    let tmp = TempDir::new("swarm");
    let (repo, linked_wt) = init_repo_with_worktree(&tmp.0);
    let test_name =
        "kit_owned_concurrency::cross_process_concurrent_saves_preserve_all_owners_and_paths";

    for (label, target) in [("main", &repo), ("linked", &linked_wt)] {
        let coord = tmp.0.join(format!("coord-{label}"));
        fs::create_dir_all(&coord).unwrap();
        let owners: Vec<String> = (0..10).map(|i| format!("owner-{i}")).collect();

        let mut writers = Vec::new();
        for owner in &owners {
            writers.push(spawn_child(
                test_name,
                "writer",
                target,
                &coord,
                &[(OWNER_ENV, owner)],
            ));
        }
        let reader = spawn_child(test_name, "reader", target, &coord, &[]);

        for owner in &owners {
            wait_file(&coord.join(format!("ready.{owner}")), "writer ready");
        }
        wait_file(&coord.join("ready.reader"), "reader ready");
        fs::write(coord.join("go"), b"go").unwrap();

        for child in writers {
            assert_child_ok(child);
        }
        fs::write(coord.join("done"), b"done").unwrap();
        assert_child_ok(reader);

        let manifest = owned::load_bound(target)
            .unwrap_or_else(|| panic!("manifest missing on {label} worktree"));
        assert_eq!(manifest.files.len(), owners.len() * 2);
        for owner in &owners {
            for (suffix, tag) in [("a.json", "a"), ("b.json", "b")] {
                let rel = format!("gen/{owner}/{suffix}");
                let rec = manifest
                    .get(&rel)
                    .unwrap_or_else(|| panic!("missing {rel} on {label}: {:?}", manifest.files));
                assert_eq!(rec.owner, *owner);
                assert_eq!(
                    rec.digest,
                    owned::bytes_digest(format!("{owner}-{tag}-r4").as_bytes())
                );
            }
        }
        let git_dir = owned::manifest_path(target)
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let tmps: Vec<_> = fs::read_dir(&git_dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(owned::MANIFEST_NAME)
                    && e.path().extension().is_some_and(|ext| ext == "tmp")
            })
            .collect();
        assert!(
            tmps.is_empty(),
            "leftover manifest tmps on {label}: {tmps:?}"
        );
    }
}

fn run_barrier_child(mode: &str, wt: &Path, coord: &Path) {
    let owner = std::env::var(OWNER_ENV).unwrap();
    let rel = std::env::var(PATH_ENV).unwrap_or_default();
    let expect_changed = std::env::var(EXPECT_CHANGED_ENV).ok().map(|v| v == "true");
    match mode {
        "hold_clear" => {
            let (changed, ()) = owned::update(wt, &owner, |_, mine| {
                fs::write(coord.join("entered"), b"1").unwrap();
                wait_file(&coord.join("release"), "hold_clear release");
                mine.clear();
                Ok(())
            })
            .unwrap();
            if let Some(want) = expect_changed {
                assert_eq!(changed, want);
            }
        }
        "hold_add" => {
            let (changed, ()) = owned::update(wt, &owner, |_, mine| {
                fs::write(coord.join("entered"), b"1").unwrap();
                wait_file(&coord.join("release"), "hold_add release");
                mine.push(entry(&owner, &rel, owner.as_bytes()));
                Ok(())
            })
            .unwrap();
            if let Some(want) = expect_changed {
                assert_eq!(changed, want);
            }
        }
        "save_add" => {
            fs::write(coord.join("starting"), b"1").unwrap();
            let changed =
                owned::save(wt, &owner, vec![entry(&owner, &rel, owner.as_bytes())]).unwrap();
            if let Some(want) = expect_changed {
                assert_eq!(changed, want);
            }
        }
        "save_clear" => {
            fs::write(coord.join("starting"), b"1").unwrap();
            let changed = owned::save(wt, &owner, Vec::new()).unwrap();
            if let Some(want) = expect_changed {
                assert_eq!(changed, want);
            }
        }
        other => panic!("unknown barrier mode: {other}"),
    }
}

#[test]
fn cross_process_barrier_serializes_delete_vs_add_and_same_path_claim() {
    if let Ok(mode) = std::env::var(MODE_ENV) {
        let wt = PathBuf::from(std::env::var(WT_ENV).unwrap());
        let coord = PathBuf::from(std::env::var(COORD_ENV).unwrap());
        run_barrier_child(&mode, &wt, &coord);
        return;
    }

    let tmp = TempDir::new("barrier");
    let (_repo, wt) = init_repo_with_worktree(&tmp.0);
    let test_name =
        "kit_owned_concurrency::cross_process_barrier_serializes_delete_vs_add_and_same_path_claim";
    let lock = owned::manifest_lock_path(&wt).unwrap();

    // Case 1: holder clears owner-a (deletes manifest) while owner-b waits to add b.txt.
    assert!(owned::save(&wt, "owner-a", vec![entry("owner-a", "a.txt", b"a")]).unwrap());
    let c1 = tmp.0.join("c1");
    fs::create_dir_all(&c1).unwrap();
    let holder = spawn_child(
        test_name,
        "hold_clear",
        &wt,
        &c1,
        &[(OWNER_ENV, "owner-a"), (EXPECT_CHANGED_ENV, "true")],
    );
    wait_file(&c1.join("entered"), "c1 entered");
    assert!(fsutil::probe_lock_busy(&lock).unwrap());
    let mut waiter = spawn_child(
        test_name,
        "save_add",
        &wt,
        &c1,
        &[
            (OWNER_ENV, "owner-b"),
            (PATH_ENV, "b.txt"),
            (EXPECT_CHANGED_ENV, "true"),
        ],
    );
    wait_file(&c1.join("starting"), "c1 waiter starting");
    std::thread::sleep(Duration::from_millis(20));
    assert!(
        waiter.try_wait().unwrap().is_none(),
        "waiter must block on aigit-generated.lock while holder runs"
    );
    fs::write(c1.join("release"), b"1").unwrap();
    assert_child_ok(holder);
    assert_child_ok(waiter);
    let m1 = owned::load_bound(&wt).unwrap();
    assert_eq!(m1.files.len(), 1);
    assert_eq!(m1.get("b.txt").unwrap().owner, "owner-b");

    // Case 2: holder adds c.txt while owner-b waits to clear its own entries (must NOT delete file).
    let c2 = tmp.0.join("c2");
    fs::create_dir_all(&c2).unwrap();
    let holder = spawn_child(
        test_name,
        "hold_add",
        &wt,
        &c2,
        &[
            (OWNER_ENV, "owner-c"),
            (PATH_ENV, "c.txt"),
            (EXPECT_CHANGED_ENV, "true"),
        ],
    );
    wait_file(&c2.join("entered"), "c2 entered");
    let mut waiter = spawn_child(
        test_name,
        "save_clear",
        &wt,
        &c2,
        &[(OWNER_ENV, "owner-b"), (EXPECT_CHANGED_ENV, "true")],
    );
    wait_file(&c2.join("starting"), "c2 waiter starting");
    std::thread::sleep(Duration::from_millis(20));
    assert!(waiter.try_wait().unwrap().is_none());
    fs::write(c2.join("release"), b"1").unwrap();
    assert_child_ok(holder);
    assert_child_ok(waiter);
    let m2 = owned::load_bound(&wt).unwrap();
    assert_eq!(m2.files.len(), 1);
    assert_eq!(m2.get("c.txt").unwrap().owner, "owner-c");

    // Case 3: same-path claim race — owner-x acquires lock first, owner-y must not take over.
    let c3 = tmp.0.join("c3");
    fs::create_dir_all(&c3).unwrap();
    let holder = spawn_child(
        test_name,
        "hold_add",
        &wt,
        &c3,
        &[
            (OWNER_ENV, "owner-x"),
            (PATH_ENV, "shared.json"),
            (EXPECT_CHANGED_ENV, "true"),
        ],
    );
    wait_file(&c3.join("entered"), "c3 entered");
    let mut waiter = spawn_child(
        test_name,
        "save_add",
        &wt,
        &c3,
        &[
            (OWNER_ENV, "owner-y"),
            (PATH_ENV, "shared.json"),
            (EXPECT_CHANGED_ENV, "false"),
        ],
    );
    wait_file(&c3.join("starting"), "c3 waiter starting");
    std::thread::sleep(Duration::from_millis(20));
    assert!(waiter.try_wait().unwrap().is_none());
    fs::write(c3.join("release"), b"1").unwrap();
    assert_child_ok(holder);
    assert_child_ok(waiter);
    let m3 = owned::load_bound(&wt).unwrap();
    assert_eq!(m3.get("shared.json").unwrap().owner, "owner-x");
    assert_eq!(
        m3.get("shared.json").unwrap().digest,
        owned::bytes_digest(b"owner-x")
    );
}

#[test]
fn update_and_save_refuse_corrupt_unknown_format_symlinks_and_keep_readonly_clean() {
    let tmp = TempDir::new("guards");
    let (repo, wt) = init_repo_with_worktree(&tmp.0);
    let mpath = owned::manifest_path(&wt).unwrap();
    let lpath = owned::manifest_lock_path(&wt).unwrap();

    // Read-only load creates neither manifest nor lock file.
    assert_eq!(owned::load(&wt).unwrap(), None);
    assert_eq!(owned::load_bound(&wt), None);
    assert!(!mpath.exists());
    assert!(!lpath.exists());

    // Corrupt manifest is rejected and preserved verbatim.
    fs::write(&mpath, b"{broken").unwrap();
    let err = owned::save(&wt, "setup", vec![entry("setup", "a.json", b"a")]).unwrap_err();
    assert_eq!(err.code, "manifest");
    assert_eq!(fs::read(&mpath).unwrap(), b"{broken");

    // Unknown format version is rejected and preserved verbatim.
    let future = serde_json::json!({
        "format": owned::FORMAT + 1,
        "worktree": fs::canonicalize(&wt).unwrap().display().to_string(),
        "files": []
    });
    let future_bytes = serde_json::to_vec(&future).unwrap();
    fs::write(&mpath, &future_bytes).unwrap();
    let err = owned::save(&wt, "setup", vec![entry("setup", "a.json", b"a")]).unwrap_err();
    assert_eq!(err.code, "format");
    assert_eq!(fs::read(&mpath).unwrap(), future_bytes);

    // Unbound format-1 manifest is left intact on no-op clear, and rewritten on real claim.
    let unbound = Manifest::new(&repo, vec![entry("other", "x.json", b"x")]);
    let unbound_bytes = serde_json::to_vec(&unbound).unwrap();
    fs::write(&mpath, &unbound_bytes).unwrap();
    assert!(!owned::save(&wt, "setup", Vec::new()).unwrap());
    assert_eq!(fs::read(&mpath).unwrap(), unbound_bytes);
    assert!(owned::save(&wt, "setup", vec![entry("setup", "a.json", b"a")]).unwrap());
    let bound = owned::load_bound(&wt).unwrap();
    assert_eq!(bound.files.len(), 1);
    assert_eq!(bound.get("a.json").unwrap().owner, "setup");

    #[cfg(unix)]
    {
        let decoy = tmp.0.join("decoy.json");
        fs::write(&decoy, b"keep-me").unwrap();
        fs::remove_file(&mpath).unwrap();
        std::os::unix::fs::symlink(&decoy, &mpath).unwrap();
        assert_eq!(owned::load(&wt).unwrap_err().code, "manifest");
        assert_eq!(
            owned::save(&wt, "setup", vec![entry("setup", "a.json", b"a")])
                .unwrap_err()
                .code,
            "manifest"
        );
        assert_eq!(fs::read(&decoy).unwrap(), b"keep-me");
        fs::remove_file(&mpath).unwrap();

        let lock_decoy = tmp.0.join("lock-decoy");
        fs::write(&lock_decoy, b"keep-lock").unwrap();
        let _ = fs::remove_file(&lpath);
        std::os::unix::fs::symlink(&lock_decoy, &lpath).unwrap();
        assert!(owned::save(&wt, "setup", vec![entry("setup", "a.json", b"a")]).is_err());
        assert_eq!(fs::read(&lock_decoy).unwrap(), b"keep-lock");
    }
}
