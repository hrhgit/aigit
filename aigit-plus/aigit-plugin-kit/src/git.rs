//! 跑 git：找仓库、跑命令、读写配置。各插件在这上面加自己要的查询。

use crate::{Error, Result, err, platform};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 主干：中心自己的引用。
pub const MAIN_REF: &str = "refs/aigit/main";

/// 会让 git 去别处找仓库的环境变量。插件跑 git 时一律去掉，只看给它的目录。
pub const LOCATION_VARS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// 一个仓库：git 的公共目录（配置在这里，各个工作目录共用）和 aigit 的数据目录。
#[derive(Debug, Clone)]
pub struct Git {
    pub common_dir: PathBuf,
    pub data_dir: PathBuf,
    /// 读配置时 git 出错（退出码 2 以上）报的错误码；`None`：当作没有配置。
    /// 默认 `config`，各插件照自己原来的错误码改。
    pub config_error: Option<&'static str>,
}

/// 一条 git 命令的结果。
pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Out {
    /// 标准输出，去掉末尾的空白。
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).trim_end().to_string()
    }

    /// 标准输出里以 NUL 分开的各项（空的不要）。
    pub fn records(&self) -> Vec<String> {
        let records = self.stdout.split(|&b| b == 0).filter(|r| !r.is_empty());
        records
            .map(|r| String::from_utf8_lossy(r).into_owned())
            .collect()
    }

    /// 退出码是 0 时的自己，不然报 `git` 错，说 `what` 失败了。
    pub fn checked(self, what: impl FnOnce() -> String) -> Result<Self> {
        if self.code != 0 {
            return err("git", format!("{} 失败：{}", what(), self.stderr.trim()));
        }
        Ok(self)
    }
}

/// 在 `cwd` 里跑 git，去掉指向别处仓库的环境变量。路径照原样给出，不转义。
pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(platform::git_program());
    cmd.args(["-c", "core.quotePath=false"]).current_dir(cwd);
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// 跑起来等它结束；`input` 写进它的标准输入。
pub fn output(cmd: &mut Command, input: Option<&[u8]>) -> Result<Out> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
    // 另起一个线程写：输入和输出都大时，一边写一边读才不会互相等住。
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        let data = data.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(Out {
        code: out.status.code().unwrap_or(-1),
        stdout: out.stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn discover_common_dir(dir: &Path, keep_env: bool) -> Result<PathBuf> {
    let mut cmd = if keep_env {
        let mut cmd = Command::new(platform::git_program());
        cmd.current_dir(dir);
        cmd
    } else {
        command(dir)
    };
    cmd.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let out = output(&mut cmd, None)?;
    if out.code != 0 {
        let text = format!("{} 不在 git 仓库里：{}", dir.display(), out.stderr.trim());
        return err("not_a_repo", text);
    }
    Ok(PathBuf::from(out.text()))
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cur = path;
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        match cur.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => {
                if let Ok(mut canon) = std::fs::canonicalize(parent) {
                    for part in tail.into_iter().rev() {
                        canon.push(part);
                    }
                    return canon;
                }
                cur = parent;
            }
            _ => break,
        }
    }
    path.to_path_buf()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || normalize_path(a) == normalize_path(b)
}

fn path_within(child: &Path, parent: &Path) -> bool {
    normalize_path(child).starts_with(normalize_path(parent))
}

/// `keep_env == false` 时，环境里的 `AIGIT_DIR` 只在目标就是当前/继承的仓库（或它自己就位于
/// 目标仓库的公共目录下）时生效；`-C <别的仓库>` 不会把外面的 `AIGIT_DIR` 套过去。
fn env_aigit_dir_applies(start: &Path, common_dir: &Path, env_dir: &Path) -> bool {
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    if same_path(start, &cwd) || path_within(env_dir, common_dir) {
        return true;
    }
    discover_common_dir(&cwd, true).is_ok_and(|cwd_common| same_path(common_dir, &cwd_common))
}

fn config_records_from(
    out: Out,
    what: &str,
    config_error: Option<&'static str>,
) -> Result<Vec<String>> {
    match (out.code, config_error) {
        (0, _) => Ok(out.records()),
        (_, Some(code)) if out.code != 1 => {
            let text = format!("读配置 {what} 失败：{}", out.stderr.trim());
            err(code, text)
        }
        _ => Ok(vec![]),
    }
}

fn parse_config_pairs(records: Vec<String>) -> Vec<(String, String)> {
    records
        .into_iter()
        .map(|rec| match rec.split_once('\n') {
            Some((key, val)) => (key.to_string(), val.to_string()),
            None => (rec, String::new()),
        })
        .collect()
}

