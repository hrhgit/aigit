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

/// 未运行警报与 `status_render` 共用的同一句说明（不含插件名）。
pub(crate) const NOT_RUNNING_TEXT: &str =
    "同步程序没在跑，收不到别的机器的新内容；运行 aigit multi start";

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

/// 现算全部警报所需的只读快照输入。
pub struct AlarmInput<'a> {
    pub remote: &'a str,
    pub versions: bool,
    pub check: Option<&'a crate::check::Check>,
    pub running: bool,
    pub paused: bool,
    pub local_branch: &'a str,
    pub self_machine: &'a str,
    pub self_site: &'a str,
    pub local_merge_rules: &'a str,
    pub accepted_manifests: &'a BTreeMap<String, ParsedManifest>,
    pub corrupt_accepted: &'a [(String, String)],
    pub seen_machines: &'a BTreeSet<String>,
    /// 很久没来或已注销的机器，见 [`quiet_machines`]。
    pub quiet_machines: &'a BTreeSet<String>,
    pub state: Option<&'a State>,
    pub unshared: UnsharedInfo,
    /// `status` 现算出的共有主干被改写警报说明（不再从 `state.json::trunk_alarm` 读）。
    pub remote_rewritten: Option<&'a str>,
    pub now_secs: i64,
}

/// 短期内等不到它升级的机器：`machines[]` 里标了 `stale` 或 `forgotten` 的行。
pub(crate) fn quiet_machines(machines: &[Value]) -> BTreeSet<String> {
    machines
        .iter()
        .filter(|m| m["stale"] == true || m["forgotten"] == true)
        .filter_map(|m| m["machine"].as_str().map(str::to_string))
        .collect()
}

/// 要到那台机器上升级、而它又长期不在的项：本机没有能做的事，只在机器清单里列出。
pub(crate) fn is_quiet(code: Option<&str>, machine: &str, quiet: &BTreeSet<String>) -> bool {
    code == Some("format") && quiet.contains(machine)
}

/// 按本机抄本、本机中心信息和同远端的上一轮记录现算全部警报（严格只读、不碰远端）。
pub fn compute(input: &AlarmInput<'_>) -> Vec<Alarm> {
    let mut alarms = Vec::new();
    push_state_alarms(input, &mut alarms);
    if !input.versions {
        return alarms;
    }

    // 1. 本机名下那份现状单：走全包唯一的判定函数，不从 state.json 读。
    let self_state = identity::classify_self_manifest(
        input.accepted_manifests.get(input.self_machine),
        input.self_machine,
        input.self_site,
    );
    if let Some((kind, text, since)) = self_state.alarm(input.remote) {
        alarms.push(Alarm { kind, text, since });
    }

    // 2. 对端仍在远端上（seen 中存在）的现状单：报 format、merge_rules 与 branch_mismatch。
    push_other_manifest_alarms(
        input.self_machine,
        input.local_merge_rules,
        input.accepted_manifests,
        input.seen_machines,
        &mut alarms,
    );
    alarms.extend(branch_check::peer_branch_alarms(
        input.local_branch,
        input.self_machine,
        input.accepted_manifests,
        input.seen_machines,
    ));

    // 3. 本机已收下抄本里损坏的单子：照实报出来，不静默隐藏。
    for (mid, err_msg) in input.corrupt_accepted {
        alarms.push(Alarm {
            kind: "peer_error",
            text: format!("机器 {} 的本地现状单抄本损坏：{err_msg}", short_id(mid)),
            since: input.now_secs,
        });
    }

    alarms
}

