//! 警报现算：只报要人动手的项，每条警报字段统一为 `kind`、`text`、`since`（不含 `code`/`message`），
//! `text` 里不写插件名 `aigit-multi`。
//!
//! `duplicate_machine`/`forgotten`/本机 `format` 全部经 `identity::classify_self_manifest`
//! 从本机抄本现算，绝不从 `state.json` 读。

use crate::branch_check;
use crate::identity;
use crate::manifest::ParsedManifest;
use crate::state::State;
use crate::{format_duration, short_id};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// 未进共有主干的本机落地汇总（供 `not_shared` 警报判定）。
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsharedInfo {
    pub count: usize,
    pub oldest_at: Option<i64>,
    pub alarm_after: u64,
}

/// 一条多机警报。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alarm {
    pub kind: &'static str,
    pub text: String,
    pub since: i64,
}

impl Alarm {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "text": self.text,
            "since": self.since,
        })
    }
}

/// 按本机抄本、本机中心信息和同远端的上一轮记录现算全部警报（严格只读、不碰远端）。
#[allow(clippy::too_many_arguments)]
pub fn compute(
    remote: &str,
    versions: bool,
    running: bool,
    paused: bool,
    local_branch: &str,
    self_machine: &str,
    self_site: &str,
    local_merge_rules: &str,
    accepted_manifests: &BTreeMap<String, ParsedManifest>,
    corrupt_accepted: &[(String, String)],
    seen_machines: &BTreeSet<String>,
    state: Option<&State>,
    unshared: UnsharedInfo,
    now_secs: i64,
) -> Vec<Alarm> {
    let mut alarms = Vec::new();
    push_state_alarms(
        remote,
        versions,
        running,
        paused,
        state,
        unshared,
        now_secs,
        &mut alarms,
    );
    if !versions {
        return alarms;
    }

    // 1. 本机名下那份现状单：走全包唯一的判定函数，不从 state.json 读。
    let self_state = identity::classify_self_manifest(
        accepted_manifests.get(self_machine),
        self_machine,
        self_site,
    );
    if let Some((kind, text, since)) = self_state.alarm(remote) {
        alarms.push(Alarm { kind, text, since });
    }

    // 2. 对端仍在远端上（seen 中存在）的现状单：报 format、merge_rules 与 branch_mismatch。
    push_other_manifest_alarms(
        self_machine,
        local_merge_rules,
        accepted_manifests,
        seen_machines,
        &mut alarms,
    );
    alarms.extend(branch_check::peer_branch_alarms(
        local_branch,
        self_machine,
        accepted_manifests,
        seen_machines,
    ));

    // 3. 本机已收下抄本里损坏的单子：照实报出来，不静默隐藏。
    for (mid, err_msg) in corrupt_accepted {
        alarms.push(Alarm {
            kind: "peer_error",
            text: format!("机器 {} 的本地现状单抄本损坏：{err_msg}", short_id(mid)),
            since: now_secs,
        });
    }

    alarms
}

#[allow(clippy::too_many_arguments)]
fn push_state_alarms(
    remote: &str,
    versions: bool,
    running: bool,
    paused: bool,
    state: Option<&State>,
    unshared: UnsharedInfo,
    now_secs: i64,
    alarms: &mut Vec<Alarm>,
) {
    if !running && !paused {
        let since = state
            .and_then(|s| s.last_round.as_ref().filter(|lr| lr.remote == remote))
            .map_or(now_secs, |lr| lr.at);
        alarms.push(Alarm {
            kind: "not_running",
            text: "同步程序没在跑，收不到别的机器的新内容；运行 aigit multi start".to_string(),
            since,
        });
    }

    if let Some(ta) = state.and_then(|s| s.trunk_alarm_for(remote)) {
        let kind = match ta.kind.as_str() {
            "main_conflict" => Some("main_conflict"),
            "remote_rewritten" => Some("remote_rewritten"),
            _ => None,
        };
        if let Some(kind) = kind {
            alarms.push(Alarm {
                kind,
                text: ta.text.clone(),
                since: ta.since,
            });
        }
    }

    if !paused {
        push_not_shared_alarm(remote, state, unshared, now_secs, alarms);
    }

    let Some(last) = state.and_then(|s| s.last_round.as_ref()) else {
        return;
    };
    // 切换远端后，旧远端的错误绝不归到新远端（F-32）。
    if last.remote != remote {
        return;
    }
    if let Some(code) = last.error_code.as_deref() {
        let since = last.error_since.unwrap_or(last.at);
        let detail = last.error.as_deref().unwrap_or("");
        if let Some(alarm) = last_round_error_alarm(remote, versions, code, detail, since) {
            alarms.push(alarm);
        }
    }

    for pe in &last.peer_errors {
        alarms.push(Alarm {
            kind: "peer_error",
            text: pe.text.clone(),
            since: if pe.since > 0 { pe.since } else { now_secs },
        });
    }
}

