use crate::apply::{Snapshot, Work, check_idle, has_conflicts};
use crate::experiments::{self, Experiment, Meta, active_ref, update};
use crate::repo::Repo;
use crate::{Failure, Result, merge, undo};
use aigit_plugin_kit::{Error, Global, aigit, center};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::Path;

const LONG_HOLD: u64 = 365 * 24 * 60 * 60;

#[derive(Subcommand)]
pub enum Trial {
    /// 占住工作目录并保存第 0 版
    Start { description: Option<String> },
    /// 存下一版及结果
    Save { result: Option<String> },
    /// 切换到已保存的版本
    Go { number: u64 },
    /// 选择一版验证、验证后落地，或回到第 0 版
    #[command(group(clap::ArgGroup::new("finish").args(["number", "land", "none"]).required(true)))]
    End {
        number: Option<u64>,
        #[arg(long)]
        land: bool,
        #[arg(long)]
        none: bool,
        #[arg(short = 'm', requires = "land")]
        message: Option<String>,
    },
    /// 列出实验及各版结果
    List,
}

pub fn run(repo: &Repo, global: &Global, action: Option<&Trial>) -> Result<()> {
    let experiments = Experiment::read(repo)?;
    let Some(action) = action.filter(|action| !matches!(action, Trial::List)) else {
        return list(global, &experiments);
    };
    let status = center::command_json(&repo.root, &["status", "--no-plugins"])?;
    if matches!(action, Trial::Start { .. })
        && repo.dirs.git_dir == repo.dirs.common_dir
        && let Some(main) = status["mirror"]["branch"].as_str()
        && status["branch"].as_str() == Some(&format!("refs/heads/{main}"))
    {
        return Err(Error::new(
            "main_checkout",
            "主检出上的提交会直接进入主干，请用 aigit connect 另开工作目录",
        )
        .into());
    }
    let dir_id = status["dir_id"]
        .as_str()
        .ok_or_else(|| Error::new("not_connected", "请先用 aigit connect 接入独立的工作目录"))?;
    let active = experiments
        .iter()
        .find(|e| e.active() && e.first().meta.dir_id == dir_id);
    if let Trial::Start { description } = action {
        check_start(&status, active.is_some())?;
        return start(repo, global, dir_id, description.clone());
    }
    let exp = active.ok_or_else(|| Error::new("no_experiment", "当前工作目录没有进行中的实验"))?;
    match action {
        Trial::Save { result } => save(repo, global, exp, result.clone()),
        Trial::Go { number } => go(repo, global, exp, *number, false),
        Trial::End {
            number: Some(number),
            ..
        } => go(repo, global, exp, *number, true),
        Trial::End { none: true, .. } => discard(repo, global, exp),
        Trial::End {
            land: true,
            message,
            ..
        } => land(repo, global, exp, message.as_deref()),
        _ => unreachable!("clap validates the experiment action"),
    }
}

fn check_start(status: &Value, active: bool) -> Result<()> {
    if active {
        return Err(Error::new("experiment_active", "当前工作目录已有进行中的实验").into());
    }
    let queued = &status["status"]["queue"];
    if queued["kind"] == "land" && matches!(queued["state"].as_str(), Some("queued" | "waiting")) {
        return Err(Error::new("queued", "当前工作目录有落地正在排队，请先处理队列条目").into());
    }
    check_idle(status)?;
    if has_conflicts(status) {
        return Err(start_conflict());
    }
    Ok(())
}

fn start_conflict() -> Failure {
    Error::new("conflict", "当前工作目录有未解冲突，请先处理冲突").into()
}

