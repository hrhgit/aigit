//! `aigit multi uninstall`：先撤登记让常驻退出、再拿 `round.lock` 注销远端现状单与版本引用、
//! 清理本机追踪引用、配置与整个 `<数据目录>/multi/` 目录。

use crate::config::Config;
use crate::forget;
use crate::identity::{self, SelfManifestState};
use crate::refs;
use crate::remote;
use crate::sweep;
use crate::{
    CenterConn, MainInfo, NAME, REGISTER_POINTS, Repo, Result, SUBSCRIBED_EVENTS,
    acquire_round_lock, err, now,
};
use aigit_plugin_kit::aigit::set_registered_points_with_events;
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::time::{Duration, Instant};

/// 执行 `aigit multi uninstall`：本机的中心、主干、改动都不动。
pub fn uninstall(repo: &Repo) -> Result<(Value, String)> {
    // 严格读配置：配置写错直接报 config 错，不静默跳过清理（F-26）。
    let cfg = Config::load(repo)?;

    // 先撤登记（常驻程序看到不再登记后会自己退出，且新事件不再拉起它）。
    let reg = set_registered_points_with_events(
        &repo.common_dir,
        NAME,
        REGISTER_POINTS,
        SUBSCRIBED_EVENTS,
        false,
    )?;
    let reg_installed = reg["installed"].as_bool().unwrap_or(false);
    let reg_changed = reg["changed"].as_bool().unwrap_or(false);
    let still: Vec<String> = reg["still"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // 等 round.lock（确保不与正在跑的一轮并发改写引用/状态）。
    let round_lock = acquire_round_lock(repo)?;

    let mut center = CenterConn::new(&repo.common_dir);
    let main_info = match center.main_info(false) {
        Ok(info) => Some(info),
        Err(e) if e.code == "not_initialized" => None,
        Err(e) => return Err(e),
    };

    let (remote_cleaned, deleted_refs, warning, can_clear_config) =
        cleanup_remote_if_needed(repo, &cfg, &mut center, main_info.as_ref());

    let mut cfg_changed = false;
    if can_clear_config {
        if let Some(remote_name) = cfg.remote.as_deref() {
            delete_local_remote_refs(repo, remote_name)?;
        }
        cfg_changed = unset_local_multi_config(repo)?;
    }

    // 删除 multi/ 里的 state.json、daemon.log、round.lock、daemon.lock 及目录本身。
    drop(round_lock);
    cleanup_multi_dir(repo);

    let out = json!({
        "ok": true,
        "installed": reg_installed,
        "changed": reg_changed || cfg_changed,
        "still": still,
        "remote_cleaned": remote_cleaned,
        "deleted_refs": deleted_refs,
        "warning": warning,
    });
    let mut lines = vec![
        "aigit-multi：已退出多机同步，撤掉登记与本地状态（本机中心、主干和改动未动）".to_string(),
    ];
    if remote_cleaned {
        lines.push(format!(
            "远端现状单已标为已注销，删除 {deleted_refs} 个版本引用"
        ));
    }
    if !still.is_empty() {
        lines.push(format!(
            "提示：全局或系统配置里仍登记在 {}，需在对应配置文件撤掉",
            still.join("、")
        ));
    }
    if let Some(w) = &warning {
        lines.push(format!("提示：{w}"));
    }
    Ok((out, lines.join("\n")))
}

fn cleanup_remote_if_needed(
    repo: &Repo,
    cfg: &Config,
    center: &mut CenterConn,
    main_info: Option<&MainInfo>,
) -> (bool, usize, Option<String>, bool) {
    let (Some(remote_name), Some(info)) = (cfg.remote.as_deref(), main_info) else {
        return (false, 0, None, true);
    };
    if !cfg.versions {
        return (false, 0, None, true);
    }
    match cleanup_remote_self(
        repo,
        remote_name,
        center,
        info,
        cfg.remote_timeout_duration(),
    ) {
        Ok((cleaned, del, partial_warn)) => (cleaned, del, partial_warn, true),
        Err(e) => (
            false,
            0,
            Some(format!(
                "未能清理远端 {remote_name} 上的现状单与版本引用（{}）；本机已撤掉插件登记并保留 aigit-multi.remote，联网后重跑 aigit multi uninstall 可补清远端",
                e.message
            )),
            false,
        ),
    }
}

fn cleanup_remote_self(
    repo: &Repo,
    remote_name: &str,
    center: &mut CenterConn,
    main_info: &MainInfo,
    timeout: Option<Duration>,
) -> Result<(bool, usize, Option<String>)> {
    let remote_refs =
        remote::ask(repo, remote_name, &main_info.branch, timeout).map_err(|e| e.into_error())?;
    let self_oid = remote_refs
        .machines
        .get(&main_info.machine)
        .map(String::as_str);
    let self_sync = identity::sync_self_manifest(
        repo,
        remote_name,
        &main_info.machine,
        &repo.site(),
        self_oid,
        timeout,
    )
    .map_err(|e| e.into_error())?;

    let SelfManifestState::Own(m) = self_sync.state else {
        // 远端没有、已注销、异地同号或更新格式：不动远端现状单。
        return Ok((false, 0, None));
    };
    let r_oid = self_sync.remote_oid.expect("Own implies remote_oid");
    let prev_seq = self_sync.prev_seq.unwrap_or(m.seq);

    // 共用 forget_machine：先 CAS 换成已注销，换成了才删版本引用。
    let pushed = forget::forget_machine(
        repo,
        remote_name,
        &main_info.machine,
        &r_oid,
        &m,
        prev_seq,
        now(),
        timeout,
    )?;
    let swept = sweep::sweep_machine(
        repo,
        remote_name,
        center,
        &main_info.machine,
        &main_info.machine,
        &BTreeSet::new(),
        timeout,
    )
    .map_err(|e| e.into_error())?;
    let total_deleted = pushed.deleted_refs + swept.deleted;
    let remaining_failed = swept
        .failed
        .max(pushed.failed_deletes.saturating_sub(swept.deleted));
    let warn = (remaining_failed > 0)
        .then(|| format!("远端现状单已注销，但仍有 {remaining_failed} 个远端版本引用未能删除"));
    Ok((true, total_deleted, warn))
}

fn delete_local_remote_refs(repo: &Repo, remote_name: &str) -> Result<()> {
    let prefix = refs::local_remote_prefix(remote_name);
    let list = repo.list_refs(&prefix)?;
    for refname in list.keys() {
        repo.delete_ref(refname)?;
    }
    Ok(())
}

fn unset_local_multi_config(repo: &Repo) -> Result<bool> {
    let pairs = repo.config_local_regexp(r"^aigit-multi\.")?;
    if pairs.is_empty() {
        return Ok(false);
    }
    let mut seen = BTreeSet::new();
    for (k, _) in pairs {
        if seen.insert(k.clone()) {
            let out = repo.run(&["config", "--local", "--unset-all", &k])?;
            if out.code != 0 && out.code != 5 {
                return err(
                    "config",
                    format!("清除本地配置 {k} 失败：{}", out.stderr.trim()),
                );
            }
        }
    }
    Ok(true)
}

fn cleanup_multi_dir(repo: &Repo) {
    // 若常驻刚收到撤登记，短暂等它退出释放 daemon.lock（跨平台尤其是 Windows 需要先放锁再删文件）。
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match fsutil::probe_lock_busy(&repo.daemon_lock_path()) {
            Ok(true) => std::thread::sleep(Duration::from_millis(25)),
            _ => break,
        }
    }
    for path in [
        repo.state_path(),
        repo.daemon_log_path(),
        repo.round_lock_path(),
        repo.daemon_lock_path(),
    ] {
        // 清理残留文件失败（例如刚被外部删掉或 Windows 锁未彻底释放）不阻塞卸载收尾。
        let _ = fsutil::remove_file_with_retry(&path);
    }
    match fs::remove_dir_all(&repo.state_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        // 目录里若有外部残留或仍被占的锁，不让已撤登记的 uninstall 报错失败。
        Err(_) => {}
    }
}
