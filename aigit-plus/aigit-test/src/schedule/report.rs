use super::{Job, State, admission, history, home, live_jobs, now_ms, settings};
use crate::Result;
use crate::git::short_id;
use serde::Serialize;

#[derive(Serialize)]
pub struct Report {
    ok: bool,
    limit: usize,
    jobs: Vec<Job>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recent: Option<Vec<history::Sample>>,
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} 毫秒")
    } else {
        format!("{:.1} 秒", ms as f64 / 1000.0)
    }
}

fn details(agent: Option<&str>, submitted: u64, wait: u64, estimate: Option<u64>) -> String {
    let mut fields = Vec::new();
    if let Some(agent) = agent {
        fields.push(agent.to_owned());
    }
    if submitted != 0 {
        let seconds = submitted / 1000;
        fields.push(format!(
            "{:02}:{:02}:{:02} UTC 提交",
            seconds / 3600 % 24,
            seconds / 60 % 60,
            seconds % 60
        ));
        fields.push(format!("排队 {}", duration(wait)));
    }
    if let Some(ms) = estimate {
        fields.push(format!("预计执行 {}", duration(ms)));
    }
    fields.join("  ")
}

impl Report {
    pub fn text(&self) -> String {
        let mut lines = vec![match self.limit {
            0 => "本机测试并发不限".to_owned(),
            limit => format!("本机最多同时运行 {limit} 路测试"),
        }];
        if self.jobs.is_empty() {
            lines.push("没有已登记的测试命令".into());
        }
        for job in &self.jobs {
            let state = match job.state {
                State::Waiting if job.waiting_for_shared_check => "等候同一快检",
                State::Waiting => "等候",
                State::Running => "运行",
            };
            let commit = job.requested_commit.as_deref().map(short_id);
            let source = commit.map_or_else(
                || job.source.clone(),
                |commit| format!("{} {commit}", job.source),
            );
            lines.push(format!("{state}  {}  {source}  {}", job.pid, job.directory));
            let timing = details(
                job.agent.as_deref(),
                job.submitted_at_ms,
                job.timing.wait_ms,
                job.estimated_ms,
            );
            if !timing.is_empty() {
                lines.push(format!("  {}  {timing}", short_id(&job.timing.test_key)));
            }
            if let Some(execution) = &job.command {
                lines.push(format!(
                    "  {}  {}  {}",
                    execution.pid,
                    execution
                        .commit
                        .as_deref()
                        .map(short_id)
                        .unwrap_or_default(),
                    execution.command
                ));
            } else if let Some(command) = &job.requested_command {
                lines.push(format!("  {command}"));
            }
        }
        if let Some(samples) = &self.recent {
            lines.push(format!("最近结束的 {} 次请求", samples.len()));
            for sample in samples {
                let name = sample.program.as_deref().unwrap_or(&sample.source);
                let key = short_id(&sample.test_key);
                let timing = details(
                    sample.agent.as_deref(),
                    sample.submitted_at_ms,
                    sample.wait_ms,
                    sample.estimated_ms,
                );
                let actual = sample.run_ms.map_or_else(
                    || "无完整用时".to_owned(),
                    |ms| format!("执行 {}", duration(ms)),
                );
                let total = sample.finished_at_ms.saturating_sub(sample.submitted_at_ms);
                lines.push(format!(
                    "{name} {key}  {timing}  {actual}  总计 {}",
                    duration(total)
                ));
            }
        }
        lines.join("\n")
    }
}

pub fn report(limit: Option<usize>) -> Result<Report> {
    report_with_recent(limit, None)
}

pub fn report_with_recent(limit: Option<usize>, recent: Option<usize>) -> Result<Report> {
    let home = home().ok_or_else(|| crate::Error::new("home", "找不到用户目录"))?;
    if let Some(limit) = limit {
        settings::set(&home, limit)?;
    }
    let mut jobs = if home.join("jobs").try_exists()? {
        let _admission = admission(&home)?;
        live_jobs(&home)?
    } else {
        Vec::new()
    };
    let now = now_ms();
    for job in &mut jobs {
        job.timing.include_current_wait(now);
    }
    Ok(Report {
        ok: true,
        limit: settings::Limit::default().read(&home)?,
        jobs,
        recent: recent
            .map(|count| history::recent(&home, count))
            .transpose()?,
    })
}
