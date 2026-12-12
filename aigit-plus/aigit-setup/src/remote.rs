//! 远端参数（`--remote`）与本机机器名（`--machine-name` / `aigit.machineName`）的规划与写入。

use crate::plan::{Action, PlannedStep};
use crate::repo::RepoContext;
use crate::steps::{StepRecord, StepStatus};
use crate::{Result, err, platform};
use aigit_plugin_kit::git::Git;
use std::path::Path;

pub const KEY_MACHINE_NAME: &str = "aigit.machineName";

/// 解析 `--remote` 参数后的规划结果。
pub(crate) struct RemotePlan {
    /// 最终交给 `aigit multi install <remote_name>` 的 git 远端名。
    pub remote_name: String,
    /// 若需要 `git remote add`、核对已有 `origin` 或报告冲突/缺失，则生成此步骤。
    pub step: Option<PlannedStep>,
}

/// 本机机器名检查结果。
pub(crate) struct MachineNamePlan {
    /// 生效后给人看的名字（用于输出提示和 JSON）。
    pub effective: Option<String>,
    /// 本机名来源描述。
    pub source: MachineNameSource,
    /// 若显式传了 `--machine-name`，生成写入/跳过步骤。
    pub step: Option<PlannedStep>,
    /// 是否会修改本地 `aigit.machineName`。
    pub will_change: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineNameSource {
    /// 本次 `--machine-name` 写入或确认。
    CliFlag,
    /// 沿用已有 `aigit.machineName`（本地或全局 git 配置）。
    ExistingConfig,
    /// 未配置，沿用系统默认主机名。
    HostnameDefault,
    /// 既未配置也取不到主机名（回退机器号前 8 位）。
    FallbackId,
}

/// 校验 `--machine-name` 合法性（与内核 `names::check_machine_name` 口径一致）。
pub fn validate_machine_name(raw: &str) -> Result<String> {
    if raw.contains(['\n', '\r', '\0']) {
        return err(
            "bad_name",
            format!("--machine-name 不能包含换行：{}", raw.escape_debug()),
        );
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return err("bad_name", "--machine-name 不能为空");
    }
    Ok(trimmed.to_string())
}

/// 规划 `--machine-name` 步骤并计算本机生效名字与提示来源。
pub(crate) fn plan_machine_name(
    ctx: &RepoContext,
    requested: Option<&str>,
) -> Result<MachineNamePlan> {
    let existing_local = match &ctx.git {
        Some(git) => git
            .config_local(KEY_MACHINE_NAME)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        None => None,
    };
    let existing_any = match &ctx.git {
        Some(git) => git
            .config(KEY_MACHINE_NAME)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        None => None,
    };

    if let Some(raw) = requested {
        let name = validate_machine_name(raw)?;
        let cmd = format!("git config --local {KEY_MACHINE_NAME} {name}");
        let unchanged = existing_local.as_deref() == Some(name.as_str());
        let step = if unchanged {
            PlannedStep {
                record: StepRecord::simple(
                    "machine-name",
                    "machine_name",
                    KEY_MACHINE_NAME,
                    StepStatus::Skip,
                    cmd,
                )
                .with_note(Some(format!("机器名已是 {name}，跳过"))),
                action: None,
                disclose_global: false,
            }
        } else {
            PlannedStep {
                record: StepRecord::simple(
                    "machine-name",
                    "machine_name",
                    KEY_MACHINE_NAME,
                    StepStatus::Planned,
                    cmd,
                )
                .with_affects(vec![format!(".git/config ({KEY_MACHINE_NAME})")]),
                action: Some(Action::SetMachineName(name.clone())),
                disclose_global: false,
            }
        };
        return Ok(MachineNamePlan {
            effective: Some(name),
            source: MachineNameSource::CliFlag,
            step: Some(step),
            will_change: !unchanged,
        });
    }

    if let Some(name) = existing_any {
        return Ok(MachineNamePlan {
            effective: Some(name),
            source: MachineNameSource::ExistingConfig,
            step: None,
            will_change: false,
        });
    }
    if let Some(host) = aigit_plugin_kit::platform::hostname() {
        return Ok(MachineNamePlan {
            effective: Some(host),
            source: MachineNameSource::HostnameDefault,
            step: None,
            will_change: false,
        });
    }
    Ok(MachineNamePlan {
        effective: None,
        source: MachineNameSource::FallbackId,
        step: None,
        will_change: false,
    })
}

/// 写入本地 `aigit.machineName`（幂等）。
pub fn apply_machine_name(git: &Git, name: &str) -> Result<bool> {
    let cur = git.config_local_all(KEY_MACHINE_NAME)?;
    if cur.len() == 1 && cur[0] == name {
        return Ok(false);
    }
    git.checked(&["config", "--local", "--replace-all", KEY_MACHINE_NAME, name])?;
    Ok(true)
}

/// 构造给人看的本机名提示（说明本机叫什么、怎么改）。
pub(crate) fn format_machine_name_notice(
    plan: &MachineNamePlan,
    machine_id: Option<&str>,
) -> String {
    let shown = plan
        .effective
        .as_deref()
        .map(str::to_string)
        .or_else(|| machine_id.map(|id| aigit_plugin_kit::short_id(id).to_string()))
        .unwrap_or_else(|| "默认主机名".to_string());
    match plan.source {
        MachineNameSource::CliFlag => format!(
            "本机名：{shown}（aigit.machineName；如需修改：git config aigit.machineName <名字>）"
        ),
        MachineNameSource::ExistingConfig => format!(
            "本机名：{shown}（沿用已有 aigit.machineName；如需修改：git config aigit.machineName <名字>）"
        ),
        MachineNameSource::HostnameDefault => format!(
            "本机名：{shown}（默认主机名；如需修改：git config aigit.machineName <名字> 或加 --machine-name <名字>）"
        ),
        MachineNameSource::FallbackId => format!(
            "本机名：{shown}（未取到主机名，回退机器号前 8 位；如需修改：git config aigit.machineName <名字> 或加 --machine-name <名字>）"
        ),
    }
}

/// 判断传入字符串更像是远端地址（URL、路径、`host:path`）还是 git 远端名。
pub fn looks_like_address(raw: &str) -> bool {
    raw.contains("://")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.contains('@')
        || raw.ends_with(".git")
        || Path::new(raw).exists()
}

/// 解析 `--remote <远端>`：区分已有远端名、地址（加/核对 `origin`、冲突报错）和不存在的远端名。
pub(crate) fn plan_remote(ctx: &RepoContext, raw: &str) -> Result<RemotePlan> {
    if raw.contains(['\n', '\r', '\0']) {
        return err("usage", "--remote 参数不能包含换行");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return err("usage", "--remote 参数不能为空");
    }

    // 1. 先查仓库里是否已有同名 git 远端：有就直接用。
    if !trimmed.chars().any(char::is_whitespace)
        && let Some(git) = &ctx.git
        && let Some(_url) = get_remote_url(git, trimmed)?
    {
        return Ok(RemotePlan {
            remote_name: trimmed.to_string(),
            step: None,
        });
    }

    // 2. 不是已有远端名：判断是不是地址。
    if !looks_like_address(trimmed) {
        if trimmed.chars().any(char::is_whitespace) {
            return err("usage", format!("git 远端名不能包含空白字符：{trimmed:?}"));
        }
        let rec = StepRecord::simple(
            "remote",
            "remote",
            trimmed,
            StepStatus::Blocked,
            format!("检查 git 远端 {trimmed}"),
        )
        .with_error(
            Some("remote_not_found".into()),
            Some(format!("本机没有名为 `{trimmed}` 的 git 远端")),
            Some(format!(
                "请先运行 git remote add {trimmed} <地址>，或直接把远端地址传给 aigit setup --remote <地址>"
            )),
        );
        return Ok(RemotePlan {
            remote_name: trimmed.to_string(),
            step: Some(PlannedStep {
                record: rec,
                action: None,
                disclose_global: false,
            }),
        });
    }

    // 3. 是地址：目标远端名固定为 origin；已存在且地址不同则停下不覆盖。
    let existing_origin = match &ctx.git {
        Some(git) => get_remote_url(git, "origin")?,
        None => None,
    };
    let cmd = format!("git remote add origin {trimmed}");
    match existing_origin {
        None => {
            let rec = StepRecord::simple("remote", "remote", "origin", StepStatus::Planned, cmd)
                .with_affects(vec![".git/config (remote.origin)".into()]);
            Ok(RemotePlan {
                remote_name: "origin".into(),
                step: Some(PlannedStep {
                    record: rec,
                    action: Some(Action::AddOriginRemote(trimmed.to_string())),
                    disclose_global: false,
                }),
            })
        }
        Some(existing) if same_remote_url(&existing, trimmed) => {
            let rec = StepRecord::simple("remote", "remote", "origin", StepStatus::Skip, cmd)
                .with_note(Some("远端 origin 已指向同一地址，跳过".into()));
            Ok(RemotePlan {
                remote_name: "origin".into(),
                step: Some(PlannedStep {
                    record: rec,
                    action: None,
                    disclose_global: false,
                }),
            })
        }
        Some(existing) => {
            let rec = StepRecord::simple("remote", "remote", "origin", StepStatus::Blocked, cmd)
                .with_error(
                    Some("remote_conflict".into()),
                    Some(format!(
                        "远端 origin 已存在且地址为 `{existing}`，与 `{trimmed}` 不同；已停止，未覆盖"
                    )),
                    Some(format!(
                        "如要沿用现有 origin，请运行 aigit setup --remote origin；如要换地址，请先运行 git remote set-url origin {trimmed}，或用 git remote add <新远端名> {trimmed} 后再传 --remote <新远端名>"
                    )),
                );
            Ok(RemotePlan {
                remote_name: "origin".into(),
                step: Some(PlannedStep {
                    record: rec,
                    action: None,
                    disclose_global: false,
                }),
            })
        }
    }
}

/// 执行 `git remote add origin <url>`（幂等；若已存在不同地址则报 `remote_conflict`）。
pub fn apply_add_origin(git: &Git, url: &str) -> Result<bool> {
    if let Some(existing) = get_remote_url(git, "origin")? {
        if same_remote_url(&existing, url) {
            return Ok(false);
        }
        return err(
            "remote_conflict",
            format!("远端 origin 已存在且地址为 `{existing}`，与 `{url}` 不同；已停止，未覆盖"),
        );
    }
    git.checked(&["remote", "add", "origin", url])?;
    Ok(true)
}

fn get_remote_url(git: &Git, name: &str) -> Result<Option<String>> {
    let out = git.run(&["remote", "get-url", name])?;
    match out.code {
        0 => {
            let url = out.text();
            Ok((!url.is_empty()).then_some(url))
        }
        2 => Ok(None),
        _ => err(
            "git",
            format!("读取远端 `{name}` 失败：{}", out.stderr.trim()),
        ),
    }
}

fn same_remote_url(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let pa = Path::new(a);
    let pb = Path::new(b);
    pa.exists() && pb.exists() && platform::same_path(pa, pb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_machine_name_and_rejects_empty_or_newlines() {
        assert_eq!(validate_machine_name("laptop-1").unwrap(), "laptop-1");
        assert_eq!(validate_machine_name("  my box  ").unwrap(), "my box");

        for bad in ["", "   ", "a\nb", "a\rb", "a\0b"] {
            let e = validate_machine_name(bad).unwrap_err();
            assert_eq!(e.code, "bad_name", "{bad:?}: {e}");
        }
    }

    #[test]
    fn distinguishes_addresses_from_plain_remote_names() {
        for addr in [
            "https://github.com/org/repo.git",
            "ssh://git@example.com/repo.git",
            "git@github.com:org/repo.git",
            "server:repos/demo.git",
            "/srv/demo.git",
            "./demo.git",
            "../demo",
            r"C:\repos\demo.git",
            "demo.git",
        ] {
            assert!(looks_like_address(addr), "expected address: {addr}");
        }
        for name in ["origin", "upstream", "backup-1", "mirror_cn"] {
            assert!(!looks_like_address(name), "expected remote name: {name}");
        }
    }
}
