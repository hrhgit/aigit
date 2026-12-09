//! 跑 git：找仓库、跑命令、读写配置。各插件在这上面加自己要的查询。

use crate::{Error, Result, err, platform};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 主干：中心自己的引用。
pub const MAIN_REF: &str = "refs/aigit/main";

/// 会让 git 去别处找仓库的环境变量（与内核及 `docs/plugins/environment.md` 同一份 7 项清单）。
/// 插件跑 git 时一律去掉，只看给它的目录。
pub const LOCATION_VARS: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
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

/// 在 `cwd` 里跑 git，去掉指向别处仓库的环境变量和 `AIGIT_DIR`。
/// 路径照原样给出不转义；忽略 `git replace` 对象（与内核口径一致，防缓存污染）且禁用交互提示。
pub fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(platform::git_program());
    cmd.args(["-c", "core.quotePath=false"]).current_dir(cwd);
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd.env_remove("AIGIT_DIR")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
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
        cmd.current_dir(dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1");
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
    /// 从 `start` 找仓库。`keep_env`：环境里的 `GIT_DIR` 这类照用（git 叫合并驱动、或内核叫
    /// `pre-land` 时设了它，运行的目录不一定在工作目录里）。数据目录固定为 `<common_dir>/aigit`
    /// （与内核一致，`AIGIT_DIR` 仅是内核传给脚本 hook 的只读提示，不作覆盖开关）。
    pub fn discover(start: &Path, keep_env: bool) -> Result<Self> {
        let common_dir = discover_common_dir(start, keep_env)?;
        let data_dir = common_dir.join("aigit");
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
    use super::{Git, LOCATION_VARS, command, config_regexp_in, diff_names, output};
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
    fn discover_always_uses_common_aigit_dir_regardless_of_aigit_dir_env() {
        const CHILD: &str = "AIGIT_KIT_DISCOVER_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            let repo_a = PathBuf::from(std::env::var_os("AIGIT_KIT_REPO_A").unwrap());
            let repo_b = PathBuf::from(std::env::var_os("AIGIT_KIT_REPO_B").unwrap());
            let expected_a = std::fs::canonicalize(repo_a.join(".git"))
                .unwrap()
                .join("aigit");
            let expected_b = std::fs::canonicalize(repo_b.join(".git"))
                .unwrap()
                .join("aigit");
            match mode.as_str() {
                "same-and-other" => {
                    for (target, keep, want) in [
                        (&repo_a, false, &expected_a),
                        (&repo_a.join("sub"), false, &expected_a),
                        (&repo_b, false, &expected_b),
                        (&repo_b, true, &expected_b),
                    ] {
                        let g = Git::discover(target, keep).unwrap();
                        assert_eq!(
                            std::fs::canonicalize(&g.common_dir).unwrap().join("aigit"),
                            *want
                        );
                        assert_eq!(
                            g.data_dir,
                            g.common_dir.join("aigit"),
                            "target={} keep={keep} must always resolve to <common_dir>/aigit",
                            target.display()
                        );
                    }
                }
                "inside-target-common" => {
                    let g_b = Git::discover(&repo_b, false).unwrap();
                    assert_eq!(g_b.data_dir, g_b.common_dir.join("aigit"));
                    assert_eq!(
                        std::fs::canonicalize(&g_b.common_dir)
                            .unwrap()
                            .join("aigit"),
                        expected_b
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
                "git::tests::discover_always_uses_common_aigit_dir_regardless_of_aigit_dir_env",
                "--exact",
                "--nocapture",
            ])
            .current_dir(cwd)
            .env(CHILD, mode)
            .env("AIGIT_KIT_REPO_A", &repo_a)
            .env("AIGIT_KIT_REPO_B", &repo_b)
            .env("AIGIT_DIR", aigit_dir);
            for var in LOCATION_VARS {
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

        run_child("same-and-other", &repo_a, &custom);
        run_child(
            "inside-target-common",
            &outside,
            &repo_b.join(".git").join("alt-aigit"),
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn command_ignores_git_replace_objects_and_clears_location_vars() {
        let root = temp_root("replace");
        let repo = root.join("repo");
        init_repo(&repo);
        let real_blob = output(
            command(&repo).args(["hash-object", "-w", "--stdin"]),
            Some(b"real\n"),
        )
        .unwrap()
        .checked(|| "hash-object real".into())
        .unwrap()
        .text();
        let fake_blob = output(
            command(&repo).args(["hash-object", "-w", "--stdin"]),
            Some(b"fake\n"),
        )
        .unwrap()
        .checked(|| "hash-object fake".into())
        .unwrap()
        .text();
        // Set up a `git replace` mapping real_blob -> fake_blob.
        let mut raw_replace = Command::new(crate::platform::git_program());
        raw_replace
            .current_dir(&repo)
            .args(["replace", &real_blob, &fake_blob]);
        for var in LOCATION_VARS {
            raw_replace.env_remove(var);
        }
        assert!(raw_replace.status().unwrap().success());

        // `kit::git::command` must set GIT_NO_REPLACE_OBJECTS=1 and read the real blob.
        let got = output(command(&repo).args(["cat-file", "blob", &real_blob]), None)
            .unwrap()
            .checked(|| "cat-file".into())
            .unwrap()
            .text();
        assert_eq!(got, "real");

        let cmd = command(&repo);
        let envs: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs.contains(&("GIT_NO_REPLACE_OBJECTS".into(), Some("1".into()))));
        assert!(envs.contains(&("GIT_TERMINAL_PROMPT".into(), Some("0".into()))));
        assert!(envs.contains(&("AIGIT_DIR".into(), None)));
        for var in LOCATION_VARS {
            assert!(envs.contains(&(var.into(), None)), "missing strip of {var}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn env_cleanup_lists_match_documented_single_source() {
        let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/plugins/environment.md");
        let text = std::fs::read_to_string(&doc)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", doc.display()));
        let extract = |prefix: &str| -> Vec<String> {
            let line = text
                .lines()
                .find(|l| l.starts_with(prefix))
                .unwrap_or_else(|| {
                    panic!("missing line starting with {prefix:?} in {}", doc.display())
                });
            let after = line.split_once('：').expect("colon").1;
            let list_part = after.split('。').next().unwrap_or(after);
            list_part
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_string)
                .collect()
        };
        let doc_git = extract("- **指路的 git 变量");
        let code_git: Vec<String> = LOCATION_VARS.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(
            code_git, doc_git,
            "LOCATION_VARS drifted from environment.md"
        );

        let doc_hook = extract("- **hook 与隔离上下文变量");
        let code_hook: Vec<String> = crate::aigit::HOOK_ENV_VARS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            code_hook, doc_hook,
            "HOOK_ENV_VARS drifted from environment.md"
        );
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