fn push_state_alarms(input: &AlarmInput<'_>, alarms: &mut Vec<Alarm>) {
    let last = input.state.and_then(|s| s.last_round_for(input.remote));
    if let Some(hooks) = input.state.and_then(|s| s.before_advance.as_ref()) {
        alarms.extend(hooks.alarms(input.remote));
    }
    if !input.running && !input.paused {
        let since = last.map_or(input.now_secs, |lr| lr.at);
        alarms.push(Alarm {
            kind: "not_running",
            text: NOT_RUNNING_TEXT.to_string(),
            since,
        });
    }

    if let Some(ce) = input.state.and_then(|s| s.config_error.as_ref()) {
        let text = if ce.text.is_empty() {
            "多机配置无法读取，同步程序正留用上一份配置".to_string()
        } else {
            format!("多机配置无法读取（正留用上一份配置）：{}", ce.text)
        };
        alarms.push(Alarm {
            kind: "config",
            text,
            since: ce.since,
        });
    }

    if let Some(text) = input.remote_rewritten {
        let since = last.map_or(input.now_secs, |lr| lr.at);
        alarms.push(Alarm {
            kind: "remote_rewritten",
            text: text.to_string(),
            since,
        });
    }

    if let Some(ta) = input.state.and_then(|s| s.trunk_alarm_for(input.remote))
        && ta.kind == "main_conflict"
    {
        alarms.push(Alarm {
            kind: "main_conflict",
            text: ta.text.clone(),
            since: ta.since,
        });
    }

    if let Some(check) = input.check
        && check.decision == crate::check::Decision::Failed
    {
        alarms.push(Alarm {
            kind: "gate",
            text: format!(
                "提交 {} 的推前检查未通过，修好后继续落地。{}",
                short_id(&check.commit),
                check.detail
            ),
            since: check.since,
        });
    }
    if !input.paused {
        push_not_shared_alarm(input, alarms);
    }

    // 切换远端后，旧远端的错误绝不归到新远端（F-32）：last 已按 input.remote 过滤。
    let Some(last) = last else {
        return;
    };
    if let Some(code) = last.error_code.as_deref() {
        let since = last.error_since.unwrap_or(last.at);
        let detail = last.error.as_deref().unwrap_or("");
        if let Some(alarm) =
            last_round_error_alarm(input.remote, input.versions, code, detail, since)
        {
            alarms.push(alarm);
        }
    }

    for pe in &last.peer_errors {
        if is_quiet(pe.code.as_deref(), &pe.machine, input.quiet_machines) {
            continue;
        }
        alarms.push(Alarm {
            kind: "peer_error",
            text: pe.text.clone(),
            since: if pe.since > 0 {
                pe.since
            } else {
                input.now_secs
            },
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
        "gate" => (
            "gate",
            format!("共有主干未接收本机落地，修好后继续落地或用 aigit revert 撤回。{detail}"),
        ),
        "fact_plugin" => ("fact_plugin", detail.to_string()),
        "remote_error" => {
            let text = if detail.is_empty() {
                format!("访问远端 {remote} 出错")
            } else {
                format!("访问远端 {remote} 出错：{detail}")
            };
            ("remote_error", text)
        }
        "center" => {
            let text = if detail.is_empty() {
                "同步程序连不上本机中心".to_string()
            } else {
                format!("同步程序连不上本机中心：{detail}")
            };
            ("center", text)
        }
        // duplicate_machine / forgotten / format / remote_rewritten 现算；config 读独立字段；offline / timeout / changed 不报警。
        _ => return None,
    };
    Some(Alarm { kind, text, since })
}

/// 远端连得上、本机落地过了 `aigit-multi.alarmAfter` 还没进共有主干才报 `not_shared`；正常的“还没进”不报。
fn push_not_shared_alarm(input: &AlarmInput<'_>, alarms: &mut Vec<Alarm>) {
    let unshared = input.unshared;
    if unshared.alarm_after == 0 || unshared.count == 0 {
        return;
    }
    let Some(oldest_at) = unshared.oldest_at else {
        return;
    };
    let Some(st) = input.state else {
        return;
    };
    let Some(last) = st.last_round_for(input.remote) else {
        return;
    };
    if st.offline_since_for(input.remote).is_some()
        || matches!(last.error_code.as_deref(), Some("offline" | "timeout"))
    {
        return;
    }
    let age = input.now_secs.saturating_sub(oldest_at);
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

pub(crate) fn format_alarm(machine: &str, format: u32, since: i64) -> Alarm {
    Alarm {
        kind: "format",
        text: format!(
            "机器 {} 的现状单格式（第 {format} 版）不受支持：请各机一起升级并重新发布现状单",
            short_id(machine)
        ),
        since,
    }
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
            } => alarms.push(format_alarm(machine_id, *format, *written)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::State;

    #[test]
    fn an_absent_machines_old_format_is_listed_without_alarming() {
        let mut st = State::default();
        let error = |machine: &str, code: Option<&str>| crate::state::PeerError {
            machine: machine.into(),
            text: format!("{machine} {code:?}"),
            since: 100,
            code: code.map(str::to_string),
        };
        st.record_ok(
            "origin",
            200,
            15,
            vec![
                error("away", Some("format")),
                error("away", Some("stale_snapshot")),
                error("here", Some("format")),
            ],
        );
        let rows = [
            json!({"machine": "away", "stale": true, "forgotten": false}),
            json!({"machine": "here", "stale": false, "forgotten": false}),
        ];
        let empty = BTreeSet::new();
        let alarms = compute(&AlarmInput {
            remote: "origin",
            versions: false,
            check: None,
            running: true,
            paused: false,
            local_branch: "main",
            self_machine: "m1",
            self_site: "h:/r",
            local_merge_rules: "r1",
            accepted_manifests: &BTreeMap::new(),
            corrupt_accepted: &[],
            seen_machines: &empty,
            quiet_machines: &quiet_machines(&rows),
            state: Some(&st),
            unshared: UnsharedInfo::default(),
            remote_rewritten: None,
            now_secs: 250,
        });
        let texts: Vec<&str> = alarms.iter().map(|a| a.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["away Some(\"stale_snapshot\")", "here Some(\"format\")"]
        );
    }

    #[test]
    fn computes_config_from_dedicated_field_and_remote_rewritten_live() {
        let mut st = State::default();
        st.record_ok("origin", 200, 15, Vec::new());
        st.set_config_error("pollInterval 不合法".into(), 180);
        // 旧版残留的 remote_rewritten trunk_alarm 必须被忽略（只从现算参数出）。
        st.set_trunk_alarm("origin", "remote_rewritten", "stale".into(), 100);

        let accepted = BTreeMap::new();
        let seen = BTreeSet::new();
        let run = |rewritten: Option<&str>, state: &State| {
            compute(&AlarmInput {
                remote: "origin",
                versions: false,
                check: None,
                running: true,
                paused: false,
                local_branch: "main",
                self_machine: "m1",
                self_site: "h:/r",
                local_merge_rules: "r1",
                accepted_manifests: &accepted,
                corrupt_accepted: &[],
                seen_machines: &seen,
                quiet_machines: &seen,
                state: Some(state),
                unshared: UnsharedInfo::default(),
                remote_rewritten: rewritten,
                now_secs: 250,
            })
        };

        let alarms = run(None, &st);
        assert_eq!(alarms.len(), 1, "{alarms:?}");
        assert_eq!(alarms[0].kind, "config");
        assert_eq!(alarms[0].since, 180);
        assert!(alarms[0].text.contains("pollInterval 不合法"));

        // 现算传入 remote_rewritten + state 里的 main_conflict 同时生效。
        st.set_trunk_alarm("origin", "main_conflict", "conflict text".into(), 190);
        let alarms2 = run(Some("rewritten now"), &st);
        let kinds: Vec<&str> = alarms2.iter().map(|a| a.kind).collect();
        assert_eq!(kinds, vec!["config", "remote_rewritten", "main_conflict"]);
        assert_eq!(alarms2[1].text, "rewritten now");
        assert_eq!(alarms2[1].since, 200);
    }
}
