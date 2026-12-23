//! `aigit disk prune` 安全性实测与反例回归：
//! 覆盖符号链接/替换目录误删他目录、移动检出后解绑或损坏清单、
//! 目录暂存但文件还原 / `status.showUntrackedFiles=no` / `skip-worktree` / `assume-unchanged` /
//! 进行中 rebase 与 bisect，以及保留位置耐受 `clean`/`prune` 与中断后恢复。

mod common;

use aigit_disk::owned::ProvenFile;
use aigit_disk::prune_stage;
use aigit_plugin_kit::owned::bytes_digest;
use aigit_plugin_kit::platform;
use common::{Lab, make_tagged_cache, set_worktree_age};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}

fn expire_for_prune(candidates: &[&Path]) -> &'static str {
    if platform::complete_process_table().is_ok() {
        "now"
    } else {
        for wt in candidates {
            if wt.is_dir() {
                set_worktree_age(wt, 7_200);
            }
        }
        "1h"
    }
}

#[cfg(unix)]
fn replace_with_symlink(path: &Path, backup: &Path, target: &Path) {
    fs::rename(path, backup).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap();
}

#[cfg(unix)]
fn make_other_repo_worktree(lab: &Lab) -> PathBuf {
    let repo2 = lab.root.join("repo2");
    let repo2_wt = lab.root.join("repo2-wt");
    lab.git(
        &lab.root,
        &[
            "clone",
            "-q",
            lab.repo().to_str().unwrap(),
            repo2.to_str().unwrap(),
        ],
    );
    lab.git(
        &repo2,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat",
            repo2_wt.to_str().unwrap(),
        ],
    );
    let _ = make_tagged_cache(&repo2_wt, "target", 20_000, 4096);
    repo2_wt
}

