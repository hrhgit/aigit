//! Reverse calls use the program observed by the original session. Registry
//! lookup is pure. Revalidation and process I/O happen outside the state lock.

use super::{invoke, selected};
use crate::contract::{
    CONTRACT_VERSION, HostBinding, WakeAdapter, WakeCall, WakeCapabilities, WakeOutcome,
};
use aigit_plugin_kit::platform;
use serde::Deserialize;
use serde_json::json;

struct External {
    id: String,
    binding: HostBinding,
}

pub(crate) fn adapter(id: &str, binding: &HostBinding) -> Box<dyn WakeAdapter> {
    Box::new(External {
        id: id.into(),
        binding: binding.clone(),
    })
}

#[derive(Deserialize)]
struct Response {
    version: u32,
    id: String,
    outcome: String,
    message: String,
}

impl WakeAdapter for External {
    fn wake_capabilities(&self) -> WakeCapabilities {
        self.binding.wake
    }

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        let program = match selected(call.dir, &self.id) {
            Ok(path) => path,
            Err(why) => return WakeOutcome::Failed(why),
        };
        if program.as_os_str() != self.binding.program.as_os_str()
            || platform::file_stamp(&program) != Some(self.binding.stamp)
        {
            return WakeOutcome::Failed(format!(
                "{} 的宿主程序已更换。请核对登记并重新开始会话，待办已保留",
                self.id
            ));
        }
        // The external wire format deliberately contains neither the internal
        // token nor a path to the base's state directory.
        let input = json!({
            "version":CONTRACT_VERSION, "id":self.id, "session":call.session,
            "dir":call.dir, "address":call.address, "text":call.text
        });
        let reply = invoke(&program, "wake", call.dir, &input)
            .and_then(|raw| serde_json::from_value::<Response>(raw).map_err(|e| e.to_string()));
        let answer = match reply {
            Ok(answer) if answer.version == CONTRACT_VERSION && answer.id == self.id => answer,
            Ok(_) => return WakeOutcome::Unconfirmed("唤醒回执的版本或宿主名不匹配".into()),
            Err(e) => {
                return WakeOutcome::Unconfirmed(format!("未取得 {} 的唤醒回执：{e}", self.id));
            }
        };
        match answer.outcome.as_str() {
            "delivered" => WakeOutcome::Delivered,
            "failed" => WakeOutcome::Failed(answer.message),
            "uncertain" => WakeOutcome::Unconfirmed(answer.message),
            _ => WakeOutcome::Unconfirmed(format!("无法辨认 {} 的唤醒结果", self.id)),
        }
    }
}
