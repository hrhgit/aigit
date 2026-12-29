//! 本机共享状态与 Git 事实引用的读写。
use aigit_max_kit::{BOARD_FORMAT, BoardState};
use aigit_plugin_kit::fact_store::FactStore;
use aigit_plugin_kit::versioned_json::VersionedJson;
use aigit_plugin_kit::{Error, Result, git::Git};

pub const STORE: FactStore<BoardState> = FactStore {
    name: "board",
    decode: decode_state,
    validate: BoardState::validate,
    merge: BoardState::merge,
};

pub fn read(git: &Git) -> Result<BoardState> {
    STORE.read(git)
}

pub fn update<T>(git: &Git, change: &mut impl FnMut(&mut BoardState) -> Result<T>) -> Result<T> {
    STORE.update(git, change)
}

fn decode_state(bytes: &[u8]) -> Result<BoardState> {
    let value = VersionedJson::parse(bytes, "format", &[u64::from(BOARD_FORMAT)])
        .map_err(|_| Error::new("format", "共享黑板数据格式不受支持，旧数据已保留但未载入"))?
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
