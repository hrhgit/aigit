//! 可选的 GitHub 接入。所有 fetch 和 push 都交给 aigit-multi。
mod api;
mod checks;
mod setup;

use aigit_plugin_kit::{Error, Global, Result, err, git::Git};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const KEY: &str = "aigit-github.binding";
const CHECK: &str = "aigit-multi.check";

#[derive(Parser)]
#[command(
    name = "aigit-github",
    version,
    about = "接入 GitHub 私有仓库、管理共享主干的规则和读取检查结论"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 用当前 gh 身份接入仓库，按需建库、设规则和启用检查
    Setup(setup::Options),
    /// 查询指定提交的检查，默认正在送检的候选或本机主干
    Status { commit: Option<String> },
    /// 移除本机的 GitHub 检查登记，保留远端仓库与规则
    Uninstall {
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    #[command(hide = true)]
    MultiFacts,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Binding {
    repo: String,
    remote: String,
    branch: String,
    checks: Vec<String>,
    app_id: Option<u64>,
}

impl Binding {
    fn load(git: &Git) -> Result<Self> {
        let raw = git
            .config_local(KEY)?
            .ok_or_else(|| Error::new("config", "请先运行 aigit github setup"))?;
        Ok(serde_json::from_str(&raw)?)
    }

    fn verify_remote(&self, git: &Git) -> Result<()> {
        let urls = git.config_all(&format!("remote.{}.url", self.remote))?;
        if urls.is_empty() {
            return err("remote", "尚未配置 GitHub 远端");
        }
        let push = git.config_all(&format!("remote.{}.pushurl", self.remote))?;
        for url in urls.iter().chain(push.iter()) {
            let address = url.trim_end_matches('/').trim_end_matches(".git");
            let same = [
                "https://github.com/",
                "git@github.com:",
                "ssh://git@github.com/",
            ]
            .iter()
            .any(|prefix| {
                address
                    .strip_prefix(prefix)
                    .is_some_and(|path| path.eq_ignore_ascii_case(&self.repo))
            });
            if !same {
                return err(
                    "remote",
                    format!(
                        "请核对远端 {} 的取送地址，应指向 github.com/{}",
                        self.remote, self.repo
                    ),
                );
            }
        }
        Ok(())
    }
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["multi-facts"]);
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-github", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let git = Git::discover(&cli.global.start()?, false)?;
    let (value, text) = match &cli.command {
        Cmd::Setup(opts) => setup::configure(&git, opts)?,
        Cmd::Uninstall { dry_run } => uninstall(&git, *dry_run)?,
        Cmd::Status { commit } => status(&git, commit.as_deref())?,
        Cmd::MultiFacts => {
            let req = serde_json::from_reader(std::io::stdin().lock())?;
            println!("{}", checks::check(&git, req)?);
            return Ok(());
        }
    };
    cli.global.say(value, text);
    Ok(())
}

fn current_target(git: &Git, cfg: &Binding) -> Result<String> {
    if !cfg.checks.is_empty() {
        let state = aigit_plugin_kit::center::command_json(&git.common_dir, &["multi", "status"])?;
        let check = &state["check"];
        if check["provider"] == "github"
            && check["remote"] == cfg.remote
            && matches!(check["decision"].as_str(), Some("pending" | "failed"))
            && let Some(commit) = check["commit"].as_str()
        {
            return Ok(commit.to_owned());
        }
    }
    git.main_commit()?
        .ok_or_else(|| Error::new("no_main", "本机中心还没有主干"))
}

fn status(git: &Git, commit: Option<&str>) -> Result<(Value, String)> {
    let cfg = Binding::load(git)?;
    cfg.verify_remote(git)?;
    let commit = match commit {
        Some(id) => id.to_owned(),
        None => current_target(git, &cfg)?,
    };
    let result = if cfg.checks.is_empty() {
        Value::Null
    } else {
        checks::inspect(&cfg, &commit)?
    };
    let text = format!(
        "GitHub {}  {}  {}",
        cfg.repo,
        commit,
        result["detail"].as_str().unwrap_or("未登记必需检查")
    );
    Ok((
        json!({"ok":true,"repository":cfg.repo,"branch":cfg.branch,"commit":commit,"result":result}),
        text,
    ))
}

fn uninstall(git: &Git, dry_run: bool) -> Result<(Value, String)> {
    let remove_check = git.config_local(CHECK)?.as_deref() == Some("v1:github");
    let remove_binding = git.config_local(KEY)?.is_some();
    if !dry_run {
        if remove_check {
            git.unset_local_config(CHECK)?;
        }
        if remove_binding {
            git.unset_local_config(KEY)?;
        }
    }
    let when = if dry_run { "将" } else { "已" };
    Ok((
        json!({"ok":true,"changed":!dry_run && (remove_check|| remove_binding),"dry_run":dry_run}),
        format!("{when}撤掉本机 GitHub 检查登记，远端规则由仓库管理员管理"),
    ))
}
