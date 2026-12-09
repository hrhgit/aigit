//! 唯一的角色来源：统一回答“当前仓库是客户端、服务器还是单机模式”以及配置是否冲突。
//!
//! 规则：
//! - `aigit-upstream.role` 显式写成 `client` 或 `server` 时，按它认定角色，并核对配置是否矛盾；
//! - 未写 `aigit-upstream.role`（默认值，兼顾旧仓和未跑 `install --server` 的裸服务器）时：
//!   - 有 `aigit-upstream.remote` -> `Client`；
//!   - 无 `remote` 但留着 `aigit.landHere false` 或客户端钩子（`aigit.preLand`/`aigit.onEvent`）：
//!     有服务器库（`server.db`/`mail.db`）则认 `Server` 并报配置冲突，否则认 `Client` 并报缺 `remote` 冲突；
//!   - 无 `remote`、无客户端钩子、有 `aigit.status` 登记或已有服务器库 -> `Server`；
//!   - 其余 -> `Standalone`（未启用多机同步）。

use crate::{NAME, Result};
use aigit_plugin_kit::git::Git;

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

/// 仓库角色、安装完整度与配置冲突的只读检查结果（不建库、不建锁、不连网）。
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
    /// 角色与当前配置之间的冲突：每项是 `(alarm_kind, message)`。
    pub conflicts: Vec<(&'static str, String)>,
    /// 按当前角色是否已完整安装好全部必需配置和钩子。
    pub installed: bool,
}

/// 统一读取当前仓库的角色与配置冲突（严格只读）。
pub fn inspect(git: &Git) -> Result<RoleReport> {
    let configured = git
        .config(ROLE_KEY)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let remote = git
        .config("aigit-upstream.remote")?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let lands_here_disabled = crate::install::lands_here_disabled(git)?;
    let has_pre_land = has_point(git, "aigit.preLand")?;
    let has_on_event = has_point(git, "aigit.onEvent")?;
    let has_status = has_point(git, "aigit.status")?;
    let up = git.data_dir.join("upstream");
    let has_server_dbs = up.join("server.db").is_file() || up.join("mail.db").is_file();

    let mut conflicts: Vec<(&'static str, String)> = vec![];
    let role = resolve_role(
        configured.as_deref(),
        remote.is_some(),
        lands_here_disabled,
        has_pre_land,
        has_on_event,
        has_status,
        has_server_dbs,
        &mut conflicts,
    );

    let installed = match role {
        Role::Client => {
            conflicts.is_empty()
                && lands_here_disabled
                && has_pre_land
                && has_on_event
                && has_status
        }
        Role::Server => conflicts.is_empty() && has_status,
        Role::Standalone => false,
    };

    Ok(RoleReport {
        role,
        configured,
        remote,
        lands_here_disabled,
        has_pre_land,
        has_on_event,
        has_status,
        has_server_dbs,
        conflicts,
        installed,
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_role(
    configured: Option<&str>,
    has_remote: bool,
    lands_here_disabled: bool,
    has_pre_land: bool,
    has_on_event: bool,
    has_status: bool,
    has_server_dbs: bool,
    conflicts: &mut Vec<(&'static str, String)>,
) -> Role {
    match configured.map(str::to_ascii_lowercase).as_deref() {
        Some("client") => {
            if !has_remote {
                conflicts.push((
                    "role_conflict",
                    "当前仓库角色是 client（aigit-upstream.role = client），但没有配 aigit-upstream.remote：\
                     请配回远端，或运行 aigit upstream uninstall 恢复单机模式"
                        .to_string(),
                ));
            }
            Role::Client
        }
        Some("server") => {
            if has_remote {
                conflicts.push((
                    "role_conflict",
                    "当前仓库角色是 server（aigit-upstream.role = server），但同时配置了 aigit-upstream.remote：\
                     服务器仓库不能再接上游"
                        .to_string(),
                ));
            }
            check_server_conflicts(lands_here_disabled, has_pre_land, has_on_event, conflicts);
            Role::Server
        }
        Some(other) => {
            conflicts.push((
                "role_conflict",
                format!("不认识的 {ROLE_KEY} 值：{other}（只支持 client 或 server）"),
            ));
            Role::Standalone
        }
        None => infer_implicit_role(
            has_remote,
            lands_here_disabled,
            has_pre_land,
            has_on_event,
            has_status,
            has_server_dbs,
            conflicts,
        ),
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

fn infer_implicit_role(
    has_remote: bool,
    lands_here_disabled: bool,
    has_pre_land: bool,
    has_on_event: bool,
    has_status: bool,
    has_server_dbs: bool,
    conflicts: &mut Vec<(&'static str, String)>,
) -> Role {
    if has_remote {
        Role::Client
    } else if lands_here_disabled || has_pre_land || has_on_event {
        if has_server_dbs {
            check_server_conflicts(lands_here_disabled, has_pre_land, has_on_event, conflicts);
            Role::Server
        } else {
            conflicts.push((
                "role_conflict",
                "未配置 aigit-upstream.remote，但仍留着客户端配置（aigit.landHere=false 或 aigit.preLand/aigit.onEvent）：\
                 本机落地会被拦住；请配回远端，或运行 aigit upstream uninstall 恢复单机模式"
                    .to_string(),
            ));
            Role::Client
        }
    } else if has_status || has_server_dbs {
        Role::Server
    } else {
        Role::Standalone
    }
}

/// 要求当前仓库是配置无冲突且带 `remote` 的客户端；否则显式拒绝并说明原因（不建库、不写警报）。
pub fn require_client(git: &Git) -> Result<RoleReport> {
    let info = inspect(git)?;
    match info.role {
        Role::Server => crate::err(
            "role_conflict",
            "当前仓库角色是 server，不是客户端，不能运行同步或守护进程命令",
        ),
        Role::Standalone => {
            if let Some((_, msg)) = info.conflicts.first() {
                crate::err("config", msg.clone())
            } else {
                crate::err(
                    "no_remote",
                    "没有配 aigit-upstream.remote（一个 git 远端的名字），不同步",
                )
            }
        }
        Role::Client => {
            if let Some((_, msg)) = info.conflicts.first() {
                return crate::err("role_conflict", msg.clone());
            }
            if info.remote.is_none() {
                return crate::err(
                    "no_remote",
                    "没有配 aigit-upstream.remote（一个 git 远端的名字），不同步",
                );
            }
            Ok(info)
        }
    }
}

fn has_point(git: &Git, key: &str) -> Result<bool> {
    Ok(git.config_all(key)?.iter().any(|s| s.trim() == NAME))
}
