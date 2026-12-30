//! 用多机事实传递查询与经过筛选的回答。请求人取走回答后撤掉请求，对方在下次同步时撤掉回答。
use crate::{Answer, Filter};
use aigit_plugin_kit::{
    Error, Result, aigit, center, err, fact_store::valid_oid, fsutil, git::Git, hash::sha256_hex,
    log, machines,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

const REF: &str = "refs/aigit/facts/logs";
const FACT: &str = "aigit-multi.fact.logs";
const REFRESH: &str = "aigit-multi.factRefresh.logs";
/// 只在第一次登记时有事做，之后每次都是空跑，所以隔一天才叫一次。没叫过时下一轮就会叫。
pub const REFRESH_SECONDS: &str = "86400";
const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Query {
    on: String,
    filter: Filter,
    /// 每次请求都有自己的号，防止上一次的迟到回答被当成新结果。
    id: String,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    id: String,
    answer: Answer,
}

#[derive(Serialize, Deserialize)]
struct Mail {
    format: u32,
    machine: String,
    queries: BTreeMap<String, Query>,
    replies: BTreeMap<String, Reply>,
}

impl Mail {
    fn empty(machine: &str) -> Self {
        Self {
            format: FORMAT,
            machine: machine.into(),
            queries: BTreeMap::new(),
            replies: BTreeMap::new(),
        }
    }
}

fn read(git: &Git, oid: &str, machine: &str) -> Result<Mail> {
    if !valid_oid(oid) {
        return err("protocol", "日志查询的对象号无效");
    }
    let data = git.checked(&["cat-file", "blob", oid])?;
    decode(&data.stdout, machine)
}

fn decode(data: &[u8], machine: &str) -> Result<Mail> {
    let mail: Mail = serde_json::from_slice(data).map_err(|_| {
        Error::new(
            "format",
            format!("机器 {machine} 的日志查询格式不兼容，请核对 aigit-logs 版本"),
        )
    })?;
    if mail.format != FORMAT || mail.machine != machine {
        return err("format", format!("机器 {machine} 的日志查询版本或来源不符"));
    }
    Ok(mail)
}

fn update<T>(git: &Git, me: &str, change: impl FnOnce(&mut Mail) -> Result<T>) -> Result<T> {
    let lock = git.data_dir.join("logs/write.lock");
    let _guard = fsutil::lock_exclusive(&lock)?;
    let before = git.read_ref(REF)?;
    let mut mail = match before.as_deref() {
        Some(oid) => read(git, oid, me)?,
        None => Mail::empty(me),
    };
    let result = change(&mut mail)?;
    let data = serde_json::to_vec(&mail)?;
    let oid = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(&data))?
        .checked(|| "写入日志查询".into())?
        .text();
    if before.as_deref() != Some(&oid) {
        git.update_ref(REF, &oid)?;
    }
    Ok(result)
}

#[derive(Deserialize)]
struct Request {
    protocol: u32,
    op: String,
    machine: String,
    #[serde(default)]
    sources: BTreeMap<String, String>,
}

pub fn serve(git: &Git) -> Result<Value> {
    let request: Request = serde_json::from_reader(std::io::stdin().lock())?;
    if request.protocol != 1 {
        return err("protocol", "日志查询需要 multi-facts v1");
    }
    let me = &request.machine;
    let mut errors = Vec::new();
    match request.op.as_str() {
        "refresh" => {
            if git.read_ref(REF)?.is_none() {
                update(git, me, |_| Ok(()))?;
            }
        }
        "receive" => {
            let sources: Vec<_> = request
                .sources
                .iter()
                .filter(|(from, oid)| {
                    if valid_oid(oid) {
                        return true;
                    }
                    errors.push(
                        json!({"machine":from,"error":"protocol","text":"日志查询的对象号无效"}),
                    );
                    false
                })
                .collect();
            let specs: Vec<_> = sources.iter().map(|(_, oid)| oid.as_str()).collect();
            let objects = aigit_plugin_kit::git::cat_file_batch_cmd(git.command(), &specs)?;
            update(git, me, |mail| {
                mail.replies.retain(|key, _| {
                    key.split_once('/')
                        .is_some_and(|(from, _)| request.sources.contains_key(from))
                });
                let mut logs = None;
                for ((from, _), data) in sources.into_iter().zip(objects) {
                    let incoming = data
                        .ok_or_else(|| Error::new("git", "缺少日志查询对象"))
                        .and_then(|data| decode(&data, from));
                    let incoming = match incoming {
                        Ok(incoming) => incoming,
                        Err(e) => {
                            errors.push(json!({"machine":from,"error":e.code,"text":e.message}));
                            continue;
                        }
                    };
                    let prefix = format!("{from}/");
                    mail.replies.retain(|key, _| {
                        incoming.queries.contains_key(key) || !key.starts_with(&prefix)
                    });
                    for (key, query) in incoming.queries {
                        if query.on != *me || !key.starts_with(&prefix) {
                            continue;
                        }
                        if mail
                            .replies
                            .get(&key)
                            .is_some_and(|reply| reply.id == query.id)
                        {
                            continue;
                        }
                        let rows = logs.get_or_insert_with(|| log::read(&git.common_dir));
                        let answer = query.filter.select(rows);
                        mail.replies.insert(
                            key,
                            Reply {
                                id: query.id,
                                answer,
                            },
                        );
                    }
                }
                Ok(())
            })?;
        }
        _ => return err("protocol", "日志查询需要 refresh 或 receive"),
    }
    Ok(json!({"ok":true, "protocol":1, "op":request.op, "result":{"peer_errors":errors}}))
}

