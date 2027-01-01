//! Park failing landings using ordinary advance requests.

mod checks;
mod handoff;
mod history;
mod join;
mod multi;
mod resolution;
mod restore;
mod source;
mod state;
mod stop;
mod trees;
mod upgrade;
mod work;

use aigit_plugin_kit::aigit::{self, Point};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::daemon::Pending;
use aigit_plugin_kit::fsutil::{lock_exclusive, try_lock_exclusive};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::registration::{RegistrationItem, RegistrationSpec, check_registration};
use aigit_plugin_kit::settings::{self, Setting};
use aigit_plugin_kit::{Global, Result, daemon, err, platform};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::fs;
use std::io::Read;

use checks::{Facts, Probes};
use state::{Journal, Store};

const NAME: &str = "park";
const POINTS: &[Point] = &[Point::OnEvent, Point::Status];
const EVENTS: &[&str] = &["version", "landed", "main_advanced"];
const CHANGED: &str = "aigit-test.changed.park";
const RETRIES: usize = 5;

#[derive(Parser)]
#[command(name = "aigit park", about = "临时停下导致主干编译或测试失败的落地")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(hide = true)]
    FixRecheck,
    /// 登记自动停下与放回
    Install,
    /// 撤掉登记、占位和停放待办
    Uninstall,
    /// 查看停下的落地和最近的判定
    Status,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 试算这次会不会停下
    Check,
    /// 放弃放回，释放占位
    Drop { id: String },
    /// 在当前工作目录接手停下的内容
    Join {
        id: String,
        /// 在以指定主干提交为基线的干净目录里解放回冲突
        #[arg(long, value_name = "主干提交")]
        resolve: Option<String>,
    },
    #[command(name = "_tick", hide = true)]
    DaemonTick,
    #[command(hide = true)]
    FailuresChanged,
    #[command(hide = true)]
    BeforeAdvance,
    #[command(hide = true)]
    MultiFacts,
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

fn settings() -> [Setting; 1] {
    let title = "落地弄坏主干时先停下它，修好再放回";
    [Setting::enabled(NAME, true, title)]
}

fn run(cli: &Cli) -> Result<Value> {
    if matches!(cli.command, Command::Settings) {
        return Ok(settings::answer(&settings()));
    }
    let git = Git::discover(&cli.global.start()?, false)?;
    let store = Store::new(&git);
    let client = Client::new(&git.common_dir);
    match &cli.command {
        Command::FixRecheck => {
            let req: Value = serde_json::from_reader(std::io::stdin().lock())?;
            let Some(id) = req["key"].as_str().and_then(|v| v.strip_prefix("park:")) else {
                return err("protocol", "缺少停放编号");
            };
            let Some(main) = req["main"].as_str() else {
                return err("protocol", "缺少主干提交");
            };
            if req["version"] != 1 || !history::valid_id(id) {
                return err("protocol", "停放复查需要版本 1 和完整编号");
            }
            let state = if store.history(&git, main, false)?.parks.contains_key(id) {
                "present"
            } else {
                "gone"
            };
            Ok(json!({"ok":true,"state":state}))
        }
        Command::Install => install(&git, &client, &store, true),
        Command::Uninstall => install(&git, &client, &store, false),
        Command::BeforeAdvance => multi::prepare(
            &git,
            &client,
            &store,
            serde_json::from_reader(std::io::stdin().lock())?,
        ),
        Command::MultiFacts => multi::receive(
            &git,
            &store,
            serde_json::from_reader(std::io::stdin().lock())?,
        ),
        Command::Status => {
            let mut answer = state::status(&git, &store, &client)?;
            let registration = check_registration(
                &git,
                &RegistrationSpec {
                    plugin: NAME,
                    items: &[
                        RegistrationItem::Point(Point::OnEvent),
                        RegistrationItem::ConfigEquals {
                            key: "aigit-fix.recheck.park",
                            value: "v1",
                        },
                        RegistrationItem::Point(Point::Status),
                        RegistrationItem::ConfigEquals {
                            key: "aigit.daemon.park",
                            value: "v1",
                        },
                        RegistrationItem::ConfigEquals {
                            key: CHANGED,
                            value: "v1",
                        },
                        RegistrationItem::ConfigEquals {
                            key: multi::FACT,
                            value: "v1:both",
                        },
                        RegistrationItem::ConfigEquals {
                            key: multi::BEFORE,
                            value: multi::BEFORE_VERSION,
                        },
                    ],
                    fix: "aigit park install",
                },
            )?;
            answer["installed"] = json!(registration.complete);
            answer["registration"] = registration.to_json();
            // 停放靠底座续占位，底座装不上的地方也装不上。
            if !registration.complete
                && let Ok(base) = client.json(&["daemon", "status"])
                && base["unsupported"].is_string()
            {
                answer["unsupported"] = base["unsupported"].clone();
            }
            Ok(answer)
        }
        Command::Check => {
            let facts = Facts::read(&client)?;
            let history = store.history(&git, &facts.main, false)?;
            let probes = Probes {
                git: &git,
                leases: None,
            };
            let mut answer = stop::plan(&probes, &client, &facts, &history)?.report(&facts.main);
            if git.main_commit()?.as_deref() != Some(&facts.main) {
                answer["stale"] = json!(true);
            }
            Ok(answer)
        }
        Command::Drop { id } => drop_park(&git, &store, &client, id),
        Command::Join { id, resolve } => join::run(
            &git,
            &store,
            &client,
            &cli.global.start()?,
            id,
            resolve.as_deref(),
        ),
        Command::Settings => unreachable!("上面已经答完"),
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
        Command::Reconcile => worker(&git, &store, &client),
    }
}

