//! `aigit multi install`：五步上手（核对本机与配置、核对远端、核对历史、写配置与登记、
//! 走第一轮），每步不成就停在该步并标出步骤号；不再单独推空现状单试写。

use crate::branch_check;
use crate::config::{self, Config, GITHUB_PUSH_INTERVAL, is_github_url};
use crate::daemon_support;
use crate::install_report::{DryRunInput, InstallSummary, dry_run_report, render_install_text};
use crate::manifest::{self, ParsedManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteRefs};
use crate::round::{self, RoundOpts};
use crate::trunk::Relation;
use crate::{
    CenterConn, Error, MainInfo, NAME, REGISTER_POINTS, Repo, Result, SUBSCRIBED_EVENTS,
    acquire_round_lock, err, short_id,
};
use aigit_plugin_kit::aigit::{
    find_plugin_in_dirs, plugin_paths, set_registered_points_with_events,
};
use aigit_plugin_kit::fsutil::FileLock;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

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

struct Step4Result {
    cfg: Config,
    changed: bool,
    set_github_interval: bool,
}

fn step_err(step: u8, title: &str, e: Error) -> Error {
    let prefix = format!("步骤 {step}（{title}）失败：");
    if e.message.starts_with(&prefix) {
        e
    } else {
        Error::new(e.code, format!("{prefix}{}", e.message))
    }
}

/// 执行 `aigit multi install <remote> [--dry-run] [--moved] [--main-only]`。
pub fn install(repo: &Repo, opts: &InstallOpts) -> Result<(Value, String)> {
    // 第 1 步：最先读配置（读不出来立即停，什么都没写），再核对 git、中心与程序路径。
    let (existing_cfg, already_installed) =
        Config::load_with_installed(repo).map_err(|e| step_err(1, "核对本机", e))?;
    let mut center = CenterConn::new(&repo.common_dir);
    let main_info = step1_check_local(repo, &mut center, opts.dry_run)?;

    // 第 2 步：核对远端存在且可连。
    let timeout = existing_cfg.remote_timeout_duration();
    let (remote_url, remote_refs) =
        step2_check_remote(repo, &opts.remote, &main_info.branch, timeout)?;
    let raw_url = repo
        .config(&format!("remote.{}.url", opts.remote))
        .map_err(|e| step_err(2, "核对远端", e))?;
    let github = is_github_url(&remote_url) || raw_url.as_deref().is_some_and(is_github_url);
    let will_set_github_interval = github && !existing_cfg.has_explicit_push_interval;

    if opts.dry_run {
        let effective_versions = if opts.main_only {
            false
        } else {
            config::effective_versions_without_local(repo)
                .map_err(|e| step_err(1, "核对本机", e))?
        };
        let notices = build_notices(effective_versions, &opts.remote, &remote_url, &repo.site());
        return dry_run_report(
            repo,
            &DryRunInput {
                opts,
                main_info: &main_info,
                remote_url: &remote_url,
                remote_refs: &remote_refs,
                notices: &notices,
                already_installed,
                effective_versions,
                will_set_github_interval,
            },
        );
    }

    // 第 3 步：核对历史（有远端主干且本机缺提交时才拉取，无共同提交停下报 unrelated）。
    step3_check_history(repo, &opts.remote, &main_info, &remote_refs, timeout)?;

    // 写配置、登记和第一轮同步都在 round.lock 下串行执行；第一轮结束后放锁再拉起常驻。
    let round_lock = acquire_round_lock(repo).map_err(|e| step_err(4, "写配置与登记", e))?;

    // 第 4 步：写配置与登记插件，重读生效配置（全局 versions=false 时照实反映）。
    let step4 = step4_configure_and_register(repo, opts, will_set_github_interval)?;

    // 第 5 步：跑第一轮，复用第 2 步已问到的远端引用，第一份主干与现状单按三步顺序写出，完成后拉起常驻。
    step5_finish_install(
        repo,
        opts,
        &mut center,
        &step4,
        (&remote_url, remote_refs),
        round_lock,
    )
}

