//! One file per host. Each adapter changes only its own file.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod dsh;

use crate::contract::Host;

pub fn all() -> Vec<Box<dyn Host>> {
    vec![
        Box::new(claude::Claude),
        Box::new(codex::Codex),
        Box::new(agy::Agy),
        Box::new(dsh::Dsh),
    ]
}

pub fn by_name(name: &str) -> Option<Box<dyn Host>> {
    all().into_iter().find(|host| host.name() == name)
}
