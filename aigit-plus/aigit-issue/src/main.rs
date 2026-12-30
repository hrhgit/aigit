//! `aigit issue`：把发现但当次不修的问题按统一写法记进仓库。

mod collect;
mod issue;
mod report;
mod store;

use aigit_plugin_kit::{
    Error, Global, Result, err,
    settings::{self, Kind, Scope, Setting},
};
use clap::{Parser, Subcommand, ValueEnum};
use issue::{Draft, Issue};
use serde_json::json;
use std::io::{Read, Write};
use std::path::Path;
use store::{Found, Repo};

const DEFAULT_DIR: &str = "docs/issues";

#[derive(Parser)]
#[command(
    name = "aigit issue",
    about = "记下发现但当次不修的问题，和干活时碰到的缺功能"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 新建一条，写进当前工作目录，随改动一起提交
    New {
        /// 英文短名，小写加短横，如 disk-handoff-flake
        name: String,
        /// bug 是出了错，need 是因为缺功能实际绕了路
        #[arg(long, value_enum, default_value = "bug")]
        kind: Sort,
        /// 归哪一块：包名或目录名
        #[arg(long)]
        area: String,
        /// 一句话说清现象，需求写想做什么、做不到
        #[arg(long)]
        title: String,
        /// 现象：看到了什么。需求写当时要做什么，卡在哪一步
        #[arg(long)]
        what: Option<String>,
        /// 重现：怎样能再次看到
        #[arg(long, default_value = "")]
        repro: String,
        /// 影响：耽误什么，怎么绕过。需求写最后怎么绕的，多花了什么
        #[arg(long, default_value = "")]
        impact: String,
        /// 已知原因：查到哪里写到哪里
        #[arg(long, default_value = "")]
        cause: String,
        /// 想要的：要达到的效果，不用设计方案。只给需求写，也必须写
        #[arg(long)]
        want: Option<String>,
        /// 从这个候选来
        #[arg(long)]
        from: Option<String>,
        /// 在哪个版本上看到的，默认写当前提交
        #[arg(long)]
        version: Option<String>,
    },
    /// 列出没解决的问题和候选
    List {
        #[arg(long)]
        area: Option<String>,
        /// 只看故障或只看需求
        #[arg(long, value_enum)]
        kind: Option<Sort>,
        /// 已经了结的也列
        #[arg(long)]
        all: bool,
        /// 看主干上的，不看当前工作目录
        #[arg(long)]
        main: bool,
    },
    /// 又碰到了，补一行时间、机器和版本
    Seen {
        name: String,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        version: Option<String>,
    },
    /// 了结一条。和修复放在同一个提交里
    Close {
        name: String,
        /// 怎么修的，或者为什么不改
        how: String,
        #[arg(long = "as", value_enum, default_value = "fixed")]
        status: End,
    },
    /// 这个候选不值得记，以后不再提
    Skip {
        id: String,
    },
    /// 整理成可以发给别的项目的一份，只打印不发送
    Report {
        name: String,
        /// 代码和路径也留着
        #[arg(long)]
        full: bool,
    },
    /// 在这个仓库里启用自动收集和提醒
    Install,
    Uninstall,
    /// 有没有启用自动收集
    Status,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    #[command(name = "on-event", hide = true)]
    OnEvent,
    #[command(name = "_tick", hide = true)]
    Tick,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Sort {
    Bug,
    Need,
}

