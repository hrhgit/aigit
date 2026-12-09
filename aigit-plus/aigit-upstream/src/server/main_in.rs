//! 服务器侧 `main_in`：核对被退回的旧主干 tip 并把本机 `main` 分支上的提交经内核 `advance` 并入。

use super::{ConnSession, Server, fail};
use crate::Result;
use crate::server_state::ServerState;
use serde_json::{Value, json};

const REWOUND_SEQ: &str = "rewound_seq";
const LAST_MAIN: &str = "last_main";
const REWOUND_PAGE_LIMIT: usize = 1000;
const REWOUND_MAX_PAGES: usize = 100;

impl Server {
    /// 扫描中心主干改写事件并核对上次记录的 `last_main`，把被 git 退回掉的旧主干 tip 记入 `server.db`。
    fn sync_rewound(
        &self,
        main: &str,
        last_event: Option<i64>,
    ) -> Result<std::result::Result<ServerState, Value>> {
        self.sync_rewound_with(
            main,
            last_event,
            REWOUND_PAGE_LIMIT,
            REWOUND_MAX_PAGES,
            |since, limit| {
                self.request(&json!({
                    "op": "events",
                    "since": since,
                    "limit": limit,
                    "kinds": crate::events::SERVER_REWOUND_KINDS,
                }))
            },
        )
    }

