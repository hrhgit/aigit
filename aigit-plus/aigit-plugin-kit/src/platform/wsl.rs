//! Windows 和 WSL 发行版之间的路径对应，以及从 Windows 运行发行版里的程序。

use std::process::Command;

/// 当前是否运行在 WSL 里。别的系统没有 `/proc/version`，读不到就不是。
pub fn is_wsl() -> bool {
    std::fs::read_to_string("/proc/version").is_ok_and(|text| is_wsl_version(&text))
}

fn is_wsl_version(text: &str) -> bool {
    text.to_ascii_lowercase().contains("microsoft")
}

/// WSL 共享目录里的一个位置：发行版名和其中的 Linux 绝对路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslShare {
    pub distro: String,
    pub path: String,
}

/// 认出 `\\wsl.localhost\<发行版>\…` 和 `\\wsl$\<发行版>\…`（正斜杠、`\\?\UNC\` 写法同样认）。
pub fn wsl_share(text: &str) -> Option<WslShare> {
    let text = super::normalize_windows_verbatim(text);
    let (host, rest) = text.strip_prefix("//")?.split_once('/')?;
    if !["wsl.localhost", "wsl$"]
        .iter()
        .any(|name| host.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let (distro, path) = rest.split_once('/').unwrap_or((rest, ""));
    (!distro.is_empty()).then(|| WslShare {
        distro: distro.into(),
        path: format!("/{path}"),
    })
}

/// Windows 路径在发行版 `distro` 里的写法：它自己的共享目录去掉前缀，盘符换成 `/mnt/<盘>`。
/// 其余写法（相对路径、Linux 路径、别的发行版）返回 `None`。
pub fn path_in_wsl(text: &str, distro: &str) -> Option<String> {
    if let Some(share) = wsl_share(text) {
        return share
            .distro
            .eq_ignore_ascii_case(distro)
            .then_some(share.path);
    }
    let text = super::normalize_windows_verbatim(text);
    let (drive, rest) = text.split_once(":/")?;
    (drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
        .then(|| format!("/mnt/{}/{rest}", drive.to_ascii_lowercase()))
}

/// 在发行版的 `share.path` 目录里直接运行程序（不经登录 shell）。程序和参数由调用方接着加。
/// 找不到 `wsl.exe` 时返回 `None`。
pub fn wsl_command(share: &WslShare) -> Option<Command> {
    let mut cmd = Command::new(super::on_path("wsl.exe")?);
    cmd.args(["-d", &share.distro, "--cd", &share.path, "--exec"]);
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_is_recognized_by_kernel_version() {
        assert!(is_wsl_version(
            "Linux version 6.18.58.1-microsoft-standard-WSL2"
        ));
        assert!(is_wsl_version("Linux version 5.15.0-Microsoft"));
        assert!(!is_wsl_version("Linux version 6.8.0-generic"));
    }

    #[test]
    fn share_spellings_name_the_same_place() {
        for text in [
            r"\\wsl.localhost\Ubuntu-24.04\srv\my repo",
            r"\\WSL$\Ubuntu-24.04\srv\my repo",
            r"\\?\UNC\wsl.localhost\Ubuntu-24.04\srv\my repo",
            "//wsl.localhost/Ubuntu-24.04/srv/my repo",
        ] {
            let share = wsl_share(text).expect(text);
            assert_eq!(share.distro, "Ubuntu-24.04", "{text}");
            assert_eq!(share.path, "/srv/my repo", "{text}");
        }
        assert_eq!(wsl_share(r"\\wsl$\Ubuntu").unwrap().path, "/");
        for text in [
            r"C:\Users\u\repo",
            r"\\server\share\repo",
            r"\\wsl.localhost",
            r"\\wsl.localhost\",
            "/srv/repo",
            "src/lib.rs",
        ] {
            assert_eq!(wsl_share(text), None, "{text}");
        }
    }

    #[test]
    fn paths_map_only_when_the_distro_can_see_them() {
        let map = |text| path_in_wsl(text, "ubuntu-24.04");
        assert_eq!(
            map(r"\\wsl.localhost\Ubuntu-24.04\srv\a.rs").as_deref(),
            Some("/srv/a.rs")
        );
        assert_eq!(
            map(r"C:\Users\u\.claude\x.jsonl").as_deref(),
            Some("/mnt/c/Users/u/.claude/x.jsonl")
        );
        assert_eq!(map(r"\\?\D:\x").as_deref(), Some("/mnt/d/x"));
        for text in [r"\\wsl$\Debian\srv\a.rs", "/srv/a.rs", "src/a.rs", "a:b"] {
            assert_eq!(map(text), None, "{text}");
        }
    }
}
