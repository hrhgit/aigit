//! 本机共享状态与 Git 事实引用的读写。
use aigit_max_kit::{MESSAGE_FORMAT, MessageState};
use aigit_plugin_kit::fact_store::{FactStore, valid_oid};
use aigit_plugin_kit::versioned_json::VersionedJson;
use aigit_plugin_kit::{Error, Result, err, git::Git};
use std::path::PathBuf;

pub const STORE: FactStore<MessageState> = FactStore {
    name: "message",
    decode: decode_state,
    validate: MessageState::validate,
    merge: MessageState::merge,
};

pub fn read(git: &Git) -> Result<MessageState> {
    STORE.read(git)
}

pub fn update<T>(git: &Git, change: &mut impl FnMut(&mut MessageState) -> Result<T>) -> Result<T> {
    STORE.update(git, change)
}

pub(crate) fn state_path(git: &Git) -> PathBuf {
    git.data_dir.join("message").join("state.json")
}

fn validated_state(bytes: &[u8]) -> Result<MessageState> {
    let state = decode_state(bytes)?;
    state
        .validate()
        .map_err(|message| Error::new("format", message))?;
    Ok(state)
}

/// Read the destination's own published snapshot. A merged inbox can contain
/// the sender's copy or a copy from an unrelated machine.
pub fn published(git: &Git, oid: &str) -> Result<MessageState> {
    if !valid_oid(oid) {
        return err("protocol", "消息事实的 Git 对象号无效");
    }
    let blob = git
        .run(&["cat-file", "blob", oid])?
        .checked(|| "读取收件机器的消息记录".into())?;
    validated_state(&blob.stdout)
}

fn decode_state(bytes: &[u8]) -> Result<MessageState> {
    let value = VersionedJson::parse(bytes, "format", &[u64::from(MESSAGE_FORMAT)])
        .map_err(|_| Error::new("format", "消息数据格式不受支持，旧数据已保留但未载入"))?
        .into_value();
    serde_json::from_value(value).map_err(|error| Error::new("format", error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::decode_state;

    #[test]
    fn old_state_format_is_rejected_without_reading_its_previous_layout() {
        let error = decode_state(br#"{"format":2,"clock":1,"board_history":{},"messages":{}}"#)
            .unwrap_err();
        assert_eq!(error.code, "format");
    }
}
