use crate::{Repo, Result, config::Config, err};
use aigit_plugin_kit::platform;
use std::path::PathBuf;
use std::process::Command;

pub(super) struct Transport {
    pub command: Command,
    pub socket: Option<PathBuf>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(path) = &self.socket {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Transport {
    pub fn new(repo: &Repo, cfg: &Config, remote: &str) -> Result<Self> {
        if let Some(script) = &cfg.wait_command {
            let mut command = platform::shell_command(script, &[]);
            command.env("AIGIT_MULTI_REMOTE", remote);
            return Ok(Self {
                command,
                socket: None,
            });
        }
        let url = repo.ok(&["remote", "get-url", remote])?;
        if crate::config::is_github_url(&url) {
            return err("notify_unsupported", "这个远端使用 Git 轮询");
        }
        if let Some((host, path, port)) = ssh_target(&url) {
            let mut args = vec![
                "-T".into(),
                "-o".into(),
                "BatchMode=yes".into(),
                "-o".into(),
                "ServerAliveInterval=15".into(),
            ];
            if cfg.remote_timeout != 0 {
                args.extend([
                    "-o".into(),
                    format!("ConnectTimeout={}", cfg.remote_timeout),
                ]);
            }
            if let Some(port) = port {
                args.extend(["-p".into(), port.to_string()]);
            }
            let script = std::env::var("GIT_SSH_COMMAND")
                .ok()
                .or(repo.config("core.sshCommand")?);
            let program = std::env::var_os("GIT_SSH");
            let mut socket = None;
            if cfg!(unix)
                && script.is_none()
                && program.is_none()
                && cfg.remote.as_deref() == Some(remote)
                && repo.ok(&["remote", "get-url", "--push", "--all", remote])? == url
            {
                // 短路径供 macOS 使用。只让等待进程当主连接，退出时一并回收。
                let path = aigit_plugin_kit::fsutil::temp_path(&PathBuf::from("/tmp/aigit-ssh"));
                args.extend([
                    "-o".into(),
                    "ControlMaster=yes".into(),
                    "-o".into(),
                    "ControlPersist=no".into(),
                    "-S".into(),
                    path.to_string_lossy().into_owned(),
                ]);
                socket = Some(path);
            }
            let path = path.replace('\'', "'\\''");
            args.extend([
                "--".into(),
                host.into(),
                format!("aigit-multi wait --connected -- '{path}'"),
            ]);
            let command = match script {
                Some(script) => platform::shell_command(
                    &script,
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                ),
                None => {
                    let mut cmd = Command::new(program.unwrap_or_else(|| "ssh".into()));
                    cmd.args(args);
                    cmd
                }
            };
            return Ok(Self { command, socket });
        }
        let path = url.strip_prefix("file://").unwrap_or(&url);
        if path.contains("://") {
            return err("notify_unsupported", "远端没有订阅入口");
        }
        let mut command = Command::new(platform::invoked_exe()?);
        command.args(["wait", "--connected", "--", path]);
        Ok(Self {
            command,
            socket: None,
        })
    }
}

fn ssh_target(url: &str) -> Option<(&str, &str, Option<u16>)> {
    if let Some(address) = url.strip_prefix("ssh://") {
        let split = address.find('/')?;
        let (authority, path) = address.split_at(split);
        let (name, port) = match authority.rsplit_once(':') {
            Some((name, port)) if !port.contains(']') => (name, Some(port.parse().ok()?)),
            _ => (authority, None),
        };
        return Some((name, path, port));
    }
    let (name, path) = url.split_once(':')?;
    (name.len() > 1 && !name.contains(['/', '\\']) && !path.starts_with("//"))
        .then_some((name, path, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_urls_keep_original_path_and_user() {
        assert_eq!(
            ssh_target("u@work:src/my project.git"),
            Some(("u@work", "src/my project.git", None))
        );
        assert_eq!(
            ssh_target("ssh://u@work:2201/src/my.git"),
            Some(("u@work", "/src/my.git", Some(2201)))
        );
        assert_eq!(ssh_target("https://host/a"), None);
        assert_eq!(ssh_target("D:/temp/test.git"), None);
    }
}
