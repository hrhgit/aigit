//! Local compile-failure parking. The center only sees ordinary advance requests.

mod checks;
mod history;
mod restore;
mod state;
mod stop;
mod trees;
mod work;

use aigit_plugin_kit::aigit::{self, Point};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::fsutil::{lock_exclusive, try_lock_exclusive};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Global, Result, daemon, err, platform};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;

use checks::Facts;
use state::{Journal, Store};

const NAME: &str = "park";
const POINTS: &[Point] = &[Point::OnEvent, Point::Status];
const EVENTS: &[&str] = &["version", "landed", "main_advanced"];
const CHANGED: &str = "aigit-test.changed.park";
const RETRIES: usize = 5;

#[derive(Parser)]
#[command(name = "aigit park", about = "临时停下导致主干编译失败的落地")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 登记自动停下与放回
    Install,
    /// 撤掉登记、占位和停放待办
    Uninstall,
    /// 查看停下的落地和最近的判定
    Status,
    /// 试算这次会不会停下
    Check,
    /// 放弃放回，释放占位
    Drop { id: String },
    #[command(hide = true)]
    Tick,
    #[command(name = "_tick", hide = true)]
    DaemonTick,
    #[command(hide = true)]
    FailuresChanged,
    #[command(hide = true)]
    OnEvent,
    #[command(name = "_reconcile", hide = true)]
    Reconcile,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    match run(&cli) {
        Ok(answer) => cli.global.say(&answer, render(&answer)),
        Err(error) => cli.global.fail("aigit-park", &error, 1),
    }
}

fn run(cli: &Cli) -> Result<Value> {
    let git = Git::discover(&cli.global.start()?, false)?;
    let store = Store::new(&git);
    let client = Client::new(&git.common_dir);
    match &cli.command {
        Command::Install => install(&git, &client, &store, true),
        Command::Uninstall => install(&git, &client, &store, false),
        Command::Status => state::status(&git, &store, &client),
        Command::Check => {
            let facts = Facts::read(&client)?;
            let history = store.history(&git, &facts.main, false)?;
            Ok(stop::plan(&git, &client, &facts, &history)?.report(&facts.main))
        }
        Command::Drop { id } => drop_park(&git, &store, &client, id),
        Command::OnEvent => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            if input.lines().any(|line| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .is_some_and(|event| {
                        event["kind"]
                            .as_str()
                            .is_some_and(|kind| EVENTS.contains(&kind))
                    })
            }) {
                wake(&git, &store)?;
            }
            Ok(json!({"ok":true}))
        }
        Command::DaemonTick | Command::FailuresChanged => {
            wake(&git, &store)?;
            Ok(json!({"ok":true}))
        }
        Command::Tick | Command::Reconcile => worker(&git, &store, &client),
    }
}

fn install(git: &Git, client: &Client, store: &Store, enabled: bool) -> Result<Value> {
    let _lock = lock_exclusive(&store.root.join("worker.lock"))?;
    if enabled {
        let daemon = client.json(&["daemon", "status"]).map_err(|e| {
            aigit_plugin_kit::Error::new(
                "daemon_required",
                format!(
                    "停放需要后台底座续占位，请先运行 aigit daemon install（{}）",
                    e.message
                ),
            )
        })?;
        if !daemon["repos"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|repo| repo["dir"].as_str() == git.common_dir.to_str())
        {
            return err(
                "daemon_required",
                "停放需要后台底座续占位，请先运行 aigit daemon install",
            );
        }
    }
    let mut report =
        aigit::set_registered_points_with_events(&git.common_dir, NAME, POINTS, EVENTS, enabled)?;
    let mut changed = daemon::register(git, NAME, enabled)?;
    if enabled {
        if git.config_local(CHANGED)?.as_deref() != Some("v1") {
            git.set_local_config(CHANGED, "v1")?;
            changed = true;
        }
    } else {
        changed |= git.unset_local_config(CHANGED)?;
        for name in store.journal_names()? {
            if let Some(journal) = store.read(&name)? {
                let id = name.trim_end_matches(".json");
                work::release(git, id, &journal, true)?;
                store.forget(&name)?;
            }
        }
    }
    report["changed"] = json!(changed || report["changed"] == true);
    drop(_lock);
    if enabled {
        wake(git, store)?;
    }
    Ok(report)
}

fn drop_park(git: &Git, store: &Store, client: &Client, id: &str) -> Result<Value> {
    if !history::valid_id(id) {
        return err("park_id", "请指定 aigit park status 里的停放编号");
    }
    let _lock = lock_exclusive(&store.root.join("worker.lock"))?;
    let Some(main) = git.main_commit()? else {
        return err("no_main", "没有主干");
    };
    let history = store.history(git, &main, true)?;
    let Some(park) = history.parks.get(id) else {
        return err("not_found", format!("没有停着的 {id}"));
    };
    let name = format!("{id}.json");
    let journal = match store.read(&name)? {
        Some(journal) => journal,
        None => work::reconstruct(git, client, park)?,
    };
    store.save(&name, &journal)?;
    git.update_ref(&format!("{}{id}", history::DROPPED), &park.commit)?;
    work::release(git, id, &journal, true)?;
    store.forget(&name)?;
    Ok(json!({"ok":true,"dropped":id}))
}