fn multi(work: &Path) -> Result<Value> {
    let Some((true, status)) = aigit::json(work, &["multi", "machines", "--json"]) else {
        return err("no_multi", "跨机看日志需要安装并启用多机插件 aigit-multi");
    };
    if status["installed"] != true || status["versions"] != true {
        return err(
            "no_multi",
            "跨机看日志需要启用多机同步和现状单，见 aigit multi",
        );
    }
    Ok(status)
}

fn own(work: &Path) -> Result<String> {
    let info = center::request(work, &json!({"op":"main"}))?;
    info["machine"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("machine", "没有本机号"))
}

pub fn install(git: &Git, work: &Path) -> Result<()> {
    multi(work)?;
    let me = own(work)?;
    if aigit_plugin_kit::settings::managed(git)? {
        return err(
            "managed",
            format!(
                "仓库统一管理设置，请用 aigit settings on {FACT} 和 aigit settings set {REFRESH} -- {REFRESH_SECONDS}"
            ),
        );
    }
    git.set_local_config(FACT, "v1:both")?;
    git.set_local_config(REFRESH, REFRESH_SECONDS)?;
    update(git, &me, |_| Ok(()))
}

pub fn query(
    git: &Git,
    work: &Path,
    name: &str,
    filter: &Filter,
) -> Result<Option<(Answer, String)>> {
    let status = multi(work)?;
    let me = own(work)?;
    let rows = status["machines"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if name == me || name == "self" {
        return Ok(None);
    }
    let peer = machines::resolve(rows, name)?;
    if peer["machine"] == me {
        return Ok(None);
    }
    let on = peer["machine"].as_str().unwrap();
    if peer["missing_on_remote"] == true {
        return err(
            "offline",
            format!("远端上找不到机器 {name} 的现状单，请检查对方的同步状态"),
        );
    }
    if peer["stale"] == true {
        return err(
            "offline",
            format!("机器 {name} 长时间未同步，请检查对方的同步状态"),
        );
    }
    if git.config(FACT)?.as_deref() != Some("v1:both") {
        return err(
            "not_registered",
            "请先在本机执行 aigit logs --enable-remote，启用跨机日志查询",
        );
    }
    let Some(oid) = peer["fact_oids"]["logs"].as_str() else {
        return err(
            "no_remote_logs",
            format!(
                "机器 {name} 未发布日志查询能力，可能版本太旧或尚未启用。请在对方运行 aigit logs --enable-remote 并同步"
            ),
        );
    };
    let incoming = read(git, oid, on)?;
    let key = format!("{me}/{}", sha256_hex(&serde_json::to_vec(&(on, filter))?));
    let result = update(git, &me, |mail| {
        if let Some(query) = mail.queries.get(&key) {
            if let Some(reply) = incoming
                .replies
                .get(&key)
                .filter(|reply| reply.id == query.id)
            {
                mail.queries.remove(&key);
                return Ok(Some(reply.answer.clone()));
            }
            return Ok(None);
        }
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|e| Error::new("query_id", e.to_string()))?;
        let id = format!("{:032x}", u128::from_ne_bytes(id));
        mail.queries.insert(
            key,
            Query {
                on: on.into(),
                filter: filter.clone(),
                id,
            },
        );
        Ok(None)
    })?;
    match result {
        Some(answer) => Ok(Some((answer, on.to_owned()))),
        None => err(
            "log_pending",
            format!(
                "已向机器 {name} 请求日志。两机同步后重试同一命令。若持续等待，请检查对方是否离线或已停止同步"
            ),
        ),
    }
}
