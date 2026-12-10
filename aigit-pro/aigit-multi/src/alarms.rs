//! 警报现算：只报要人动手的六种（`auth`、`refs_refused`、`duplicate_machine`、`forgotten`、
//! `format`、`merge_rules`），每种只给一种办法；断网、落后/分叉、等主干、机器很久没来都不报警。

use crate::manifest::ParsedManifest;
use crate::short_id;
use crate::state::State;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// 一条多机警报。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alarm {
    pub code: &'static str,
    pub message: String,
    pub since: i64,
}

impl Alarm {
    /// 同时带 `code`/`message`（`aigit multi status --json` 约定）和 `kind`/`text`
    /// （供 `aigit status` 插件汇总直接显示，见 `docs/plugins/conventions.md`）。
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "kind": self.code,
            "text": self.message,
            "since": self.since,
        })
    }
}

/// 按本机现状单抄本、本机中心信息和上一轮记录现算全部警报（严格只读、不碰远端）。
#[allow(clippy::too_many_arguments)]
pub fn compute(
    remote: &str,
    versions: bool,
    self_machine: &str,
    self_site: &str,
    local_merge_rules: &str,
    self_local_manifest: Option<&ParsedManifest>,
    remote_manifests: &BTreeMap<String, ParsedManifest>,
    state: Option<&State>,
    now_secs: i64,
) -> Vec<Alarm> {
    let mut alarms = Vec::new();
    push_state_remote_alarms(remote, versions, state, now_secs, &mut alarms);
    if !versions {
        return alarms;
    }
    push_self_manifest_alarms(
        remote,
        self_machine,
        self_site,
        self_local_manifest,
        remote_manifests,
        state,
        now_secs,
        &mut alarms,
    );
    push_other_manifest_alarms(
        self_machine,
        local_merge_rules,
        remote_manifests,
        &mut alarms,
    );
    alarms
}

fn push_state_remote_alarms(
    remote: &str,
    versions: bool,
    state: Option<&State>,
    now_secs: i64,
    alarms: &mut Vec<Alarm>,
) {
    let Some(st) = state else {
        return;
    };
    let Some(code) = st.error_code.as_deref() else {
        return;
    };
    let since = st
        .error_since
        .or_else(|| st.last_round.as_ref().map(|r| r.at))
        .unwrap_or(now_secs);
    let detail = st.error_message.as_deref().unwrap_or("");
    match code {
        "auth" => {
            let msg = if detail.is_empty() {
                format!("远端 {remote} 拒绝访问（没权限或认证失败）：修好远端权限后重试")
            } else {
                format!("远端 {remote} 拒绝访问（修好权限后重试）：{detail}")
            };
            alarms.push(Alarm {
                code: "auth",
                message: msg,
                since,
            });
        }
        "refs_refused" if versions => {
            let msg = if detail.is_empty() {
                format!("远端 {remote} 不收 refs/aigit/… 引用：换一个支持自定义引用的远端")
            } else {
                detail.to_string()
            };
            alarms.push(Alarm {
                code: "refs_refused",
                message: msg,
                since,
            });
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn push_self_manifest_alarms(
    remote: &str,
    self_machine: &str,
    self_site: &str,
    self_local_manifest: Option<&ParsedManifest>,
    remote_manifests: &BTreeMap<String, ParsedManifest>,
    state: Option<&State>,
    now_secs: i64,
    alarms: &mut Vec<Alarm>,
) {
    let mut has_dup = false;
    let mut has_forgotten = false;
    if let Some(remote_self) = remote_manifests.get(self_machine) {
        let local_seq = self_local_manifest.map(ParsedManifest::seq).unwrap_or(-1);
        let superseded =
            local_seq > remote_self.seq() && self_local_manifest.is_some_and(|m| !m.is_forgotten());
        if !superseded {
            match remote_self {
                ParsedManifest::Forgotten(f) => {
                    has_forgotten = true;
                    alarms.push(Alarm {
                        code: "forgotten",
                        message: format!(
                            "本机已被注销，同步已停止：要接回来请重新运行 aigit multi install {remote}"
                        ),
                        since: state_since_for(state, "forgotten").unwrap_or(f.written),
                    });
                }
                ParsedManifest::Active(m) if m.site != self_site => {
                    has_dup = true;
                    alarms.push(Alarm {
                        code: "duplicate_machine",
                        message: format!(
                            "另一个地方（{}）在用同一个机器号：如果是拷出来的，删掉 .git/aigit/ 重新 aigit init；如果是本机仓库搬了位置，运行 aigit multi install {remote} --moved",
                            m.site
                        ),
                        since: state_since_for(state, "duplicate_machine").unwrap_or(m.written),
                    });
                }
                ParsedManifest::UnsupportedFormat {
                    format, written, ..
                } => {
                    alarms.push(Alarm {
                        code: "format",
                        message: format!(
                            "远端本机现状单格式（第 {format} 版）比本机认得的新：请升级本机的 aigit-multi"
                        ),
                        since: *written,
                    });
                }
                ParsedManifest::Active(_) => {}
            }
        }
    }

    if let Some(st) = state {
        let since = st
            .error_since
            .or_else(|| st.last_round.as_ref().map(|r| r.at))
            .unwrap_or(now_secs);
        if !has_dup && st.error_code.as_deref() == Some("duplicate_machine") {
            alarms.push(Alarm {
                code: "duplicate_machine",
                message: st.error_message.clone().unwrap_or_else(|| {
                    format!(
                        "另一个地方在用同一个机器号：拷出来的删掉 .git/aigit/ 重新 aigit init；搬了位置运行 aigit multi install {remote} --moved"
                    )
                }),
                since,
            });
        }
        if !has_forgotten && st.error_code.as_deref() == Some("forgotten") {
            alarms.push(Alarm {
                code: "forgotten",
                message: st.error_message.clone().unwrap_or_else(|| {
                    format!("本机已被注销：要接回来请重新运行 aigit multi install {remote}")
                }),
                since,
            });
        }
    }
}

fn push_other_manifest_alarms(
    self_machine: &str,
    local_merge_rules: &str,
    remote_manifests: &BTreeMap<String, ParsedManifest>,
    alarms: &mut Vec<Alarm>,
) {
    for (machine_id, parsed) in remote_manifests {
        if machine_id == self_machine {
            continue;
        }
        match parsed {
            ParsedManifest::UnsupportedFormat {
                format, written, ..
            } => alarms.push(Alarm {
                code: "format",
                message: format!(
                    "机器 {} 的现状单格式（第 {format} 版）比本机认得的新：请升级本机的 aigit-multi",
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
                    code: "merge_rules",
                    message: format!(
                        "机器 {}（{}）的合并规则指纹（{}）与本机（{}）不一致：把合并驱动和有关配置装成一样",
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

fn state_since_for(state: Option<&State>, code: &str) -> Option<i64> {
    let st = state?;
    if st.error_code.as_deref() == Some(code) {
        st.error_since
            .or_else(|| st.last_round.as_ref().map(|r| r.at))
    } else {
        None
    }
}
