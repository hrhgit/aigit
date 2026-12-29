//! 多机引用命名规则：所有远端与本机抄本引用的拼接与解析集中在一处。

/// 远端主干分支引用名：`refs/heads/<branch>`。
pub fn remote_main_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// 从 `refs/heads/<branch>` 解析出短分支名 `<branch>`（非空）。
pub fn parse_head_ref(refname: &str) -> Option<&str> {
    let rest = refname.strip_prefix("refs/heads/")?;
    (!rest.is_empty()).then_some(rest)
}

/// 本机跟踪共有主干的引用名：`refs/remotes/<remote>/<branch>`。
pub fn local_shared_main_ref(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}

/// 远端机器现状单引用名：`refs/aigit/machines/<machine>`。
pub fn machine_ref(machine: &str) -> String {
    format!("refs/aigit/machines/{machine}")
}

/// 从 `refs/aigit/machines/<machine>` 解析出 `<machine>`。
pub fn parse_machine_ref(refname: &str) -> Option<&str> {
    parse_prefixed_machine("refs/aigit/machines/", refname)
}

/// 本机存放某远端全部追踪引用的前缀：`refs/aigit/remote/<remote>/`。
pub fn local_remote_prefix(remote: &str) -> String {
    format!("refs/aigit/remote/{remote}/")
}

/// 本机存放某远端“已收下”现状单抄本的引用名：`refs/aigit/remote/<remote>/machines/<machine>`。
pub fn local_remote_machine_ref(remote: &str, machine: &str) -> String {
    format!("refs/aigit/remote/{remote}/machines/{machine}")
}

/// 本机存放某远端全部“已收下”现状单抄本的前缀。
pub fn local_remote_machines_prefix(remote: &str) -> String {
    format!("refs/aigit/remote/{remote}/machines/")
}

/// 本机存放某远端“上次看见”现状单的引用名：`refs/aigit/remote/<remote>/seen/machines/<machine>`。
pub fn local_seen_machine_ref(remote: &str, machine: &str) -> String {
    format!("refs/aigit/remote/{remote}/seen/machines/{machine}")
}

/// 本机存放某远端全部“上次看见”现状单的前缀。
pub fn local_seen_machines_prefix(remote: &str) -> String {
    format!("refs/aigit/remote/{remote}/seen/machines/")
}

/// 从带 `<prefix>` 的机器引用名解析出 `<machine>`（非空且不含 `/`）。
pub fn parse_prefixed_machine<'a>(prefix: &str, refname: &'a str) -> Option<&'a str> {
    let rest = refname.strip_prefix(prefix)?;
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest)
}

/// 远端和本机中心共用的版本引用名：`refs/aigit/v/<change>/<commit>`。
pub fn version_ref(change: &str, commit: &str) -> String {
    format!("refs/aigit/v/{change}/{commit}")
}

/// 固定版本以发布机器分组，和中心的改动号使用不同的名字。
pub fn pin_group(machine: &str) -> String {
    format!("pin-{machine}")
}

pub const DRAFT_PINS_PREFIX: &str = "refs/aigit/draft-pins/";

/// 远端版本引用的通配符前缀。
pub const REMOTE_VERSIONS_GLOB: &str = "refs/aigit/v/*";

/// 远端现状单引用的通配符前缀。
pub const REMOTE_MACHINES_GLOB: &str = "refs/aigit/machines/*";

/// 远端全部分支引用的通配符前缀（仅 `install` 核对主分支名时使用）。
pub const REMOTE_HEADS_GLOB: &str = "refs/heads/*";

/// 本机暂存某远端版本引用的名字：`refs/aigit/remote/<remote>/v/<change>/<commit>`。
pub fn local_remote_version_ref(remote: &str, change: &str, commit: &str) -> String {
    format!("refs/aigit/remote/{remote}/v/{change}/{commit}")
}

/// 本机暂存某远端全部版本引用的前缀。
pub fn local_remote_versions_prefix(remote: &str) -> String {
    format!("refs/aigit/remote/{remote}/v/")
}

/// 本机暂存某远端单个改动的版本引用前缀。
pub fn local_remote_change_versions_prefix(remote: &str, change: &str) -> String {
    format!("refs/aigit/remote/{remote}/v/{change}/")
}

/// 从 `refs/aigit/v/<change>/<commit>` 解析出 `(change, commit)`。
pub fn parse_version_ref(refname: &str) -> Option<(&str, &str)> {
    let rest = refname.strip_prefix("refs/aigit/v/")?;
    let (change, commit) = rest.split_once('/')?;
    if change.is_empty() || commit.is_empty() || commit.contains('/') {
        return None;
    }
    Some((change, commit))
}

/// 从 `refs/aigit/remote/<remote>/v/<change>/<commit>` 解析出 `(change, commit)`。
pub fn parse_remote_version_ref<'a>(remote: &str, refname: &'a str) -> Option<(&'a str, &'a str)> {
    let prefix = local_remote_versions_prefix(remote);
    let rest = refname.strip_prefix(&prefix)?;
    let (change, commit) = rest.split_once('/')?;
    if change.is_empty() || commit.is_empty() || commit.contains('/') {
        return None;
    }
    Some((change, commit))
}
