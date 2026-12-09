//! DeepSeek Harness（`dsh`）宿主的探测、安装与卸载。
//!
//! 照 `aigit-plus/aigit-agent/hosts/dsh/README.md`：
//! `dsh` 按 profile 存放在 `$DSH_HOME/profiles/<profile>`（默认 `~/.dsh/profiles/<profile>`），
//! 属于用户全局配置，只有显式加 `--global` 才安装或卸载。
//! 只读探测直接读 `package.json`，不运行 `dsh plugin why`（它会初始化不存在的 profile）。

use super::{Host, HostInspection, format_host_failure, run_host_cmd};
use crate::{Error, Result, platform};
use serde_json::Value;
use std::path::{Path, PathBuf};

const PKG_NAME: &str = "aigit-agent";

fn dsh_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DSH_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    platform::home_dir().map(|h| h.join(".dsh"))
}

pub fn inspect(
    program: PathBuf,
    package: Option<PathBuf>,
    searched_packages: Vec<PathBuf>,
    profiles: &[String],
) -> HostInspection {
    let home = dsh_home();
    let mut installed = Vec::new();
    let mut missing = Vec::new();
    let mut affects_global = Vec::new();
    let mut has_any_legacy = false;

    for profile in profiles {
        let pkg_json = home
            .as_ref()
            .map(|h| h.join("profiles").join(profile).join("package.json"));
        match &pkg_json {
            Some(p) => affects_global.push(p.display().to_string()),
            None => affects_global.push(format!("~/.dsh/profiles/{profile}/package.json")),
        }
        let has_cur = pkg_json
            .as_deref()
            .is_some_and(|p| profile_has_pkg(p, PKG_NAME));
        let has_legacy = pkg_json
            .as_deref()
            .is_some_and(|p| profile_has_pkg(p, legacy::LEGACY_PKG_NAME));
        if has_cur || has_legacy {
            installed.push(profile.clone());
        }
        if !has_cur || has_legacy {
            missing.push(profile.clone());
        }
        if has_legacy {
            has_any_legacy = true;
        }
    }

    let global_installed = !profiles.is_empty() && missing.is_empty();

    HostInspection {
        host: Host::Dsh,
        program,
        package,
        searched_packages,
        project_installed: false,
        project_outdated: false,
        local_installed: false,
        global_installed,
        global_disabled: false,
        global_outdated: has_any_legacy,
        dsh_installed_profiles: installed,
        dsh_missing_profiles: missing,
        affects_project: Vec::new(),
        affects_global,
        note: None,
    }
}

fn profile_has_pkg(pkg_json: &Path, name: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(pkg_json) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let in_bundles = val["dsh"]["profile"]["bundles"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(name)));
    let in_deps = val["dependencies"]
        .as_object()
        .is_some_and(|deps| deps.contains_key(name));
    in_bundles || in_deps
}

pub fn install(
    program: &Path,
    pkg_dir: &Path,
    cwd: &Path,
    missing_profiles: &[String],
) -> Result<(bool, Option<String>)> {
    if missing_profiles.is_empty() {
        return Ok((false, None));
    }
    let home = dsh_home();
    let pkg = pkg_dir.to_string_lossy().into_owned();
    for profile in missing_profiles {
        let pkg_json = home
            .as_ref()
            .map(|h| h.join("profiles").join(profile).join("package.json"));
        legacy::remove_if_present(program, cwd, profile, pkg_json.as_deref())?;
        let has_cur = pkg_json
            .as_deref()
            .is_some_and(|p| profile_has_pkg(p, PKG_NAME));
        if !has_cur {
            let out = run_host_cmd(program, cwd, &["plugin", "--profile", profile, "add", &pkg])?;
            if !out.success {
                return Err(Error::new(
                    "host_install",
                    format_host_failure("dsh", &format!("plugin --profile {profile} add"), &out),
                ));
            }
        }
    }
    Ok((true, None))
}

pub fn remove(program: &Path, cwd: &Path, installed_profiles: &[String]) -> Result<bool> {
    if installed_profiles.is_empty() {
        return Ok(false);
    }
    let home = dsh_home();
    for profile in installed_profiles {
        let pkg_json = home
            .as_ref()
            .map(|h| h.join("profiles").join(profile).join("package.json"));
        let has_cur = pkg_json
            .as_deref()
            .is_some_and(|p| profile_has_pkg(p, PKG_NAME));
        let has_legacy = pkg_json
            .as_deref()
            .is_some_and(|p| profile_has_pkg(p, legacy::LEGACY_PKG_NAME));
        if has_cur || !has_legacy {
            remove_pkg(program, cwd, profile, PKG_NAME)?;
        }
        if has_legacy {
            remove_pkg(program, cwd, profile, legacy::LEGACY_PKG_NAME)?;
        }
    }
    Ok(true)
}

fn remove_pkg(program: &Path, cwd: &Path, profile: &str, name: &str) -> Result<()> {
    let out = run_host_cmd(
        program,
        cwd,
        &["plugin", "--profile", profile, "remove", name],
    )?;
    if !out.success {
        return Err(Error::new(
            "host_remove",
            format_host_failure("dsh", &format!("plugin --profile {profile} remove"), &out),
        ));
    }
    Ok(())
}

/// 过渡兼容：旧版本 dsh 插件包名为 `aigit-dsh`。
/// 删除条件：所有已按旧包名装过 dsh 插件的机器完成升级（不再存在 `aigit-dsh`）后整块删除。
mod legacy {
    use super::*;

    pub(super) const LEGACY_PKG_NAME: &str = "aigit-dsh";

    pub(super) fn remove_if_present(
        program: &Path,
        cwd: &Path,
        profile: &str,
        pkg_json: Option<&Path>,
    ) -> Result<()> {
        if pkg_json.is_some_and(|p| profile_has_pkg(p, LEGACY_PKG_NAME)) {
            remove_pkg(program, cwd, profile, LEGACY_PKG_NAME)?;
        }
        Ok(())
    }
}
