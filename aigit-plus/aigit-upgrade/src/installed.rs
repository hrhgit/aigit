//! 本机装着的 aigit：装在哪、现在是哪一版、怎么调它带的安装脚本。
use aigit_plugin_kit::{Error, Result, err, platform};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Installed {
    root: PathBuf,
}

pub struct Current {
    /// 安装目录的名字，和发行包的版本号相同。
    pub version: String,
    /// 程序自己答的提交号，前 8 位。
    pub commit: String,
    bin: PathBuf,
}

impl Current {
    pub fn name(&self) -> String {
        format!("{}（{}）", self.version, self.commit)
    }

    pub fn to_json(&self) -> Value {
        json!({"version":self.version,"commit":self.commit})
    }

    pub fn has(&self, program: &str) -> bool {
        self.bin
            .join(format!("{program}{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    }
}

/// 解开链接后的路径，Windows 上去掉别的程序不认的 `\\?\` 开头。
pub fn real_path(path: &Path) -> Result<PathBuf> {
    let real = path
        .canonicalize()
        .map_err(|e| Error::new("path", format!("读不到 {}：{e}", path.display())))?;
    let text = platform::normalize_windows_verbatim(&real.to_string_lossy());
    Ok(PathBuf::from(text))
}

impl Installed {
    /// 先看 `AIGIT_INSTALL_ROOT`，再看本程序是不是装在某个安装目录里，最后是默认位置。
    pub fn find() -> Result<Self> {
        let given = std::env::var_os("AIGIT_INSTALL_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let own = || {
            let root = crate::own_dir().ok()?.parent()?.parent()?.to_path_buf();
            root.join("current/bin").is_dir().then_some(root)
        };
        let root = match given.or_else(own) {
            Some(root) => root,
            None => crate::home()?.join(".local/aigit"),
        };
        if !root.join("current/bin").is_dir() {
            return err(
                "not_installed",
                format!(
                    "{} 里没有装好的 aigit，第一次安装见 docs/release.md",
                    root.display()
                ),
            );
        }
        Ok(Self { root })
    }

    pub fn current(&self) -> Result<Current> {
        let dir = real_path(&self.root.join("current"))?;
        let bin = dir.join("bin");
        let program = bin.join(format!("aigit{}", std::env::consts::EXE_SUFFIX));
        let out = Command::new(&program)
            .args(["--version", "--json"])
            .output()
            .map_err(|e| Error::new("aigit", format!("运行不了 {}：{e}", program.display())))?;
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        let (Some(version), Some(commit)) = (
            dir.file_name().map(|n| n.to_string_lossy().into_owned()),
            answer["commit"].as_str().map(str::to_owned),
        ) else {
            return err("aigit", format!("{} 答不出版本", program.display()));
        };
        Ok(Current {
            version,
            commit,
            bin,
        })
    }

    /// 参数照 `install.sh` 的写法给，Windows 上换成 `install.ps1` 的。
    pub fn run_script(&self, args: &[String]) -> Result<()> {
        let current = self.root.join("current");
        let mut args = args.to_vec();
        args.extend([
            "--install-dir".into(),
            self.root.to_string_lossy().into_owned(),
            "--no-modify-path".into(),
        ]);
        let (mut command, script) = if cfg!(windows) {
            let mut command = Command::new("powershell");
            // 从 PowerShell 7 里运行时会继承它的模块路径，自带的 5.1 就找不到 Get-FileHash。
            command.env_remove("PSModulePath").args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ]);
            for arg in &mut args {
                if let Some(name) = arg.strip_prefix("--") {
                    *arg = format!("-{}", name.replace('-', ""));
                }
            }
            (command, current.join("install.ps1"))
        } else {
            (Command::new("sh"), current.join("install.sh"))
        };
        if !script.is_file() {
            return err(
                "script",
                format!(
                    "装着的这一版没带安装脚本（{}），请照 docs/release.md 手动安装一次",
                    script.display()
                ),
            );
        }
        // 来源全由参数给，不受安装脚本自己认的环境变量影响。
        command
            .arg(script)
            .args(args)
            .env_remove("AIGIT_RELEASE_URL");
        crate::show_progress(&mut command, "安装")
    }
}
