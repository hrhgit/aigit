//! `aigit multi install`：六步上手（核对本机、核对远端、核对历史、试写现状单、
//! 记配置、登记并走第一轮），每步不成就停在该步；`--dry-run` 不写任何引用或配置。

use crate::config::{Config, GITHUB_PUSH_INTERVAL, is_github_url};
use crate::install_report::{dry_run_report, render_install_text};
use crate::manifest::{self, Manifest, ParsedManifest};
use crate::remote::{self, FetchSpec, PushItemStatus, PushOp, RejectKind, RemoteRefs};
use crate::round::{self, RoundOpts};
use crate::trunk::{self, Relation};
use crate::{
    CenterConn, Error, MANIFEST_FORMAT, MainInfo, NAME, REGISTER_POINTS, Repo, Result,
    SUBSCRIBED_EVENTS, err, now, short_id,
};
use aigit_plugin_kit::aigit::{find_plugin, set_registered_points_with_events};
use aigit_plugin_kit::fsutil;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// 最低要求的 git 版本（与 `docs/core/platforms.md` 一致）。
const MIN_GIT_VERSION: (u32, u32) = (2, 43);

/// `aigit multi install` 的命令行参数。
#[derive(Debug, Clone)]
pub struct InstallOpts {
    pub remote: String,
    pub dry_run: bool,
    pub moved: bool,
    pub main_only: bool,
}

/// 执行 `aigit multi install <remote> [--dry-run] [--moved] [--main-only]`。
pub fn install(repo: &Repo, opts: &InstallOpts) -> Result<(Value, String)> {
    // 第 1 步：核对本机；第 2 步：核对远端。
    let mut center = CenterConn::new(&repo.common_dir);
    let main_info = step1_check_local(repo, &mut center)?;
    let (remote_url, remote_refs) = step2_check_remote(repo, &opts.remote, &main_info.branch)?;

    let self_site = repo.site();
    let notices = build_notices(opts.main_only, &opts.remote, &remote_url, &self_site);
    let raw_url = repo
        .config(&format!("remote.{}.url", opts.remote))
        .ok()
        .flatten();
    let github = is_github_url(&remote_url) || raw_url.as_deref().is_some_and(is_github_url);

    if opts.dry_run {
        return dry_run_report(
            repo,
            opts,
            &main_info,
            &remote_url,
            &remote_refs,
            &notices,
            github,
        );
    }

    // 第 3 步：核对历史；第 4 步：试写现状单（--main-only 跳过）。
    let (trunk_rel, pushed_main_initial) =
        step3_check_history(repo, &opts.remote, &main_info, &remote_refs)?;
    if !opts.main_only {
        step4_probe_manifest(
            repo,
            &opts.remote,
            &main_info,
            &self_site,
            &remote_refs,
            opts.moved,
        )?;
    }

    // 第 5 步：记配置；第 6 步：登记插件并走第一轮。
    let set_github_interval = step5_write_config(repo, opts, github)?;
    step6_register_and_report(
        repo,
        opts,
        &mut center,
        &remote_url,
        &remote_refs,
        &notices,
        set_github_interval,
        trunk_rel,
        pushed_main_initial,
    )
}

fn step1_check_local(repo: &Repo, center: &mut CenterConn) -> Result<MainInfo> {
    check_git_version(repo)?;
    let main_info = center.main_info(false).map_err(|e| {
        if e.code == "not_initialized" {
            Error::new(
                "not_initialized",
                "步骤 1（核对本机）失败：这里还不是 aigit 中心，先运行 aigit init",
            )
        } else {
            Error::new(e.code, format!("步骤 1（核对本机）失败：{}", e.message))
        }
    })?;
    if find_plugin(repo, NAME).is_none() {
        return err(
            "plugin_not_found",
            "步骤 1（核对本机）失败：找不到插件程序 aigit-multi；把它放进 PATH 或配进 aigit.pluginPath",
        );
    }
    Ok(main_info)
}

fn step2_check_remote(
    repo: &Repo,
    remote_name: &str,
    branch: &str,
) -> Result<(String, RemoteRefs)> {
    let remote_url = resolve_remote_url(repo, remote_name)?;
    let remote_refs = remote::ask(repo, remote_name, branch).map_err(|e| {
        Error::new(
            e.code(),
            format!(
                "步骤 2（核对远端）失败：无法访问远端 {remote_name}（{remote_url}）：{}",
                e.message()
            ),
        )
    })?;
    Ok((remote_url, remote_refs))
}

