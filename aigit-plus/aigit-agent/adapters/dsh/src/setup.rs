mod install;
mod package;
mod profiles;

use aigit_host_dsh::Dsh;
use aigit_host_kit::setup::{self, BundleState, Op, Report, Request, Scope, SetupError};
use install::State;
use serde_json::json;

const PACKAGE: &str = "aigit-agent";

pub fn run() -> Result<i32, String> {
    setup::run(&Dsh, "DSH", &[Scope::Global], execute)
}

fn execute(request: &Request) -> Result<Report, SetupError> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let program =
        aigit_plugin_kit::platform::on_path("dsh").ok_or("找不到 dsh CLI，请检查 PATH")?;
    let names = profiles::configured(&cwd)?;
    let home = profiles::dsh_home()?;
    let _guard = install::lock(&home, request.writes())?;
    let adapter = std::path::Path::new(&request.program);
    let removing = request.removing();
    // Inspect strictly read-only first (zero filesystem mutations on plan/check/remove_plan).
    let pre = package::prepare(&request.program, adapter, &home, false, removing)?;
    let target = if removing {
        State::Absent
    } else {
        State::Installed
    };
    let inspect_with = |bundle: &std::path::Path, bstate: &BundleState| {
        names
            .iter()
            .map(|name| install::inspect(&home, name, bundle, bstate, removing))
            .collect::<Result<Vec<_>, _>>()
    };
    let before = inspect_with(&pre.bundle, &pre.state)?;
    if request.op == Op::Check
        && request.dirs.is_empty()
        && before.iter().any(|state| *state != State::Installed)
    {
        return Err(SetupError::preflight(
            "DSH 尚未接入，请运行 aigit setup --host dsh",
        ));
    }
    let pending: Vec<_> = names
        .iter()
        .zip(&before)
        .filter(|(_, state)| **state != target && request.op != Op::Check)
        .map(|(name, _)| name.as_str())
        .collect();
    let mut installed = before.iter().all(|state| *state == State::Installed);
    let mut changed = !pending.is_empty();
    if request.writes() && (changed || (!removing && pre.state != BundleState::Current)) {
        let prepared = package::prepare(&request.program, adapter, &home, true, removing)
            .map_err(SetupError::after_write)?;
        if !removing && pre.state != BundleState::Current {
            changed = true;
        }
        for name in &pending {
            install::apply(&program, &home, name, &prepared.bundle, target)
                .map_err(SetupError::after_write)?;
        }
        if inspect_with(&prepared.bundle, &prepared.state)
            .map_err(SetupError::after_write)?
            .iter()
            .any(|state| *state != target)
        {
            return Err(SetupError::after_write(
                "DSH profile 执行后状态不符，保留现场，请核对后重试",
            ));
        }
        installed = target == State::Installed;
    }
    let message = if !changed {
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
        let list = if pending.is_empty() {
            names.join(",")
        } else {
            pending.join(",")
        };
        format!(
            "DSH profile {list} {}{}",
            if request.writes() { "已" } else { "将" },
            if removing { "移除" } else { "接入" }
        )
    };
    let items = request
        .dirs
        .iter()
        .map(|dir| {
            json!({
                "dir": dir,
                "installed": installed,
                "changed": changed,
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
