use super::{PACKAGE, package};
use aigit_host_kit::setup::BundleState;
use aigit_plugin_kit::{fsutil, git, owned::parents_real};
use serde::Deserialize;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Absent,
    DependencyOnly,
    MissingModule,
    Outdated,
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

pub(super) fn inspect(
    home: &Path,
    name: &str,
    package: &Path,
    bundle_state: &BundleState,
    removing: bool,
) -> Result<State, String> {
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
    let target_spec = dir.join(raw);
    if !matches!(kind, "link" | "file") || raw.is_empty() || !same_source(&target_spec, package) {
        return Err(conflict());
    }
    let mut copy_outdated = false;
    if let Some(meta) = &module_meta {
        if kind == "file" && meta.is_dir() {
            if !removing && *bundle_state == BundleState::Current {
                if package::verify_copy(&module, package).is_err() {
                    if *bundle_state == BundleState::Outdated {
                        copy_outdated = true;
                    } else {
                        return Err(conflict());
                    }
                }
            } else if *bundle_state == BundleState::Outdated {
                copy_outdated = true;
            }
        } else if !same_source(&module, package) {
            return Err(conflict());
        }
    }
    Ok(if count == 0 {
        State::DependencyOnly
    } else if module_meta.is_none() {
        State::MissingModule
    } else if *bundle_state == BundleState::Outdated || copy_outdated {
        State::Outdated
    } else {
        State::Installed
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn same_source(path: &Path, package: &Path) -> bool {
    match (fs::canonicalize(path), fs::canonicalize(package)) {
        (Ok(actual), Ok(expected)) => actual == expected,
        _ => normalize_lexical(path) == normalize_lexical(package),
    }
}

pub(super) fn apply(
    program: &Path,
    home: &Path,
    name: &str,
    package: &Path,
    target: State,
) -> Result<(), String> {
    let removing = target == State::Absent;
    let state = inspect(home, name, package, &BundleState::Current, removing)?;
    if state == target {
        return Ok(());
    }
    let verify = |expected| {
        if inspect(home, name, package, &BundleState::Current, removing)? != expected {
            return Err(format!("DSH profile {name} 执行后状态不符，请核对后重试"));
        }
        Ok(())
    };
    if target == State::Absent || matches!(state, State::DependencyOnly | State::Outdated) {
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
    let line = text.trim().lines().next().unwrap_or("");
    if !line.is_empty() {
        return line.to_string();
    }
    String::from_utf8_lossy(stdout)
        .trim()
        .lines()
        .next()
        .unwrap_or("未知错误")
        .to_string()
}