fn step5_finish_install(
    repo: &Repo,
    opts: &InstallOpts,
    center: &mut CenterConn,
    step4: &Step4Result,
    (remote_url, remote_refs): (&str, RemoteRefs),
    round_lock: FileLock,
) -> Result<(Value, String)> {
    let cfg = &step4.cfg;
    let outcome = round::run_one_with_refs(
        repo,
        cfg,
        center,
        RoundOpts {
            respect_push_interval: false,
            force_full: true,
            allow_rejoin: true,
            allow_moved: opts.moved,
            reuse_fetched_peers: true,
        },
        Some(remote_refs),
    )
    .map_err(|e| step_err(5, "第一轮同步", e))?;

    // 第一轮已写完并落盘，释放 round.lock 再后台拉起常驻，避免新常驻等待本进程放锁。
    drop(round_lock);
    let running = if cfg.paused {
        false
    } else {
        daemon_support::ensure_daemon_started(repo, true)
            .map_err(|e| step_err(5, "第一轮同步", e))?;
        true
    };

    let notices = build_notices(cfg.versions, &opts.remote, remote_url, &repo.site());
    let final_rel = outcome.trunk_relation.unwrap_or(Relation::Same);
    let global_versions_off = !opts.main_only && !cfg.versions;

    let out = json!({
        "ok": true,
        "installed": true,
        "changed": step4.changed,
        "dry_run": false,
        "running": running,
        "remote": opts.remote,
        "url": remote_url,
        "versions": cfg.versions,
        "github_push_interval": step4.set_github_interval.then_some(GITHUB_PUSH_INTERVAL),
        "notices": notices,
        "actions": [],
        "trunk_relation": final_rel.as_str(),
        "remote_machines": outcome.remote_machines,
        "active_machines": outcome.active_machines,
        "forgotten_machines": outcome.forgotten_machines,
        "received": outcome.received,
        "pushed_main": outcome.pushed_main,
        "pushed_versions": outcome.pushed_versions,
    });
    let text = render_install_text(&InstallSummary {
        opts,
        remote_url,
        effective_versions: cfg.versions,
        global_versions_off,
        poll_interval: cfg.poll_interval,
        running,
        notices: &notices,
        set_github_interval: step4.set_github_interval,
        rel: final_rel,
        active_machines: outcome.active_machines,
        forgotten_machines: outcome.forgotten_machines,
        received: outcome.received,
        pushed_main: outcome.pushed_main,
        pushed_versions: outcome.pushed_versions,
    });
    Ok((out, text))
}

