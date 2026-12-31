//! Codex v1 global setup. The native CLI owns mutations of its configuration.

mod check;
mod config;
mod package;

use aigit_host_codex::Codex;
use aigit_host_kit::{
    contract::Host,
    setup::{self, Notice, Op, Report, Request, Scope, SetupError},
};
use aigit_plugin_kit::{fsutil, platform};
use config::State;
use package::{CACHE, MARKER, Package, SOURCE};
use serde_json::json;
use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const PLUGIN_ID: &str = "aigit-agent@aigit";
const TRUST: &str =
    "请在 Codex 的 /hooks 或 Settings → Hooks 审阅并信任 aigit-agent@aigit 的八条命令，再重开会话";
const LOCK: &str = "aigit-marketplace.lock";
const BUSY: &str = "其他仓库正在装卸 Codex，请稍后重试";

pub(super) fn run() -> Result<i32, String> {
    setup::run(&Codex, "Codex", &[Scope::Global], execute)
}

fn execute(request: &Request) -> Result<Report, SetupError> {
    let cli = platform::on_path(Codex.name()).ok_or("找不到 Codex CLI，请检查 PATH")?;
    let home = config::home()?;
    let package = Package::new(&request.program)?;
    let removing = request.removing();
    let target = if removing {
        State::Absent
    } else {
        State::Installed
    };
    let (state, changed, config) = reconcile(request, &cli, &home, &package, target)?;
    let installed = state == State::Installed;
    if request.dirs.is_empty() && request.op == Op::Check && !installed {
        return Err(SetupError::preflight(
            "Codex 尚未接入，请运行 aigit setup --host codex",
        ));
    }
    let note = match state {
        State::Installed => "已全局接入",
        State::Outdated { .. } => "市场或缓存需更新",
        _ => "未接入",
    };
    let (message, notices) = if installed && request.op == Op::Check {
        match check::run(&cli, &package, config.as_item()) {
            Ok(None) => ("Codex 八条命令均已信任，启动试跑通过".into(), Vec::new()),
            Ok(Some(problem)) => (problem, vec![Notice::new("hook_trust_required", TRUST)]),
            Err(message) => (
                message,
                vec![Notice::new(
                    "hook_check_failed",
                    "请核对 Codex 和适配程序的路径及版本，修复后重开会话",
                )],
            ),
        }
    } else if installed && !removing {
        (
            format!("Codex {note}。{TRUST}"),
            vec![Notice::new("manual_trust", TRUST)],
        )
    } else {
        (format!("Codex {note}"), Vec::new())
    };
    let items: Vec<_> = request
        .dirs
        .iter()
        .map(|dir| {
            json!({
                "dir": dir, "installed": installed, "changed": changed, "message": note
            })
        })
        .collect();
    let affects = ["config.toml", SOURCE, CACHE, LOCK]
        .iter()
        .map(|path| home.join(path).display().to_string())
        .collect();
    Ok(Report {
        message,
        items,
        affects,
        notices,
    })
}

fn lock_exists(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(format!("Codex 市场锁路径异常，请核对 {}", path.display())),
    }
}

fn read_lock(path: &Path) -> Result<File, String> {
    let error = |e| format!("无法读取 Codex 市场锁 {}：{e}", path.display());
    let file = File::open(path).map_err(error)?;
    match file.try_lock_shared() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(BUSY.into()),
        Err(TryLockError::Error(e)) => return Err(error(e)),
    }
    if !platform::same_inode(&file, path).map_err(error)? {
        return Err("Codex 市场锁已被替换，请重试".into());
    }
    Ok(file)
}

