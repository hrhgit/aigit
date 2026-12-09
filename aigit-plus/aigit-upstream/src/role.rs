//! 唯一的角色判定与入口把关：只从一次读出的 [`Config`] 推导角色、冲突和警告，
//! 所有入口统一调 [`check`] 并传入自己要的 [`Need`]。
//!
//! 规则：
//! - 角色由 `aigit-upstream.role` 和 `aigit-upstream.remote`（以及钩子登记）决定，不看文件；
//! - 仅在配置全部未写时经 `compat::has_legacy_server_dbs` 兼容旧版未写 `role` 的服务器，并报警告；
//! - 文件在、配置不对（例如客户端仓留着 `server.db`/`mail.db`）只报警告，不翻转角色；
//! - 致命配置冲突（`role` 值不认识，或 `role = server` 同时配了 `remote`）在全部入口统一报 `role_conflict`。

use crate::Result;
use crate::config::Config;
use std::path::Path;

/// 角色配置键（存在本仓库 git 配置里，默认不写）。
pub const ROLE_KEY: &str = "aigit-upstream.role";

/// 仓库在多机同步中的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// 未启用多机同步（本机单机）。
    Standalone,
    /// 客户端：连接到一个上游服务器。
    Client,
    /// 服务器：唯一主干中心。
    Server,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standalone => "none",
            Self::Client => "client",
            Self::Server => "server",
        }
    }
}

/// 各入口对仓库角色的要求（统一交给 [`check`] 把关）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// 任意合法角色（拦致命角色冲突：`role` 值不认识，或 `server` 同配 `remote`）。
    /// 用于 `status`、`dismiss`、`at`（本机改动分支）、`mail`、`machine`。
    Any,
    /// 必须是无冲突且配了 `remote` 的客户端。
    /// 用于 `daemon start/once/ensure`、`watch` 重读配置、`reset`。
    Client,
    /// 客户端钩子（`pre-land` 落地与取消）：拦致命冲突和服务器角色；
    /// 允许正常客户端、单机以及临时缺 `remote` 的客户端（保留 S11 在途请求保护）。
    ClientHook,
    /// 服务器 RPC（`hello`、`client_alarms`、`main_in`、转发写请求、信箱 RPC）：
    /// 拦致命冲突、客户端角色、客户端钩子残留与 `aigit.landHere false`；
    /// 允许已配置服务器或干净的裸服务器中心。
    ServerRpc,
    /// 仅服务器角色（`at` 写远端信箱 `mail.db`）：绝不在客户端或单机仓建 `mail.db`。
    ServerOnly,
}

/// [`resolve`] 的纯输入（全部来自单次 `Config::load`）。
pub(crate) struct RoleInput<'a> {
    pub configured: Option<&'a str>,
    pub remote: Option<&'a str>,
    pub lands_here_disabled: bool,
    pub has_pre_land: bool,
    pub has_on_event: bool,
    pub has_status: bool,
    pub data_dir: &'a Path,
}

