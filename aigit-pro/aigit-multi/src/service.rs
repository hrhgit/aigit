//! 登录时由系统拉起同一个 run。暂停、卸载、并发启动仍由本机的登记、paused 和 daemon.lock 决定。
use crate::{Error, Repo, Result, err};
use aigit_plugin_kit::{fsutil, platform, util::fnv1a64};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const KEY: &str = "aigit-multi.service";

fn run(command: &mut Command) -> Result<()> {
    let output = command.output().map_err(|e| {
        Error::new(
            "service",
            format!("启动 {:?} 失败：{e}", command.get_program()),
        )
    })?;
    if !output.status.success() {
        return err(
            "service",
            format!(
                "{:?} 失败：{}",
                command.get_program(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        );
    }
    Ok(())
}

fn label(repo: &Repo) -> String {
    format!(
        "aigit-multi-{:016x}",
        fnv1a64(repo.common_dir.to_string_lossy().as_bytes())
    )
}

fn systemd_arg(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

fn unit(program: &str, dir: &str) -> String {
    let exe = systemd_arg(program);
    let cwd = systemd_arg(dir);
    format!(
        "[Unit]\nDescription=aigit multi\n\n[Service]\nType=exec\nExecStart=:{exe} -C {cwd} run --login\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
    )
}

fn plist(label: &str, program: &str, dir: &str) -> String {
    fn xml(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    let exe = xml(program);
    let cwd = xml(dir);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>
<string>{exe}</string><string>-C</string><string>{cwd}</string>
<string>run</string><string>--login</string>
</array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
    )
}

fn file_and_contents(repo: &Repo, prog: &Path) -> Result<(PathBuf, String)> {
    let dir = repo.common_dir.to_string_lossy();
    let p = prog.to_string_lossy();
    let label = label(repo);
    let home = platform::home_dir().ok_or_else(|| Error::new("service", "找不到用户目录"))?;
    match std::env::consts::OS {
        "linux" => {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"));
            Ok((
                base.join("systemd/user").join(format!("{label}.service")),
                unit(&p, &dir),
            ))
        }
        "macos" => Ok((
            home.join("Library/LaunchAgents")
                .join(format!("{label}.plist")),
            plist(&label, &p, &dir),
        )),
        _ => err("service", "本系统没有可用的用户服务管理器"),
    }
}

fn fingerprint(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a64(bytes))
}

fn managed_file(repo: &Repo, remove: bool) -> Result<bool> {
    let program = platform::invoked_exe()?;
    let (path, contents) = file_and_contents(repo, &program)?;
    let saved = repo.config_local(KEY)?;
    let current = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Some(fs::read(&path)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Ok(_) => return err("service", format!("{} 不是普通的服务文件", path.display())),
        Err(e) => return Err(e.into()),
    };
    let new = contents.as_bytes();
    if let Some(bytes) = &current
        && bytes != new
        && saved.as_ref() != Some(&fingerprint(bytes))
    {
        return err(
            "service",
            format!("{} 已由用户编辑，保留原文件，请核对后重跑", path.display()),
        );
    }
    let linux = cfg!(target_os = "linux");
    let name = format!("{}.service", label(repo));
    if remove {
        if linux {
            run(Command::new("systemctl").args(["--user", "disable", &name]))?;
        }
        if current.is_some() {
            fs::remove_file(&path)?;
        }
        return repo.unset_local_config(KEY);
    }
    let changed = current.as_deref() != Some(new) || saved.as_ref() != Some(&fingerprint(new));
    if changed {
        fs::create_dir_all(path.parent().unwrap())?;
        fsutil::write_atomic(&path, new, false, false)?;
    }
    if linux {
        run(Command::new("systemctl").args(["--user", "enable", &name]))?;
    }
    if changed {
        repo.set_local_config(KEY, &fingerprint(new))?;
    }
    Ok(changed)
}

fn windows_task(repo: &Repo, remove: bool) -> Result<bool> {
    let exe = platform::invoked_exe()?;
    let previous = repo.config_local(KEY)?;
    let key = fingerprint(format!("{}\n{}", exe.display(), repo.common_dir.display()).as_bytes());
    let script = r#"
$ErrorActionPreference = 'Stop'
$name = $env:AIGIT_TASK_NAME
$owner = 'aigit-multi ' + $env:AIGIT_TASK_KEY
$existing = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
if ($existing -and $existing.Description -ne $owner -and $existing.Description -ne ('aigit-multi ' + $env:AIGIT_TASK_PREVIOUS)) {
    throw "Scheduled task $name already exists"
}
if ($env:AIGIT_TASK_REMOVE -eq '1') {
    if ($existing) { Unregister-ScheduledTask -TaskName $name -Confirm:$false }
} else {
    $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $action = New-ScheduledTaskAction -Execute $env:AIGIT_TASK_PROGRAM -WorkingDirectory $env:AIGIT_TASK_DIR -Argument 'run --login'
    $options = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $name -Description $owner -Trigger $trigger -Action $action -Settings $options -User $user -Force | Out-Null
}
"#;
    run(Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("AIGIT_TASK_NAME", label(repo))
        .env("AIGIT_TASK_KEY", &key)
        .env("AIGIT_TASK_PREVIOUS", previous.as_deref().unwrap_or(""))
        .env("AIGIT_TASK_REMOVE", if remove { "1" } else { "0" })
        .env("AIGIT_TASK_DIR", &repo.common_dir)
        .env("AIGIT_TASK_PROGRAM", exe))?;
    if remove {
        return repo.unset_local_config(KEY);
    }
    repo.set_local_config(KEY, &key)?;
    Ok(previous.as_ref() != Some(&key))
}

pub(crate) fn configure(repo: &Repo, remove: bool) -> Result<bool> {
    if cfg!(windows) {
        windows_task(repo, remove)
    } else {
        managed_file(repo, remove)
    }
}
