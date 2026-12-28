//! 由系统在登录时和退出后重新调用同一个入口。
use crate::{Error, Result, err, fsutil, git::Git, platform, util::fnv1a64};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Service<'a> {
    repo: &'a Git,
    key: String,
    label: String,
    args: &'a str,
}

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

fn systemd_arg(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

fn unit(program: &str, dir: &str, args: &str) -> String {
    let exe = systemd_arg(program);
    let cwd = systemd_arg(dir);
    format!(
        "[Unit]\nDescription=aigit background work\n\n[Service]\nType=exec\nKillMode=process\nExecStart=:{exe} -C {cwd} {args}\n"
    )
}

fn plist(label: &str, program: &str, dir: &str, args: &str) -> String {
    fn xml(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    let exe = xml(program);
    let cwd = xml(dir);
    let args = args
        .split_whitespace()
        .map(|s| format!("<string>{}</string>", xml(s)))
        .collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>
<string>{exe}</string><string>-C</string><string>{cwd}</string>
{args}
</array>
<key>AbandonProcessGroup</key><true/>
<key>RunAtLoad</key><true/>
<key>StartInterval</key><integer>60</integer>
</dict></plist>
"#
    )
}

fn file_and_contents(service: &Service, prog: &Path) -> Result<(PathBuf, String)> {
    let dir = service.repo.common_dir.to_string_lossy();
    let p = prog.to_string_lossy();
    let label = &service.label;
    let home = platform::home_dir().ok_or_else(|| Error::new("service", "找不到用户目录"))?;
    match std::env::consts::OS {
        "linux" => {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"));
            Ok((
                base.join("systemd/user").join(format!("{label}.service")),
                unit(&p, &dir, service.args),
            ))
        }
        "macos" => Ok((
            home.join("Library/LaunchAgents")
                .join(format!("{label}.plist")),
            plist(label, &p, &dir, service.args),
        )),
        _ => err("service", "本系统没有可用的用户服务管理器"),
    }
}

fn fingerprint(bytes: &[u8]) -> String {
    format!("{:016x}", fnv1a64(bytes))
}

fn managed_file(service: &Service, remove: bool) -> Result<bool> {
    let repo = service.repo;
    let program = platform::plugin_launcher().unwrap_or(platform::invoked_exe()?);
    let (path, contents) = file_and_contents(service, &program)?;
    let mut files = vec![(path.clone(), contents)];
    let linux = cfg!(target_os = "linux");
    if linux {
        files.push((path.with_extension("timer"),
            "[Timer]\nOnActiveSec=1s\nOnUnitInactiveSec=60s\nAccuracySec=1s\n\n[Install]\nWantedBy=timers.target\n".into()));
    }
    // 先核对整组文件，避免已经改了一个才发现另一个被用户编辑。
    let mut changed = false;
    let mut fingerprints = Vec::new();
    let saved = repo.config_local(&service.key)?.unwrap_or_default();
    for (index, (path, contents)) in files.iter().enumerate() {
        let bytes = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => Some(fs::read(path)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Ok(_) => return err("service", format!("{} 不是普通的服务文件", path.display())),
            Err(e) => return Err(e.into()),
        };
        let new = contents.as_bytes();
        if let Some(bytes) = &bytes
            && bytes != new
            && saved.split(':').nth(index) != Some(&fingerprint(bytes))
        {
            return err(
                "service",
                format!("{} 已由用户编辑，保留原文件，请核对后重跑", path.display()),
            );
        }
        changed |= bytes.as_deref() != Some(new);
        fingerprints.push(fingerprint(new));
    }
    let name = format!("{}.timer", service.label);
    if remove {
        if linux && path.with_extension("timer").exists() {
            run(Command::new("systemctl").args(["--user", "disable", "--now", &name]))?;
        } else if linux && path.exists() && !saved.is_empty() && !saved.contains(':') {
            run(Command::new("systemctl").args([
                "--user",
                "disable",
                &format!("{}.service", service.label),
            ]))?;
        }
        for (path, _) in files {
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        return repo.unset_local_config(&service.key);
    }
    let fingerprint = fingerprints.join(":");
    if changed {
        fs::create_dir_all(path.parent().unwrap())?;
        for (path, contents) in files {
            fsutil::write_atomic(&path, contents.as_bytes(), false, false)?;
        }
    }
    if linux {
        if !saved.is_empty() && !saved.contains(':') {
            run(Command::new("systemctl").args([
                "--user",
                "disable",
                &format!("{}.service", service.label),
            ]))?;
        }
        run(Command::new("systemctl").args(["--user", "enable", "--now", &name]))?;
    }
    if saved != fingerprint {
        repo.set_local_config(&service.key, &fingerprint)?;
        changed = true;
    }
    Ok(changed)
}

fn windows_task(service: &Service, remove: bool) -> Result<bool> {
    let repo = service.repo;
    let exe = platform::plugin_launcher().unwrap_or(platform::invoked_exe()?);
    let previous = repo.config_local(&service.key)?;
    let key = fingerprint(
        format!(
            "{}\n{}\n{}\n60",
            exe.display(),
            repo.common_dir.display(),
            service.args
        )
        .as_bytes(),
    );
    let script = r#"
$ErrorActionPreference = 'Stop'
$name = $env:AIGIT_TASK_NAME
$owner = $env:AIGIT_TASK_PLUGIN + ' ' + $env:AIGIT_TASK_KEY
$existing = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
if ($existing -and $existing.Description -ne $owner -and $existing.Description -ne ($env:AIGIT_TASK_PLUGIN + ' ' + $env:AIGIT_TASK_PREVIOUS)) {
    throw "Scheduled task $name already exists"
}
if ($env:AIGIT_TASK_REMOVE -eq '1') {
    if ($existing) { Unregister-ScheduledTask -TaskName $name -Confirm:$false }
} else {
    $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $periodic = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 1)
    $action = New-ScheduledTaskAction -Execute $env:AIGIT_TASK_PROGRAM -WorkingDirectory $env:AIGIT_TASK_DIR -Argument $env:AIGIT_TASK_ARGS
    $options = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $name -Description $owner -Trigger @($trigger, $periodic) -Action $action -Settings $options -User $user -Force | Out-Null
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
        .env("AIGIT_TASK_NAME", &service.label)
        .env("AIGIT_TASK_ARGS", service.args)
        .env(
            "AIGIT_TASK_PLUGIN",
            service.label.rsplit_once('-').unwrap().0,
        )
        .env("AIGIT_TASK_KEY", &key)
        .env("AIGIT_TASK_PREVIOUS", previous.as_deref().unwrap_or(""))
        .env("AIGIT_TASK_REMOVE", if remove { "1" } else { "0" })
        .env("AIGIT_TASK_DIR", &repo.common_dir)
        .env("AIGIT_TASK_PROGRAM", exe))?;
    if remove {
        return repo.unset_local_config(&service.key);
    }
    repo.set_local_config(&service.key, &key)?;
    Ok(previous.as_ref() != Some(&key))
}

pub fn configure(repo: &Git, plugin: &str, args: &str, remove: bool) -> Result<bool> {
    let hash = fnv1a64(repo.common_dir.to_string_lossy().as_bytes());
    let service = Service {
        repo,
        args,
        key: format!("aigit-{plugin}.service"),
        label: format!("aigit-{plugin}-{hash:016x}"),
    };
    if cfg!(windows) {
        windows_task(&service, remove)
    } else {
        managed_file(&service, remove)
    }
}