fn reconcile(
    request: &Request,
    cli: &Path,
    home: &Path,
    package: &Package,
    target: State,
) -> Result<(State, bool, toml_edit::Document<String>), SetupError> {
    let path = home.join(LOCK);
    let inspect = || config::inspect(home, package, &target);
    let changed = |state: &State| request.op != Op::Check && *state != target;
    if !lock_exists(&path)? {
        let initial = inspect();
        if !lock_exists(&path)? {
            let (state, config) = initial?;
            let change = changed(&state);
            if !request.writes() || !change {
                return Ok((state, change, config));
            }
        }
    }
    if !request.writes() {
        let _guard = read_lock(&path)?;
        let (state, config) = inspect()?;
        let change = changed(&state);
        return Ok((state, change, config));
    }
    let _guard = fsutil::try_lock_exclusive_checked_within(&path, Duration::from_secs(2))
        .map_err(|e| format!("无法锁定 Codex 市场：{e}"))?
        .ok_or(BUSY)?;
    let (state, config) = inspect()?;
    let change = changed(&state);
    let after = apply(cli, home, package, state, target).map_err(SetupError::after_write)?;
    Ok((after, change, config))
}

fn apply(
    cli: &Path,
    home: &Path,
    package: &Package,
    mut state: State,
    target: State,
) -> Result<State, String> {
    let source = home.join(SOURCE);
    let marker = home.join(MARKER);
    let plugin = |args: &[&str]| {
        let output = Command::new(cli)
            .current_dir(home)
            .env("CODEX_HOME", home)
            .arg("plugin")
            .args(args)
            .output()
            .map_err(|e| format!("启动 codex plugin 失败：{e}"))?;
        if !output.status.success() {
            return Err(format!(
                "codex plugin {} 失败（{}），请核对 {} 后重试",
                args.join(" "),
                output.status,
                home.display()
            ));
        }
        Ok(())
    };
    while state != target {
        let expected = match (state, target) {
            (
                State::Outdated {
                    has_market,
                    has_plugin_or_cache,
                },
                State::Installed,
            ) => {
                if has_plugin_or_cache {
                    plugin(&["remove", PLUGIN_ID, "--json"])?;
                }
                package.write(&source, &marker)?;
                if has_market {
                    State::Market
                } else {
                    State::Package
                }
            }
            (
                State::Outdated {
                    has_market,
                    has_plugin_or_cache,
                },
                State::Absent,
            ) => {
                if has_plugin_or_cache {
                    plugin(&["remove", PLUGIN_ID, "--json"])?;
                    if has_market {
                        State::Outdated {
                            has_market: true,
                            has_plugin_or_cache: false,
                        }
                    } else {
                        State::Outdated {
                            has_market: false,
                            has_plugin_or_cache: false,
                        }
                    }
                } else if has_market {
                    plugin(&["marketplace", "remove", "aigit"])?;
                    State::Outdated {
                        has_market: false,
                        has_plugin_or_cache: false,
                    }
                } else {
                    package.remove(&source, &marker)?;
                    State::Absent
                }
            }
            (State::Absent, State::Installed) => {
                package.write(&source, &marker)?;
                State::Package
            }
            (State::Package, State::Installed) => {
                plugin(&[
                    "marketplace",
                    "add",
                    source.to_str().ok_or("市场路径需要 UTF-8")?,
                ])?;
                State::Market
            }
            (State::Market | State::Partial, State::Installed) => {
                plugin(&["add", PLUGIN_ID, "--json"])?;
                State::Installed
            }
            (State::Installed | State::Partial, State::Absent) => {
                plugin(&["remove", PLUGIN_ID, "--json"])?;
                State::Market
            }
            (State::Market, State::Absent) => {
                plugin(&["marketplace", "remove", "aigit"])?;
                State::Package
            }
            (State::Package, State::Absent) => {
                package.remove(&source, &marker)?;
                State::Absent
            }
            _ => return Err("无法确定 Codex 装卸目标".into()),
        };
        state = config::inspect(home, package, &target)?.0;
        if state != expected {
            // After removing an outdated cache/plugin, source might already be Current -> Market/Package.
            let benign_outdated_step = matches!(
                (expected, state),
                (
                    State::Outdated {
                        has_market: true,
                        has_plugin_or_cache: false
                    },
                    State::Market
                ) | (
                    State::Outdated {
                        has_market: false,
                        has_plugin_or_cache: false
                    },
                    State::Package
                )
            );
            if !benign_outdated_step {
                return Err(format!(
                    "Codex 执行后市场、配置或缓存不符，请核对 {} 后重试",
                    home.display()
                ));
            }
        }
    }
    Ok(state)
}
