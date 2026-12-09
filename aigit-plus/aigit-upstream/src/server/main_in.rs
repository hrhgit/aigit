//! 服务器侧 `main_in`：核对被退回的旧主干 tip 并把本机 `main` 分支上的提交经内核 `advance` 并入。

use super::{ConnSession, Server, fail};
use crate::Result;
use crate::server_state::ServerState;
use serde_json::{Value, json};

const REWOUND_SEQ: &str = "rewound_seq";
const LAST_MAIN: &str = "last_main";

/// `sync_rewound` 只关心 `main_advanced` 事件，排除其余全部已知高频事件（Section 4 会统一改用正向 `kinds`）。
const EXCLUDE_NON_MAIN: [&str; 15] = [
    "opened",
    "version",
    "closed",
    "conflict_found",
    "conflict_cleared",
    "enqueued",
    "candidate",
    "waiting",
    "landed",
    "rejected",
    "canceled",
    "noop",
    "reverted",
    "landings_dropped",
    "queue_alarm",
];

impl Server {
    /// 扫描中心主干改写事件并核对上次记录的 `last_main`，把被 git 退回掉的旧主干 tip 记入 `server.db`。
    fn sync_rewound(&self, main: &str) -> Result<ServerState> {
        let st = ServerState::open(&self.git.data_dir)?;
        let mut tips = vec![];
        if let Some(prev) = st.meta(LAST_MAIN)?
            && prev != main
            && self.run.rev(&prev)?.is_some()
            && !self.run.is_ancestor(&prev, main)?
        {
            tips.push(prev);
        }
        for _ in 0..100 {
            let since = st.seq(REWOUND_SEQ)?;
            let got = self.request(&json!({
                "op": "events",
                "since": since,
                "limit": 1000,
                "exclude": EXCLUDE_NON_MAIN,
            }));
            if got["ok"] != true {
                break;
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
            if events.len() < 1000 {
                break;
            }
        }
        if !tips.is_empty() {
            st.note_rewound(&tips, None)?;
        }
        Ok(st)
    }

    /// 检查 `commit` 是否带着服务器曾被 git 退回掉的提交；顺带清理已经回到 `main` 上的记录。
    fn carries_rewound(
        &self,
        st: &ServerState,
        commit: &str,
        main: &str,
    ) -> Result<Option<String>> {
        for tip in st.rewound_tips()? {
            if self.run.rev(&tip)?.is_some() && self.run.is_ancestor(&tip, main)? {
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
        // 只读一次主干信息（同时拿到 `lands` 和当前 `main`）；内核 `CenterSession` 会自动核对主干。
        let info = self.request(&json!({"op": "main"}));
        if info["lands"] == Value::Bool(false) {
            return Ok(fail(
                "lands_here_disabled",
                "服务器仓库设置了 aigit.landHere false，无法推进主干，拒绝并入",
            ));
        }
        let main = match info["main"].as_str() {
            Some(m) => m.to_string(),
            None => self.main_commit()?,
        };
        let st = self.sync_rewound(&main)?;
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