#[cfg(unix)]
#[test]
fn prune_never_follows_symlink_worktree_or_alias_to_delete_another_worktree() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-symlink-target");
    let wt_runner = lab.connect("wt-runner");
    let wt_victim = lab.connect("wt-victim");
    let wt_x = lab.connect("wt-x");
    let victim_cache = make_tagged_cache(&wt_victim, "target", 20_000, 4096);

    replace_with_symlink(&wt_x, &lab.root.join("wt-x-orig"), &wt_victim);
    let expire = expire_for_prune(&[]);
    let only_x = lab.disk_in(
        &wt_runner,
        &[
            "prune",
            "--expire",
            expire,
            wt_x.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(only_x.code, 0, "{} {}", only_x.out, only_x.err);
    let row_x = find_dir(&only_x.json, "wt-x");
    assert_eq!(row_x["verdict"], "keep", "{row_x}");
    assert_eq!(row_x["reason"], "link", "{row_x}");
    assert!(wt_victim.is_dir(), "wt-victim must not be deleted via wt-x");
    assert!(victim_cache.is_dir(), "wt-victim/target must remain intact");

    let alias = lab.root.join("alias-to-victim");
    std::os::unix::fs::symlink(&wt_victim, &alias).unwrap();
    let bad_alias = lab.disk_in(
        &wt_runner,
        &[
            "prune",
            "--expire",
            expire,
            alias.to_str().unwrap(),
            "--json",
        ],
    );
    assert_ne!(bad_alias.code, 0, "{} {}", bad_alias.out, bad_alias.err);
    assert_eq!(bad_alias.json["error"], "no_dir", "{}", bad_alias.out);
    assert!(wt_victim.is_dir());
}

#[cfg(unix)]
#[test]
fn prune_never_wipes_main_locked_or_other_repo_cache_via_replaced_worktree() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-replaced-wt");
    let wt_runner = lab.connect("wt-runner");
    let wt_locked = lab.connect("wt-locked");
    let wt_ok = lab.connect("wt-ok");
    let wt_tomain = lab.connect("wt-tomain");
    let wt_tolocked = lab.connect("wt-tolocked");
    let wt_slot = lab.connect("wt-slot");

    lab.git(
        &lab.repo(),
        &["worktree", "lock", wt_locked.to_str().unwrap()],
    );
    let main_cache = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let locked_cache = make_tagged_cache(&wt_locked, "target", 20_000, 4096);
    let repo2_wt = make_other_repo_worktree(&lab);

    replace_with_symlink(&wt_tomain, &lab.root.join("wt-tomain-orig"), &lab.repo());
    replace_with_symlink(&wt_tolocked, &lab.root.join("wt-tolocked-orig"), &wt_locked);
    fs::rename(&wt_slot, lab.root.join("wt-slot-orig")).unwrap();
    fs::rename(&repo2_wt, &wt_slot).unwrap();

    let expire = expire_for_prune(&[&wt_ok]);
    let all = lab.disk_in(
        &wt_runner,
        &[
            "prune",
            "--expire",
            expire,
            wt_tomain.to_str().unwrap(),
            wt_tolocked.to_str().unwrap(),
            wt_slot.to_str().unwrap(),
            wt_ok.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(all.code, 0, "{} {}", all.out, all.err);
    assert_eq!(
        find_dir(&all.json, "wt-tomain")["reason"],
        "link",
        "{}",
        all.out
    );
    assert_eq!(
        find_dir(&all.json, "wt-tolocked")["reason"],
        "link",
        "{}",
        all.out
    );
    assert_eq!(
        find_dir(&all.json, "wt-slot")["reason"],
        "worktree",
        "{}",
        all.out
    );
    assert_eq!(find_dir(&all.json, "wt-ok")["pruned"], true, "{}", all.out);

    assert!(
        main_cache.is_dir(),
        "main checkout target/ must not be wiped"
    );
    assert!(
        locked_cache.is_dir(),
        "locked worktree target/ must not be wiped"
    );
    assert!(
        wt_slot.join("target").is_dir(),
        "other repo target/ must not be wiped"
    );
    assert!(
        !wt_ok.exists(),
        "genuine eligible worktree must still be pruned"
    );
}

fn setup_moved_manifest_worktree(lab: &Lab) -> PathBuf {
    let wt_orig = lab.connect("wt-custom-orig");
    let wt_moved = lab.root.join("wt-custom-moved");
    lab.write(&wt_orig, ".custom/gen.json", "{\"gen\":true}\n");
    let orig_git_dir = lab.git(&wt_orig, &["rev-parse", "--absolute-git-dir"]);
    let manifest_json = serde_json::json!({
        "format": 1,
        "worktree": wt_orig.canonicalize().unwrap().to_string_lossy(),
        "files": [{
            "path": ".custom/gen.json",
            "kind": "file",
            "digest": bytes_digest(b"{\"gen\":true}\n"),
            "root": ".custom/gen.json",
            "owner": "custom-plugin"
        }]
    });
    fs::write(
        Path::new(&orig_git_dir).join("aigit-generated.json"),
        serde_json::to_vec_pretty(&manifest_json).unwrap(),
    )
    .unwrap();
    lab.write(&wt_orig, ".custom/gen.json", "{\"user\":\"secret\"}\n");
    lab.git(
        &lab.repo(),
        &[
            "worktree",
            "move",
            wt_orig.to_str().unwrap(),
            wt_moved.to_str().unwrap(),
        ],
    );
    wt_moved
}

fn move_worktree(lab: &Lab, src: &Path, dst_name: &str) -> PathBuf {
    let dst = lab.root.join(dst_name);
    lab.git(
        &lab.repo(),
        &[
            "worktree",
            "move",
            src.to_str().unwrap(),
            dst.to_str().unwrap(),
        ],
    );
    dst
}

#[test]
fn prune_keeps_moved_or_corrupt_manifest_custom_root_and_moved_open_or_held() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-moved-manifest");
    lab.config_add("aigit.generated", ".custom/gen.json");
    fs::write(lab.repo().join(".git/info/exclude"), "/.custom/gen.json\n").unwrap();

    let wt_moved = setup_moved_manifest_worktree(&lab);
    let wt_corrupt = lab.connect("wt-corrupt-manifest");
    lab.write(
        &wt_corrupt,
        ".custom/gen.json",
        "{\"user\":\"keep-on-corrupt\"}\n",
    );
    let corrupt_git_dir = lab.git(&wt_corrupt, &["rev-parse", "--absolute-git-dir"]);
    fs::write(
        Path::new(&corrupt_git_dir).join("aigit-generated.json"),
        b"{broken",
    )
    .unwrap();

    let wt_open_orig = lab.connect("wt-open-orig");
    lab.write(&wt_open_orig, "wip.txt", "open\n");
    lab.git(&wt_open_orig, &["add", "wip.txt"]);
    lab.git(&wt_open_orig, &["commit", "-qm", "wip"]);
    lab.aigit(&wt_open_orig, &["publish"]);
    let wt_open_moved = move_worktree(&lab, &wt_open_orig, "wt-open-moved");

    let wt_hold_orig = lab.connect("wt-hold-orig");
    lab.aigit(&wt_hold_orig, &["hold", "busy", "--for", "600"]);
    let wt_hold_moved = move_worktree(&lab, &wt_hold_orig, "wt-hold-moved");

    let wt_clean_orig = lab.connect("wt-clean-orig");
    let wt_clean_moved = move_worktree(&lab, &wt_clean_orig, "wt-clean-moved");

    let expire = expire_for_prune(&[&wt_clean_moved]);
    for dry_run in [true, false] {
        let mut args = vec![
            "prune",
            "--expire",
            expire,
            wt_moved.to_str().unwrap(),
            wt_corrupt.to_str().unwrap(),
            wt_open_moved.to_str().unwrap(),
            wt_hold_moved.to_str().unwrap(),
            wt_clean_moved.to_str().unwrap(),
        ];
        if dry_run {
            args.push("-n");
        }
        args.push("--json");
        let res = lab.disk(&args);
        assert_eq!(res.code, 0, "{} {}", res.out, res.err);
        assert_eq!(
            find_dir(&res.json, "wt-custom-moved")["reason"],
            "generated_unproven"
        );
        assert_eq!(
            find_dir(&res.json, "wt-corrupt-manifest")["reason"],
            "generated_unproven"
        );
        assert_eq!(
            find_dir(&res.json, "wt-open-moved")["reason"],
            "open_change"
        );
        assert_eq!(find_dir(&res.json, "wt-hold-moved")["reason"], "held");
        assert_eq!(find_dir(&res.json, "wt-clean-moved")["pruned"], !dry_run);
    }

    assert_eq!(
        lab.read(&wt_moved, ".custom/gen.json"),
        "{\"user\":\"secret\"}\n"
    );
    assert_eq!(
        lab.read(&wt_corrupt, ".custom/gen.json"),
        "{\"user\":\"keep-on-corrupt\"}\n"
    );
    assert!(!wt_clean_moved.exists());
}

fn start_paused_rebase(lab: &Lab, wt: &Path) {
    let seq_script = lab.root.join("seq-break.sh");
    fs::write(
        &seq_script,
        "#!/bin/sh\ntmp=\"$1.aigit-test-tmp\"\n{ printf 'break\\n'; cat \"$1\"; } > \"$tmp\" && mv \"$tmp\" \"$1\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&seq_script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let reb = lab.exec(
        "git",
        wt,
        &["rebase", "-i", "HEAD~1"],
        &[("GIT_SEQUENCE_EDITOR", seq_script.to_str().unwrap())],
        None,
    );
    assert_eq!(reb.code, 0, "{} {}", reb.out, reb.err);
}

#[test]
fn prune_protects_staged_restored_index_and_untracked_config() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-staged-restored");

    let wt_staged = lab.connect("wt-staged-restored");
    lab.write(&wt_staged, "README.md", "# staged only\n");
    lab.git(&wt_staged, &["add", "README.md"]);
    lab.write(&wt_staged, "README.md", "# demo\n");

    let wt_staged_rm = lab.connect("wt-staged-rm");
    lab.write(&wt_staged_rm, "staged_new.txt", "only in index\n");
    lab.git(&wt_staged_rm, &["add", "staged_new.txt"]);
    fs::remove_file(wt_staged_rm.join("staged_new.txt")).unwrap();

    let wt_staged_ign = lab.connect("wt-staged-ign");
    lab.write(&wt_staged_ign, ".env", "STAGED_SECRET=1\n");
    lab.git(&wt_staged_ign, &["add", "-f", ".env"]);
    lab.write(&wt_staged_ign, ".env", "DISK_VAL=0\n");

    let wt_untracked = lab.connect("wt-untracked-cfg");
    lab.write(&wt_untracked, "user_notes.txt", "do not lose\n");
    lab.config_set("status.showUntrackedFiles", "no");

    let expire = expire_for_prune(&[]);
    let res = lab.disk(&[
        "prune",
        "--expire",
        expire,
        wt_staged.to_str().unwrap(),
        wt_staged_rm.to_str().unwrap(),
        wt_staged_ign.to_str().unwrap(),
        wt_untracked.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    for name in [
        "wt-staged-restored",
        "wt-staged-rm",
        "wt-staged-ign",
        "wt-untracked-cfg",
    ] {
        let row = find_dir(&res.json, name);
        assert_eq!(row["verdict"], "keep", "{name}: {row}");
        assert_eq!(row["reason"], "dirty", "{name}: {row}");
    }
    assert_eq!(
        lab.git(&wt_staged, &["show", ":README.md"]),
        "# staged only"
    );
    assert_eq!(lab.read(&wt_staged, "README.md"), "# demo\n");
    assert_eq!(
        lab.git(&wt_staged_rm, &["show", ":staged_new.txt"]),
        "only in index"
    );
    assert_eq!(
        lab.git(&wt_staged_ign, &["show", ":.env"]),
        "STAGED_SECRET=1"
    );
    assert_eq!(lab.read(&wt_untracked, "user_notes.txt"), "do not lose\n");
}

#[test]
fn prune_protects_skip_worktree_assume_unchanged_and_git_busy_with_sparse_control() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-flags-busy");
    lab.write(&lab.repo(), "README.md", "# demo v2\n");
    lab.git(&lab.repo(), &["add", "README.md"]);
    lab.git(&lab.repo(), &["commit", "-qm", "v2"]);
    let head = lab.git(&lab.repo(), &["rev-parse", "HEAD"]);
    lab.git(&lab.repo(), &["update-ref", "refs/aigit/main", &head]);

    let wt_skip = lab.connect("wt-skip-mod");
    lab.git(&wt_skip, &["update-index", "--skip-worktree", "README.md"]);
    lab.write(&wt_skip, "README.md", "# local skip-worktree edit\n");

    let wt_assume = lab.connect("wt-assume-mod");
    lab.git(
        &wt_assume,
        &["update-index", "--assume-unchanged", "README.md"],
    );
    lab.write(&wt_assume, "README.md", "# local assume-unchanged edit\n");

    let wt_sparse_ok = lab.connect("wt-sparse-ok");
    lab.git(
        &wt_sparse_ok,
        &["update-index", "--skip-worktree", "README.md"],
    );
    fs::remove_file(wt_sparse_ok.join("README.md")).unwrap();

    let wt_bisect = lab.connect("wt-bisect");
    lab.git(&wt_bisect, &["bisect", "start", "HEAD", "HEAD~1"]);

    let wt_rebase = lab.connect("wt-rebase");
    start_paused_rebase(&lab, &wt_rebase);

    let expire = expire_for_prune(&[&wt_sparse_ok]);
    let res = lab.disk(&[
        "prune",
        "--expire",
        expire,
        wt_skip.to_str().unwrap(),
        wt_assume.to_str().unwrap(),
        wt_sparse_ok.to_str().unwrap(),
        wt_bisect.to_str().unwrap(),
        wt_rebase.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    for name in ["wt-skip-mod", "wt-assume-mod", "wt-bisect", "wt-rebase"] {
        let row = find_dir(&res.json, name);
        assert_eq!(row["verdict"], "keep", "{name}: {row}");
        assert_eq!(row["reason"], "dirty", "{name}: {row}");
    }
    assert_eq!(
        find_dir(&res.json, "wt-sparse-ok")["pruned"],
        true,
        "{}",
        res.out
    );
    assert!(!wt_sparse_ok.exists());
    assert_eq!(
        lab.read(&wt_skip, "README.md"),
        "# local skip-worktree edit\n"
    );
    assert_eq!(
        lab.read(&wt_assume, "README.md"),
        "# local assume-unchanged edit\n"
    );
    assert!(wt_bisect.is_dir());
    assert!(wt_rebase.is_dir());
}

#[test]
fn preserved_staged_generated_file_survives_subsequent_clean_and_keeps_rel_path() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("prune-preserve-survive");
    let wt = lab.connect("wt-pres");
    let rel = ".claude/settings.json";
    let orig_body = "{\"enabledPlugins\":{\"aigit-agent@aigit\":true}}\n";
    lab.write(&wt, rel, orig_body);

    let proven = vec![ProvenFile {
        rel: rel.into(),
        abs: wt.join(rel),
        digest: bytes_digest(orig_body.as_bytes()),
    }];
    let state_dir = lab.data_dir().join("disk");
    let git_dir = Path::new(&lab.git(&wt, &["rev-parse", "--absolute-git-dir"])).to_path_buf();
    let staged = prune_stage::stage(&state_dir, &wt, &git_dir, &proven).unwrap();
    lab.write(&wt, rel, "{\"user\":\"new\"}\n");
    let left = staged.restore();
    assert_eq!(left.len(), 1, "expected 1 preserved file: {left:?}");
    let preserved = &left[0];
    assert!(
        preserved.is_file(),
        "preserved file must exist: {}",
        preserved.display()
    );
    assert!(
        preserved
            .to_string_lossy()
            .replace('\\', "/")
            .ends_with(rel),
        "preserved path should keep original relative path {rel}: {}",
        preserved.display()
    );

    let cl = lab.disk(&["clean", "--json"]);
    assert_eq!(cl.code, 0, "{} {}", cl.out, cl.err);
    assert!(preserved.is_file(), "preserved file was wiped by clean!");
    assert_eq!(fs::read_to_string(preserved).unwrap(), orig_body);
    assert_eq!(lab.read(&wt, rel), "{\"user\":\"new\"}\n");
}