fn wake(git: &Git, store: &Store) -> Result<()> {
    if !daemon::is_registered(git, NAME)? {
        return Ok(());
    }
    fs::create_dir_all(&store.root)?;
    fs::write(store.root.join("pending"), [])?;
    if try_lock_exclusive(&store.root.join("worker.lock"))?.is_some() {
        let exe = aigit::exe();
        platform::spawn_detached(
            &platform::invoked_exe()?,
            &["_reconcile"],
            &git.common_dir,
            &store.root.join("worker.log"),
            &[("AIGIT_EXE", &exe)],
        )?;
    }
    Ok(())
}

fn worker(git: &Git, store: &Store, client: &Client) -> Result<Value> {
    loop {
        let Some(lock) = try_lock_exclusive(&store.root.join("worker.lock"))? else {
            return Ok(json!({"ok":true,"running":true}));
        };
        if !daemon::is_registered(git, NAME)? {
            return Ok(json!({"ok":true,"installed":false}));
        }
        store.forget("pending")?;
        let result = reconcile(git, store, client);
        drop(lock);
        if result.is_err() || !store.root.join("pending").exists() {
            return result;
        }
    }
}

fn reconcile(git: &Git, store: &Store, client: &Client) -> Result<Value> {
    'retry: for retries in 0..RETRIES {
        let facts = Facts::read(client)?;
        let main = &facts.main;
        let history = store.history(git, main, true)?;
        let dropped = if history.parks.is_empty() {
            Default::default()
        } else {
            git.list_refs(history::DROPPED)?
        };
        for name in store.journal_names()? {
            let id = name.trim_end_matches(".json");
            if history.parks.contains_key(id)
                && !dropped.contains_key(&format!("{}{id}", history::DROPPED))
            {
                continue;
            }
            if let Some(journal) = store.read::<Journal>(&name)? {
                let landed = journal
                    .stop
                    .as_ref()
                    .map(|stop| git.is_ancestor(stop, main))
                    .transpose()?
                    .unwrap_or(false);
                work::release(git, id, &journal, landed)?;
                store.forget(&name)?;
            }
        }
        for (id, park) in &history.parks {
            if dropped.contains_key(&format!("{}{id}", history::DROPPED)) {
                continue;
            }
            match restore::reconcile(git, client, store, &facts, park)? {
                restore::Restore::Advance(Advance::Landed) => {
                    return Ok(json!({"ok":true,"unparked":id,"retries":retries}));
                }
                restore::Restore::Advance(Advance::Moved) => continue 'retry,
                restore::Restore::Wait => {}
            }
        }
        let decision = stop::plan(git, client, &facts, &history)?;
        let mut report = decision.report(main);
        report["retries"] = json!(retries);
        match decision {
            stop::Decision::Ready(plan) => match stop::apply(git, client, store, main, &plan) {
                Ok(Advance::Landed) => {
                    report["stopped"] = json!(plan.id);
                    store.forget("decision.json")?;
                }
                Ok(Advance::Moved) => continue,
                Err(error) => {
                    report["will_park"] = json!(false);
                    report["problem"] = json!(state::Problem::from_error(error));
                    store.save("decision.json", &report)?;
                }
            },
            stop::Decision::Declined(_) => store.save("decision.json", &report)?,
            stop::Decision::Idle => {}
        }
        return Ok(report);
    }
    Ok(json!({"ok":true,"retries":RETRIES,"reason":"main_moved"}))
}

pub enum Advance {
    Landed,
    Moved,
}

fn advance(git: &Git, client: &Client, commit: &str) -> Result<Advance> {
    let answer = client.answer(&json!({"op":"advance","commit":commit}));
    if let Some(main) = git.main_commit()?
        && git.is_ancestor(commit, &main)?
    {
        return Ok(Advance::Landed);
    }
    match answer? {
        Err(refused) if refused.code == "not_fast_forward" => Ok(Advance::Moved),
        Err(refused) => Err(refused.into_error()),
        Ok(_) => err("advance", "主干上找不到请求落地的提交"),
    }
}

fn render(answer: &Value) -> String {
    if let Some(parks) = answer["parks"].as_array() {
        let mut lines: Vec<_> = parks
            .iter()
            .map(|park| {
                format!(
                    "{} 停着 {} 次落地，占住 {} 个目录",
                    park["id"].as_str().unwrap_or_default(),
                    park["parked"].as_array().map_or(0, Vec::len),
                    park["dirs"].as_array().map_or(0, Vec::len)
                )
            })
            .collect();
        if lines.is_empty() {
            lines.push("没有停着的落地".into());
        }
        for park in parks {
            if let Some(text) = park["attempt"]["problem"]["text"].as_str() {
                lines.push(text.to_owned());
            }
            for check in park["tests"].as_array().into_iter().flatten() {
                if let Some(name) = check["name"].as_str() {
                    lines.push(format!("停下后新增测试失败 {name}"));
                }
            }
        }
        if let Some(text) = answer["decision"]["problem"]["text"].as_str() {
            lines.push(text.to_owned());
        }
        return lines.join("\n");
    }
    if let Some(text) = answer["problem"]["text"].as_str() {
        return text.to_owned();
    }
    if answer["will_park"] == true {
        return format!(
            "编译判定通过，拟停下 {}",
            answer["id"].as_str().unwrap_or_default()
        );
    }
    if answer["will_park"] == false {
        return "当前没有要停下的落地".into();
    }
    if answer["installed"] == true {
        return "已登记自动停下与放回".into();
    }
    if answer["installed"] == false {
        return "停放插件未登记".into();
    }
    if let Some(id) = answer["dropped"].as_str() {
        return format!("已放开 {id} 的占位");
    }
    String::new()
}
