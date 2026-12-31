//! 通用 git 引用、祖先关系、提交对象、本地配置写入与 `%x1e` 日志记录原语。

use super::{Git, discover::is_oid, objects, read::IN_PROCESS};
use crate::{Error, Result, err};
use std::collections::BTreeMap;

impl Git {
    /// 写本仓库（`--local --replace-all`）配置项。
    pub fn set_local_config(&self, key: &str, val: &str) -> Result<()> {
        self.checked(&["config", "--local", "--replace-all", key, val])?;
        Ok(())
    }

    /// 清除本仓库（`--local --unset-all`）配置项：存在并清除返回 `Ok(true)`，
    /// 不存在（退出码 5）返回 `Ok(false)`，其它非 0 报错。
    pub fn unset_local_config(&self, key: &str) -> Result<bool> {
        let out = self.run(&["config", "--local", "--unset-all", key])?;
        match out.code {
            0 => Ok(true),
            5 => Ok(false),
            _ => err(
                self.config_error.unwrap_or("git"),
                format!("清除配置 {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// 列出以 `prefix` 开头的所有本地引用 `(完整引用名, 对象号)`。
    pub fn list_refs(&self, prefix: &str) -> Result<BTreeMap<String, String>> {
        self.list_refs_many(&[prefix])
    }

    /// 一次 `git for-each-ref` 列出多个前缀下的全部本地引用 `(完整引用名, 对象号)`。
    pub fn list_refs_many(&self, prefixes: &[&str]) -> Result<BTreeMap<String, String>> {
        if prefixes.is_empty() {
            return Ok(BTreeMap::new());
        }
        if let Some(refs) = IN_PROCESS
            .get()
            .and_then(|backend| (backend.refs)(&self.common_dir, prefixes))
        {
            return Ok(refs);
        }
        let mut args = Vec::with_capacity(2 + prefixes.len());
        args.push("for-each-ref");
        args.push("--format=%(refname)\t%(objectname)");
        args.extend_from_slice(prefixes);
        let out = self.run(&args)?;
        if out.code != 0 {
            return err(
                "git",
                format!(
                    "列本地引用 {} 失败：{}",
                    prefixes.join(" "),
                    out.stderr.trim()
                ),
            );
        }
        let mut map = BTreeMap::new();
        for line in out.text().lines() {
            if let Some((name, oid)) = line.split_once('\t')
                && !name.is_empty()
                && !oid.is_empty()
            {
                map.insert(name.to_string(), oid.to_string());
            }
        }
        Ok(map)
    }

    /// 读一个本地引用指向的对象号：退出码 1 是不存在（`Ok(None)`），其它非 0 是错。
    pub fn read_ref(&self, refname: &str) -> Result<Option<String>> {
        if let Some(oid) = self.verify_in_process(refname) {
            return Ok(Some(oid));
        }
        let out = self.run(&["rev-parse", "--verify", "--quiet", refname])?;
        match out.code {
            0 => {
                let text = out.text();
                if text.is_empty() {
                    err("git", format!("读引用 {refname} 返回空输出"))
                } else {
                    Ok(Some(text))
                }
            }
            1 => Ok(None),
            _ => err(
                "git",
                format!("读引用 {refname} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// 写本地引用到指定对象号。
    pub fn update_ref(&self, refname: &str, oid: &str) -> Result<()> {
        self.checked(&["update-ref", refname, oid])?;
        Ok(())
    }

    /// 删除本地引用：`git update-ref -d` 对不存在引用返回 0；任何非 0（含锁冲突）都是错。
    pub fn delete_ref(&self, refname: &str) -> Result<()> {
        let out = self.run(&["update-ref", "-d", refname])?;
        if out.code != 0 {
            return err(
                "git",
                format!("删引用 {refname} 失败：{}", out.stderr.trim()),
            );
        }
        Ok(())
    }

    /// 判断 `ancestor` 是否是 `descendant` 的祖先：退出码 0 是，1 否，其它（含 128）是错。
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        if ancestor == descendant {
            return Ok(true);
        }
        let out = self.run(&["merge-base", "--is-ancestor", ancestor, descendant])?;
        match out.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => err(
                "git",
                format!("git merge-base --is-ancestor 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// 判断 `ancestor` 是否在本机对象库里且是 `descendant` 的祖先（合并 `has_commit && is_ancestor`）。
    pub fn is_reachable_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        Ok(self.has_commit(ancestor)? && self.is_ancestor(ancestor, descendant)?)
    }

    /// 返回两个提交的共同祖先；退出码 0 返回 `Some(sha)`，1 无共同历史返回 `None`，其它是错。
    pub fn merge_base(&self, a: &str, b: &str) -> Result<Option<String>> {
        let out = self.run(&["merge-base", a, b])?;
        match out.code {
            0 => {
                let sha = out.text();
                if sha.is_empty() {
                    err("git", "git merge-base 返回空输出")
                } else {
                    Ok(Some(sha))
                }
            }
            1 => Ok(None),
            _ => err("git", format!("git merge-base 失败：{}", out.stderr.trim())),
        }
    }

    /// 判断两个提交是否有共同祖先：退出码 0 有，1 无共同历史，其它是错。
    pub fn merge_base_exists(&self, a: &str, b: &str) -> Result<bool> {
        Ok(self.merge_base(a, b)?.is_some())
    }

    /// 读一个提交对象的树号。
    pub fn tree_of(&self, commit: &str) -> Result<String> {
        let spec = format!("{commit}^{{tree}}");
        if is_oid(commit) {
            if let Some(oid) = objects::tree(&self.common_dir, &spec)? {
                return Ok(oid);
            }
        } else if let Some(oid) = self.verify_in_process(&spec) {
            return Ok(oid);
        }
        self.ok(&["rev-parse", "--verify", &spec])
    }

    /// 检查本地对象库里有没有这个提交对象（经 `cat-file --batch-check`，不把仓库错误折成 false）。
    pub fn has_commit(&self, oid: &str) -> Result<bool> {
        Ok(self.missing_commits(&[oid.to_string()])?.is_empty())
    }

    /// 批量检查本地有没有这些提交对象，返回缺失的那一部分。
    pub fn missing_commits(&self, oids: &[String]) -> Result<Vec<String>> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(missing) = IN_PROCESS
            .get()
            .and_then(|backend| (backend.missing_commits)(&self.common_dir, oids))
        {
            return Ok(missing);
        }
        if oids.iter().all(|id| is_oid(id)) {
            return objects::missing_commits(&self.common_dir, oids);
        }
        let mut input = String::new();
        for oid in oids {
            input.push_str(oid);
            input.push('\n');
        }
        let out = self.run_input(
            &["cat-file", "--batch-check=%(objecttype)"],
            Some(input.as_bytes()),
        )?;
        if out.code != 0 {
            return err(
                "git",
                format!("git cat-file --batch-check 失败：{}", out.stderr.trim()),
            );
        }
        let mut missing = Vec::new();
        let text = out.text();
        let lines: Vec<&str> = text.lines().collect();
        for (idx, oid) in oids.iter().enumerate() {
            let line = lines.get(idx).copied().unwrap_or("");
            if line.trim() != "commit" {
                missing.push(oid.clone());
            }
        }
        Ok(missing)
    }

    /// 读取提交的父提交列表（直接读提交头，哪怕父提交对象不在本机库里也能拿到 SHA）。
    pub fn commit_parents(&self, oid: &str) -> Result<Vec<String>> {
        if is_oid(oid) {
            if let Some(raw) = objects::bodies(&self.common_dir, &[oid], true)?
                .pop()
                .flatten()
            {
                return Ok(commit_parents_from_bytes(&raw));
            }
        } else if let Some(mut objects) = IN_PROCESS
            .get()
            .and_then(|backend| (backend.objects)(&self.common_dir, &[oid], true))
            && let Some(bytes) = objects.pop().flatten()
        {
            return Ok(commit_parents_from_bytes(&bytes));
        }
        let out = self.run(&["cat-file", "commit", oid])?;
        if out.code != 0 {
            return err("git", format!("读提交 {oid} 失败：{}", out.stderr.trim()));
        }
        Ok(commit_parents_from_bytes(&out.stdout))
    }

    /// 一次读一批完整对象号的父提交。对象不存在或不是提交时，对应位置为 None。
    pub fn commit_parents_batch(&self, ids: &[&str]) -> Result<Vec<Option<Vec<String>>>> {
        let objects = if ids.iter().all(|id| is_oid(id)) {
            objects::bodies(&self.common_dir, ids, true)?
        } else {
            match IN_PROCESS
                .get()
                .and_then(|backend| (backend.objects)(&self.common_dir, ids, true))
            {
                Some(objects) => objects,
                None => super::diff::cat_file_batch_filtered(self.command(), ids, Some("commit"))?,
            }
        };
        Ok(objects
            .iter()
            .map(|raw| raw.as_deref().map(commit_parents_from_bytes))
            .collect())
    }

    /// 提交者时间戳（Unix 秒）。
    pub fn commit_time(&self, oid: &str) -> Result<i64> {
        let out = self.ok(&["show", "-s", "--format=%ct", oid])?;
        out.trim()
            .parse::<i64>()
            .map_err(|_| Error::new("git", format!("无法解析提交 {oid} 的时间：{out}")))
    }

    /// 运行带 `%x1e` 记录分隔符的 `git log` 命令，按记录切分并去掉前导换行和空项。
    pub fn log_records(&self, args: &[&str], what: &str) -> Result<Vec<String>> {
        if let Some(records) = IN_PROCESS
            .get()
            .and_then(|backend| (backend.log_records)(&self.common_dir, args))
        {
            return Ok(records);
        }
        let out = self.run(args)?;
        if out.code != 0 {
            return err("git", format!("{what}失败：{}", out.stderr.trim()));
        }
        Ok(split_log_records(&String::from_utf8_lossy(&out.stdout))
            .map(str::to_string)
            .collect())
    }
}

fn commit_parents_from_bytes(raw: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(raw)
        .lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("parent "))
        .map(|id| id.trim().to_string())
        .collect()
}

/// 按 `\x1e` 切分 `git log --format=...%x1e` 输出并去掉每条前导换行与空记录。
pub fn split_log_records(raw: &str) -> impl Iterator<Item = &str> {
    raw.split('\x1e')
        .map(|rec| rec.trim_start_matches(['\n', '\r']))
        .filter(|rec| !rec.is_empty())
}
