//! 多机引用命名规则：所有远端与本机抄本引用的拼接与解析集中在一处。

/// 远端主干分支引用名：`refs/heads/<branch>`。
pub fn remote_main_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// 本机跟踪共有主干的引用名：`refs/remotes/<remote>/<branch>`。
pub fn local_shared_main_ref(remote: &str, branch: &str) -> String {
    format!("refs/remotes/{remote}/{branch}")
}

/// 远端和本机自己的现状单引用名：`refs/aigit/machines/<machine>`。
pub fn machine_ref(machine: &str) -> String {
    format!("refs/aigit/machines/{machine}")
}

/// 本机存放某远端现状单抄本的引用名：`refs/aigit/remote/<remote>/machines/<machine>`。
pub fn local_remote_machine_ref(remote: &str, machine: &str) -> String {
    format!("refs/aigit/remote/{remote}/machines/{machine}")
}

/// 本机存放某远端全部现状单抄本的前缀。
pub fn local_remote_machines_prefix(remote: &str) -> String {
    format!("refs/aigit/remote/{remote}/machines/")
}

/// 远端和本机中心共用的版本引用名：`refs/aigit/v/<change>/<commit>`。
pub fn version_ref(change: &str, commit: &str) -> String {
    format!("refs/aigit/v/{change}/{commit}")
}

/// 本机暂存某远端版本引用的名字：`refs/aigit/remote/<remote>/v/<change>/<commit>`。
pub fn local_remote_version_ref(remote: &str, change: &str, commit: &str) -> String {
    format!("refs/aigit/remote/{remote}/v/{change}/{commit}")
}

/// 本机暂存某远端全部版本引用的前缀。
pub fn local_remote_versions_prefix(remote: &str) -> String {
    format!("refs/aigit/remote/{remote}/v/")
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