/// 在 `cwd` 里直接跑一次 `git config --null --get-regexp <regex>`（无需先 `Git::discover`）。
/// 返回 `(键, 值)`（按配置顺序，支持多行值）；无匹配（退出码 1）返回空表；配置错误返回 `Err`。
pub fn config_regexp_in(cwd: &Path, regex: &str) -> Result<Vec<(String, String)>> {
    let mut cmd = command(cwd);
    cmd.args(["config", "--null", "--get-regexp", regex]);
    let out = output(&mut cmd, None)?;
    let records = config_records_from(out, regex, Some("config"))?;
    Ok(parse_config_pairs(records))
}

/// 两个提交（或树）之间变动过的文件路径（不探测重命名，NUL 分隔、原样不转义）。
pub fn diff_names(dir: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let mut cmd = command(dir);
    cmd.args(["diff", "--name-only", "--no-renames", "-z", from, to, "--"]);
    let out = output(&mut cmd, None)?.checked(|| format!("git diff --name-only {from} {to}"))?;
    Ok(out.records())
}

impl Git {
    /// 从 `start` 找仓库。`keep_env`：环境里的 `GIT_DIR` 这类照用（git 叫合并驱动时设了它，
    /// 驱动运行的目录不一定在工作目录里）。数据目录在 `keep_env` 为真、或 `start` 指向当前
    /// 继承的同一个仓库时优先用环境变量 `AIGIT_DIR`，否则用 `<common_dir>/aigit`。
    pub fn discover(start: &Path, keep_env: bool) -> Result<Self> {
        let common_dir = discover_common_dir(start, keep_env)?;
        let data_dir = match std::env::var_os("AIGIT_DIR") {
            Some(v)
                if !v.is_empty()
                    && (keep_env || env_aigit_dir_applies(start, &common_dir, Path::new(&v))) =>
            {
                PathBuf::from(v)
            }
            _ => common_dir.join("aigit"),
        };
        Ok(Self {
            common_dir,
            data_dir,
            config_error: Some("config"),
        })
    }

    /// 在公共目录跑 git 的命令，还没加参数。
    pub fn command(&self) -> Command {
        let mut cmd = command(&self.common_dir);
        cmd.env("GIT_DIR", &self.common_dir);
        cmd
    }

    /// 跑一条 git，退出码交给调用的人看。
    pub fn run(&self, args: &[&str]) -> Result<Out> {
        self.run_input(args, None)
    }

    /// 跑一条 git，`input` 写进它的标准输入。
    pub fn run_input(&self, args: &[&str], input: Option<&[u8]>) -> Result<Out> {
        output(self.command().args(args), input)
    }

    /// 跑一条 git，退出码不是 0 就算出错。
    pub fn checked(&self, args: &[&str]) -> Result<Out> {
        self.run(args)?
            .checked(|| format!("git {}", args.join(" ")))
    }

    /// 跑一条 git，失败就报错，输出去掉末尾的空白。
    pub fn ok(&self, args: &[&str]) -> Result<String> {
        Ok(self.checked(args)?.text())
    }

    /// 认得出就给完整的提交号，不然 `None`。
    pub fn commit(&self, name: &str) -> Result<Option<String>> {
        let name = format!("{name}^{{commit}}");
        let out = self.run(&["rev-parse", "--verify", "--quiet", &name])?;
        let id = out.text();
        Ok((out.code == 0 && !id.is_empty()).then_some(id))
    }

    /// 主干现在的提交；还没有主干时是 `None`。
    pub fn main_commit(&self) -> Result<Option<String>> {
        self.commit(MAIN_REF)
    }

    /// git 配置里的一些值（`--get-all <键>` 或 `--get-regexp <式子>`），没有就是空的。
    fn config_records(&self, args: &[&str]) -> Result<Vec<String>> {
        let out = self.run(&[&["config", "--null"], args].concat())?;
        config_records_from(out, args[1], self.config_error)
    }

