use super::{PACKAGE, package};
use aigit_plugin_kit::{fsutil, git, owned::parents_real};
use serde::Deserialize;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Absent,
    DependencyOnly,
    MissingModule,
    Installed,
}

pub(super) fn lock(home: &Path, writing: bool) -> Result<Option<fsutil::FileLock>, String> {
    if !writing {
        return Ok(None);
    }
    fs::create_dir_all(home)
        .map_err(|error| format!("无法创建 DSH_HOME {}：{error}", home.display()))?;
    let path = home.join("aigit-agent-host.lock");
    fsutil::try_lock_exclusive_checked_within(&path, Duration::from_secs(10))
        .map_err(|error| format!("无法锁定 DSH profile 装卸：{error}"))?
        .map(Some)
        .ok_or_else(|| "DSH profile 正在由另一项装卸操作修改，请稍后重试".into())
}

// Deserialize the fields that establish ownership explicitly. Duplicate keys,
// nulls and malformed sections must never be mistaken for an empty profile.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Manifest {
    dependencies: Dependencies,
    dev_dependencies: Dependencies,
    optional_dependencies: Dependencies,
    peer_dependencies: Dependencies,
    dsh: Dsh,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Dependencies {
    #[serde(rename = "aigit-agent", deserialize_with = "source")]
    agent: Option<String>,
}

fn source<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Dsh {
    profile: Profile,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Profile {
    bundles: Vec<String>,
}

pub(super) fn inspect(home: &Path, name: &str, package: &Path) -> Result<State, String> {
    let dir = home.join("profiles").join(name);
    let path = dir.join("package.json");
    let module = dir.join("node_modules").join(PACKAGE);
    let conflict = || {
        format!(
            "DSH profile {name} 同名 {PACKAGE} 来源或入口无法确认，保留现有安装，请核对 {} 和 {}，预期来源 {}",
            path.display(),
            module.display(),
            package.display()
        )
    };
    if !parents_real(home, &format!("profiles/{name}/node_modules/{PACKAGE}")) {
        return Err(conflict());
    }
    let manifest: Manifest = match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => {
            let data = fs::read(&path).map_err(|e| format!("无法读取 {}：{e}", path.display()))?;
            aigit_host_kit::frame::decode(&data)
                .map_err(|e| format!("无法检查 {}：{e}", path.display()))?
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Manifest::default(),
        _ => return Err(conflict()),
    };
    let bundles = &manifest.dsh.profile.bundles;
    let count = bundles.iter().filter(|s| *s == PACKAGE).count();
    if count > 1
        || manifest.dev_dependencies.agent.is_some()
        || manifest.optional_dependencies.agent.is_some()
        || manifest.peer_dependencies.agent.is_some()
    {
        return Err(conflict());
    }
    let module_meta = match module.symlink_metadata() {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        _ => return Err(conflict()),
    };
    let Some(spec) = manifest.dependencies.agent else {
        if count != 0 || module_meta.is_some() {
            return Err(conflict());
        }
        return Ok(State::Absent);
    };
    let (kind, raw) = spec.split_once(':').ok_or_else(conflict)?;
    if !matches!(kind, "link" | "file") || raw.is_empty() || !same_source(&dir.join(raw), package) {
        return Err(conflict());
    }
    if let Some(meta) = &module_meta {
        if kind == "file" && meta.is_dir() {
            package::verify_copy(&module, package)?;
        } else if !same_source(&module, package) {
            return Err(conflict());
        }
    }
    Ok(if count == 0 {
        State::DependencyOnly
    } else if module_meta.is_none() {
        State::MissingModule
    } else {
        State::Installed
    })
}

fn same_source(path: &Path, package: &Path) -> bool {
    matches!((fs::canonicalize(path), fs::canonicalize(package)), (Ok(actual), Ok(expected)) if actual == expected)
}

pub(super) fn apply(
    program: &Path,
    home: &Path,
    name: &str,
    package: &Path,
    target: State,
) -> Result<(), String> {
    // A previous CLI invocation can change another profile after preflight.
    let state = inspect(home, name, package)?;
    if state == target {
        return Ok(());
    }
    let verify = |expected| {
        if inspect(home, name, package)? != expected {
            return Err(format!("DSH profile {name} 执行后状态不符，请核对后重试"));
        }
        Ok(())
    };
    // DSH activates a bundle only for a newly added dependency. A retry
    // after pnpm wrote the dependency but before activation must re-add it.
    if target == State::Absent || state == State::DependencyOnly {
        run_command(program, home, name, "remove", Path::new(PACKAGE))?;
        verify(State::Absent)?;
    }
    if target == State::Installed {
        run_command(program, home, name, "add", package)?;
        verify(State::Installed)?;
    }
    Ok(())
}

fn run_command(
    program: &Path,
    home: &Path,
    profile: &str,
    action: &str,
    argument: &Path,
) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .args(["plugin", "--profile", profile, action])
        .arg(argument)
        .env("DSH_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for variable in git::LOCATION_VARS {
        command.env_remove(variable);
    }
    for variable in aigit_plugin_kit::aigit::HOOK_ENV_VARS {
        command.env_remove(variable);
    }
    let output = command
        .output()
        .map_err(|error| format!("无法运行 DSH profile {profile} {action}：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "DSH profile {profile} {action} 失败（退出码 {}）：{}",
            output.status.code().unwrap_or(-1),
            diagnostic(&output.stdout, &output.stderr)
        ));
    }
    Ok(())
}

fn diagnostic(stdout: &[u8], stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let message = text.trim();
    if !message.is_empty() {
        return message.chars().take(4096).collect();
    }
    let text = String::from_utf8_lossy(stdout);
    text.trim().chars().take(4096).collect()
}