fn start(repo: &Repo, global: &Global, dir_id: &str, description: Option<String>) -> Result<()> {
    let token = tempfile::Builder::new()
        .prefix("exp-")
        .tempdir()
        .map_err(Error::from)?;
    let id = token.path().file_name().unwrap().to_string_lossy();
    let key = experiments::hold_key(&id);
    aigit::hold(&repo.root, &key, Some(LONG_HOLD))?;
    let saved = (|| -> Result<()> {
        let work = Work::open(repo)?;
        if work.snapshot.conflicted {
            return Err(start_conflict());
        }
        let meta = metadata(repo, &work.snapshot, dir_id, description, None);
        let version = experiments::version_commit(repo, 0, &work.snapshot.tree, &meta)?;
        update(
            repo,
            &format!(
                "create {} {version}\ncreate {} {version}\n",
                experiments::reference(&id, "0"),
                active_ref(dir_id)
            ),
        )?;
        Ok(())
    })();
    if saved.is_err() {
        let _ = aigit::hold(&repo.root, &key, None);
    }
    saved?;
    global.say(
        json!({"ok":true, "experiment":id, "version":0, "hold":key}),
        "已占住目录并保存实验第 0 版",
    );
    Ok(())
}

fn list(global: &Global, experiments: &[Experiment]) -> Result<()> {
    let mut lines = Vec::new();
    for exp in experiments {
        let meta = &exp.first().meta;
        let state = match exp.outcome {
            Some("chosen") => "已采用",
            Some(_) => "未采用",
            None => "进行中",
        };
        lines.push(format!(
            "{}  {state}  {}  {}",
            exp.id,
            meta.dir,
            meta.description.as_deref().unwrap_or("")
        ));
        for version in exp.versions.values() {
            lines.push(format!(
                "  第 {} 版  {}  {}",
                version.number,
                version.commit,
                version.meta.result.as_deref().unwrap_or("")
            ));
        }
    }
    if lines.is_empty() {
        lines.push("没有实验".into());
    }
    global.say(
        json!({"ok":true, "experiments":experiments}),
        lines.join("\n"),
    );
    Ok(())
}

fn metadata(
    repo: &Repo,
    snapshot: &Snapshot,
    dir_id: &str,
    description: Option<String>,
    result: Option<String>,
) -> Meta {
    Meta {
        base: snapshot.base.clone(),
        dir: repo.root.to_string_lossy().into_owned(),
        dir_id: dir_id.into(),
        session: snapshot.session.clone(),
        description,
        result,
    }
}

fn save(repo: &Repo, global: &Global, exp: &Experiment, result: Option<String>) -> Result<()> {
    let work = Work::open(repo)?;
    let meta = metadata(repo, &work.snapshot, &exp.first().meta.dir_id, None, result);
    let number = exp.append(repo, &work.snapshot.tree, &meta)?;
    global.say(
        json!({"ok":true, "experiment": exp.id, "version": number}),
        format!("已保存实验第 {number} 版"),
    );
    Ok(())
}

fn switch(repo: &Repo, exp: &Experiment, number: u64) -> Result<(Vec<String>, Option<u64>)> {
    let version = exp
        .versions
        .get(&number)
        .ok_or_else(|| Error::new("version", format!("没有实验第 {number} 版")))?;
    let work = Work::open(repo)?;
    let snapshot = &work.snapshot;
    let target = merge::tree(
        repo,
        &repo.tree(&version.meta.base)?,
        &version.tree,
        &repo.tree(&snapshot.base)?,
    )?;
    let saved = if exp
        .versions
        .values()
        .any(|v| v.tree == snapshot.tree && v.meta.base == snapshot.base)
    {
        None
    } else {
        let meta = metadata(
            repo,
            snapshot,
            &exp.first().meta.dir_id,
            None,
            Some("切换前自动保存".into()),
        );
        Some(exp.append(repo, &snapshot.tree, &meta)?)
    };
    let files = undo::written(work.apply(&target, Path::new(""))?)?;
    Ok((files, saved))
}

