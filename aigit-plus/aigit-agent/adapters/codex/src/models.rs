//! The model catalog Codex keeps in its home directory.

use aigit_host_kit::{
    launch::LaunchError,
    models::{Model, ModelList, unreadable},
};
use serde_json::Value;
use std::{fs, path::Path};

pub(super) fn list() -> Result<ModelList, LaunchError> {
    let home = super::history::resolve_home()
        .map_err(|message| LaunchError::new("models_failed", message))?;
    read(&home).ok_or_else(|| unreadable("Codex"))
}

pub(super) fn read(home: &Path) -> Option<ModelList> {
    let catalog = model_catalog(home)?;
    let mut models: Vec<Model> = Vec::new();
    for item in catalog["models"].as_array()? {
        let Some(slug) = item["slug"].as_str().filter(|slug| !slug.is_empty()) else {
            continue;
        };
        if models.iter().any(|known| known.model == slug) {
            continue;
        }
        models.push(Model {
            model: slug.to_owned(),
            efforts: item["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level["effort"].as_str())
                .filter(|effort| !effort.is_empty())
                .map(str::to_owned)
                .collect(),
        });
    }
    (!models.is_empty()).then_some(ModelList {
        complete: true,
        models,
    })
}

fn model_catalog(home: &Path) -> Option<Value> {
    let read = |path| serde_json::from_slice(&fs::read(path).ok()?).ok();
    if let Ok(text) = fs::read_to_string(home.join("config.toml")) {
        let config = toml_edit::Document::parse(text).ok()?;
        if let Some(path) = config.get("model_catalog_json") {
            return read(home.join(path.as_str()?));
        }
    }
    ["magpie-desktop-models.json", "models_cache.json"]
        .into_iter()
        .find_map(|name| read(home.join(name)))
}
