mod install;
mod package;
mod profiles;

use aigit_host_dsh::Dsh;
use aigit_host_kit::setup::{self, Op, Report, Request, Scope};
use install::State;
use serde_json::json;

const PACKAGE: &str = "aigit-agent";

pub fn run() -> Result<i32, String> {
    setup::run(&Dsh, "DSH", &[Scope::Global], execute)
}

fn execute(request: &Request) -> Result<Report, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let program =
        aigit_plugin_kit::platform::on_path("dsh").ok_or("找不到 dsh CLI，请检查 PATH")?;
    let names = profiles::configured(&cwd)?;
    let home = profiles::dsh_home()?;
    let _guard = install::lock(&home, request.writes())?;
    let adapter = std::path::Path::new(&request.program);
    let package = package::locate(&request.program, adapter, &home)?;
    let target = if request.removing() {
        State::Absent
    } else {
        State::Installed
    };
    // Preflight all profiles before giving the first one to DSH.
    let inspect = || {
        names
            .iter()
            .map(|name| install::inspect(&home, name, &package))
            .collect::<Result<Vec<_>, _>>()
    };
    let before = inspect()?;
    if request.op == Op::Check
        && request.dirs.is_empty()
        && before.iter().any(|state| *state != State::Installed)
    {
        return Err("DSH 尚未接入，请使用 --global 安装".into());
    }
    let pending: Vec<_> = names
        .iter()
        .zip(&before)
        .filter(|(_, state)| **state != target && request.op != Op::Check)
        .map(|(name, _)| name.as_str())
        .collect();
    let mut installed = before.iter().all(|state| *state == State::Installed);
    if request.writes() {
        for name in &pending {
            install::apply(&program, &home, name, &package, target)?;
        }
        if inspect()?.iter().any(|state| *state != target) {
            return Err("DSH profile 执行后状态不符，保留现场，请核对后重试".into());
        }
        installed = target == State::Installed;
    }
    let message = if pending.is_empty() {
        format!(
            "DSH profile {} {}",
            names.join(","),
            if installed {
                "已接入"
            } else {
                "未全部接入"
            }
        )
    } else {
        format!(
            "DSH profile {} {}{}",
            pending.join(","),
            if request.writes() { "已" } else { "将" },
            if request.removing() {
                "移除"
            } else {
                "接入"
            }
        )
    };
    let items = request
        .dirs
        .iter()
        .map(|dir| {
            json!({
                "dir": dir,
                "installed": installed,
                "changed": !pending.is_empty(),
                "message": if installed { "已接入" } else { "未接入" },
            })
        })
        .collect();
    let affects = names
        .iter()
        .map(|name| {
            home.join("profiles")
                .join(name)
                .join("package.json")
                .display()
                .to_string()
        })
        .collect();
    Ok(Report {
        message,
        items,
        affects,
        notices: Vec::new(),
    })
}