    /// 一个配置项的所有值，没有就是空的。
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        self.config_records(&["--get-all", key])
    }

    /// 一个配置项的值（有几个取最后一个），没有就是 `None`。
    pub fn config(&self, key: &str) -> Result<Option<String>> {
        Ok(self.config_all(key)?.pop())
    }

    /// 键合得上式子的配置项：键（小写）和值，按配置里的顺序。
    pub fn config_regexp(&self, regex: &str) -> Result<Vec<(String, String)>> {
        let records = self.config_records(&["--get-regexp", regex])?;
        Ok(parse_config_pairs(records))
    }

    /// 一个是非的配置项，没有时是 `default`；值非法或配置文件损坏（退出码 2 以上）按 `config_error` 报错。
    pub fn config_bool(&self, key: &str, default: bool) -> Result<bool> {
        let out = self.run(&["config", "--type=bool", "--get", key])?;
        match (out.code, self.config_error) {
            (0, _) => Ok(out.text() == "true"),
            (_, Some(code)) if out.code != 1 => {
                err(code, format!("读配置 {key} 失败：{}", out.stderr.trim()))
            }
            _ => Ok(default),
        }
    }

    /// 插件 `name` 登记在 `aigit.onEvent` 里没有。
    pub fn on_event(&self, name: &str) -> Result<bool> {
        let names = self.config_all("aigit.onEvent")?;
        Ok(names.iter().any(|n| n.trim() == name))
    }

    /// 经 `aigit plugin add|remove` 把插件 `name` 登记到 `aigit.onEvent`（`on`）或撤掉，
    /// 给出 `{"ok", "installed", "changed"}`：`changed` 是改没改配置。
    pub fn set_on_event(&self, name: &str, on: bool) -> Result<serde_json::Value> {
        crate::aigit::set_on_event(&self.common_dir, name, on)
    }

    /// 经 `aigit plugin add|remove` 把插件 `name` 登记到这几个点（`--on-event`、
    /// `--pre-land`、`--status`）或撤掉，给出 `{"ok", "installed", "changed"}`。
    pub fn set_points(&self, name: &str, points: &[&str], on: bool) -> Result<serde_json::Value> {
        crate::aigit::set_points(&self.common_dir, name, points, on)
    }
}

