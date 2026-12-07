//! Claude Code. Not written yet.

use crate::contract::{HookEvent, Host, Moment, Output, Reply};
use serde_json::Value;

pub struct Claude;

impl Host for Claude {
    fn name(&self) -> &'static str {
        "claude"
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
