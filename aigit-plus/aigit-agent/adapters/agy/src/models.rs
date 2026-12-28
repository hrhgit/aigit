//! `agy models` prints one `<model>\t<display name>` line per available model.

use super::launch::EFFORTS;
use aigit_host_kit::{
    launch::{LaunchError, native_program},
    models::{Model, ModelList, ask, unreadable},
};

pub(super) fn list() -> Result<ModelList, LaunchError> {
    parse(&ask(&native_program("agy")?, &["models"], None)?)
        .ok_or_else(|| unreadable("Antigravity"))
}

fn parse(stdout: &[u8]) -> Option<ModelList> {
    let models: Vec<Model> = std::str::from_utf8(stdout)
        .ok()?
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(model, _)| Model {
            model: model.trim().to_owned(),
            efforts: EFFORTS.map(str::to_owned).to_vec(),
        })
        .collect();
    (!models.is_empty()).then_some(ModelList {
        complete: true,
        models,
    })
}

#[test]
fn reads_the_first_column() {
    let list = parse(b"fast-low\tFast (Low)\nfast-high\tFast (High)\n").unwrap();
    assert!(list.complete);
    assert_eq!(list.models[1].model, "fast-high");
    assert_eq!(list.models[1].efforts, EFFORTS);
    assert_eq!(parse(b"please sign in\n"), None);
}
