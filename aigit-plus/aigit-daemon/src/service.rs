//! 登录时由系统启动底座，退出了再叫起来。每个用户只登记一份，和仓库无关。
use crate::service_error;
use aigit_plugin_kit::{Result, fsutil, platform};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "aigit-daemon";

fn run(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let out = command
        .output()
        .map_err(|e| service_error(format!("启动 {program} 失败：{e}")))?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    Err(service_error(format!("{program} 失败：{}", text.trim())))
}

/// 这里登记不了登录服务的原因。登记得了时答 `None`。
pub fn unsupported() -> Option<&'static str> {
    if std::env::var_os("AIGIT_NO_SERVICE").is_some_and(|v| v == "1") {
        return Some("设了 AIGIT_NO_SERVICE=1，不登记登录服务");
    }
    (cfg!(target_os = "linux") && systemctl(&["show-environment"]).is_err())
        .then_some("这里没有可用的 systemd 用户服务，后台底座装不上。中断的工作要手动接着做")
}

/// 登记过登录服务，服务文件也还在。
pub fn installed(home: &Path) -> bool {
    home.join("service").is_file() && (cfg!(windows) || file().is_ok_and(|file| file.is_file()))
}

fn systemctl(args: &[&str]) -> Result<()> {
    run(Command::new("systemctl").arg("--user").args(args))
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

/// 系统起的程序只有很短的 PATH，找不到用户装的 codex、cargo，所以把登记时的带上。
fn unit(program: &str, path: &str) -> String {
    let (exe, path) = (systemd_arg(program), systemd_arg(&format!("PATH={path}")));
    format!(
        "[Unit]\nDescription=aigit background work\n\n\
         [Service]\nType=exec\nKillMode=process\nEnvironment={path}\n\
         ExecStart=:{exe} run\nRestart=always\nRestartSec=60\n\n\
         [Install]\nWantedBy=default.target\n"
    )
}

fn plist(program: &str, path: &str) -> String {
    let xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let (exe, path) = (xml(program), xml(path));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>{NAME}</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>run</string></array>
<key>EnvironmentVariables</key><dict><key>PATH</key><string>{path}</string></dict>
<key>AbandonProcessGroup</key><true/>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
<key>ThrottleInterval</key><integer>60</integer>
</dict></plist>
"#
    )
}

fn file() -> Result<PathBuf> {
    let user = || platform::home_dir().ok_or_else(|| service_error("找不到用户目录"));
    if cfg!(target_os = "macos") {
        return Ok(user()?.join(format!("Library/LaunchAgents/{NAME}.plist")));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map_or_else(|| user().map(|h| h.join(".config")), Ok)?;
    Ok(base.join(format!("systemd/user/{NAME}.service")))
}

/// 现在的服务文件。和上次写的不一样就是用户改过，不动它。
fn current(file: &Path, copy: &Path) -> Result<Option<Vec<u8>>> {
    let found = match fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if fs::read(copy).ok().as_ref() != Some(&found) {
        return Err(service_error(format!(
            "{} 已由用户编辑，保留原文件，请核对后重跑",
            file.display()
        )));
    }
    Ok(Some(found))
}

pub fn install(home: &Path) -> Result<bool> {
    fs::create_dir_all(home)?;
    let program = platform::plugin_launcher().unwrap_or(platform::invoked_exe()?);
    let program = program.to_string_lossy();
    let copy = home.join("service");
    if cfg!(windows) {
        let changed = fs::read(&copy).ok().as_deref() != Some(program.as_bytes());
        windows_task(&program, false)?;
        fsutil::write_atomic(&copy, program.as_bytes(), false, false)?;
        return Ok(changed);
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let text = if cfg!(target_os = "macos") {
        plist(&program, &path)
    } else {
        unit(&program, &path)
    };
    let file = file()?;
    let found = current(&file, &copy)?;
    let changed = found.as_deref() != Some(text.as_bytes());
    if changed {
        fs::create_dir_all(file.parent().unwrap())?;
        fsutil::write_atomic(&copy, text.as_bytes(), false, false)?;
        fsutil::write_atomic(&file, text.as_bytes(), false, false)?;
    }
    if cfg!(target_os = "macos") {
        if changed && found.is_some() {
            run(Command::new("launchctl").arg("unload").arg(&file))?;
        }
        run(Command::new("launchctl").args(["load", "-w"]).arg(&file))?;
    } else {
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", NAME])?;
        systemctl(&[if changed { "restart" } else { "start" }, NAME])?;
    }
    Ok(changed)
}

pub fn uninstall(home: &Path) -> Result<bool> {
    let copy = home.join("service");
    if cfg!(windows) {
        windows_task("", true)?;
    } else {
        let file = file()?;
        if current(&file, &copy)?.is_some() {
            if cfg!(target_os = "macos") {
                run(Command::new("launchctl").args(["unload", "-w"]).arg(&file))?;
            } else {
                systemctl(&["disable", "--now", NAME])?;
            }
            fs::remove_file(&file)?;
        }
    }
    match fs::remove_file(&copy) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        done => Ok(done.map(|()| true)?),
    }
}

/// 登录时启动，之后每分钟看一次，已经在跑的由底座自己的锁挡住。
fn windows_task(program: &str, remove: bool) -> Result<()> {
    let script = r#"
$ErrorActionPreference = 'Stop'
$name = $env:AIGIT_TASK_NAME
$existing = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
if ($existing -and $existing.Description -ne $name) { throw "Scheduled task $name already exists" }
if ($env:AIGIT_TASK_REMOVE -eq '1') {
    if ($existing) {
        Stop-ScheduledTask -TaskName $name
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
    }
} else {
    $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
    $periodic = New-ScheduledTaskTrigger -Once -At (Get-Date) -RepetitionInterval (New-TimeSpan -Minutes 1)
    $action = New-ScheduledTaskAction -Execute $env:AIGIT_TASK_PROGRAM -Argument 'run'
    $options = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskName $name -Description $name -Trigger @($trigger, $periodic) -Action $action -Settings $options -User $user -Force | Out-Null
    Start-ScheduledTask -TaskName $name
}
"#;
    run(Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden"])
        .args(["-Command", script])
        .env("AIGIT_TASK_NAME", NAME)
        .env("AIGIT_TASK_REMOVE", if remove { "1" } else { "0" })
        .env("AIGIT_TASK_PROGRAM", program))
}
