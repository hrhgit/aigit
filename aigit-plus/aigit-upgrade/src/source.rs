//! 新版从哪来：GitHub 上最新的稳定版，或者用本仓库主干现编。
use crate::installed::Current;
use aigit_plugin_kit::{Error, Result, err, fsutil, git, short_id};
use std::path::{Path, PathBuf};
use std::process::Command;

const URL_KEY: &str = "aigit-upgrade.url";
const DEFAULT_URL: &str = "https://github.com/hrhgit/aigit/releases";

/// 最新稳定版的版本号和下载基地址。`<地址>/latest` 会跳转到 `<地址>/tag/v<版本>`，
/// 读跳转地址就够了，不用 GitHub API，没有配额。
pub fn latest_stable(start: &Path) -> Result<(String, String)> {
    let set = git::output(git::command(start).args(["config", "--get", URL_KEY]), None)?;
    let url = match set.code {
        0 => set.text(),
        1 => DEFAULT_URL.to_owned(),
        _ => {
            return err(
                "config",
                format!("读 {URL_KEY} 失败：{}", set.stderr.trim()),
            );
        }
    };
    let url = url.trim_end_matches('/');
    let latest = format!("{url}/latest");
    let out = Command::new("curl")
        .args(["-sS", "--max-time", "30", "-o"])
        .arg(if cfg!(windows) { "NUL" } else { "/dev/null" })
        .args(["-w", "%{redirect_url}", &latest])
        .output()
        .map_err(|e| Error::new("network", format!("查最新版要用 curl，启动不了：{e}")))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return err("network", format!("连不上 {latest}：{}", why.trim()));
    }
    let to = String::from_utf8_lossy(&out.stdout);
    match to.trim().rsplit_once("/tag/v") {
        Some((_, version)) if semver::Version::parse(version).is_ok() => {
            Ok((version.to_owned(), format!("{url}/download")))
        }
        _ => err("network", format!("{latest} 没有指向一个稳定版")),
    }
}

/// aigit 源码仓库里主干现在的提交。
pub struct Trunk {
    /// 前 8 位，和程序自己答的一样长。
    pub commit: String,
    full: String,
    git: git::Git,
}

impl Trunk {
    pub fn find(start: &Path) -> Result<Self> {
        let git = git::Git::discover(start, false)?;
        let Some(full) = git.main_commit()? else {
            return err("no_main", "这个仓库还没有 aigit 主干");
        };
        let script = format!("{full}:release/package.sh");
        if git.run(&["cat-file", "-e", &script])?.code != 0 {
            return err("not_source", "--main 要在 aigit 的源码仓库里用");
        }
        Ok(Self {
            commit: short_id(&full).to_owned(),
            full,
            git,
        })
    }

    /// 从干净的克隆编一个本机用的包，程序种类和装着的一样。克隆和编译缓存留着，下次只编改过的。
    pub fn package(&self, now: &Current) -> Result<PathBuf> {
        if cfg!(windows) {
            return err(
                "platform",
                "Windows 上不能现编。在 Linux 或 WSL 里运行 release/package.sh --dev --target x86_64-pc-windows-gnu，再用 install.ps1 -From 安装",
            );
        }
        let cache = match std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => dir,
            _ => crate::home()?.join(".cache"),
        };
        let repo = self.git.common_dir.to_string_lossy().into_owned();
        let key = aigit_plugin_kit::hash::sha256_hex(repo.as_bytes());
        let cache = cache.join("aigit/upgrade").join(short_id(&key));
        std::fs::create_dir_all(&cache)?;
        let Some(_lock) = fsutil::try_lock_exclusive(&cache.join("lock"))? else {
            return err("busy", "另一个 aigit upgrade --main 正在编译");
        };

        let (src, out) = (cache.join("src"), cache.join("out"));
        eprintln!("用主干 {} 编译，源码在 {}", self.commit, src.display());
        let run = |dir: &Path, args: &[&str]| {
            git::output(git::command(dir).args(args), None)?
                .checked(|| format!("git {}", args.join(" ")))
        };
        if !src.join(".git").exists() {
            let to = src.to_string_lossy();
            run(
                &cache,
                &["clone", "-q", "--shared", "--no-checkout", &repo, &to],
            )?;
        }
        // 版本号按稳定版标签算。提交本身经共享的对象库就看得到。
        run(
            &src,
            &[
                "fetch",
                "-q",
                "--force",
                "origin",
                "refs/tags/*:refs/tags/*",
            ],
        )?;
        run(&src, &["checkout", "-q", "--force", "--detach", &self.full])?;

        if out.exists() {
            std::fs::remove_dir_all(&out)?;
        }
        let mut command = Command::new("bash");
        command
            .current_dir(&src)
            .arg("release/package.sh")
            .args(["--dev", "--out"])
            .arg(&out);
        if cfg!(target_os = "linux") {
            // 只给本机用，不必迁就旧系统，也就不要求装 zig。
            command.arg("--native-glibc");
        }
        for (program, flag) in [
            ("aigit-multi", "--with-multi"),
            ("aigit-readfs", "--with-readfs"),
        ] {
            if now.has(program) {
                command.arg(flag);
            }
        }
        crate::show_progress(&mut command, "打包")?;
        for entry in std::fs::read_dir(&out)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "gz") {
                return Ok(path);
            }
        }
        err("package", format!("{} 里没有打出来的包", out.display()))
    }
}