    fn sync_rewound_with(
        &self,
        main: &str,
        last_event: Option<i64>,
        page_limit: usize,
        max_pages: usize,
        mut fetch_events: impl FnMut(i64, usize) -> Value,
    ) -> Result<std::result::Result<ServerState, Value>> {
        let st = ServerState::open(&self.git.data_dir)?;
        let mut tips = vec![];
        if let Some(prev) = st.meta(LAST_MAIN)?
            && prev != main
            && self.run.rev(&prev)?.is_some()
            && !self.run.is_ancestor(&prev, main)?
        {
            tips.push(prev);
        }
        let mut since = st.seq(REWOUND_SEQ)?;
        if let Some(tail) = last_event
            && tail < since
        {
            st.set_meta(REWOUND_SEQ, "0")?;
            since = 0;
        }
        let mut caught_up = false;
        for _ in 0..max_pages {
            let got = fetch_events(since, page_limit);
            if got["ok"] != true {
                if !tips.is_empty() {
                    st.note_rewound(&tips, None)?;
                }
                let msg = got["message"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("读取服务器事件失败");
                return Ok(Err(fail("aigit", msg)));
            }
            let events = got["events"].as_array().cloned().unwrap_or_default();
            let next = got["next"].as_i64().unwrap_or(since);
            for e in &events {
                if e["kind"] == "main_advanced"
                    && e["data"]["rewritten"] == true
                    && let Some(from) = e["data"]["from"].as_str().filter(|s| !s.is_empty())
                {
                    tips.push(from.to_string());
                }
            }
            st.note_rewound(&tips, Some((REWOUND_SEQ, next)))?;
            tips.clear();
            since = next;
            if events.len() < page_limit || last_event.is_some_and(|tail| since >= tail) {
                caught_up = true;
                break;
            }
        }
        if !tips.is_empty() {
            st.note_rewound(&tips, None)?;
        }
        if !caught_up {
            return Ok(Err(fail(
                "busy",
                "服务器正在补扫主干退回事件，请下一轮重试",
            )));
        }
        Ok(Ok(st))
    }

    /// 检查 `commit` 是否带着服务器曾被 git 退回掉的提交；顺带清理已经回到 `main` 上的记录。
    /// 对象已被 gc 回收（`rev` 为空）时跳过但不删记录：客户端推回带着该提交的分支时对象会回来，照样拦。
    fn carries_rewound(
        &self,
        st: &ServerState,
        commit: &str,
        main: &str,
    ) -> Result<Option<String>> {
        for tip in st.rewound_tips()? {
            if self.run.rev(&tip)?.is_none() {
                continue;
            }
            if self.run.is_ancestor(&tip, main)? {
                st.drop_rewound(&tip)?;
                continue;
            }
            if crate::mainline::carries_from(&self.run, commit, &tip, main)? {
                return Ok(Some(tip));
            }
        }
        Ok(None)
    }

    /// 本机 `main` 分支上用 git 做的提交（已经推到服务器上）：并进主干。
    /// 与转发写操作共用 `request_checked(..., Some(conn))`，断流重开后重发同样复核会话。
    pub(super) fn main_in(
        &self,
        conn: &ConnSession,
        commit: &str,
        machine: &str,
        base: Option<&str>,
    ) -> Result<Value> {
        let Some(commit) = self.run.rev(commit)? else {
            return Ok(fail("not_found", format!("服务器上找不到提交 {commit}")));
        };
        // 只读一次主干信息（同时拿到 `lands`、`main` 和 `last_event`）；失败回 `aigit` 不回退读 git。
        let info = self.request(&json!({"op": "main"}));
        if info["ok"] != true {
            let msg = info["message"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("读取服务器主干信息失败");
            return Ok(fail("aigit", msg));
        }
        if info["lands"] == Value::Bool(false) {
            return Ok(fail(
                "lands_here_disabled",
                "服务器仓库设置了 aigit.landHere false，无法推进主干，拒绝并入",
            ));
        }
        let Some(main) = info["main"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(fail("aigit", "服务器 op:main 回答缺少 main"));
        };
        let main = main.to_string();
        let last_event = info["last_event"].as_i64();
        let st = match self.sync_rewound(&main, last_event)? {
            Ok(st) => st,
            Err(reply) => return Ok(reply),
        };
        if !self.run.is_ancestor(&commit, &main)?
            && let Some(tip) = self.carries_rewound(&st, &commit, &main)?
        {
            return Ok(reject_rewound_main_in(&st, machine, &commit, &tip, &main));
        }
        let author = self
            .run
            .git_ok(&["log", "-1", "--format=%an%x00%ae", &commit])?;
        let (name, email) = author.split_once('\0').unwrap_or(("aigit-upstream", ""));
        let mut req = json!({
            "op": "advance", "commit": commit, "merge": true,
            "message": format!("aigit-upstream: 并入机器 {machine} 的 main 分支上的提交"),
            "who": {"name": name, "email": email},
        });
        if let Some(base) = base {
            req["base"] = json!(base);
        }
        let said = self.request_checked(&req, Some(conn));
        if said["ok"] == true {
            let new = said["main"].as_str().unwrap_or(&main).to_string();
            let _ = st.set_meta(LAST_MAIN, &new);
            if !machine.is_empty() {
                let _ = st.clear_alarm(&format!("apart:{machine}"));
            }
            let merged = said["advanced"] == true;
            return Ok(json!({"ok": true, "main": new, "merged": merged}));
        }
        Ok(handle_main_in_advance_error(&st, machine, base, said))
    }
}

fn reject_rewound_main_in(
    st: &ServerState,
    machine: &str,
    commit: &str,
    tip: &str,
    main: &str,
) -> Value {
    let short = aigit_plugin_kit::short_id;
    if !machine.is_empty() {
        let srv_text = format!(
            "机器 {} 的主干 {} 带着服务器已退回的提交 {}，已拒绝并入：需在该机器运行 aigit upstream reset",
            short(machine),
            short(commit),
            short(tip)
        );
        let _ = st.alarm(
            &format!("apart:{machine}"),
            &srv_text,
            aigit_plugin_kit::now(),
        );
    }
    let text = format!(
        "服务器主干曾从 {} 退回到 {}，本机主干 {} 还带着被退掉的提交，不收。\
         要跟服务器：在本机运行 aigit upstream reset",
        short(tip),
        short(main),
        short(commit)
    );
    let mut v = fail("rewound", text);
    v["data"] = json!({"dropped": tip, "main": main});
    v
}

fn handle_main_in_advance_error(
    st: &ServerState,
    machine: &str,
    base: Option<&str>,
    said: Value,
) -> Value {
    let short = aigit_plugin_kit::short_id;
    let data = &said["data"];
    let err_code = said["error"].as_str().unwrap_or("");
    let text = match err_code {
        "rewound" => format!(
            "本机看到的服务器主干 {} 已经被退回掉了（现在是 {}），不收，免得把退掉的提交送回去。\
             要跟服务器：在本机运行 aigit upstream reset",
            short(base.unwrap_or("")),
            short(data["main"].as_str().unwrap_or(""))
        ),
        "landing_outside" => {
            let marked: Vec<&str> = data["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c.as_str().map(short))
                .collect();
            format!(
                "本机 main 分支上的提交 {} 带着落地的说明行（Aigit-Change、Aigit-Version 等），落地只能经服务器的队列，不收。\
                 本机中心自己落了地时先 aigit upstream install，再把本机 main 退到服务器的主干、重新请求落地；\
                 手写的说明行改掉提交说明再提交",
                marked.join("、")
            )
        }
        "conflict" => "本机 main 分支上的提交和服务器的主干冲突，在检出 main 的目录里 git merge refs/aigit/upstream/main、解决后提交，下次同步会接过去".to_string(),
        "main_moved" => return fail("busy", "主干一直在动，下次再并"),
        _ => return said,
    };
    if !machine.is_empty() && matches!(err_code, "rewound" | "landing_outside" | "conflict") {
        let srv_text = format!(
            "机器 {} 并入主干失败（{err_code}）：需在该机器处理主干分叉后重同步",
            short(machine)
        );
        let _ = st.alarm(
            &format!("apart:{machine}"),
            &srv_text,
            aigit_plugin_kit::now(),
        );
    }
    let mut v = fail(err_code, text);
    v["data"] = data.clone();
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_plugin_kit::git::Git;

    #[test]
    fn sync_rewound_page_limit_saves_cursor_returns_busy_and_resumes() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-rewound-pages-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("aigit");
        std::fs::create_dir_all(data_dir.join("upstream")).unwrap();
        let git = Git {
            common_dir: root.clone(),
            data_dir: data_dir.clone(),
            config_error: Some("config"),
        };
        let srv = Server {
            run: crate::run::Runner::new(&git.common_dir),
            config_watch: std::sync::Mutex::new(aigit_plugin_kit::git::ConfigWatch::new(
                &git.common_dir,
            )),
            git,
            stream: std::sync::Mutex::new(None),
        };

        let all = [
            json!({"seq": 10, "kind": "main_advanced", "data": {"from": "a".repeat(40), "rewritten": false}}),
            json!({"seq": 20, "kind": "main_advanced", "data": {"from": "b".repeat(40), "rewritten": true}}),
            json!({"seq": 30, "kind": "main_advanced", "data": {"from": "c".repeat(40), "rewritten": true}}),
        ];
        let fetch = |since: i64, limit: usize| -> Value {
            let slice: Vec<Value> = all
                .iter()
                .filter(|e| e["seq"].as_i64().unwrap() > since)
                .take(limit)
                .cloned()
                .collect();
            let next = slice
                .last()
                .and_then(|e| e["seq"].as_i64())
                .unwrap_or(30)
                .max(since);
            json!({"ok": true, "events": slice, "next": next})
        };

        // 第 1 轮：最多 2 页、每页 1 条，扫到 seq=20 还没追到 last_event=30 -> 记下进度并回 busy。
        let first = srv
            .sync_rewound_with(&"0".repeat(40), Some(30), 1, 2, fetch)
            .unwrap()
            .err()
            .expect("未追上 last_event 时应回 busy");
        assert_eq!(first["error"], "busy", "{first}");
        let st = ServerState::open(&data_dir).unwrap();
        assert_eq!(st.seq(REWOUND_SEQ).unwrap(), 20);
        assert_eq!(st.rewound_tips().unwrap(), vec!["b".repeat(40)]);

        // 第 2 轮：从 seq=20 接着扫到 seq=30，追平并返回 Ok，收下第 3 页的 c。
        let st2 = srv
            .sync_rewound_with(&"0".repeat(40), Some(30), 1, 2, fetch)
            .unwrap()
            .expect("第二轮应追平");
        assert_eq!(st2.seq(REWOUND_SEQ).unwrap(), 30);
        let tips = st2.rewound_tips().unwrap();
        assert!(tips.contains(&"b".repeat(40)), "{tips:?}");
        assert!(tips.contains(&"c".repeat(40)), "{tips:?}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