fn install(git: &Git, client: &Client, store: &Store, enabled: bool) -> Result<Value> {
    let lock = lock_exclusive(&store.root.join("worker.lock"))?;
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
    changed |= multi::register(git, store, enabled)?;
    let point = "aigit-fix.recheck.park";
    if !enabled {
        changed |= git.unset_local_config(point)?;
    } else if git.config_local(point)?.as_deref() != Some("v1") {
        git.set_local_config(point, "v1")?;
        changed = true;
    }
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
    drop(lock);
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
    Pending::new(&store.root).mark()?;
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
    let pending = Pending::new(&store.root);
    loop {
        let Some(lock) = try_lock_exclusive(&store.root.join("worker.lock"))? else {
            return Ok(json!({"ok":true,"running":true}));
        };
        if !daemon::is_registered(git, NAME)? {
            return Ok(json!({"ok":true,"installed":false}));
        }
        pending.take(&lock)?;
        let result = reconcile(git, store, client)?;
        if !pending.release(lock) {
            return Ok(result);
        }
    }
}

fn reconcile(git: &Git, store: &Store, client: &Client) -> Result<Value> {
    let probes = Probes {
        git,
        leases: Some(store),
    };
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
            if let Some(mut journal) = store.read::<Journal>(&name)? {
                let mut landed = false;
                if let Some(stop) = journal.stop.clone() {
                    landed = git.is_ancestor(&stop, main)?;
                    if journal.incoming && !landed {
                        // A later multi round can renew the preliminary hold.
                        // Only an adopted park is renewed by the worker.
                        continue;
                    }
                    if !landed
                        && git.commit(&format!("{stop}^1"))?.as_deref() == Some(main.as_str())
                    {
                        // A child advance could finish after its worker was killed.
                        // Replay that exact commit while the original holds still apply.
                        work::occupy(store, id, &mut journal)?;
                        match advance(git, client, &stop)? {
                            Advance::Landed => {
                                if let Some(main) = git.main_commit()?
                                    && let Some(park) =
                                        store.history(git, &main, true)?.parks.get(id)
                                    && let Err(error) = handoff::open(git, park, &journal)
                                {
                                    aigit_plugin_kit::warn!(
                                        code = error.code,
                                        "aigit-park：修复交接 {id}：{error}"
                                    );
                                }
                                store.forget("decision.json")?;
                                return Ok(json!({"ok":true,"stopped":id,"retries":retries}));
                            }
                            Advance::Moved => continue 'retry,
                        }
                    }
                }
                work::release(git, id, &journal, landed)?;
                store.forget(&name)?;
            }
        }
        for (id, park) in &history.parks {
            if dropped.contains_key(&format!("{}{id}", history::DROPPED)) {
                continue;
            }
            match restore::reconcile(&probes, client, store, &facts, park)? {
                restore::Restore::Advance(Advance::Landed) => {
                    return Ok(json!({"ok":true,"unparked":id,"retries":retries}));
                }
                restore::Restore::Advance(Advance::Moved) => continue 'retry,
                restore::Restore::Wait => {}
            }
        }
        let decision = stop::plan(&probes, client, &facts, &history)?;
        let mut report = decision.report(main);
        report["retries"] = json!(retries);
        match decision {
            stop::Decision::Ready(plan) => match stop::apply(&probes, client, store, main, &plan) {
                Ok(Advance::Landed) => {
                    report["stopped"] = json!(plan.park.id);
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
            stop::Decision::Idle => store.forget("decision.json")?,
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
            if let Some(card) = park["upgrade"]["card"].as_str() {
                lines.push(format!("  接口升级（任务卡 {card}）"));
                for path in park["upgrade"]["unassigned"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(path) = path.as_str() {
                        lines.push(format!("  未找到最近落地的目录 {path}"));
                    }
                }
            }
            for (key, label) in [
                ("parked", "落地"),
                ("paths", "文件"),
                ("dirs", "目录"),
                ("waiting_paths", "待适配文件"),
            ] {
                let entries: Vec<_> = park[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if !entries.is_empty() {
                    lines.push(format!("  {label} {}", entries.join("、")));
                }
            }
            if let Some(text) = park["attempt"]["problem"]["text"].as_str() {
                lines.push(format!("  放回 {text}"));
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
        if answer["installed"] == false
            && let Some(text) = aigit_plugin_kit::registration::format_registration_from_json(
                &answer["registration"],
            )
        {
            lines.push(text);
        }
        return lines.join("\n");
    }
    if let Some(text) = answer["problem"]["text"].as_str() {
        return text.to_owned();
    }
    if answer["will_park"] == true {
        return format!(
            "检查通过，拟停下 {}",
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
    if let Some(id) = answer["joined"].as_str() {
        return format!("已接手停放 {id}，修好后记下版本即可");
    }
    String::new()
}