fn last_round_error_alarm(
    remote: &str,
    versions: bool,
    code: &str,
    detail: &str,
    since: i64,
) -> Option<Alarm> {
    let (kind, text) = match code {
        "auth" => {
            let text = if detail.is_empty() {
                format!("远端 {remote} 拒绝访问（没权限或认证失败）：修好远端权限后重试")
            } else {
                format!("远端 {remote} 拒绝访问（修好权限后重试）：{detail}")
            };
            ("auth", text)
        }
        "refs_refused" if versions => {
            let text = if detail.is_empty() {
                format!("远端 {remote} 不收 refs/aigit/… 引用：换一个支持自定义引用的远端")
            } else {
                detail.to_string()
            };
            ("refs_refused", text)
        }
        "remote_error" => {
            let text = if detail.is_empty() {
                format!("访问远端 {remote} 出错")
            } else {
                format!("访问远端 {remote} 出错：{detail}")
            };
            ("remote_error", text)
        }
        "config" => {
            let text = if detail.is_empty() {
                "多机配置无法读取，同步程序正留用上一份配置".to_string()
            } else {
                format!("多机配置无法读取（正留用上一份配置）：{detail}")
            };
            ("config", text)
        }
        "center" => {
            let text = if detail.is_empty() {
                "同步程序连不上本机中心".to_string()
            } else {
                format!("同步程序连不上本机中心：{detail}")
            };
            ("center", text)
        }
        // duplicate_machine / forgotten / format 由抄本现算；offline / timeout / changed 不报警。
        _ => return None,
    };
    Some(Alarm { kind, text, since })
}

/// 远端连得上、本机落地过了 `aigit-multi.alarmAfter` 还没进共有主干才报 `not_shared`；正常的“还没进”不报。
fn push_not_shared_alarm(
    remote: &str,
    state: Option<&State>,
    unshared: UnsharedInfo,
    now_secs: i64,
    alarms: &mut Vec<Alarm>,
) {
    if unshared.alarm_after == 0 || unshared.count == 0 {
        return;
    }
    let Some(oldest_at) = unshared.oldest_at else {
        return;
    };
    let Some(st) = state else {
        return;
    };
    let Some(last) = st.last_round.as_ref().filter(|lr| lr.remote == remote) else {
        return;
    };
    if st.offline_since.is_some()
        || matches!(last.error_code.as_deref(), Some("offline" | "timeout"))
    {
        return;
    }
    let age = now_secs.saturating_sub(oldest_at);
    let threshold = i64::try_from(unshared.alarm_after).unwrap_or(i64::MAX);
    if age < threshold {
        return;
    }
    alarms.push(Alarm {
        kind: "not_shared",
        text: format!(
            "本机有 {} 次落地已超过 {} 还没进共有主干：运行 aigit multi status 查看原因或运行 aigit multi run --once",
            unshared.count,
            format_duration(age)
        ),
        since: oldest_at,
    });
}

fn push_other_manifest_alarms(
    self_machine: &str,
    local_merge_rules: &str,
    accepted_manifests: &BTreeMap<String, ParsedManifest>,
    seen_machines: &BTreeSet<String>,
    alarms: &mut Vec<Alarm>,
) {
    for (machine_id, parsed) in accepted_manifests {
        if machine_id == self_machine {
            continue;
        }
        // 远端上已经不见的机器不出幽灵警报（状态里标 missing_on_remote）。
        if !seen_machines.contains(machine_id) {
            continue;
        }
        match parsed {
            ParsedManifest::UnsupportedFormat {
                format, written, ..
            } => alarms.push(Alarm {
                kind: "format",
                text: format!(
                    "机器 {} 的现状单格式（第 {format} 版）比本机认得的新：请升级同步程序",
                    short_id(machine_id)
                ),
                since: *written,
            }),
            ParsedManifest::Active(m)
                if !local_merge_rules.is_empty()
                    && !m.merge_rules.is_empty()
                    && m.merge_rules != local_merge_rules =>
            {
                alarms.push(Alarm {
                    kind: "merge_rules",
                    text: format!(
                        "机器 {}（{}）的合并规则指纹（{}）与本机（{}）不一致：两台装的插件或合并配置不一样（比如只有一台装了 aigit-mergedriver），在两台各跑一次 aigit setup",
                        m.name,
                        short_id(machine_id),
                        m.merge_rules,
                        local_merge_rules
                    ),
                    since: m.written,
                });
            }
            _ => {}
        }
    }
}
