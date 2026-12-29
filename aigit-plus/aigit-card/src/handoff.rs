//! 换机只由正在执行的机器交棒。确认派工程序已经停下，保存改动，再把下一轮指向新机器。
use crate::{card::Card, history::History};
use aigit_plugin_kit::{
    Error, Result, err, fsutil,
    git::{self, Git},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, path::Path};

#[derive(Clone, Serialize, Deserialize)]
pub struct Transfer {
    pub context: String,
    pub patch: String,
}

/// 用独立索引包含新增文件，避免影响用户已暂存的内容。
fn patch(git: &Git, card: &Card) -> Result<String> {
    if card.dir.is_empty() {
        return Ok(String::new());
    }
    let path = git.data_dir.join("card").join(format!("{}.index", card.id));
    let dir = Path::new(&card.dir);
    let run = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(git::output(
            git::command(dir).env("GIT_INDEX_FILE", &path).args(args),
            None,
        )?
        .checked(|| format!("准备任务卡 {} 的改动", card.id))?
        .stdout)
    };
    let result = (|| {
        run(&["read-tree", "HEAD"])?;
        run(&["add", "-A", "--", ":/"])?;
        let bytes = run(&[
            "diff",
            "--cached",
            "--binary",
            "--no-ext-diff",
            "--no-textconv",
            "--full-index",
            "HEAD",
            "--",
        ])?;
        String::from_utf8(bytes).map_err(|e| Error::new("patch", e.to_string()))
    })();
    let _ = fs::remove_file(path);
    result
}

pub fn pass(git: &Git, history: &History, card: &mut Card, on: String) -> Result<()> {
    if !card.here() || card.closed() {
        return err("not_dispatched", "只能转交还在本机派工的卡");
    }
    if card.active() {
        return err("running", "请等原执行者停下再交接");
    }
    let lock = git
        .data_dir
        .join("dispatch")
        .join(format!("{}.lock", card.id));
    if fsutil::probe_lock_busy(&lock)? {
        return err("running", "原执行者还在退出，稍后再试");
    }
    let mut detail = history.detail(card);
    let context = json!({"agent":card.agent,"result":card.result,"lessons":card.lessons,
        "previous":card.handoff.as_ref().map(|x|&x.context),"requests":detail["requests"].take(),
        "actual":card.actual,"landed":card.landed,"pending":card.pending})
    .to_string();
    let patch = if card.dir.is_empty() {
        card.handoff
            .as_ref()
            .map(|h| h.patch.clone())
            .unwrap_or_default()
    } else {
        patch(git, card)?
    };
    card.handoff = Some(Transfer { context, patch });
    card.generation += 1;
    card.plan.on = Some(on);
    card.dir.clear();
    card.agent = None;
    card.log = None;
    card.resume(None);
    Ok(())
}

/// Git 在任何文件对不上时整份拒绝。若进程刚应用完改动就退出，重试时先核对反向补丁。
pub fn restore(card: &Card, dir: &Path) -> Result<()> {
    let Some(transfer) = &card.handoff else {
        return Ok(());
    };
    if transfer.patch.is_empty() || !card.dir.is_empty() {
        return Ok(());
    }
    let apply = |args: &[&str]| {
        git::output(
            git::command(dir)
                .args(["apply", "--whitespace=nowarn"])
                .args(args),
            Some(transfer.patch.as_bytes()),
        )
    };
    if apply(&["--reverse", "--check"])?.code == 0 {
        return Ok(());
    }
    apply(&[])?.checked(|| "接入上一台机器的改动".into())?;
    Ok(())
}