#[cfg(test)]
mod tests {
    use super::{Git, command, config_regexp_in, diff_names, output, same_path};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aigit-kit-git-{tag}-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let out = output(command(dir).args(["init", "-q"]), None).unwrap();
        assert_eq!(out.code, 0, "git init failed: {}", out.stderr);
    }

    #[test]
    fn discover_aigit_dir_scoping_rules() {
        const CHILD: &str = "AIGIT_KIT_DISCOVER_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            let repo_a = PathBuf::from(std::env::var_os("AIGIT_KIT_REPO_A").unwrap());
            let repo_b = PathBuf::from(std::env::var_os("AIGIT_KIT_REPO_B").unwrap());
            let custom = PathBuf::from(std::env::var_os("AIGIT_KIT_CUSTOM").unwrap());
            match mode.as_str() {
                "other-repo" => {
                    // cwd is repo_a with AIGIT_DIR=custom; targeting repo_b with keep_env=false
                    // must NOT inherit custom AIGIT_DIR.
                    let g_b = Git::discover(&repo_b, false).unwrap();
                    assert!(
                        same_path(&g_b.data_dir, &repo_b.join(".git").join("aigit")),
                        "expected repo_b default data_dir, got {}",
                        g_b.data_dir.display()
                    );
                    // Targeting repo_a (same repo, including a subdir) DOES inherit AIGIT_DIR.
                    let sub_a = repo_a.join("sub");
                    let g_a = Git::discover(&repo_a, false).unwrap();
                    assert!(same_path(&g_a.data_dir, &custom));
                    let g_sub = Git::discover(&sub_a, false).unwrap();
                    assert!(same_path(&g_sub.data_dir, &custom));
                    // keep_env=true always honors AIGIT_DIR.
                    let g_keep = Git::discover(&repo_b, true).unwrap();
                    assert!(same_path(&g_keep.data_dir, &custom));
                }
                "outside-repo" => {
                    // cwd is non-repo dir with AIGIT_DIR pointing to repo_a; -C repo_b must ignore it.
                    let g_b = Git::discover(&repo_b, false).unwrap();
                    assert!(
                        same_path(&g_b.data_dir, &repo_b.join(".git").join("aigit")),
                        "expected repo_b default data_dir, got {}",
                        g_b.data_dir.display()
                    );
                }
                "inside-target-common" => {
                    // cwd is non-repo dir, but AIGIT_DIR is already inside repo_b/.git -> honor it.
                    let g_b = Git::discover(&repo_b, false).unwrap();
                    assert!(
                        same_path(&g_b.data_dir, &custom),
                        "expected custom inside repo_b/.git, got {}",
                        g_b.data_dir.display()
                    );
                }
                other => panic!("unknown child mode: {other}"),
            }
            return;
        }

        let root = temp_root("discover");
        let repo_a = root.join("repo-a");
        let repo_b = root.join("repo-b");
        let outside = root.join("outside");
        let custom = root.join("custom-aigit");
        init_repo(&repo_a);
        init_repo(&repo_b);
        std::fs::create_dir_all(repo_a.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&custom).unwrap();

        let run_child = |mode: &str, cwd: &Path, aigit_dir: &Path| {
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.args([
                "git::tests::discover_aigit_dir_scoping_rules",
                "--exact",
                "--nocapture",
            ])
            .current_dir(cwd)
            .env(CHILD, mode)
            .env("AIGIT_KIT_REPO_A", &repo_a)
            .env("AIGIT_KIT_REPO_B", &repo_b)
            .env("AIGIT_KIT_CUSTOM", aigit_dir)
            .env("AIGIT_DIR", aigit_dir);
            for var in super::LOCATION_VARS {
                c.env_remove(var);
            }
            let out = c.output().unwrap();
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(out.status.success(), "mode {mode} failed: {text}");
            assert!(text.contains("1 passed"), "mode {mode} did not run: {text}");
        };

        run_child("other-repo", &repo_a, &custom);
        run_child("outside-repo", &outside, &repo_a.join(".git").join("aigit"));
        run_child(
            "inside-target-common",
            &outside,
            &repo_b.join(".git").join("alt-aigit"),
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn config_regexp_in_preserves_multiline_values_and_reports_errors() {
        let root = temp_root("config");
        let repo = root.join("repo");
        init_repo(&repo);

        // No match -> empty Ok.
        let empty = config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap();
        assert!(empty.is_empty());

        // Multiline value + repeated key + valueless boolean key.
        let cfg = repo.join(".git").join("config");
        let mut content = std::fs::read_to_string(&cfg).unwrap();
        content.push_str(
            "\n[aigit-test-kit]\n\tcheck = cargo test\\n--workspace\n\tcheck = npm test\n\tflag\n",
        );
        std::fs::write(&cfg, &content).unwrap();

        let pairs = config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap();
        assert_eq!(
            pairs,
            vec![
                (
                    "aigit-test-kit.check".to_string(),
                    "cargo test\n--workspace".to_string(),
                ),
                ("aigit-test-kit.check".to_string(), "npm test".to_string()),
                ("aigit-test-kit.flag".to_string(), String::new()),
            ]
        );

        // Git::config_regexp matches config_regexp_in.
        let git = Git::discover(&repo, false).unwrap();
        assert_eq!(git.config_regexp(r"^aigit-test-kit\.").unwrap(), pairs);

        // Invalid regex (exit code >= 2) returns Err with code "config".
        let err = config_regexp_in(&repo, "[").unwrap_err();
        assert_eq!(err.code, "config");

        // config_bool: missing -> default, valid -> parsed, invalid bool / corrupt config -> Err("config").
        assert!(git.config_bool("aigit-test-kit.missing", true).unwrap());
        assert!(!git.config_bool("aigit-test-kit.missing", false).unwrap());
        assert!(git.config_bool("aigit-test-kit.flag", false).unwrap());
        let bad_bool = output(
            command(&repo).args(["config", "aigit-test-kit.badbool", "not-a-bool"]),
            None,
        )
        .unwrap();
        assert_eq!(bad_bool.code, 0);
        let err = git.config_bool("aigit-test-kit.badbool", true).unwrap_err();
        assert_eq!(err.code, "config");

        // Corrupt config file (exit code 128) also returns Err with code "config".
        std::fs::write(&cfg, "[broken\n").unwrap();
        let err = config_regexp_in(&repo, r"^aigit-test-kit\.").unwrap_err();
        assert_eq!(err.code, "config");
        let err = git.config_bool("aigit-test-kit.missing", true).unwrap_err();
        assert_eq!(err.code, "config");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_names_lists_changed_files_without_renames_or_quoting() {
        let root = temp_root("diff-names");
        let repo = root.join("repo");
        init_repo(&repo);
        for args in [
            &["config", "user.email", "test@example.com"][..],
            &["config", "user.name", "Test"][..],
        ] {
            assert_eq!(output(command(&repo).args(args), None).unwrap().code, 0);
        }
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join("中文 空格.txt"), "c1\n").unwrap();
        assert_eq!(
            output(command(&repo).args(["add", "."]), None)
                .unwrap()
                .code,
            0
        );
        assert_eq!(
            output(command(&repo).args(["commit", "-qm", "c1"]), None)
                .unwrap()
                .code,
            0
        );
        let c1 = output(command(&repo).args(["rev-parse", "HEAD"]), None)
            .unwrap()
            .text();

        std::fs::remove_file(repo.join("a.txt")).unwrap();
        std::fs::write(repo.join("b.txt"), "one\n").unwrap();
        std::fs::write(repo.join("中文 空格.txt"), "c2\n").unwrap();
        assert_eq!(
            output(command(&repo).args(["add", "-A"]), None)
                .unwrap()
                .code,
            0
        );
        assert_eq!(
            output(command(&repo).args(["commit", "-qm", "c2"]), None)
                .unwrap()
                .code,
            0
        );
        let c2 = output(command(&repo).args(["rev-parse", "HEAD"]), None)
            .unwrap()
            .text();

        let mut names = diff_names(&repo, &c1, &c2).unwrap();
        names.sort();
        assert_eq!(names, vec!["a.txt", "b.txt", "中文 空格.txt"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
