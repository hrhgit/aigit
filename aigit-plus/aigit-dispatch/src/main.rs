mod quota;
mod repair;
mod run;
mod slot;
use aigit_plugin_kit::{
    Global, Result,
    aigit::{Point, RegistrationItem, RegistrationSpec, check_registration},
    center, err, fsutil,
    git::{self, Git},
    platform,
    settings::{self, Setting},
};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const READY: (&str, &str) = ("aigit-card.ready.dispatch", "v1");
/// 启用时的 PATH，后台服务收到卡时靠它找到各家 agent。
const PATH: &str = "aigit-dispatch.path";

#[derive(Parser)]
#[command(name = "aigit dispatch", about = "任务卡派给谁，就启动谁来做")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 在这个仓库里启用。派出去的 agent 不询问权限
    Install,
    Uninstall,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 在跑的、停着的和中断的卡
    Status {
        /// 也列出通过多机同步收到的派工卡和最后一次运行状态
        #[arg(long)]
        all_machines: bool,
        /// 从标准输入读取同一轮的任务卡状态，供汇总显示时复用
        #[arg(long)]
        from_card: bool,
    },
    /// `aigit-card` 告诉有哪些卡能开工
    #[command(hide = true)]
    CardsReady,
    #[command(hide = true)]
    PreLand,
    /// 做一张卡或一批到点的卡，直到 agent 退出
    #[command(hide = true)]
    Run {
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

/// 这个插件的文件都在 `<数据目录>/dispatch/`。
struct Files(PathBuf);

impl Files {
    /// 一张卡在跑时一直占着。
    fn card(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.lock"))
    }
    fn running(&self, id: &str) -> Result<bool> {
        Ok(fsutil::probe_lock_busy(&self.card(id))?)
    }
    /// 叫停时写下它，做这张卡的进程看到就停。
    fn stop(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.stop"))
    }
    /// 正在干活的 agent 是哪一组进程，派工进程先没了时靠它停。
    fn group(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.group"))
    }
    fn log(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.log"))
    }
    fn slot(&self, n: usize) -> PathBuf {
        self.0.join(format!("slot-{n}.lock"))
    }
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = act(&cli.global, cli.action) {
        cli.global.fail("aigit-dispatch", &e, 1)
    }
}

fn act(global: &Global, action: Action) -> Result<()> {
    if matches!(action, Action::Settings) {
        let all = [Setting::enabled(
            "dispatch",
            false,
            "任务卡派给谁，就启动谁来做",
        )];
        global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let cwd = global.start()?;
    let dirs = git::discover_dirs(&cwd, false)?;
    let git = Git {
        data_dir: dirs.data_dir(),
        common_dir: dirs.common_dir,
        config_error: Some("config"),
    };
    let files = Files(git.data_dir.join("dispatch"));
    match action {
        Action::Install => register(global, &git, true),
        Action::Uninstall => register(global, &git, false),
        Action::Status {
            all_machines,
            from_card,
        } => status(global, &git, &cwd, &files, all_machines, from_card),
        Action::CardsReady => cards_ready(global, &cwd, &files),
        Action::PreLand => {
            let entry = serde_json::from_reader(std::io::stdin().lock())?;
            aigit_plugin_kit::out::line(repair::pre_land(&git, &files, &entry)?);
            Ok(())
        }
        Action::Settings => unreachable!("上面已经答完"),
        Action::Run { ids } => run::cards(&git, &cwd, &files, &ids),
    }
}

fn register(global: &Global, git: &Git, on: bool) -> Result<()> {
    let points: &[Point] = if on {
        &[Point::Status]
    } else {
        &[Point::Status, Point::PreLand]
    };
    let result = git.set_registered_points("dispatch", points, on)?;
    let path = if on {
        aigit_plugin_kit::card::search_path(git)?
            .into_string()
            .map_err(|_| aigit_plugin_kit::Error::new("path", "派工搜索路径无法保存为 UTF-8"))?
    } else {
        String::new()
    };
    let mut changed = aigit_plugin_kit::daemon::register(git, "card", on)?;
    for (key, value) in [READY, (PATH, &path)] {
        if !on {
            changed |= git.unset_local_config(key)?;
        } else if git.config_local(key)?.as_deref() != Some(value) {
            git.set_local_config(key, value)?;
            changed = true;
        }
    }
    global.say(
        json!({"ok":true,"installed":on,"changed":changed || result["changed"] == true}),
        if on {
            "已启用派工：带 --to 的任务卡发出后自动开工，agent 不询问权限"
        } else {
            "已停用派工，在跑的会做完"
        },
    );
    Ok(())
}

#[derive(Deserialize)]
struct Ready {
    protocol: u32,
    cards: Vec<String>,
    #[serde(default)]
    stop: Vec<String>,
}

/// 同轮普通卡共用一次开工查询。到点的额度等待另起一批，慢查询不挡住普通卡。
fn cards_ready(global: &Global, cwd: &Path, files: &Files) -> Result<()> {
    let ready: Ready = serde_json::from_reader(std::io::stdin().lock())?;
    if ready.protocol != 1 {
        return err("protocol", "需要 cards-ready v1");
    }
    let exe = platform::invoked_exe()?;
    let mut fresh = vec!["run"];
    let mut due = vec!["run"];
    for id in &ready.cards {
        if files.running(id)? {
            continue;
        }
        if files.quota(id).exists() {
            due.push(id);
        } else {
            fresh.push(id);
        }
    }
    for batch in [fresh, due] {
        if batch.len() > 1 {
            platform::spawn_detached(&exe, &batch, cwd, &files.log(batch[1]), &[])?;
        }
    }
    for id in &ready.stop {
        if files.running(id)? {
            run::stop(files, id)?;
        }
    }
    global.say(
        json!({"ok":true,"protocol":1,"cards":ready.cards}),
        format!("该做的 {} 张", ready.cards.len()),
    );
    Ok(())
}

fn sent_cards(cwd: &Path, all_machines: bool, from_card: bool) -> Result<Vec<Value>> {
    let mut cards = if from_card {
        let input = serde_json::from_reader(std::io::stdin().lock())?;
        center::checked(input, "aigit card status", &[])?
    } else {
        let mut args = vec!["card", "status", "--json"];
        if all_machines {
            args.push("--all-machines");
        }
        center::command_json(cwd, &args)?
    };
    let Value::Array(mut sent) = cards["sent"].take() else {
        return err("protocol", "任务卡状态缺少 sent 列表");
    };
    if !all_machines {
        sent.retain(|card| card["machine"].is_null());
    }
    Ok(sent)
}

fn status(
    global: &Global,
    git: &Git,
    cwd: &Path,
    files: &Files,
    all_machines: bool,
    from_card: bool,
) -> Result<()> {
    let reg = check_registration(
        git,
        &RegistrationSpec {
            plugin: "dispatch",
            items: &[
                RegistrationItem::Point(Point::Status),
                RegistrationItem::ConfigEquals {
                    key: READY.0,
                    value: READY.1,
                },
            ],
            fix: "aigit dispatch install",
        },
    )?;
    let mut answer = json!({"ok":true,"installed":reg.complete,"registration":reg.to_json(),"alarms":[],"held":[]});
    let mut text = reg.format_status();
    if !from_card && !all_machines && std::env::var_os("AIGIT_IN_PLUGIN_STATUS").is_some() {
        global.say(answer, text);
        return Ok(());
    }
    let mut cards = sent_cards(cwd, all_machines, from_card)?;
    let (mut running, mut held, mut interrupted) = (vec![], vec![], vec![]);
    for card in &mut cards {
        let remote = card["worker_machine"].is_string();
        if card["state"] == "closed" || remote && !all_machines {
            continue;
        }
        let Some(id) = card["id"].as_str().map(str::to_owned) else {
            return err("protocol", "任务卡状态缺少卡号");
        };
        if !remote {
            card["running"] = json!(files.running(&id)?);
        }
        let alive = card["running"] == true;
        let stopped = card["state"] == "paused";
        let waiting = card["state"] == "waiting";
        text.push_str(&format!(
            "\n{id} {} {} {}",
            if card["confirmed"] == false {
                "等对方确认"
            } else if waiting {
                "等待"
            } else if alive {
                "在跑"
            } else if stopped {
                "停着"
            } else if card["running"].is_null() {
                "尚未上报是否在跑"
            } else {
                "中断了，会自动续上"
            },
            card["to"].as_str().unwrap_or_default(),
            card["goal"]
                .as_str()
                .and_then(|goal| goal.trim().lines().next())
                .unwrap_or_default(),
        ));
        let row: Value = json!({"id":id,"to":card["to"],"dir":card["dir"],"log":card["log"],"state":card["state"],"reason":card["reason"],"running":card["running"],"machine":card["worker_machine"]});
        if let Some(machine) = card["worker_machine"].as_str() {
            text.push_str(&format!(" 在 {} 上", aigit_plugin_kit::short_id(machine)));
        }
        if card["wait"]["reason"] == "quota" {
            text.push_str(&format!(
                "，等额度，下次检查 {}（Unix 秒）",
                card["wait"]["check_at"]
            ));
        }
        if let Some(hint) = card["wait_hint"].as_str() {
            text.push_str(&format!("，{hint}"));
        }
        if alive {
            running.push(row)
        } else if stopped {
            held.push(row)
        } else if !waiting && card["running"] == false {
            interrupted.push(row)
        }
    }
    answer["cards"] = Value::Array(cards);
    answer["running"] = Value::Array(running);
    answer["stopped"] = Value::Array(held);
    answer["interrupted"] = Value::Array(interrupted);
    global.say(answer, text);
    Ok(())
}
