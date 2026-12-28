//! 升级 aigit 自己：找到新版，交给随包带的安装脚本换上，再核对真的换了。
//! 校验、解压、切换、清旧版和退回都在安装脚本里，这里不另写一份。
mod installed;
mod source;

use aigit_plugin_kit::{Error, Global, Result, err, now, platform};
use clap::Parser;
use installed::{Current, Installed};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const PROGRAM: &str = "aigit-upgrade";

#[derive(Parser)]
#[command(name = "aigit upgrade", about = "升级 aigit：不带参数时换到最新稳定版")]
struct Cli {
    #[command(flatten)]
    global: Global,
    /// 用本仓库主干现编一版换上，只能在 aigit 的源码仓库里用
    #[arg(long)]
    main: bool,
    /// 只看有没有新版，什么都不改
    #[arg(long)]
    check: bool,
    /// 退回上一版
    #[arg(long, conflicts_with_all = ["main", "check"])]
    rollback: bool,
    /// 换好后保留最近几个版本，省略时照安装脚本的默认值
    #[arg(long, value_name = "N", conflicts_with_all = ["check", "rollback"],
          value_parser = clap::value_parser!(u32).range(1..))]
    keep: Option<u32>,
}

fn main() {
    aigit_plugin_kit::version::handle(PROGRAM, env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    match run(&cli) {
        Ok((answer, text)) => cli.global.say(answer, text),
        Err(e) => cli.global.fail(PROGRAM, &e, 1),
    }
}

/// 要换上的那一版：稳定版知道版本号，主干知道提交。
enum Target {
    Stable { version: String, base_url: String },
    Trunk(source::Trunk),
}

impl Target {
    fn find(cli: &Cli) -> Result<Self> {
        let start = cli.global.start()?;
        if cli.main {
            return source::Trunk::find(&start).map(Self::Trunk);
        }
        let (version, base_url) = source::latest_stable(&start)?;
        Ok(Self::Stable { version, base_url })
    }

    /// 比装着的新，值得换。主干只看是不是同一个提交。
    fn newer_than(&self, now: &Current) -> Result<bool> {
        match self {
            Self::Stable { version, .. } => {
                let [new, old] = [version, &now.version].map(|v| {
                    semver::Version::parse(v)
                        .map_err(|e| Error::new("version", format!("版本号 {v} 不合法：{e}")))
                });
                Ok(new?.cmp_precedence(&old?).is_gt())
            }
            Self::Trunk(trunk) => Ok(trunk.commit != now.commit),
        }
    }

    fn is(&self, now: &Current) -> bool {
        match self {
            Self::Stable { version, .. } => *version == now.version,
            Self::Trunk(trunk) => trunk.commit == now.commit,
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Stable { version, .. } => format!("稳定版 {version}"),
            Self::Trunk(trunk) => format!("主干 {}", trunk.commit),
        }
    }

    fn up_to_date(&self, now: &Current) -> String {
        match self {
            Self::Stable { version, .. } if *version != now.version => {
                format!("装着 {}，比最新稳定版 {version} 新，不用换", now.name())
            }
            _ => format!("装着 {}，已经是最新，不用换", now.name()),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Stable { version, .. } => json!({"version":version,"commit":null}),
            Self::Trunk(trunk) => json!({"version":null,"commit":trunk.commit}),
        }
    }
}

fn run(cli: &Cli) -> Result<(Value, String)> {
    let installed = Installed::find()?;
    let before = installed.current()?;
    // 换版后 current 指向别处，旧目录里的这个程序还在，先记住它。
    let daemon = own_dir()?.join(format!("aigit-daemon{}", std::env::consts::EXE_SUFFIX));
    let (since, was_running) = (now(), daemon_started(&daemon).is_some());

    if cli.rollback {
        installed.run_script(&["--rollback".into()])?;
        let after = installed.current()?;
        if after.version == before.version {
            return err("verify", format!("退回后仍是 {}", before.name()));
        }
        return Ok(changed(
            "退回",
            &before,
            &after,
            wait_daemon(&daemon, was_running, since),
        ));
    }

    let target = Target::find(cli)?;
    let newer = target.newer_than(&before)?;
    if cli.check {
        let text = if newer {
            let flag = if cli.main { " --main" } else { "" };
            format!(
                "装着 {}，可以换到{}：aigit upgrade{flag}",
                before.name(),
                target.name()
            )
        } else {
            target.up_to_date(&before)
        };
        let answer = json!({"ok":true,"current":before.to_json(),"available":target.to_json(),"newer":newer});
        return Ok((answer, text));
    }
    if !newer {
        let text = target.up_to_date(&before);
        let current = before.to_json();
        let answer = json!({"ok":true,"changed":false,"from":current,"to":current,"daemon":null});
        return Ok((answer, text));
    }

    let mut args = match &target {
        Target::Stable { version, base_url } => vec![
            "--base-url".into(),
            base_url.clone(),
            "--version".into(),
            version.clone(),
        ],
        Target::Trunk(trunk) => {
            let archive = trunk.package(&before)?;
            vec!["--from".into(), archive.to_string_lossy().into_owned()]
        }
    };
    if let Some(keep) = cli.keep {
        args.extend(["--keep".into(), keep.to_string()]);
    }
    installed.run_script(&args)?;
    let after = installed.current()?;
    if !target.is(&after) {
        return err(
            "verify",
            format!("要换到{}，装好后却是 {}", target.name(), after.name()),
        );
    }
    Ok(changed(
        "换到",
        &before,
        &after,
        wait_daemon(&daemon, was_running, since),
    ))
}

fn changed(
    verb: &str,
    before: &Current,
    after: &Current,
    switched: Option<bool>,
) -> (Value, String) {
    let mut text = format!("已从 {} {verb} {}。", before.name(), after.name());
    text += match switched {
        Some(true) => "后台底座已换到这一版。",
        Some(false) => "后台底座还没换过来，它做完手上的会自己换，用 aigit daemon status 看。",
        None => "",
    };
    text += "\n在用 aigit 的仓库里运行 aigit setup --check，看要不要补装或修复。";
    let answer = json!({
        "ok": true,
        "changed": true,
        "from": before.to_json(),
        "to": after.to_json(),
        "daemon": switched.map(|switched| json!({"switched":switched})),
    });
    (answer, text)
}

/// 本程序真正所在的目录，不经 `current`。
fn own_dir() -> Result<PathBuf> {
    let exe = installed::real_path(&std::env::current_exe()?)?;
    Ok(exe.parent().map(PathBuf::from).unwrap_or_default())
}

/// 底座进程起来的时刻，没在跑是 `None`。
fn daemon_started(program: &PathBuf) -> Option<i64> {
    let out = Command::new(program)
        .args(["status", "--json"])
        .output()
        .ok()?;
    let answer: Value = serde_json::from_slice(&out.stdout).ok()?;
    answer["started"].as_i64()
}

/// 底座和它管的常驻程序发现换版会自己交接，这里只等着看到新起的那一个。
/// 本来就没在跑时答 `None`。
fn wait_daemon(program: &PathBuf, was_running: bool, since: i64) -> Option<bool> {
    if !was_running {
        return None;
    }
    eprintln!("等后台底座换到这一版……");
    let begun = Instant::now();
    loop {
        if daemon_started(program).is_some_and(|at| at >= since) {
            return Some(true);
        }
        if begun.elapsed() >= Duration::from_secs(60) {
            return Some(false);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// 给人看进度的子命令：它的标准输出改到标准错误，标准输出只留本命令的回答。
fn show_progress(command: &mut Command, what: &str) -> Result<()> {
    let status = command
        .stdin(std::process::Stdio::null())
        .stdout(std::io::stderr())
        .status()
        .map_err(|e| {
            Error::new(
                "run",
                format!("{what}：启动不了 {:?}：{e}", command.get_program()),
            )
        })?;
    if status.success() {
        return Ok(());
    }
    err("run", format!("{what}没成，原因见上面的输出"))
}

fn home() -> Result<PathBuf> {
    platform::home_dir().ok_or_else(|| Error::new("home", "找不到用户目录"))
}
