//! agy (Antigravity). Not written yet.

use crate::contract::{HookEvent, Host, Moment, Output, Reply};
use serde_json::Value;

pub struct Agy;

impl Host for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn parse(&self, _hook: Option<&str>, _payload: &Value) -> Result<Option<HookEvent>, String> {
        Err("not written yet".into())
    }

    fn can_reply(&self, _moment: Moment, _reply: &Reply) -> bool {
        false
    }

    fn render(&self, _event: &HookEvent, _reply: &Reply) -> Output {
        Output::quiet()
    }
}
