//! Resolve a destination against a single answer of `aigit multi machines`.
use crate::{Result, err};
use serde_json::Value;

/// Prefer an exact name or ID over a short ID. Retired registrations are history.
pub fn resolve(rows: &[Value], query: &str) -> Result<Value> {
    let query = query.trim();
    let active = rows.iter().filter(|row| {
        row["forgotten"] != true && row["machine"].as_str().is_some_and(|id| !id.is_empty())
    });
    let mut matches: Vec<_> = active
        .clone()
        .filter(|row| {
            !query.is_empty()
                && (row["name"] == query
                    || row["machine"] == query
                    || query == "self" && row["self"] == true)
        })
        .collect();
    if matches.is_empty() && query.len() >= 4 {
        matches.extend(active.filter(|row| {
            row["machine"]
                .as_str()
                .is_some_and(|id| id.starts_with(query))
        }));
    }
    match matches.as_slice() {
        [row] => Ok((*row).clone()),
        [] => err(
            "target_not_found",
            format!("没有找到机器 {query}，可用 aigit multi status 查看"),
        ),
        _ => {
            let ids = matches
                .iter()
                .filter_map(|row| row["machine"].as_str())
                .collect::<Vec<_>>();
            err(
                "ambiguous_target",
                format!("有多台机器符合 {query}，请指定机器号：{}", ids.join("、")),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retired_name_and_short_id_do_not_shadow_the_replacement() {
        let mut rows = vec![
            json!({"name":"wsl","machine":"abcd1","forgotten":true}),
            json!({"name":"wsl","machine":"abcd2","self":true}),
        ];
        for query in ["wsl", "abcd", "abcd2", "self"] {
            assert_eq!(resolve(&rows, query).unwrap(), rows[1]);
        }
        assert!(
            resolve(&rows, "abcd1")
                .unwrap_err()
                .is_code("target_not_found")
        );
        rows[0]["forgotten"] = json!(false);
        assert!(
            resolve(&rows, "wsl")
                .unwrap_err()
                .is_code("ambiguous_target")
        );
    }
}
