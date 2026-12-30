//! 把一个仓库里各插件的日志按时间合起来看。日志怎么写见 `aigit_plugin_kit::log`。

use aigit_plugin_kit::log::{self, Level, Row};
use aigit_plugin_kit::{Global, Result, err, git, now, settings, util};
use clap::{Parser, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::json;

mod remote;

#[derive(Parser)]
#[command(name = "aigit logs", about = "按时间查看各插件记下的报错、警告和决定")]
struct Cli {
    #[command(flatten)]
    global: Global,
    /// 查看指定机器的日志
    #[arg(long, value_name = "机器")]
    on: Option<String>,
    /// 登记本机的跨机日志查询
    #[arg(long, conflicts_with_all = ["on", "plugins"])]
    enable_remote: bool,
    #[command(flatten)]
    filter: Filter,
}

#[derive(clap::Args, Clone, Serialize, Deserialize)]
struct Filter {
    /// 只看这个插件，可以写多个，如 agent
    #[arg(value_name = "插件")]
    plugins: Vec<String>,
    /// 至少多严重。info 连正常的决定也列出来
    #[arg(long, value_enum, default_value = "warn")]
    level: MinLevel,
    /// 只看最近这么久，如 30m、2h、3d
    #[arg(long, value_name = "时长", value_parser = duration)]
    since: Option<u64>,
    /// 只看这个错误码
    #[arg(long, value_name = "错误码")]
    code: Option<String>,
    /// 目录、会话或正文里含有这段文字，比如会话号或改动号
    #[arg(long, value_name = "文字")]
    grep: Option<String>,
    /// 最多列出最近多少条，0 是不限
    #[arg(short = 'n', long, default_value_t = 50)]
    limit: usize,
}

#[derive(Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
enum MinLevel {
    Info,
    Warn,
    Error,
}

/// `30m` 这样的时长，返回毫秒。
fn duration(text: &str) -> std::result::Result<u64, String> {
    let wrong = || "写成 45s、30m、2h 或 3d".to_owned();
    let unit = match text.chars().last() {
        Some('s') => 1,
        Some('m') => 60,
        Some('h') => 3600,
        Some('d') => 86_400,
        _ => return Err(wrong()),
    };
    let count: u64 = text[..text.len() - 1].parse().map_err(|_| wrong())?;
    count.checked_mul(unit * 1000).ok_or_else(wrong)
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(error) = run(&cli) {
        if matches!(
            error.code.as_ref(),
            "log_pending" | "offline" | "no_remote_logs" | "no_multi" | "not_registered"
        ) {
            cli.global.exit_error("aigit-logs", &error, 1);
        }
        cli.global.fail("aigit-logs", &error, 1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    let command = cli.on.is_none() && !cli.enable_remote && cli.filter.plugins.len() == 1;
    if command && cli.global.json && cli.filter.plugins[0] == "settings" {
        let all = [
            settings::shared("logs", false, "跨机日志查询"),
            settings::shared_refresh("logs", remote::REFRESH_SECONDS, "隔多少秒登记日志查询能力"),
        ];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let start = cli.global.start()?;
    let dirs = git::discover_dirs(&start, false)?;
    if !dirs.data_dir().is_dir() && !dirs.common_dir.join(log::BARE_DIR).is_dir() {
        return err("not_aigit", "这里不是用着 aigit 的仓库");
    }
    let git = git::Git {
        data_dir: dirs.data_dir(),
        common_dir: dirs.common_dir,
        config_error: Some("config"),
    };
    if command && cli.global.json && cli.filter.plugins[0] == "multi-facts" {
        cli.global.say(remote::serve(&git)?, "");
        return Ok(());
    }
    if cli.enable_remote {
        remote::install(&git, &start)?;
        cli.global
            .say(json!({"ok":true}), "已登记本机的跨机日志查询");
        return Ok(());
    }
    let remote = cli
        .on
        .as_deref()
        .map(|on| remote::query(&git, &start, on, &cli.filter))
        .transpose()?
        .flatten();
    let (answer, machine) = match remote {
        Some((answer, machine)) => (answer, Some(machine)),
        None => (cli.filter.select(&log::read(&git.common_dir)), None),
    };
    let mut data = json!({"ok": true, "rows": answer.rows, "earlier": answer.earlier});
    let mut text = render(&answer.rows, answer.earlier);
    if let Some(machine) = machine {
        data["machine"] = json!(machine);
        text = format!("机器 {}（{}）\n{text}", cli.on.as_deref().unwrap(), machine);
    }
    cli.global.say(data, text);
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
struct Answer {
    rows: Vec<Row>,
    earlier: usize,
}

impl Filter {
    fn select(&self, rows: &[Row]) -> Answer {
        let from = self
            .since
            .map_or(0, |ms| (now() as u64 * 1000).saturating_sub(ms));
        let rows: Vec<_> = rows.iter().filter(|row| self.wants(row, from)).collect();
        let earlier = match self.limit {
            0 => 0,
            limit => rows.len().saturating_sub(limit),
        };
        Answer {
            rows: rows[earlier..].iter().map(|row| (*row).clone()).collect(),
            earlier,
        }
    }

    fn wants(&self, row: &Row, from: u64) -> bool {
        let least = match self.level {
            MinLevel::Info => Level::Info,
            MinLevel::Warn => Level::Warn,
            MinLevel::Error => Level::Error,
        };
        row.level >= least
            && row.last() >= from
            && (self.plugins.is_empty() || self.plugins.iter().any(|name| is_from(row, name)))
            && self
                .code
                .as_ref()
                .is_none_or(|c| row.code.as_ref() == Some(c))
            && self.grep.as_ref().is_none_or(|word| {
                [Some(&row.text), row.dir.as_ref(), row.agent.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|field| field.contains(word.as_str()))
            })
    }
}

/// `agent` 和 `aigit-agent` 都行；`agent` 也包括各宿主的 `aigit-agent-claude` 等。
fn is_from(row: &Row, name: &str) -> bool {
    let program = row.program.strip_prefix("aigit-").unwrap_or(&row.program);
    let name = name.strip_prefix("aigit-").unwrap_or(name);
    program == name || (name == "agent" && program.starts_with("agent-"))
}

fn render(rows: &[Row], more: usize) -> String {
    if rows.is_empty() {
        return "没有符合的日志".into();
    }
    let mut lines = Vec::new();
    if more > 0 {
        lines.push(format!("更早的还有 {more} 条，加 -n 0 全列出来"));
    }
    for row in rows {
        let level = match row.level {
            Level::Info => "信息",
            Level::Warn => "警告",
            Level::Error => "错误",
        };
        let mut head = format!(
            "{} {level} {}",
            util::utc_time((row.last() / 1000) as i64),
            row.program
        );
        for part in [&row.cmd, &row.code].into_iter().flatten() {
            head.push_str(&format!(" [{part}]"));
        }
        if let Some(count) = row.count {
            let first = util::utc_time((row.time_ms / 1000) as i64);
            head.push_str(&format!("（共 {count} 次，从 {first} 起）"));
        }
        lines.push(head);
        lines.extend(row.text.lines().map(|line| format!("    {line}")));
        let place: Vec<&str> = [&row.dir, &row.agent, &row.at]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect();
        if !place.is_empty() {
            lines.push(format!("    {}", place.join("  ")));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::duration;

    #[test]
    fn durations_need_a_number_and_a_unit() {
        assert_eq!(duration("30m"), Ok(1_800_000));
        assert_eq!(duration("3d"), Ok(259_200_000));
        for wrong in ["", "m", "30", "-1h", "三天", "99999999999999999999d"] {
            assert!(duration(wrong).is_err(), "{wrong}");
        }
    }
}
