use crate::gate::Policy;
use aigit_plugin_kit::{Result, err, fsutil, git, hash::sha256_hex, platform};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

const DIGEST: &str = "aigit-server.preReceive";

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn hook(policy: &Policy) -> Result<String> {
    let exe = platform::invoked_exe()?;
    let program = quote(&exe.to_string_lossy());
    let args = quote(&serde_json::to_string(policy)?);
    Ok(format!(
        "#!/bin/sh\n# aigit-server\nexec {program} pre-receive {args}\n"
    ))
}

fn repository(path: &Path) -> Result<Option<git::Git>> {
    if !path.exists() || path.is_dir() && fs::read_dir(path)?.next().is_none() {
        return Ok(None);
    }
    let git = git::Git::discover(path, false)?;
    if !git.config_bool("core.bare", false)?
        || git.common_dir.canonicalize()? != path.canonicalize()?
    {
        return err(
            "not_bare",
            format!("{} 需要是裸仓库或空目录", path.display()),
        );
    }
    if git.config("core.hooksPath")?.is_some() {
        return err(
            "hooks_path",
            "仓库已指定 core.hooksPath，请先核对共用钩子的位置",
        );
    }
    Ok(Some(git))
}

pub(super) fn configure(path: &Path, policy: Policy, dry_run: bool, remove: bool) -> Result<Value> {
    let current = repository(path)?;
    let create = current.is_none() && !remove;
    let valid = git::output(
        git::command(&std::env::current_dir()?)
            .args(["check-ref-format", &format!("refs/heads/{}", policy.branch)]),
        None,
    )?;
    if valid.code != 0 {
        return err("branch", "主干分支名无效");
    }
    for check in &policy.checks {
        if !check.is_file() {
            return err("check", format!("找不到检查程序 {}", check.display()));
        }
    }
    let hook_path = path.join("hooks/pre-receive");
    let contents = hook(&policy)?;
    let saved = match &current {
        Some(g) => g.config_local(DIGEST)?,
        None => None,
    };
    let before = match fs::symlink_metadata(&hook_path) {
        Ok(meta) if meta.is_file() => Some(fs::read(&hook_path)?),
        Ok(_) => return err("hook_conflict", "原有 pre-receive 不是普通文件，已保留"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if let Some(data) = &before
        && data != contents.as_bytes()
        && saved.as_deref() != Some(&sha256_hex(data))
    {
        return err(
            "hook_conflict",
            format!("原有钩子已保留，请核对 {}", hook_path.display()),
        );
    }
    let digest = sha256_hex(contents.as_bytes());
    let needed = if remove {
        before.is_some() || saved.is_some()
    } else {
        before.as_deref() != Some(contents.as_bytes()) || saved.as_ref() != Some(&digest)
    };
    let out = json!({"ok":true,"dry_run":dry_run,"create":create,"remove":remove,
        "changed":needed && !dry_run,"would_change":needed,"repository":path,"hook":hook_path,"policy":policy});
    if dry_run || (remove && current.is_none()) {
        return Ok(out);
    }
    let git = if let Some(repo) = current {
        repo
    } else {
        git::output(
            git::command(&std::env::current_dir()?)
                .args(["init", "--bare", "--initial-branch", &policy.branch])
                .arg(path),
            None,
        )?
        .checked(|| "创建 Git 裸仓库".into())?;
        repository(path)?.expect("git init created repository")
    };
    if remove {
        if before.is_some() {
            fs::remove_file(&hook_path)?;
        }
        git.unset_local_config(DIGEST)?;
    } else {
        if needed {
            fs::create_dir_all(hook_path.parent().unwrap())?;
            fsutil::write_atomic(&hook_path, contents.as_bytes(), false, false)?;
            git.set_local_config(DIGEST, &digest)?;
        }
        platform::set_executable(&hook_path)?;
    }
    Ok(out)
}
