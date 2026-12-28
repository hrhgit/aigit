//! DSH prints its composed headless profile. Configured providers list their
//! models there; providers that fetch models at run time do not.

use aigit_host_kit::{
    launch::LaunchError,
    models::{Model, ModelList, ask, unreadable},
};
use serde_norway::Value;

pub(super) fn list() -> Result<ModelList, LaunchError> {
    let native = super::launch::dsh_program().ok_or_else(|| {
        LaunchError::new("host_program_unavailable", "找不到可直接运行的 dsh CLI")
    })?;
    let mut args: Vec<&str> = native.args.iter().map(String::as_str).collect();
    args.extend(["--profile", "headless", "--dump-config"]);
    parse(&ask(&native.program, &args, None)?).ok_or_else(|| unreadable("DSH"))
}

fn parse(stdout: &[u8]) -> Option<ModelList> {
    let mut models = Vec::new();
    collect(&serde_norway::from_slice(stdout).ok()?, &mut models);
    (!models.is_empty()).then_some(ModelList {
        complete: false,
        models,
    })
}

/// Every `providers.<provider>.models[].id` in the profile, at any depth.
fn collect(value: &Value, found: &mut Vec<Model>) {
    match value {
        Value::Sequence(items) => items.iter().for_each(|item| collect(item, found)),
        Value::Mapping(map) => {
            for (key, value) in map {
                if key.as_str() == Some("providers")
                    && let Some(providers) = value.as_mapping()
                {
                    for (provider, config) in providers {
                        provided(provider, config, found);
                    }
                } else {
                    collect(value, found);
                }
            }
        }
        _ => {}
    }
}

fn provided(provider: &Value, config: &Value, found: &mut Vec<Model>) {
    let models = config.get("models").and_then(Value::as_sequence);
    for item in models.into_iter().flatten() {
        if let (Some(provider), Some(id)) =
            (provider.as_str(), item.get("id").and_then(Value::as_str))
        {
            let efforts = item.get("reasoningEfforts").and_then(Value::as_mapping);
            found.push(Model {
                model: format!("{provider}/{id}"),
                efforts: efforts
                    .into_iter()
                    .flat_map(|efforts| efforts.keys())
                    .filter_map(|effort| effort.as_str().map(str::to_owned))
                    .collect(),
            });
        }
    }
}

#[test]
fn reads_configured_providers_from_the_composed_profile() {
    let dump = b"- id: tools\n  config: { root: !!js 'x' }\n- id: llm\n  config:\n    providers:\n      box:\n        models:\n          - id: a/b\n            reasoningEfforts: { off: none, high: high }\n          - id: plain\n";
    let list = parse(dump).unwrap();
    assert!(!list.complete);
    assert_eq!(list.models[0].model, "box/a/b");
    assert_eq!(list.models[0].efforts, ["off", "high"]);
    assert_eq!(list.models[1].model, "box/plain");
    assert!(list.models[1].efforts.is_empty());
}
