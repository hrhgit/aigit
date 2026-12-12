//! 本机中心流式连接：`aigit request --stream` 复用、自动重开与常用只读查询。

use crate::{Error, Result, err, is_own_change};
use aigit_plugin_kit::center::{self, CHANGES_BATCH_SIZE, Refused, Stream, StreamBreak};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 解析后的 `op: "main"` 回答。
#[derive(Debug, Clone)]
pub struct MainInfo {
    pub main: String,
    pub branch: String,
    pub machine: String,
    pub merge_rules: String,
    pub last_event: i64,
    pub wanted: i64,
}

/// 中心里归本机的一笔落地记录摘要（供 `landed` 与 `trunk_segment` 共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnLandingRecord {
    pub version: String,
    pub live: bool,
}

/// 复用同一条 `aigit request --stream` 和本机中心来往；断流时按 kit 幂等规则自动重开一次。
pub struct CenterConn {
    cwd: PathBuf,
    no_runner: bool,
    stream: Option<Stream>,
}

impl CenterConn {
    pub fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            no_runner: false,
            stream: None,
        }
    }

    /// 构造不触发后台 runner / 事件投递的只读查询连接（设置 `AIGIT_NO_RUNNER=1`），
    /// 供常驻循环等待期间轮询 `main` 而不让长驻 `aigit request --stream` 派生未回收子进程。
    pub fn new_no_runner(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            no_runner: true,
            stream: None,
        }
    }

    /// 显式关闭底层流并回收 `aigit request --stream` 子进程。
    pub fn close(&mut self) {
        self.stream = None;
    }

    fn open_stream(&self) -> Result<Stream> {
        if self.no_runner {
            Stream::open_with(
                &self.cwd,
                None,
                &[("AIGIT_NO_RUNNER", std::ffi::OsStr::new("1"))],
            )
        } else {
            Stream::open(&self.cwd)
        }
    }

    /// 发一个请求，保留中心业务拒绝（`Refused`）。
    pub fn answer(&mut self, req: &Value) -> Result<std::result::Result<Value, Refused>> {
        for attempt in 0..2 {
            if self.stream.is_none() {
                self.stream = Some(self.open_stream()?);
            }
            let raw = self.stream.as_mut().expect("opened").raw_ask(req);
            match raw {
                Ok(said) => {
                    if said["ok"] == Value::Bool(false) && said["error"].is_string() {
                        return Ok(Err(Refused {
                            code: said["error"].as_str().unwrap_or("").to_string(),
                            message: said["message"].as_str().unwrap_or("").to_string(),
                            data: said["data"].clone(),
                        }));
                    }
                    return center::checked(said, "aigit request --stream", &[]).map(Ok);
                }
                Err(StreamBreak::BeforeSend(why)) => {
                    self.stream = None;
                    if attempt == 1 {
                        return err("aigit", why);
                    }
                }
                Err(StreamBreak::AfterSend(why)) => {
                    self.stream = None;
                    if attempt == 0 && center::can_retry_after_send(req) {
                        continue;
                    }
                    return err("aigit", why);
                }
            }
        }
        err("aigit", "aigit request --stream 重开后仍中断")
    }

    /// 发一个请求，中心拒绝折成 `Error`。
    pub fn ask(&mut self, req: &Value) -> Result<Value> {
        match self.answer(req)? {
            Ok(v) => Ok(v),
            Err(r) => {
                let code = if r.code.is_empty() {
                    "aigit".to_string()
                } else {
                    r.code
                };
                Err(Error::new(code, r.message))
            }
        }
    }

    /// 发 `op: "main"` 并解析出结构化摘要。
    pub fn main_info(&mut self, on_disk: bool) -> Result<MainInfo> {
        let req = if on_disk {
            json!({"op": "main", "on_disk": true})
        } else {
            json!({"op": "main"})
        };
        let ans = self.ask(&req)?;
        let main = ans["main"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("no_main", "本机中心还没有主干提交"))?
            .to_string();
        let branch = ans["branch"].as_str().unwrap_or("main").to_string();
        let machine = ans["machine"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("aigit", "中心回答里缺少 machine"))?
            .to_string();
        let merge_rules = ans["merge_rules"].as_str().unwrap_or("").to_string();
        let last_event = ans["last_event"].as_i64().unwrap_or(0);
        let wanted = ans["wanted"].as_i64().unwrap_or(0);
        Ok(MainInfo {
            main,
            branch,
            machine,
            merge_rules,
            last_event,
            wanted,
        })
    }

    /// 一次读出全部开着的改动。
    pub fn open_changes(
        &mut self,
        with: &[&str],
        on_disk: bool,
    ) -> Result<(String, i64, Vec<Value>)> {
        let mut req = json!({"op": "changes", "open": true, "with": with});
        if on_disk {
            req["on_disk"] = json!(true);
        }
        let ans = self.ask(&req)?;
        let main = ans["main"].as_str().unwrap_or("").to_string();
        let last_event = ans["last_event"].as_i64().unwrap_or(0);
        let changes = ans["changes"].as_array().cloned().unwrap_or_default();
        Ok((main, last_event, changes))
    }

    /// 分批按改动号读改动（每批最多 200 个）。
    pub fn changes_by_ids(
        &mut self,
        ids: &[String],
        with: &[&str],
        on_disk: bool,
    ) -> Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(CHANGES_BATCH_SIZE) {
            let mut req = json!({"op": "changes", "ids": chunk, "with": with});
            if on_disk {
                req["on_disk"] = json!(true);
            }
            let ans = self.ask(&req)?;
            if let Some(arr) = ans["changes"].as_array() {
                out.extend(arr.iter().cloned());
            }
        }
        Ok(out)
    }

    /// 批量查归本机的落地映射：`(change_id, main_commit) -> OwnLandingRecord`（`landed` 与 `trunk_segment` 共用）。
    pub(crate) fn own_landings_map(
        &mut self,
        self_machine: &str,
        change_ids: &[String],
        on_disk: bool,
    ) -> Result<BTreeMap<(String, String), OwnLandingRecord>> {
        let mut map = BTreeMap::new();
        if change_ids.is_empty() {
            return Ok(map);
        }
        for item in self.changes_by_ids(change_ids, &["dir", "landings"], on_disk)? {
            if item["ok"] != true || !is_own_change(&item, self_machine) {
                continue;
            }
            let Some(cid) = item["id"].as_str() else {
                continue;
            };
            for l in item["landings"].as_array().into_iter().flatten() {
                if let (Some(ver), Some(mc)) = (l["version"].as_str(), l["main_commit"].as_str()) {
                    map.insert(
                        (cid.to_string(), mc.to_string()),
                        OwnLandingRecord {
                            version: ver.to_string(),
                            live: l["reverted"].is_null(),
                        },
                    );
                }
            }
        }
        Ok(map)
    }
}