impl Sort {
    fn text(self) -> &'static str {
        match self {
            Self::Bug => issue::BUG,
            Self::Need => issue::NEED,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum End {
    Fixed,
    Wontfix,
    Duplicate,
}

impl End {
    fn text(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Wontfix => "wontfix",
            Self::Duplicate => "duplicate",
        }
    }
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = act(&cli.global, cli.action) {
        cli.global.fail("aigit-issue", &e, 1)
    }
}

fn act(global: &Global, action: Action) -> Result<()> {
    if let Action::Settings = action {
        let all = declared();
        global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let repo = Repo::open(global.start()?)?;
    match action {
        Action::New {
            name,
            kind,
            area,
            title,
            what,
            repro,
            impact,
            cause,
            want,
            from,
            version,
        } => {
            let want = want.unwrap_or_default();
            if (kind == Sort::Need) == want.trim().is_empty() {
                return err(
                    "argument",
                    "需求要用 --want 写想达到的效果，故障不写 --want",
                );
            }
            let said = from.as_ref().map(|id| collect::what(&repo.git, id));
            let Some(what) = what.or(said.transpose()?) else {
                return err("argument", "用 --what 写看到了什么");
            };
            let parts = [
                ("现象", what.as_str()),
                ("重现", &repro),
                ("影响", &impact),
                ("已知原因", &cause),
                ("想要的", &want),
            ];
            let new = New {
                name: &name,
                kind: kind.text(),
                area: &area,
                title: &title,
                parts: &parts,
                from: from.as_deref(),
                version: version.as_deref(),
            };
            create(global, &repo, &new)
        }
        Action::List {
            area,
            kind,
            all,
            main,
        } => list(global, &repo, area.as_deref(), kind, all, main),
        Action::Seen {
            name,
            from,
            version,
        } => {
            let (_, seen) = repo.seen_now(version.as_deref())?;
            let path = edit(&repo, &name, |_, text| issue::add_seen(text, &seen))?;
            if let Some(id) = from {
                collect::settle(&repo.git, &id)?;
            }
            global.say(
                json!({"ok": true, "path": path, "seen": seen}),
                format!("已补上这次：{path}"),
            );
            Ok(())
        }
        Action::Close { name, how, status } => {
            let status = status.text();
            let path = edit(&repo, &name, |issue, text| {
                issue
                    .is_open()
                    .then(|| issue::close(text, status, &how))
                    .flatten()
            })?;
            global.say(
                json!({"ok": true, "path": path, "status": status}),
                format!("已改成 {status}：{path}\n和修复放在同一个提交里。"),
            );
            Ok(())
        }
        Action::Skip { id } => {
            let what = collect::settle(&repo.git, &id)?;
            global.say(json!({"ok": true, "id": id}), format!("不再提：{what}"));
            Ok(())
        }
        Action::Report { name, full } => {
            let found = repo.in_workdir()?;
            let text = report::render(&repo, repo.pick(&found.issues, &name)?, full);
            global.say(
                json!({"ok": true, "text": text}),
                format!("{text}\n（没有发送。看过没有不该给出去的内容，再自己发。）"),
            );
            Ok(())
        }
        Action::Install | Action::Uninstall => {
            let on = matches!(action, Action::Install);
            let text = if on {
                "已启用：反复出现的问题会攒成候选，落地后提醒一次"
            } else {
                "已停用自动收集和提醒，记下的问题都留着"
            };
            global.say(collect::register(&repo.git, on)?, text);
            Ok(())
        }
        Action::Status => {
            let said = collect::registration(&repo.git)?;
            let text = match said["installed"] == true {
                true => "已启用自动收集和提醒",
                false => "没有启用自动收集和提醒，记和查照常能用",
            };
            global.say(said, text);
            Ok(())
        }
        Action::OnEvent => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            collect::on_events(&repo.git, &repo.start, &input)
        }
        Action::Tick => collect::tick(&repo.git, &repo.start),
        Action::Settings => unreachable!("上面已经答完"),
    }
}

fn declared() -> Vec<Setting> {
    let of = |kind, key: &str, default, title: &str| {
        let key = format!("aigit-issue.{key}");
        Setting::new(Scope::Repo, kind, &key, "问题记录", title).default(default)
    };
    vec![
        Setting::enabled("issue", true, "攒反复出现的问题，落地后提醒记下"),
        of(Kind::Text, "dir", DEFAULT_DIR, "问题放在仓库的哪个目录"),
        of(Kind::Switch, "collect", "true", "自动攒反复出现的候选"),
        of(Kind::Switch, "tell", "true", "落地后把新候选告诉 agent"),
    ]
}

struct New<'a> {
    name: &'a str,
    kind: &'a str,
    area: &'a str,
    title: &'a str,
    parts: &'a [(&'a str, &'a str)],
    from: Option<&'a str>,
    version: Option<&'a str>,
}

