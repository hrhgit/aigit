//! Claude Code answers its `initialize` control request with the models of the
//! signed-in account. No message goes to a model.

use aigit_host_kit::{
    launch::{LaunchError, native_program},
    models::{Model, ModelList, ask, unreadable},
};
use serde_json::Value;

const REQUEST: &[u8] =
    b"{\"type\":\"control_request\",\"request_id\":\"1\",\"request\":{\"subtype\":\"initialize\"}}\n";

pub(super) fn list() -> Result<ModelList, LaunchError> {
    let args = [
        "--print",
        "--verbose",
        "--input-format=stream-json",
        "--output-format=stream-json",
        "--no-session-persistence",
        "--strict-mcp-config",
        "--settings={\"disableAllHooks\":true}",
    ];
    parse(&ask(&native_program("claude")?, &args, Some(REQUEST))?)
        .ok_or_else(|| unreadable("Claude Code"))
}

/// Full model names beyond the listed ones are accepted too, so the list is not complete.
fn parse(stdout: &[u8]) -> Option<ModelList> {
    let reply = stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|line| line["type"] == "control_response")?;
    let mut models: Vec<Model> = Vec::new();
    for item in reply["response"]["response"]["models"].as_array()? {
        let efforts: Vec<String> = item["supportedEffortLevels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|effort| effort.as_str().map(str::to_owned))
            .collect();
        for key in ["value", "resolvedModel"] {
            if let Some(name) = item[key].as_str()
                && !models.iter().any(|known| known.model == name)
            {
                models.push(Model {
                    model: name.to_owned(),
                    efforts: efforts.clone(),
                });
            }
        }
    }
    (!models.is_empty()).then_some(ModelList {
        complete: false,
        models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_aliases_and_full_names_from_the_initialize_reply() {
        let out = br#"{"type":"system"}
{"type":"control_response","response":{"response":{"models":[
"#;
        assert_eq!(parse(out), None);
        let out = br#"{"type":"system"}
{"type":"control_response","response":{"response":{"models":[{"value":"opus","resolvedModel":"full","supportedEffortLevels":["low","max"]},{"value":"full"},{"value":"plain"}]}}}"#;
        let list = parse(out).unwrap();
        assert!(!list.complete);
        let read: Vec<_> = list
            .models
            .iter()
            .map(|model| (model.model.as_str(), model.efforts.len()))
            .collect();
        assert_eq!(read, [("opus", 2), ("full", 2), ("plain", 0)]);
    }
}