/// 仓库角色、安装完整度、配置冲突与警告（纯内存推导，不再起 `git config`）。
#[derive(Debug, Clone)]
pub struct RoleReport {
    pub role: Role,
    pub configured: Option<String>,
    pub remote: Option<String>,
    pub lands_here_disabled: bool,
    pub has_pre_land: bool,
    pub has_on_event: bool,
    pub has_status: bool,
    pub has_server_dbs: bool,
    /// 致命角色配置错误（`role` 值不认识，或 `server` 同配 `remote`）：全部入口均拒绝并报 `role_conflict`。
    pub fatal_conflict: Option<String>,
    /// 角色与当前配置之间的冲突：每项是 `(alarm_kind, message)`。
    pub conflicts: Vec<(&'static str, String)>,
    /// 文件在但配置不匹配或依赖兼容推导时的警告（不翻转角色，也不混进状态警报）。
    pub warnings: Vec<String>,
    /// 按当前角色是否已完整安装好全部必需配置和钩子。
    pub installed: bool,
}

/// 从单次读出的配置快照推导角色、冲突与警告。
pub(crate) fn resolve(input: RoleInput<'_>) -> RoleReport {
    let has_remote = input.remote.is_some();
    let has_server_dbs = crate::compat::has_legacy_server_dbs(input.data_dir);
    let mut conflicts: Vec<(&'static str, String)> = vec![];
    let mut warnings: Vec<String> = vec![];
    let mut fatal_conflict: Option<String> = None;

    let role = match input.configured.map(str::to_ascii_lowercase).as_deref() {
        Some("client") => {
            if !has_remote {
                conflicts.push((
                    "role_conflict",
                    "当前仓库角色是 client（aigit-upstream.role = client），但没有配 aigit-upstream.remote：\
                     请配回远端，或运行 aigit upstream uninstall 恢复单机模式"
                        .to_string(),
                ));
            }
            if has_server_dbs {
                warnings.push(
                    "当前仓库配置为 client，但数据目录下存在 server.db / mail.db；\
                     角色按配置判定为客户端，如需切换为服务器请运行 aigit upstream install --server"
                        .to_string(),
                );
            }
            Role::Client
        }
        Some("server") => {
            if has_remote {
                let msg = "当前仓库角色是 server（aigit-upstream.role = server），但同时配置了 aigit-upstream.remote：\
                           服务器仓库不能再接上游"
                    .to_string();
                fatal_conflict = Some(msg.clone());
                conflicts.push(("role_conflict", msg));
            }
            check_server_conflicts(
                input.lands_here_disabled,
                input.has_pre_land,
                input.has_on_event,
                &mut conflicts,
            );
            Role::Server
        }
        Some(other) => {
            let msg = format!("不认识的 {ROLE_KEY} 值：{other}（只支持 client 或 server）");
            fatal_conflict = Some(msg.clone());
            conflicts.push(("role_conflict", msg));
            Role::Standalone
        }
        None => resolve_implicit(
            has_remote,
            input.lands_here_disabled,
            input.has_pre_land,
            input.has_on_event,
            input.has_status,
            has_server_dbs,
            &mut conflicts,
            &mut warnings,
        ),
    };

    let installed = match role {
        Role::Client => {
            conflicts.is_empty()
                && input.lands_here_disabled
                && input.has_pre_land
                && input.has_on_event
                && input.has_status
        }
        Role::Server => conflicts.is_empty() && input.has_status,
        Role::Standalone => false,
    };

    RoleReport {
        role,
        configured: input.configured.map(str::to_string),
        remote: input.remote.map(str::to_string),
        lands_here_disabled: input.lands_here_disabled,
        has_pre_land: input.has_pre_land,
        has_on_event: input.has_on_event,
        has_status: input.has_status,
        has_server_dbs,
        fatal_conflict,
        conflicts,
        warnings,
        installed,
    }
}

fn check_server_conflicts(
    lands_here_disabled: bool,
    has_pre_land: bool,
    has_on_event: bool,
    conflicts: &mut Vec<(&'static str, String)>,
) {
    if lands_here_disabled {
        conflicts.push((
            "lands_here_disabled",
            "服务器仓库设置了 aigit.landHere false，会锁死服务器主干落地：\
             请清除 aigit.landHere（检查 git config --show-origin --get-all aigit.landHere）"
                .to_string(),
        ));
    }
    if has_pre_land || has_on_event {
        conflicts.push((
            "role_conflict",
            "服务器仓库仍登记了客户端钩子（aigit.preLand / aigit.onEvent）：\
             请先运行 aigit upstream uninstall 再运行 aigit upstream install --server"
                .to_string(),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_implicit(
    has_remote: bool,
    lands_here_disabled: bool,
    has_pre_land: bool,
    has_on_event: bool,
    has_status: bool,
    has_server_dbs: bool,
    conflicts: &mut Vec<(&'static str, String)>,
    warnings: &mut Vec<String>,
) -> Role {
    if has_remote {
        if has_server_dbs {
            warnings.push(
                "已配置 aigit-upstream.remote（按客户端处理），但数据目录下存在 server.db / mail.db；\
                 角色只按配置判定，不会因库文件切成服务器"
                    .to_string(),
            );
        }
        Role::Client
    } else if lands_here_disabled || has_pre_land || has_on_event {
        conflicts.push((
            "role_conflict",
            "未配置 aigit-upstream.remote，但仍留着客户端配置（aigit.landHere=false 或 aigit.preLand/aigit.onEvent）：\
             本机落地会被拦住；请配回远端，或运行 aigit upstream uninstall 恢复单机模式"
                .to_string(),
        ));
        if has_server_dbs {
            warnings.push(
                "数据目录下存在 server.db / mail.db，但配置仍残留客户端项；\
                 请先运行 aigit upstream uninstall 再运行 aigit upstream install --server"
                    .to_string(),
            );
        }
        Role::Client
    } else if has_status {
        Role::Server
    } else if has_server_dbs {
        warnings.push(
            "未配置 aigit-upstream.role，但数据目录下存在 server.db / mail.db，暂按旧版服务器兼容处理；\
             请运行 aigit upstream install --server 显式写入角色配置"
                .to_string(),
        );
        Role::Server
    } else {
        Role::Standalone
    }
}

/// 全插件唯一的角色检查入口：所有命令、钩子与服务器 RPC 均经此按 [`Need`] 校验。
pub fn check(cfg: &Config, need: Need) -> Result<()> {
    if let Some(msg) = &cfg.role.fatal_conflict {
        return crate::err("role_conflict", msg.clone());
    }
    match need {
        Need::Any => Ok(()),
        Need::Client => match cfg.role.role {
            Role::Server => crate::err(
                "role_conflict",
                "当前仓库角色是 server，不是客户端，不能运行同步、重置或守护进程命令",
            ),
            Role::Standalone => {
                if let Some((code, msg)) = cfg.role.conflicts.first() {
                    crate::err(*code, msg.clone())
                } else {
                    crate::err(
                        "no_remote",
                        "没有配 aigit-upstream.remote（一个 git 远端的名字），不同步",
                    )
                }
            }
            Role::Client => {
                if let Some((code, msg)) = cfg.role.conflicts.first() {
                    return crate::err(*code, msg.clone());
                }
                if cfg.remote.is_none() {
                    return crate::err(
                        "no_remote",
                        "没有配 aigit-upstream.remote（一个 git 远端的名字），不同步",
                    );
                }
                Ok(())
            }
        },
        Need::ClientHook => match cfg.role.role {
            Role::Server => crate::err(
                "role_conflict",
                "当前仓库角色是 server，不能运行客户端 pre-land 钩子",
            ),
            Role::Client | Role::Standalone => Ok(()),
        },
        Need::ServerRpc => {
            if cfg.role.role == Role::Client {
                return crate::err(
                    "role_conflict",
                    "目标仓库配置为客户端角色（含 aigit-upstream.remote 或 role=client），拒绝作为服务器同步",
                );
            }
            check_server_fatal(cfg)
        }
        Need::ServerOnly => {
            if cfg.role.role != Role::Server {
                return crate::err(
                    "role_conflict",
                    "当前仓库不是服务器角色，不能向远端信箱写入命令（请先在服务器仓库运行 aigit upstream install --server）",
                );
            }
            check_server_fatal(cfg)
        }
    }
}

/// 服务器致命配置冲突的统一判断（`Need::ServerRpc` 与 `Need::ServerOnly` 共用）：
/// 检查全部冲突，只要命中 `lands_here_disabled` 或 `role_conflict` 就拒。
fn check_server_fatal(cfg: &Config) -> Result<()> {
    if !cfg.lands_here {
        return crate::err(
            "lands_here_disabled",
            "服务器仓库设置了 aigit.landHere false，无法推进主干落地，已拒绝同步；请检查服务器 git config aigit.landHere",
        );
    }
    if cfg.has_pre_land || cfg.has_on_event {
        return crate::err(
            "role_conflict",
            "服务器仓库仍登记了客户端钩子（aigit.preLand / aigit.onEvent），拒绝作为服务器同步",
        );
    }
    for (code, msg) in &cfg.role.conflicts {
        if *code == "lands_here_disabled" || *code == "role_conflict" {
            return crate::err(*code, msg.clone());
        }
    }
    Ok(())
}
