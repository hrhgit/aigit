use aigit_multi_kit::{Repo, change_owner};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::fsutil::lock_exclusive;
use aigit_plugin_kit::git::{self, output};
use aigit_plugin_kit::{Error, Result, err};
use serde_json::{Value, json};
use std::path::Path;

fn source(client: &Client, id: &str) -> Result<Value> {
    let reply = client.request(&json!({"op":"changes","ids":[id],"with":["dir"]}))?;
    let change = &reply["changes"][0];
    if change["ok"] != true {
        return Err(Error::new(
            change["error"].as_str().unwrap_or("not_found").to_owned(),
            format!("找不到唯一的改动 {id}"),
        ));
    }
    if change["state"] != "open" || change["latest_landed"] == true {
        return err("closed", "这笔改动已关闭或已落地");
    }
    let main = client.request(&json!({"op":"main"}))?;
    let machine = main["machine"]
        .as_str()
        .ok_or_else(|| Error::new("machine", "缺少本机号"))?;
    if change_owner(change, machine) == machine {
        return err("local_change", "请指定已同步的外机草稿");
    }
    Ok(change.clone())
}

fn merge(client: &Client, request: Value) -> Result<Value> {
    let answer = client.request(&request)?;
    let conflicts: Vec<String> = serde_json::from_value(answer["conflicts"].clone())?;
    if !conflicts.is_empty() {
        return err(
            "conflict",
            format!("接续遇到冲突（{}）", conflicts.join("、")),
        );
    }
    Ok(answer["tree"].clone())
}

// Project each source snapshot onto the directory's base before comparing
// drafts. This keeps unrelated trunk changes out of the local version.
fn project(client: &Client, version: &Value, base: &Value) -> Result<Value> {
    merge(
        client,
        json!({
            "op":"merge", "change":version["change"], "version":version["commit"],
            "base":version["base"], "tree":version["tree"], "theirs":base
        }),
    )
}

fn apply(repo: &Repo, dir: &Path, from: &str, to: &str) -> Result<()> {
    let patch = repo.checked(&[
        "diff",
        "--binary",
        "--full-index",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        from,
        to,
        "--",
    ])?;
    if !patch.stdout.is_empty() {
        let mut command = git::command(dir);
        command.args(["apply", "--whitespace=nowarn", "-"]);
        output(&mut command, Some(&patch.stdout))?.checked(|| "git apply".into())?;
    }
    Ok(())
}

pub fn run(repo: &Repo, start: &Path, id: &str) -> Result<Value> {
    let dirs = git::discover_dirs(start, false)?;
    let dir = dirs
        .worktree
        .ok_or_else(|| Error::new("not_a_worktree", "请在工作目录接续草稿"))?;
    let _lock = lock_exclusive(&dirs.git_dir.join("aigit-versions-join.lock"))?;
    let local = Client::new(&dir);
    let change = source(&local, id)?;
    let remote = &change["latest"];
    let full = change["id"]
        .as_str()
        .ok_or_else(|| Error::new("change", "缺少改动号"))?;
    let machine = change["dir"]["machine"]
        .as_str()
        .ok_or_else(|| Error::new("machine", "缺少来源机器号"))?;
    let version = remote["commit"]
        .as_str()
        .ok_or_else(|| Error::new("not_found", "没有收到草稿版本"))?;
    let key = format!("versions-join-{full}");
    let stamp = format!("{machine}:{version}");
    let view = local.json(&["publish"])?;
    let current = &view["status"]["version"];
    let previous = current["labels"][&key].as_str();
    let mut answer = json!({"ok":true,"source":{"machine":machine,"change":full,"version":version},
        "change":view["status"]["change"]["id"],"version":view["carried_version"],"changed":false});
    if previous == Some(&stamp) {
        return Ok(answer);
    }
    let base = &view["base"];
    let ours = view["carried_version"]
        .as_str()
        .or(view["head"].as_str())
        .ok_or_else(|| Error::new("publish", "没有取得目录版本"))?;
    let incoming = project(&local, remote, base)?;
    let common = if let Some(previous) = previous {
        let old = previous
            .strip_prefix(&format!("{machine}:"))
            .ok_or_else(|| Error::new("source_changed", "草稿来源机器已变化"))?;
        let history = local.request(&json!({"op":"changes","ids":[full],"with":["versions"]}))?;
        let old = history["changes"][0]["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|v| v["commit"] == old)
            .ok_or_else(|| Error::new("not_found", "找不到上次接续的版本"))?;
        project(&local, old, base)?
    } else {
        base.clone()
    };
    let tree = merge(
        &local,
        json!({"op":"merge","base":common,"tree":ours,"theirs":incoming}),
    )?;
    let tree = tree
        .as_str()
        .ok_or_else(|| Error::new("merge", "缺少合并结果"))?;
    if repo.tree_of(
        base.as_str()
            .ok_or_else(|| Error::new("publish", "缺少基线"))?,
    )? == tree
    {
        return err("empty", "接续结果与基线相同，没有可记下的草稿");
    }
    apply(repo, &dir, ours, tree)?;
    let saved = local.json(&["publish", "--label", &format!("{key}={stamp}")])?;
    let recorded = &saved["status"]["version"];
    if recorded["tree"] != tree
        || recorded["commit"] != saved["carried_version"]
        || recorded["labels"][&key] != stamp
    {
        return err("changed", "目录在接续期间发生变化，请核对已记版本");
    }
    answer["change"] = saved["status"]["change"]["id"].clone();
    answer["version"] = saved["carried_version"].clone();
    answer["changed"] = json!(true);
    Ok(answer)
}