fn create(global: &Global, repo: &Repo, new: &New) -> Result<()> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if new.name.is_empty() || new.name.len() > 60 || !new.name.chars().all(plain) {
        return err("argument", "短名用小写英文、数字和短横，最多 60 个字符");
    }
    if [new.area, new.title]
        .iter()
        .any(|v| v.trim().is_empty() || v.contains(['\n', '\r']))
    {
        return err("argument", "--area 和 --title 各写一行，不能空着");
    }
    let found = repo.in_workdir()?;
    let (date, seen) = repo.seen_now(new.version)?;
    let file = format!("{date}-{}.md", new.name);
    let text = issue::render(&Draft {
        kind: new.kind,
        area: new.area.trim(),
        seen: &seen,
        title: new.title.trim(),
        parts: new.parts,
    });
    let folder = repo.folder()?;
    std::fs::create_dir_all(&folder)?;
    std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(folder.join(&file))
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                Error::new("exists", format!("今天已经有一条 {file}，换个短名"))
            }
            _ => e.into(),
        })?;
    if let Some(id) = new.from {
        collect::settle(&repo.git, id)?;
    }
    let path = format!("{}/{file}", repo.dir);
    let near = issue::similar(&found.issues, new.name, new.title, new.area.trim());
    let mut said = format!("已写好 {path}，随这次改动一起提交。");
    if !near.is_empty() {
        said += "\n相近的几条。如果是同一件事，删掉刚建的，改用 aigit issue seen <那一条>：";
        for one in &near {
            said += &format!("\n{}", line(one));
        }
    }
    let near: Vec<_> = near
        .iter()
        .map(|i| json!({"name": i.name, "path": i.path, "status": i.status, "kind": i.kind, "title": i.title}))
        .collect();
    global.say(json!({"ok": true, "path": path, "similar": near}), said);
    Ok(())
}

fn line(issue: &Issue) -> String {
    let kind = if issue.kind == issue::NEED {
        " 需求"
    } else {
        ""
    };
    format!(
        "  {}  [{}{kind}] {} {}",
        issue.name, issue.status, issue.area, issue.title
    )
}

fn list(
    global: &Global,
    repo: &Repo,
    area: Option<&str>,
    kind: Option<Sort>,
    all: bool,
    main: bool,
) -> Result<()> {
    let Found { mut issues, broken } = if main {
        repo.on_main()?
    } else {
        repo.in_workdir()?
    };
    issues.retain(|i| {
        (all || i.is_open())
            && area.is_none_or(|area| i.area == area)
            && kind.is_none_or(|kind| i.kind == kind.text())
    });
    let candidates = collect::candidates(&repo.git)?;
    let mut said: Vec<String> = match issues.is_empty() {
        true => vec!["没有记着的问题。".into()],
        false => issues.iter().map(line).collect(),
    };
    if !broken.is_empty() {
        said.push("写法不对，要改：".into());
        said.extend(broken.iter().map(|b| format!("  {}：{}", b.path, b.why)));
    }
    if !candidates.is_empty() {
        said.push("反复出现、还没记的候选：".into());
        said.extend(candidates.iter().map(collect::line));
    }
    global.say(
        json!({"ok": true, "dir": repo.dir, "issues": issues, "broken": broken, "candidates": candidates}),
        said.join("\n"),
    );
    Ok(())
}

/// 改当前工作目录里的一条，给出它的路径。
fn edit(
    repo: &Repo,
    name: &str,
    change: impl FnOnce(&Issue, &str) -> Option<String>,
) -> Result<String> {
    let found = repo.in_workdir()?;
    let issue = repo.pick(&found.issues, name)?;
    let file = repo.folder()?.join(
        Path::new(&issue.path)
            .file_name()
            .ok_or_else(|| Error::new("path", "路径不对"))?,
    );
    let text = std::fs::read_to_string(&file)?;
    let Some(text) = change(issue, &text) else {
        return err(
            "closed",
            format!("{} 已经是 {}，没有改", issue.name, issue.status),
        );
    };
    std::fs::write(&file, text)?;
    Ok(issue.path.clone())
}