fn go(repo: &Repo, global: &Global, exp: &Experiment, number: u64, select: bool) -> Result<()> {
    if select {
        aigit::hold(&repo.root, &exp.hold(), Some(LONG_HOLD))?;
    }
    let (files, saved) = switch(repo, exp, number)?;
    let selected = exp.reference("selected");
    let mut text = if let Some(saved) = saved {
        format!("已自动保存实验第 {saved} 版\n")
    } else {
        String::new()
    };
    text.push_str(&format!("已切换到实验第 {number} 版"));
    let sync = if select {
        update(
            repo,
            &format!("update {selected} {}\n", exp.versions[&number].commit),
        )?;
        let sync = aigit::output_result(aigit::command(&repo.root).args(["sync", "--json"]), None)?;
        let report: Value = serde_json::from_slice(&sync.stdout).map_err(Error::from)?;
        if sync.code != 0 || report["ok"] != true {
            let paths = report["pending"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                return Err(Failure::paths(
                    "conflict",
                    "实验版已切换，目录仍占着；请运行 aigit merge 解冲突，再重新验证",
                    paths,
                ));
            }
            let error = Error::new(
                report["error"].as_str().unwrap_or("sync").to_owned(),
                report["message"]
                    .as_str()
                    .unwrap_or("并入主干失败，目录仍占着，请运行 aigit status"),
            );
            return Err(error.into());
        }
        text.push_str("，已并入主干，目录仍占着。请重新验证，再运行 aigit line try end --land");
        report
    } else {
        if let Some(previous) = &exp.selected {
            update(repo, &format!("delete {selected} {previous}\n"))?;
        }
        Value::Null
    };
    global.say(json!({"ok":true, "experiment":exp.id, "version":number, "auto_saved":saved, "files":files, "sync":sync}), text);
    Ok(())
}

fn finish(repo: &Repo, exp: &Experiment, kind: &str, commit: &str) -> Result<()> {
    let start = exp.first();
    update(
        repo,
        &format!(
            "create {} {commit}\ndelete {} {}\n",
            exp.reference(kind),
            active_ref(&start.meta.dir_id),
            start.commit
        ),
    )?;
    Ok(())
}

fn discard(repo: &Repo, global: &Global, exp: &Experiment) -> Result<()> {
    let (files, saved) = switch(repo, exp, 0)?;
    aigit::hold(&repo.root, &exp.hold(), None)?;
    finish(repo, exp, "ended-none", &exp.first().commit)?;
    let text = saved.map_or_else(
        || "已回到第 0 版，实验结束".to_string(),
        |n| format!("已自动保存实验第 {n} 版。已回到第 0 版，实验结束"),
    );
    global.say(json!({"ok":true, "experiment":exp.id, "version":0, "outcome":"none", "auto_saved":saved, "files":files}), text);
    Ok(())
}

fn land(repo: &Repo, global: &Global, exp: &Experiment, message: Option<&str>) -> Result<()> {
    let chosen = exp.selected.as_deref().ok_or_else(|| {
        Error::new(
            "select",
            "请先运行 aigit line try end <版号>，并在并入主干后验证",
        )
    })?;
    check_idle(&center::command_json(
        &repo.root,
        &["status", "--no-plugins"],
    )?)?;
    let mut args = vec!["land"];
    if let Some(message) = message {
        args.extend(["-m", message]);
    }
    let key = exp.hold();
    aigit::hold(&repo.root, &key, None)?;
    let report = match center::command_json(&repo.root, &args) {
        Ok(report) => report,
        Err(error) => {
            aigit::hold(&repo.root, &key, Some(LONG_HOLD))?;
            return Err(error.into());
        }
    };
    finish(repo, exp, "ended-land", chosen)?;
    // A pre-land check may ask to wait and land by itself later.
    let text = match report["entry"]["state"].as_str() {
        Some("landed" | "noop") => "已落地，实验结束",
        _ => "实验结束，内容还在等落地前检查，通过后自动落地",
    };
    global.say(
        json!({"ok":true, "experiment":exp.id, "outcome":"chosen", "land":report}),
        text,
    );
    Ok(())
}
