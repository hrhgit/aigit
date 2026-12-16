use crate::{Binding, CHECK, KEY, api};
use aigit_plugin_kit::{Error, Result, aigit, err, git::Git};
use clap::Args;
use serde_json::{Value, json};

#[derive(Args)]
pub struct Options {
    /// GitHub 仓库，格式 OWNER/REPO
    repo: String,
    #[arg(long, default_value = "origin")]
    remote: String,
    /// 仓库缺失时创建私有仓库
    #[arg(long)]
    create: bool,
    /// 创建主干规则集，禁止强推和删除，要求指定检查通过
    #[arg(long)]
    protect: bool,
    /// 必需检查的英文名或任务名，可重复。显式允许每机一个候选分支
    #[arg(long)]
    check: Vec<String>,
    /// 指定检查必须来自的 GitHub App ID
    #[arg(long, requires = "check")]
    app_id: Option<u64>,
    /// 允许共享未落地的版本和现状单
    #[arg(long)]
    drafts: bool,
    /// 只预演
    #[arg(long, short = 'n')]
    dry_run: bool,
}

fn plan(git: &Git, opts: &Options) -> Result<Binding> {
    let parts = opts.repo.split('/').collect::<Vec<_>>();
    if parts.len() != 2
        || parts.iter().any(|s| {
            s.is_empty()
                || matches!(*s, "." | "..")
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
    {
        return err("usage", "需要 OWNER/REPO 形式的 GitHub 仓库名");
    }
    if opts.remote.starts_with('-')
        || git
            .run(&[
                "check-ref-format",
                &format!("refs/remotes/{}/main", opts.remote),
            ])?
            .code
            != 0
    {
        return err("remote", "请提供有效的 Git 远端名称");
    }
    let branch = match git.config("aigit.main")? {
        Some(name) => name,
        None => git.ok(&["symbolic-ref", "--short", "HEAD"])?,
    };
    let mut checks = opts.check.clone();
    if checks.iter().any(|s| s.trim().is_empty()) {
        return err("usage", "检查名不能为空");
    }
    checks.sort();
    checks.dedup();
    if let Some(check) = git.config(CHECK)?
        && !matches!(check.as_str(), "off" | "v1:github")
    {
        return err("config", format!("请先核对已登记的推前检查 {check}"));
    }
    Ok(Binding {
        repo: opts.repo.clone(),
        branch,
        remote: opts.remote.clone(),
        checks,
        app_id: opts.app_id,
    })
}

pub fn configure(git: &Git, opts: &Options) -> Result<(Value, String)> {
    let config = plan(git, opts)?;
    let new_remote = git
        .config(&format!("remote.{}.url", config.remote))?
        .is_none();
    if !new_remote {
        config.verify_remote(git)?;
    }
    let user = api::get("user")?;
    let login = user["login"]
        .as_str()
        .ok_or_else(|| Error::new("github", "无法读取当前 gh 身份"))?;
    let repo = api::one("GET", &format!("repos/{}", config.repo), None)?;
    let create = repo.is_none();
    if create && !opts.create {
        return err(
            "github",
            "GitHub 返回 404，请核对权限。需要创建新私有仓库时指定 --create",
        );
    }
    let repo = if create && !opts.dry_run {
        let (owner, name) = config.repo.split_once('/').unwrap();
        let path = if owner.eq_ignore_ascii_case(login) {
            "user/repos".into()
        } else {
            format!("orgs/{owner}/repos")
        };
        api::one("POST", &path, Some(&json!({"name":name,"private":true})))?
    } else {
        repo
    };
    if let Some(repo) = &repo {
        if repo["private"] != true || repo["permissions"]["push"] != true {
            return err(
                "permission",
                format!("账号 {login} 需要能推送的私有仓库 {}", config.repo),
            );
        }
        if opts.protect && repo["permissions"]["admin"] != true {
            return err(
                "permission",
                "--protect 需要仓库管理权限，请让管理员登记规则集",
            );
        }
    }

    let protect = opts.protect && (create && opts.dry_run || ensure_rules(&config, opts.dry_run)?);
    let main_only = !opts.drafts && config.checks.is_empty();
    let mut args = vec!["multi", "install", &config.remote, "--json"];
    if main_only {
        args.push("--main-only");
    } else if opts.drafts {
        args.push("--drafts");
    } else {
        args.push("--no-drafts");
    }
    let config_changed = if opts.dry_run {
        false
    } else {
        configure_local(git, &config, new_remote)?
    };
    let sync = if opts.dry_run {
        Value::Null
    } else {
        start_multi(git, &args)?
    };
    let changed = !opts.dry_run && (protect || create || config_changed || sync["changed"] == true);
    let when = if opts.dry_run { "将" } else { "已" };
    let mode = if main_only {
        "仅共用主干"
    } else if opts.drafts {
        "共享现状单和未落地版本"
    } else {
        "共享现状单与已登记的结论，草稿已停用"
    };
    let mut text = format!(
        "{when}以 {login} 接入私有仓库 {} 的 {}，{mode}",
        config.repo, config.branch
    );
    if create {
        text.push_str("，新建私有仓库");
    }
    if protect {
        text.push_str("，新建主干规则集");
    }
    if !config.checks.is_empty() {
        text.push_str(&format!(
            "，通过 aigit-check/<机器号> 等待 {}",
            config.checks.join("、")
        ));
    }
    Ok((
        json!({"ok":true,"dry_run":opts.dry_run,"changed":changed,"login":login,
        "repository":config.repo,"create":create,"create_ruleset":protect,"add_remote":new_remote,
        "branch":config.branch,"main_only":main_only,"checks":config.checks,
        "actions":[args],"sync":sync}),
        text,
    ))
}

fn configure_local(git: &Git, config: &Binding, new_remote: bool) -> Result<bool> {
    let mut changed = new_remote;
    if new_remote {
        git.checked(&[
            "remote",
            "add",
            &config.remote,
            &format!("https://github.com/{}.git", config.repo),
        ])?;
    }
    let binding = serde_json::to_string(config)?;
    let check = (!config.checks.is_empty()).then_some("v1:github");
    for (key, value) in [(KEY, Some(binding.as_str())), (CHECK, check)] {
        if git.config_local(key)?.as_deref() == value {
            continue;
        }
        if let Some(v) = value {
            git.set_local_config(key, v)?;
        } else {
            git.unset_local_config(key)?;
        }
        changed = true;
    }
    Ok(changed)
}

fn start_multi(git: &Git, args: &[&str]) -> Result<Value> {
    if git.main_commit()?.is_none() {
        let Some((true, reply)) = aigit::json(&git.common_dir, &["init", "--json"]) else {
            return err("init", "初始化本机中心失败，请核对 aigit init");
        };
        if reply["ok"] != true {
            return err("init", reply.to_string());
        }
    }
    let (ok, output) = aigit::json(&git.common_dir, args)
        .ok_or_else(|| Error::new("multi", "无法运行 aigit multi install"))?;
    if !ok || output["ok"] != true {
        return err("multi", format!("接入多机时停止，核对后可重跑。{output}"));
    }
    Ok(output)
}

fn rules(config: &Binding) -> Value {
    let mut rules = vec![
        json!({"type":"deletion"}),
        json!({"type":"non_fast_forward"}),
    ];
    if !config.checks.is_empty() {
        let checks: Vec<_> = config
            .checks
            .iter()
            .map(|name| {
                let mut check = json!({"context":name});
                if let Some(id) = config.app_id {
                    check["integration_id"] = json!(id);
                }
                check
            })
            .collect();
        rules.push(json!({"type":"required_status_checks","parameters":{
            "strict_required_status_checks_policy":true,"do_not_enforce_on_create":false,
            "required_status_checks":checks
        }}));
    }
    json!({"name":format!("aigit {}",config.branch),"target":"branch","enforcement":"active","bypass_actors":[],
        "conditions":{"ref_name":{"include":[format!("refs/heads/{}",config.branch)],"exclude":[]}},"rules":rules})
}

fn ensure_rules(config: &Binding, dry_run: bool) -> Result<bool> {
    let path = format!("repos/{}/rulesets", config.repo);
    let wanted = rules(config);
    let pages = api::pages(&format!("{path}?includes_parents=false&per_page=100"))?;
    if let Some(found) = pages
        .iter()
        .flat_map(|v| v.as_array().into_iter().flatten())
        .find(|r| r["name"] == wanted["name"])
    {
        let id = found["id"]
            .as_u64()
            .ok_or_else(|| Error::new("github", "缺少规则集编号"))?;
        let existing = api::get(&format!("{path}/{id}"))?;
        if !covers(&existing, &wanted) {
            return err(
                "ruleset",
                format!("规则集 {id} 与所需主干规则不一致，已保留，请仓库管理员核对"),
            );
        }
        return Ok(false);
    }
    if !dry_run {
        api::one("POST", &path, Some(&wanted))?;
    }
    Ok(true)
}

fn covers(actual: &Value, wanted: &Value) -> bool {
    if actual["target"] != "branch"
        || actual["enforcement"] != "active"
        || actual["conditions"] != wanted["conditions"]
        || actual["bypass_actors"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        return false;
    }
    wanted["rules"].as_array().unwrap().iter().all(|expected| {
        actual["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|rule| {
                if rule["type"] != expected["type"] {
                    return false;
                }
                if expected["type"] != "required_status_checks" {
                    return true;
                }
                let current = &rule["parameters"];
                current["do_not_enforce_on_create"] != true
                    && current["strict_required_status_checks_policy"] == true
                    && expected["parameters"]["required_status_checks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|item| {
                            current["required_status_checks"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|check| {
                                    check["context"] == item["context"]
                                        && (item["integration_id"].is_null()
                                            || check["integration_id"] == item["integration_id"])
                                })
                        })
            })
    })
}
