//! 先把名字或自动选择变成一个确切的机器号，再按这台机器的列表核对。
use crate::card::Plan;
use aigit_plugin_kit::{Error, Result, aigit, center, err, machines};
use serde_json::Value;
use std::path::Path;

pub fn machine(work: &Path, name: &str) -> Result<Option<String>> {
    let me = center::request(work, &serde_json::json!({"op":"main"}))?["machine"].clone();
    if me == name {
        return Ok(None);
    }
    let Some((true, status)) = aigit::json(work, &["multi", "machines", "--json"]) else {
        return err("no_multi", "指定机器要先启用多机同步，见 aigit multi");
    };
    let all = status["machines"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let hit = machines::resolve(all, name).map_err(|e| Error::new("machine", e.to_string()))?;
    if hit["machine"] == me {
        return Ok(None);
    }
    if !hit["facts"]
        .as_array()
        .is_some_and(|facts| facts.iter().any(|f| f == "card"))
    {
        return err("no_card", format!("机器 {name} 还没装任务卡，收不到这张卡"));
    }
    Ok(hit["machine"].as_str().map(str::to_owned))
}

fn choose<'a>(machines: &'a [Value], to: &str, model: &str, effort: &str) -> Result<&'a str> {
    let available = machines.iter().filter(|m| {
        m["dispatch"] == true
            && m["forgotten"] != true
            && m["stale"] != true
            && m["missing_on_remote"] != true
            && m["hosts"].as_array().into_iter().flatten().any(|h| {
                h["agent"] == to
                    && h["ok"] == true
                    && h["models"].as_array().into_iter().flatten().any(|entry| {
                        entry["model"] == model
                            && entry["efforts"].as_array().is_some_and(|items| {
                                items.is_empty() || items.iter().any(|e| e == effort)
                            })
                    })
            })
    });
    available
        .min_by_key(|m| {
            (
                m["busy"].as_u64().unwrap_or(u64::MAX),
                m["self"] != true,
                m["machine"].as_str(),
            )
        })
        .and_then(|m| m["machine"].as_str())
        .ok_or_else(|| {
            Error::new(
                "no_candidate",
                format!("没有确认可派给 {to} 的机器（{model} / {effort}）"),
            )
        })
}

/// 可能要启动宿主，在任务卡写锁外做。自动选机后把决定写回，提交期间不再重新选择。
pub fn vet(work: &Path, plan: &mut Plan) -> Result<Option<String>> {
    let (Some(to), Some(model), Some(effort)) = (&plan.to, &plan.model, &plan.effort) else {
        return Ok(None);
    };
    if plan.on.as_deref() == Some("auto") {
        let list = center::command_json(work, &["agent", "models", "--all-machines", "--json"])?;
        let all = list["machines"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        plan.on = Some(choose(all, to, model, effort)?.to_owned());
    }
    let remote = if let Some(name) = &plan.on {
        let id = machine(work, name)?;
        if let Some(id) = &id {
            plan.on = Some(id.clone());
        }
        id
    } else {
        None
    };
    let mut args = vec!["agent", "models", to.as_str(), "--json"];
    if let Some(id) = remote.as_deref() {
        args.extend(["--on", id]);
    }
    let (_, list) = aigit::json(work, &args).unwrap_or_default();
    if remote.is_some() && list["dispatch"] == false {
        return err(
            "no_dispatcher",
            "目标机器没有启用派工，请先运行 aigit dispatch install",
        );
    }
    let note = verify(&list, to, model, effort)?;
    if note.is_none() && remote.is_some() && list["dispatch"] != true {
        return Ok(Some("目标机器还没上报是否已启用派工".into()));
    }
    Ok(note)
}

fn verify(list: &Value, to: &str, model: &str, effort: &str) -> Result<Option<String>> {
    if list["ok"] != true {
        let why = list["message"].as_str().unwrap_or("aigit-agent 没有回答");
        if list["error"] == "host_unavailable" {
            return err("host", format!("不能派给 {to}：{why}"));
        }
        return Ok(Some(format!("没能核对模型和思考强度：{why}")));
    }
    let models = list["models"].as_array().cloned().unwrap_or_default();
    let Some(found) = models.iter().find(|m| m["model"] == model) else {
        if list["complete"] != true {
            return Ok(Some(format!(
                "{to} 没有列出模型 {model}，写错的话开工时才会报错"
            )));
        }
        let names: Vec<_> = models.iter().filter_map(|m| m["model"].as_str()).collect();
        return err(
            "model",
            format!("{to} 没有模型 {model}，现有：{}", names.join("、")),
        );
    };
    let efforts: Vec<_> = found["efforts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !efforts.is_empty() && !efforts.contains(&effort) {
        return err(
            "effort",
            format!(
                "{model} 没有思考强度 {effort}，可用：{}",
                efforts.join("、")
            ),
        );
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn auto_requires_matching_model_and_prefers_less_busy() {
        let host = json!({"agent":"demo","ok":true,"models":[{"model":"a","efforts":["high"]},{"model":"b","efforts":["low"]}]});
        let machines = json!([
      {"machine":"off","dispatch":false,"busy":0,"hosts":[host]},
      {"machine":"old","dispatch":true,"busy":0,"stale":true,"hosts":[host]},
      {"machine":"here","dispatch":true,"busy":3,"self":true,"hosts":[host]},
      {"machine":"away","dispatch":true,"busy":1,"hosts":[host]}]);
        let rows = machines.as_array().unwrap();
        assert_eq!(choose(rows, "demo", "a", "high").unwrap(), "away");
        assert!(choose(rows, "demo", "a", "low").is_err());
    }
}