fn step1_check_local(repo: &Repo, center: &mut CenterConn, on_disk: bool) -> Result<MainInfo> {
    check_git_version(repo)?;
    let main_info = center.main_info(on_disk).map_err(|e| {
        if e.code == "not_initialized" {
            Error::new(
                "not_initialized",
                "步骤 1（核对本机）失败：这里还不是 aigit 中心，先运行 aigit setup",
            )
        } else {
            step_err(1, "核对本机", e)
        }
    })?;
    let recorded = repo
        .config("aigit.multi.program")
        .map_err(|e| step_err(1, "核对本机", e))?;
    if let Some(path) = &recorded
        && !Path::new(path).is_file()
    {
        return err(
            "config",
            format!("步骤 1（核对本机）失败：请修复 aigit.multi.program 指定的程序 {path}"),
        );
    }
    if recorded.is_none()
        && find_plugin_in_dirs(&plugin_paths(repo), NAME).is_none()
        && std::env::current_exe()
            .ok()
            .filter(|p| p.is_file())
            .is_none()
    {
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
    timeout: Option<Duration>,
) -> Result<(String, RemoteRefs)> {
    let remote_url = resolve_remote_url(repo, remote_name)?;
    let remote_refs = remote::ask_for_install(repo, remote_name, branch, timeout).map_err(|e| {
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

fn step3_check_history(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    remote_refs: &RemoteRefs,
    timeout: Option<Duration>,
) -> Result<()> {
    let peer_manifests = load_peer_manifests_for_install(
        repo,
        remote_name,
        &main_info.machine,
        remote_refs,
        timeout,
    )?;
    branch_check::check_install_branch(
        &main_info.branch,
        &main_info.machine,
        remote_name,
        &peer_manifests,
        &remote_refs.heads,
    )
    .map_err(|e| step_err(3, "核对历史", e))?;

    let Some(remote_main) = &remote_refs.main else {
        return Ok(());
    };
    let shared_ref = refs::local_shared_main_ref(remote_name, &main_info.branch);
    let already_has = repo
        .has_commit(remote_main)
        .map_err(|e| step_err(3, "核对历史", e))?;
    if !already_has {
        let main_ref = refs::remote_main_ref(&main_info.branch);
        remote::fetch(
            repo,
            remote_name,
            &[FetchSpec {
                remote_ref: main_ref,
                local_ref: shared_ref.clone(),
            }],
            timeout,
        )
        .map_err(|e| {
            Error::new(
                e.code(),
                format!("步骤 3（核对历史）失败：拉取远端主干失败：{}", e.message()),
            )
        })?;
    }
    let related = repo
        .merge_base_exists(&main_info.main, remote_main)
        .map_err(|e| step_err(3, "核对历史", e))?;
    if !related {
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
    if already_has {
        let local_shared = repo
            .read_ref(&shared_ref)
            .map_err(|e| step_err(3, "核对历史", e))?;
        if local_shared.as_deref() != Some(remote_main.as_str()) {
            repo.update_ref(&shared_ref, remote_main)
                .map_err(|e| step_err(3, "核对历史", e))?;
        }
    }
    Ok(())
}

/// 批量读取本地对象库中已存在的对端现状单（`install` 步骤 3 与 `--dry-run` 预检共用）。
pub(crate) fn read_local_peer_manifests(
    repo: &Repo,
    self_machine: &str,
    remote_refs: &RemoteRefs,
) -> Result<BTreeMap<String, ParsedManifest>> {
    let peers: Vec<(&String, &String)> = remote_refs
        .machines
        .iter()
        .filter(|(mid, _)| mid.as_str() != self_machine)
        .collect();
    if peers.is_empty() {
        return Ok(BTreeMap::new());
    }
    let oids: Vec<String> = peers.iter().map(|(_, oid)| (*oid).clone()).collect();
    let missing: BTreeSet<String> = repo.missing_commits(&oids)?.into_iter().collect();
    let present: Vec<String> = oids
        .into_iter()
        .filter(|oid| !missing.contains(oid))
        .collect();
    let batch = manifest::read_commits_map(repo, &present)?;
    let mut out = BTreeMap::new();
    for (mid, oid) in peers {
        if let Some(Ok(parsed)) = batch.get(oid) {
            out.insert(mid.clone(), parsed.clone());
        }
    }
    Ok(out)
}

/// 仅把缺失的对端现状单对象拉进对象库（不写本机引用与 `FETCH_HEAD`），供 `install` 步骤 3 核对主分支名。
fn load_peer_manifests_for_install(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_refs: &RemoteRefs,
    timeout: Option<Duration>,
) -> Result<BTreeMap<String, ParsedManifest>> {
    let peers: Vec<(&String, &String)> = remote_refs
        .machines
        .iter()
        .filter(|(mid, _)| mid.as_str() != self_machine)
        .collect();
    let oids: Vec<String> = peers.iter().map(|(_, oid)| (*oid).clone()).collect();
    let missing: BTreeSet<String> = repo
        .missing_commits(&oids)
        .map_err(|e| step_err(3, "核对历史", e))?
        .into_iter()
        .collect();
    let missing_refs: Vec<String> = peers
        .iter()
        .filter(|(_, oid)| missing.contains(*oid))
        .map(|(mid, _)| refs::machine_ref(mid))
        .collect();
    if !missing_refs.is_empty() {
        remote::fetch_objects_resilient(repo, remote_name, &missing_refs, timeout).map_err(
            |e| {
                Error::new(
                    e.code(),
                    format!(
                        "步骤 3（核对历史）失败：拉取对端现状单失败：{}",
                        e.message()
                    ),
                )
            },
        )?;
    }
    read_local_peer_manifests(repo, self_machine, remote_refs)
        .map_err(|e| step_err(3, "核对历史", e))
}

fn step4_configure_and_register(
    repo: &Repo,
    opts: &InstallOpts,
    set_github_interval: bool,
) -> Result<Step4Result> {
    let mut changed = false;

    let prev_remote = repo
        .config_local_all("aigit-multi.remote")
        .map_err(|e| step_err(4, "写配置与登记", e))?;
    if prev_remote != [opts.remote.as_str()] {
        repo.set_local_config("aigit-multi.remote", &opts.remote)
            .map_err(|e| step_err(4, "写配置与登记", e))?;
        changed = true;
    }

    let prev_versions = repo
        .config_local_all("aigit-multi.versions")
        .map_err(|e| step_err(4, "写配置与登记", e))?;
    if opts.main_only {
        if prev_versions != ["false"] {
            repo.set_local_config("aigit-multi.versions", "false")
                .map_err(|e| step_err(4, "写配置与登记", e))?;
            changed = true;
        }
    } else if !prev_versions.is_empty() {
        repo.unset_local_config("aigit-multi.versions")
            .map_err(|e| step_err(4, "写配置与登记", e))?;
        changed = true;
    }

    let (_, paused_changed) =
        crate::control::clear_paused(repo).map_err(|e| step_err(4, "写配置与登记", e))?;
    changed |= paused_changed;

    if set_github_interval {
        let val = GITHUB_PUSH_INTERVAL.to_string();
        repo.set_local_config("aigit-multi.pushInterval", &val)
            .map_err(|e| step_err(4, "写配置与登记", e))?;
        changed = true;
    }

    let reg = set_registered_points_with_events(
        &repo.common_dir,
        NAME,
        REGISTER_POINTS,
        SUBSCRIBED_EVENTS,
        true,
    )
    .map_err(|e| step_err(4, "写配置与登记", e))?;
    changed |= reg["changed"].as_bool().unwrap_or(false);
    changed |= ensure_program_config(repo).map_err(|e| step_err(4, "写配置与登记", e))?;

    let cfg = Config::load(repo).map_err(|e| step_err(4, "写配置与登记", e))?;
    Ok(Step4Result {
        cfg,
        changed,
        set_github_interval,
    })
}

/// 若 `aigit plugin add` 未能在 `aigit.pluginPath` / `PATH` 上找到并修正登记路径，
/// 再退回当前正在运行的程序路径，避免覆盖通过 `current/bin` 登记的路径。
fn ensure_program_config(repo: &Repo) -> Result<bool> {
    if std::env::var_os("AIGIT_DEFER_PROGRAM").is_some_and(|v| v == NAME)
        || repo.config("aigit.multi.program")?.is_some()
    {
        return Ok(false);
    }
    let after_program = repo.config("aigit.multi.registered")?;
    let still_invalid = after_program
        .as_deref()
        .is_none_or(|p| !Path::new(p.trim()).is_file());
    if !still_invalid {
        return Ok(false);
    }
    let exe = aigit_plugin_kit::platform::invoked_exe()?;
    let exe_str = exe.to_string_lossy();
    if after_program.as_deref() == Some(exe_str.as_ref()) {
        return Ok(false);
    }
    repo.set_local_config("aigit.multi.registered", exe_str.as_ref())?;
    Ok(true)
}

fn check_git_version(repo: &Repo) -> Result<()> {
    let text = repo
        .ok(&["--version"])
        .map_err(|e| step_err(1, "核对本机", e))?;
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
    let out = repo
        .run(&["remote", "get-url", remote_name])
        .map_err(|e| step_err(2, "核对远端", e))?;
    match out.code {
        0 => {
            let url = out.text();
            if !url.is_empty() {
                return Ok(url);
            }
        }
        2 => {}
        _ => {
            return err(
                "git",
                format!(
                    "步骤 2（核对远端）失败：读取远端 `{remote_name}` 失败：{}",
                    out.stderr.trim()
                ),
            );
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
        || Path::new(s).exists()
}

fn build_notices(versions: bool, remote_name: &str, url: &str, site: &str) -> Vec<String> {
    if !versions {
        return Vec::new();
    }
    vec![
        format!(
            "说明：这个仓库里每个工作目录正在做的内容（包括还没提交的）会推到远端 {remote_name}（{url}）。如不想上传未落地版本，请加 --main-only。"
        ),
        format!("说明：现状单里会写入本机主机名与仓库路径（{site}）。"),
    ]
}
