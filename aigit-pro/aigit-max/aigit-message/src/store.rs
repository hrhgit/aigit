//! 本机共享状态与 Git 事实引用的读写。
use aigit_max_kit::{MESSAGE_FORMAT, MessageState};
use aigit_plugin_kit::versioned_json::VersionedJson;
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git};
use std::path::PathBuf;

const REF: &str = "refs/aigit/facts/message";
const LOCK_KEY: &str = "aigit-message-state";

fn state_path(git: &Git) -> PathBuf {
    git.data_dir.join("message").join("state.json")
}

pub fn lock(git: &Git) -> Result<aigit_plugin_kit::fsutil::FileLock> {
    let path = fsutil::common_file_lock_path(&git.common_dir, LOCK_KEY)
        .map_err(|error| Error::new("io", error.to_string()))?;
    fsutil::lock_exclusive_checked(&path).map_err(|error| Error::new("io", error.to_string()))
}

fn read_file(git: &Git) -> Result<MessageState> {
    let path = state_path(git);
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MessageState::default());
        }
        Err(error) => return Err(Error::new("io", error.to_string())),
    };
    validated_state(&bytes)
}

fn validated_state(bytes: &[u8]) -> Result<MessageState> {
    let state = decode_state(bytes)?;
    state
        .validate()
        .map_err(|message| Error::new("format", message))?;
    Ok(state)
}

pub fn read(git: &Git) -> Result<MessageState> {
    read_file(git)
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

pub fn update<T>(git: &Git, change: &mut impl FnMut(&mut MessageState) -> Result<T>) -> Result<T> {
    let _lock = lock(git)?;
    let mut state = read_file(git)?;
    let result = change(&mut state)?;
    persist(git, &state)?;
    publish(git, &state)?;
    Ok(result)
}

pub fn merge_sources(git: &Git, sources: &[(String, String)]) -> Result<MessageState> {
    let _lock = lock(git)?;
    let mut state = read_file(git)?;
    let blobs = read_source_blobs(git, sources)?;
    for blob in blobs {
        let remote = decode_state(&blob)?;
        state
            .merge(remote)
            .map_err(|message| Error::new("format", message))?;
    }
    persist(git, &state)?;
    publish(git, &state)?;
    Ok(state)
}

fn decode_state(bytes: &[u8]) -> Result<MessageState> {
    let value = VersionedJson::parse(bytes, "format", &[u64::from(MESSAGE_FORMAT)])
        .map_err(|_| Error::new("format", "消息数据格式不受支持，旧数据已保留但未载入"))?
        .into_value();
    serde_json::from_value(value).map_err(|error| Error::new("format", error.to_string()))
}

fn read_source_blobs(git: &Git, sources: &[(String, String)]) -> Result<Vec<Vec<u8>>> {
    if sources.iter().any(|(_, oid)| !valid_oid(oid)) {
        return err("protocol", "共享数据引用不是有效的 Git 对象号");
    }
    if sources.is_empty() {
        return Ok(Vec::new());
    }
    let input = sources
        .iter()
        .map(|(_, oid)| oid.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let output = git
        .run_input(&["cat-file", "--batch"], Some(input.as_bytes()))?
        .checked(|| "批量读取共享事实".into())?;
    parse_batch_output(&output.stdout, sources)
}

fn parse_batch_output(bytes: &[u8], sources: &[(String, String)]) -> Result<Vec<Vec<u8>>> {
    let mut offset = 0;
    let mut blobs = Vec::with_capacity(sources.len());
    for (_, expected_oid) in sources {
        let end = bytes
            .get(offset..)
            .and_then(|rest| rest.iter().position(|byte| *byte == b'\n'))
            .map(|length| offset + length)
            .ok_or_else(|| Error::new("protocol", "Git 批量事实响应缺少对象头"))?;
        let header = std::str::from_utf8(&bytes[offset..end])
            .map_err(|error| Error::new("protocol", error.to_string()))?;
        let fields: Vec<_> = header.split_ascii_whitespace().collect();
        if fields.len() != 3 || fields[0] != expected_oid || fields[1] != "blob" {
            return err("protocol", "Git 批量事实响应与来源对象不匹配");
        }
        let size = fields[2]
            .parse::<usize>()
            .map_err(|error| Error::new("protocol", error.to_string()))?;
        let start = end + 1;
        let body_end = start
            .checked_add(size)
            .filter(|body_end| *body_end < bytes.len())
            .ok_or_else(|| Error::new("protocol", "Git 批量事实响应内容不完整"))?;
        if bytes[body_end] != b'\n' {
            return err("protocol", "Git 批量事实响应缺少对象分隔符");
        }
        blobs.push(bytes[start..body_end].to_vec());
        offset = body_end + 1;
    }
    if offset != bytes.len() {
        return err("protocol", "Git 批量事实响应有多余内容");
    }
    Ok(blobs)
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn persist(git: &Git, state: &MessageState) -> Result<()> {
    let path = state_path(git);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| Error::new("io", error.to_string()))?;
    }
    let bytes = serde_json::to_vec(state)?;
    fsutil::write_atomic(&path, &bytes, false, false)
        .map_err(|error| Error::new("io", error.to_string()))
}

fn publish(git: &Git, state: &MessageState) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    let output = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?
        .checked(|| "写入消息事实".into())?;
    let oid = output.text();
    if oid.is_empty() {
        return err("git", "Git 没有返回共享事实对象号");
    }
    git.checked(&["update-ref", REF, &oid])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{decode_state, parse_batch_output};

    #[test]
    fn batch_reader_uses_object_lengths_instead_of_line_splitting() {
        let sources = vec![
            ("first".into(), "a".repeat(40)),
            ("second".into(), "b".repeat(40)),
        ];
        let bytes = format!(
            "{} blob 5\nhello\n{} blob 0\n\n",
            sources[0].1, sources[1].1
        );
        assert_eq!(
            parse_batch_output(bytes.as_bytes(), &sources).unwrap(),
            [b"hello".to_vec(), Vec::new()]
        );
    }

    #[test]
    fn batch_reader_rejects_a_response_for_another_object() {
        let sources = vec![("first".into(), "a".repeat(40))];
        let bytes = format!("{} blob 1\nx\n", "b".repeat(40));
        assert!(parse_batch_output(bytes.as_bytes(), &sources).is_err());
    }

    #[test]
    fn old_state_format_is_rejected_without_reading_its_previous_layout() {
        let error = decode_state(br#"{"format":2,"clock":1,"board_history":{},"messages":{}}"#)
            .unwrap_err();
        assert_eq!(error.code, "format");
    }
}
