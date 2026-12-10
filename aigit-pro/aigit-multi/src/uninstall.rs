//! `aigit multi uninstall`：注销远端自己那份现状单、删掉自己版本引用、撤登记与配置。

use crate::config::Config;
use crate::manifest::{self, ForgottenManifest, ParsedManifest};
use crate::remote::{self, FetchSpec, PushItemStatus, PushOp};
use crate::{CenterConn, MainInfo, NAME, REGISTER_POINTS, Repo, Result, SUBSCRIBED_EVENTS, now};
use aigit_plugin_kit::aigit::set_registered_points_with_events;
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// 执行 `aigit multi uninstall`：本机的中心、主干、改动都不动。
pub fn uninstall(repo: &Repo) -> Result<(Value, String)> {
    let cfg = Config::load(repo).unwrap_or_default();
    let (self_machine, remote_cleaned, deleted_refs, warning) = try_cleanup_remote(repo, &cfg);

    if let Some(m) = &self_machine {
        let _ = repo.delete_ref(&remote::machine_ref(m));
    }
    if let Some(remote_name) = cfg.remote.as_deref() {
        let prefix = format!("refs/aigit/remote/{remote_name}/");
        if let Ok(refs) = repo.list_refs(&prefix) {
            for r in refs.keys() {
                let _ = repo.delete_ref(r);
            }
        }
    }

    let reg = set_registered_points_with_events(
        &repo.common_dir,
        NAME,
        REGISTER_POINTS,
        SUBSCRIBED_EVENTS,
        false,
    )?;
    let reg_changed = reg["changed"].as_bool().unwrap_or(false);
    let cfg_changed = unset_local_multi_config(repo)?;
    let _ = fsutil::remove_file_with_retry(&repo.state_path());

    let out = json!({
        "ok": true,
        "installed": false,
        "changed": reg_changed || cfg_changed,
        "remote_cleaned": remote_cleaned,
        "deleted_refs": deleted_refs,
        "warning": warning,
    });
    let mut lines =
        vec!["aigit-multi：已退出多机同步，撤掉登记与配置（本机中心、主干和改动未动）".to_string()];
    if remote_cleaned {
        lines.push(format!(
            "远端现状单已标为已注销，删除 {deleted_refs} 个版本引用"
        ));
    }
    if let Some(w) = &warning {
        lines.push(format!("提示：{w}"));
    }
    Ok((out, lines.join("\n")))
}

fn try_cleanup_remote(repo: &Repo, cfg: &Config) -> (Option<String>, bool, usize, Option<String>) {
    if !repo.data_dir.join("state.db").is_file() {
        return (None, false, 0, None);
    }
    let mut center = CenterConn::new(&repo.common_dir);
    let Ok(main_info) = center.main_info(false) else {
        return (None, false, 0, None);
    };
    let machine = Some(main_info.machine.clone());
    let Some(remote_name) = cfg.remote.as_deref() else {
        return (machine, false, 0, None);
    };
    if !cfg.versions {
        return (machine, false, 0, None);
    }
    match cleanup_remote_manifest(repo, remote_name, &main_info) {
        Ok((cleaned, del)) => (machine, cleaned, del, None),
        Err(e) => (
            machine,
            false,
            0,
            Some(format!(
                "未能清理远端 {remote_name} 上的现状单与版本引用（{}）；本机已继续撤掉配置与登记",
                e.message
            )),
        ),
    }
}

fn cleanup_remote_manifest(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
) -> Result<(bool, usize)> {
    let remote_refs =
        remote::ask(repo, remote_name, &main_info.branch).map_err(|e| e.into_error())?;
    let Some(r_oid) = remote_refs.machines.get(&main_info.machine) else {
        return Ok((false, 0));
    };
    let local_copy = remote::local_remote_machine_ref(remote_name, &main_info.machine);
    if repo.read_ref(&local_copy)?.as_deref() != Some(r_oid.as_str()) {
        remote::fetch(
            repo,
            remote_name,
            &[FetchSpec {
                remote_ref: remote::machine_ref(&main_info.machine),
                local_ref: local_copy.clone(),
            }],
        )
        .map_err(|e| e.into_error())?;
    }
    let Some((_, ParsedManifest::Active(m))) = manifest::read_ref(repo, &local_copy)? else {
        return Ok((false, 0));
    };
    if m.site != repo.site() {
        return Ok((false, 0));
    }

    let forgotten = ForgottenManifest::new(
        main_info.machine.clone(),
        now(),
        manifest::next_seq(main_info.last_event, Some(m.seq)),
    );
    let f_oid = manifest::write_forgotten_commit(repo, &forgotten)?;
    let mut ops = vec![PushOp::ReplaceWithLease {
        commit: f_oid,
        remote_ref: remote::machine_ref(&main_info.machine),
        expect_oid: Some(r_oid.clone()),
    }];
    let ver_refs = m.desired_version_refs();
    for vr in &ver_refs {
        ops.push(PushOp::Delete {
            remote_ref: vr.clone(),
        });
    }
    let report = remote::push(repo, remote_name, &ops).map_err(|e| e.into_error())?;
    let ok = report
        .status_of(&remote::machine_ref(&main_info.machine))
        .is_some_and(PushItemStatus::is_ok);
    Ok((ok, ver_refs.len()))
}

fn unset_local_multi_config(repo: &Repo) -> Result<bool> {
    let pairs = repo.config_local_regexp(r"^aigit-multi\.")?;
    if pairs.is_empty() {
        return Ok(false);
    }
    let mut seen = BTreeSet::new();
    for (k, _) in pairs {
        if seen.insert(k.clone()) {
            let _ = repo.run(&["config", "--local", "--unset-all", &k]);
        }
    }
    Ok(true)
}