fn step5_write_config(repo: &Repo, opts: &InstallOpts, github: bool) -> Result<bool> {
    repo.checked(&["config", "aigit-multi.remote", &opts.remote])?;
    if opts.main_only {
        repo.checked(&["config", "aigit-multi.versions", "false"])?;
    } else {
        let _ = repo.run(&["config", "--unset-all", "aigit-multi.versions"]);
    }
    if github {
        let val = GITHUB_PUSH_INTERVAL.to_string();
        repo.checked(&["config", "aigit-multi.pushInterval", &val])?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[allow(clippy::too_many_arguments)]
fn step6_register_and_report(
    repo: &Repo,
    opts: &InstallOpts,
    center: &mut CenterConn,
    remote_url: &str,
    remote_refs: &RemoteRefs,
    notices: &[String],
    set_github_interval: bool,
    trunk_rel: Relation,
    pushed_main_initial: bool,
) -> Result<(Value, String)> {
    let reg = set_registered_points_with_events(
        &repo.common_dir,
        NAME,
        REGISTER_POINTS,
        SUBSCRIBED_EVENTS,
        true,
    )?;
    let changed = reg["changed"].as_bool().unwrap_or(false);

    let cfg = Config::load(repo)?;
    let first_round = if let Some(_lock) = fsutil::try_lock_exclusive(&repo.lock_path())? {
        Some(round::run_one(
            repo,
            &cfg,
            center,
            RoundOpts {
                respect_push_interval: false,
                force_full: true,
            },
        )?)
    } else {
        None
    };

    let remote_machines = first_round
        .as_ref()
        .map(|r| r.remote_machines)
        .unwrap_or_else(|| remote_refs.machines.len());
    let received = first_round
        .as_ref()
        .map(|r| r.published_theirs.len())
        .unwrap_or(0);
    let pushed_main = pushed_main_initial || first_round.as_ref().is_some_and(|r| r.pushed_main);
    let pushed_versions = first_round.as_ref().map(|r| r.pushed_versions).unwrap_or(0);
    let final_rel = first_round
        .as_ref()
        .and_then(|r| r.trunk_relation)
        .unwrap_or(trunk_rel);

    let out = json!({
        "ok": true,
        "installed": true,
        "changed": changed,
        "dry_run": false,
        "remote": opts.remote,
        "url": remote_url,
        "versions": !opts.main_only,
        "github_push_interval": set_github_interval.then_some(GITHUB_PUSH_INTERVAL),
        "notices": notices,
        "trunk_relation": final_rel.as_str(),
        "remote_machines": remote_machines,
        "received": received,
        "pushed_main": pushed_main,
        "pushed_versions": pushed_versions,
    });
    let text = render_install_text(
        opts,
        remote_url,
        notices,
        set_github_interval,
        final_rel,
        remote_machines,
        received,
        pushed_main,
        pushed_versions,
    );
    Ok((out, text))
}

fn check_git_version(repo: &Repo) -> Result<()> {
    let text = repo.ok(&["--version"])?;
    let Some((maj, min)) = parse_git_version(&text) else {
        return err(
            "git",
            format!("步骤 1（核对本机）失败：无法识别 git 版本输出：{text}"),
        );
    };
    if (maj, min) < MIN_GIT_VERSION {
        return err(
            "git",
            format!(
                "步骤 1（核对本机）失败：git 版本 {maj}.{min} 过旧，需要 {}.{} 以上",
                MIN_GIT_VERSION.0, MIN_GIT_VERSION.1
            ),
        );
    }
    Ok(())
}

/// 从 `git version 2.56.1` / `git version 2.45.0.windows.1` 提取 `(major, minor)`。
pub fn parse_git_version(raw: &str) -> Option<(u32, u32)> {
    for tok in raw.split_whitespace() {
        let mut parts = tok.split('.');
        if let (Some(a), Some(b)) = (parts.next(), parts.next())
            && let (Ok(maj), Ok(min)) = (a.parse::<u32>(), b.parse::<u32>())
        {
            return Some((maj, min));
        }
    }
    None
}

fn resolve_remote_url(repo: &Repo, remote_name: &str) -> Result<String> {
    let out = repo.run(&["remote", "get-url", remote_name])?;
    if out.code == 0 {
        let url = out.text();
        if !url.is_empty() {
            return Ok(url);
        }
    }
    if looks_like_url_or_path(remote_name) {
        return err(
            "usage",
            format!(
                "步骤 2（核对远端）失败：参数 `{remote_name}` 看起来是地址而不是 git 远端名；请先运行 `git remote add origin {remote_name}`，再运行 `aigit multi install origin`"
            ),
        );
    }
    err(
        "remote_not_found",
        format!(
            "步骤 2（核对远端）失败：本机没有名为 `{remote_name}` 的 git 远端；请先运行 `git remote add {remote_name} <地址>`"
        ),
    )
}

fn looks_like_url_or_path(s: &str) -> bool {
    s.contains("://")
        || s.contains('/')
        || s.contains('\\')
        || s.contains(':')
        || s.contains('@')
        || s.ends_with(".git")
        || std::path::Path::new(s).exists()
}

fn build_notices(main_only: bool, remote_name: &str, url: &str, site: &str) -> Vec<String> {
    if main_only {
        return Vec::new();
    }
    vec![
        format!(
            "说明：这个仓库里每个工作目录正在做的内容（包括还没提交的）会推到远端 {remote_name}（{url}）。如不想上传未落地版本，请加 --main-only。"
        ),
        format!("说明：现状单里会写入本机主机名与仓库路径（{site}）。"),
    ]
}

fn step3_check_history(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    remote_refs: &RemoteRefs,
) -> Result<(Relation, bool)> {
    let main_ref = remote::remote_main_ref(&main_info.branch);
    let shared_ref = remote::local_shared_main_ref(remote_name, &main_info.branch);

    let Some(remote_main) = &remote_refs.main else {
        let report = remote::push(
            repo,
            remote_name,
            &[PushOp::FastForward {
                commit: main_info.main.clone(),
                remote_ref: main_ref.clone(),
            }],
        )
        .map_err(|e| {
            Error::new(
                e.code(),
                format!(
                    "步骤 3（核对历史）失败：推送本机主干到远端失败：{}",
                    e.message()
                ),
            )
        })?;
        if let Some(PushItemStatus::Rejected { kind, summary }) = report.status_of(&main_ref) {
            let code = match kind {
                RejectKind::RemoteRejected => "refs_refused",
                _ => "remote",
            };
            return err(
                code,
                format!("步骤 3（核对历史）失败：推送本机主干被拒（{summary}）"),
            );
        }
        repo.update_ref(&shared_ref, &main_info.main)?;
        return Ok((Relation::Same, true));
    };

    remote::fetch(
        repo,
        remote_name,
        &[FetchSpec {
            remote_ref: main_ref,
            local_ref: shared_ref,
        }],
    )
    .map_err(|e| {
        Error::new(
            e.code(),
            format!("步骤 3（核对历史）失败：拉取远端主干失败：{}", e.message()),
        )
    })?;

    let mb = repo.run(&["merge-base", &main_info.main, remote_main])?;
    if mb.code != 0 {
        return err(
            "unrelated",
            format!(
                "步骤 3（核对历史）失败：本机主干（{}）与远端 {}（{}）没有共同的提交，请先人工决定留哪一边",
                short_id(&main_info.main),
                main_info.branch,
                short_id(remote_main)
            ),
        );
    }
    let rel = trunk::relation(repo, &main_info.main, Some(remote_main))?;
    Ok((rel, false))
}

struct ProbeSeed {
    lease: Option<String>,
    prev_seq: Option<i64>,
    changes: BTreeMap<String, manifest::ChangeEntry>,
    kept: BTreeMap<String, manifest::KeptEntry>,
}

fn load_probe_seed(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    self_site: &str,
    remote_refs: &RemoteRefs,
    prev_local_seq: Option<i64>,
    moved: bool,
) -> Result<ProbeSeed> {
    let Some(r_oid) = remote_refs.machines.get(self_machine) else {
        return Ok(ProbeSeed {
            lease: None,
            prev_seq: prev_local_seq,
            changes: BTreeMap::new(),
            kept: BTreeMap::new(),
        });
    };
    let own_ref = remote::machine_ref(self_machine);
    let local_copy = remote::local_remote_machine_ref(remote_name, self_machine);
    if repo.read_ref(&local_copy)?.as_deref() != Some(r_oid.as_str()) {
        remote::fetch(
            repo,
            remote_name,
            &[FetchSpec {
                remote_ref: own_ref,
                local_ref: local_copy,
            }],
        )
        .map_err(|e| {
            Error::new(
                e.code(),
                format!(
                    "步骤 4（试写现状单）失败：拉取远端现状单失败：{}",
                    e.message()
                ),
            )
        })?;
    }
    match manifest::read_commit(repo, r_oid)? {
        ParsedManifest::UnsupportedFormat { format, .. } => err(
            "format",
            format!(
                "步骤 4（试写现状单）失败：远端已有更新格式（第 {format} 版）的现状单，请升级 aigit-multi"
            ),
        ),
        ParsedManifest::Active(m) => {
            if m.site != self_site && !moved {
                return err(
                    "duplicate_machine",
                    format!(
                        "步骤 4（试写现状单）失败：另一个地方（{}）在用同一个机器号；如果是拷出来的，删掉 .git/aigit/ 重新 aigit init；如果是本机仓库搬了位置，加 --moved 重跑",
                        m.site
                    ),
                );
            }
            let seq = prev_local_seq.map_or(m.seq, |ls| ls.max(m.seq));
            Ok(ProbeSeed {
                lease: Some(r_oid.clone()),
                prev_seq: Some(seq),
                changes: m.changes,
                kept: m.kept,
            })
        }
        ParsedManifest::Forgotten(f) => {
            let seq = prev_local_seq.map_or(f.seq, |ls| ls.max(f.seq));
            Ok(ProbeSeed {
                lease: Some(r_oid.clone()),
                prev_seq: Some(seq),
                changes: BTreeMap::new(),
                kept: BTreeMap::new(),
            })
        }
    }
}

fn step4_probe_manifest(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    self_site: &str,
    remote_refs: &RemoteRefs,
    moved: bool,
) -> Result<()> {
    let own_ref = remote::machine_ref(&main_info.machine);
    let local_copy = remote::local_remote_machine_ref(remote_name, &main_info.machine);
    let prev_local_oid = repo.read_ref(&own_ref)?;
    let prev_local_seq = prev_local_oid
        .as_deref()
        .and_then(|oid| manifest::read_commit(repo, oid).ok())
        .map(|p| p.seq());

    let seed = load_probe_seed(
        repo,
        remote_name,
        &main_info.machine,
        self_site,
        remote_refs,
        prev_local_seq,
        moved,
    )?;

    let probe = Manifest {
        format: MANIFEST_FORMAT,
        machine: main_info.machine.clone(),
        name: repo.machine_name(&main_info.machine),
        site: self_site.to_string(),
        written: now(),
        seq: manifest::next_seq(main_info.last_event, seed.prev_seq),
        main: main_info.main.clone(),
        merge_rules: main_info.merge_rules.clone(),
        changes: seed.changes,
        kept: seed.kept,
    };
    let oid = manifest::write_active_commit(repo, &probe)?;
    repo.update_ref(&own_ref, &oid)?;

    let report = remote::push(
        repo,
        remote_name,
        &[PushOp::ReplaceWithLease {
            commit: oid.clone(),
            remote_ref: own_ref.clone(),
            expect_oid: seed.lease,
        }],
    )
    .map_err(|e| {
        restore_ref(repo, &own_ref, prev_local_oid.as_deref());
        Error::new(
            e.code(),
            format!("步骤 4（试写现状单）失败：推送现状单失败：{}", e.message()),
        )
    })?;

    if let Some(PushItemStatus::Rejected { kind, summary }) = report.status_of(&own_ref) {
        restore_ref(repo, &own_ref, prev_local_oid.as_deref());
        return match kind {
            RejectKind::RemoteRejected => err(
                "refs_refused",
                format!(
                    "步骤 4（试写现状单）失败：远端不收 refs/aigit/… 引用（{summary}）；换一个支持自定义引用的远端，或者加 --main-only 只共用主干"
                ),
            ),
            RejectKind::StaleLease => err(
                "duplicate_machine",
                format!(
                    "步骤 4（试写现状单）失败：远端现状单刚被别处改写（{summary}）；确认不是重复机器号后重试"
                ),
            ),
            _ => err(
                "remote",
                format!("步骤 4（试写现状单）失败：推送现状单被拒（{summary}）"),
            ),
        };
    }

    let _ = repo.update_ref(&local_copy, &oid);
    Ok(())
}

fn restore_ref(repo: &Repo, refname: &str, prev: Option<&str>) {
    match prev {
        Some(old) => {
            let _ = repo.update_ref(refname, old);
        }
        None => {
            let _ = repo.delete_ref(refname);
        }
    }
}
