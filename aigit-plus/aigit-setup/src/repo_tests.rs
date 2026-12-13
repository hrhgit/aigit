use super::*;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct TmpDir(PathBuf);

impl TmpDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aigit-setup-repo-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["commit", "-qm", "init", "--allow-empty"]);
}

fn canon_list(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect()
}

#[test]
fn unrelated_git_worktrees_are_left_alone_even_when_locked() {
    let tmp = TmpDir::new("worktrees");
    let main = tmp.0.join("main");
    init_repo(&main);
    let sub = main.join("nested/sub");
    fs::create_dir_all(&sub).unwrap();
    let (w1, w2, w_locked) = (tmp.0.join("w1"), tmp.0.join("w2"), tmp.0.join("w-locked"));
    git(
        &main,
        &["worktree", "add", "-q", "-b", "b1", w1.to_str().unwrap()],
    );
    git(
        &main,
        &["worktree", "add", "-q", "-b", "b2", w2.to_str().unwrap()],
    );
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "b3",
            w_locked.to_str().unwrap(),
        ],
    );
    git(&main, &["worktree", "lock", w_locked.to_str().unwrap()]);

    let want_all = canon_list(std::slice::from_ref(&main));
    for from in [
        main.as_path(),
        sub.as_path(),
        &main.join(".git"),
        &main.join("nested/.."),
    ] {
        let ctx = RepoContext::inspect(from).unwrap();
        assert!(!ctx.bare, "unexpected bare for {}", from.display());
        assert_eq!(
            canon_list(&list_workdirs(&ctx)),
            want_all,
            "{}",
            from.display()
        );
    }

    let explicit = RepoContext::inspect(&w2).unwrap();
    assert_eq!(
        canon_list(&list_workdirs(&explicit)),
        canon_list(&[main.clone(), w2.clone()])
    );

    // 删除普通与锁定工作树后，枚举自动忽略已删除目录。
    fs::remove_dir_all(&w1).unwrap();
    fs::remove_dir_all(&w_locked).unwrap();
    let ctx_w2 = RepoContext::inspect(&w2).unwrap();
    assert_eq!(canon_list(&list_workdirs(&ctx_w2)), canon_list(&[main, w2]));

    // 不存在的目录保持原有 io 报错。
    assert_eq!(
        RepoContext::inspect(&tmp.0.join("does-not-exist"))
            .unwrap_err()
            .code,
        "io"
    );
}

#[test]
fn bare_repo_and_separate_or_configured_worktree_behave_consistently() {
    let tmp = TmpDir::new("bare-and-cw");
    let seed = tmp.0.join("seed");
    init_repo(&seed);

    // 1. 纯裸仓无工作目录；附加工作树后，从裸仓/其 gitdir 仍识别为 bare，从工作树内为非 bare。
    let bare = tmp.0.join("bare.git");
    git(
        &tmp.0,
        &[
            "clone",
            "--bare",
            "-q",
            seed.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let bare_ctx = RepoContext::inspect(&bare).unwrap();
    assert!(
        bare_ctx.bare && bare_ctx.project_dir().is_none() && list_workdirs(&bare_ctx).is_empty()
    );

    let wb = tmp.0.join("wb");
    git(
        &bare,
        &["worktree", "add", "-q", "-b", "wb", wb.to_str().unwrap()],
    );
    let bare_with_wt = RepoContext::inspect(&bare).unwrap();
    assert!(bare_with_wt.bare && bare_with_wt.project_dir().is_none());
    assert!(list_workdirs(&bare_with_wt).is_empty());
    let bare_wt_gitdir = RepoContext::inspect(&bare.join("worktrees/wb")).unwrap();
    assert!(bare_wt_gitdir.bare && bare_wt_gitdir.project_dir().is_none());
    let wb_ctx = RepoContext::inspect(&wb).unwrap();
    assert!(!wb_ctx.bare);
    assert_eq!(
        canon_list(&[wb_ctx.project_dir().unwrap().to_path_buf()]),
        canon_list(std::slice::from_ref(&wb))
    );
    assert_eq!(canon_list(&list_workdirs(&wb_ctx)), canon_list(&[wb]));

    // 2. 配置了 core.worktree 时主检出解析到配置路径而非 .git 父目录。
    let (cw_repo, cw_wt) = (tmp.0.join("cw-repo"), tmp.0.join("cw-wt"));
    fs::create_dir_all(&cw_repo).unwrap();
    fs::create_dir_all(&cw_wt).unwrap();
    git(&cw_repo, &["init", "-q", "-b", "main"]);
    git(
        &cw_repo,
        &["config", "core.worktree", cw_wt.to_str().unwrap()],
    );
    let cw_ctx = RepoContext::inspect(&cw_repo.join(".git")).unwrap();
    assert!(!cw_ctx.bare && canon_list(&list_workdirs(&cw_ctx)) == canon_list(&[cw_wt]));

    // 3. --separate-git-dir 下绝不把公共 git 目录当成工作目录。
    let (sep_git, sep_wt) = (tmp.0.join("sep.git"), tmp.0.join("sep-wt"));
    let sep_flag = format!("--separate-git-dir={}", sep_git.display());
    git(
        &tmp.0,
        &[
            "init",
            "-q",
            "-b",
            "main",
            &sep_flag,
            sep_wt.to_str().unwrap(),
        ],
    );
    let sep_ctx = RepoContext::inspect(&sep_wt).unwrap();
    assert!(!sep_ctx.bare && canon_list(&list_workdirs(&sep_ctx)) == canon_list(&[sep_wt]));
}
