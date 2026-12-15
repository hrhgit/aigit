//! Bounded single-line JSON object framing shared by the base and Rust host adapters.

use serde::{Serialize, de::DeserializeOwned};
use std::io::{BufRead, Read, Write};

pub const MAX_FRAME: usize = 4 * 1024 * 1024;

pub fn send(output: &mut impl Write, msg: &impl Serialize) -> Result<(), String> {
    output
        .write_all(&encode(msg)?)
        .and_then(|()| output.flush())
        .map_err(|e| e.to_string())
}

pub fn encode(input: &impl Serialize) -> Result<Vec<u8>, String> {
    encode_with_limit_error(input, || format!("请求超过 {MAX_FRAME} 字节，请分批执行"))
}

pub fn encode_with_limit_error(
    input: &impl Serialize,
    too_large: impl FnOnce() -> String,
) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec(input).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME {
        return Err(too_large());
    }
    Ok(bytes)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    // Without an object check serde accepts positional arrays as structs,
    // including [1, true] as an acknowledgement. Deserialize into the final
    // type directly so repeated fields cannot silently replace each other.
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("需要 JSON 对象".into());
    }
    serde_json::from_slice(bytes).map_err(|e| format!("JSON 格式错误：{e}"))
}

pub fn read_raw_line(input: &mut impl BufRead, what: &str) -> Result<Vec<u8>, String> {
    let mut line = Vec::new();
    input
        .by_ref()
        .take((MAX_FRAME + 1) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|e| format!("{what}失败：{e}"))?;
    if line.len() > MAX_FRAME {
        return Err(format!("{what}超过 {MAX_FRAME} 字节"));
    }
    if !line.ends_with(b"\n") {
        return Err(format!("{what}缺少完整的 JSON 行"));
    }
    Ok(line)
}

pub fn read_line<T: DeserializeOwned>(input: &mut impl BufRead, what: &str) -> Result<T, String> {
    let line = read_raw_line(input, what)?;
    decode(&line).map_err(|e| format!("{what}：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Ack;
    use std::io::{self, BufReader, Cursor};

    #[test]
    fn encode_appends_newline_and_enforces_max_frame() {
        let ok = encode(&Ack {
            version: 1,
            written: true,
        })
        .unwrap();
        assert_eq!(ok, b"{\"version\":1,\"written\":true}\n");

        let exact = "x".repeat(MAX_FRAME - 3); // `"` + payload + `"` + `\n` == MAX_FRAME
        assert_eq!(encode(&exact).unwrap().len(), MAX_FRAME);

        let too_big = "x".repeat(MAX_FRAME - 2);
        let err = encode(&too_big).unwrap_err();
        assert_eq!(err, format!("请求超过 {MAX_FRAME} 字节，请分批执行"));
    }

    #[test]
    fn decode_requires_json_object_and_rejects_duplicate_fields() {
        assert_eq!(
            decode::<Ack>(b"  {\"version\":1,\"written\":true}\n").unwrap(),
            Ack {
                version: 1,
                written: true,
            }
        );
        assert_eq!(decode::<Ack>(b"[1,true]\n").unwrap_err(), "需要 JSON 对象");
        assert_eq!(decode::<Ack>(b"null\n").unwrap_err(), "需要 JSON 对象");
        let dup = decode::<Ack>(br#"{"version":1,"version":2,"written":true}"#).unwrap_err();
        assert!(dup.starts_with("JSON 格式错误："), "{dup}");
    }

    #[test]
    fn read_line_reads_multiple_lines_and_checks_bounds_newline_and_object() {
        let stream = b"{\"version\":1,\"written\":true}\n{\"version\":1,\"written\":false}\n";
        let mut reader = BufReader::new(Cursor::new(stream.as_slice()));
        let first: Ack = read_line(&mut reader, "读取第一帧").unwrap();
        let second: Ack = read_line(&mut reader, "读取第二帧").unwrap();
        assert_eq!(
            first,
            Ack {
                version: 1,
                written: true,
            }
        );
        assert_eq!(
            second,
            Ack {
                version: 1,
                written: false,
            }
        );
        let eof = read_line::<Ack>(&mut reader, "读取第三帧").unwrap_err();
        assert_eq!(eof, "读取第三帧缺少完整的 JSON 行");

        let mut no_nl = Cursor::new(br#"{"version":1,"written":true}"#.as_slice());
        assert_eq!(
            read_line::<Ack>(&mut no_nl, "读取回执").unwrap_err(),
            "读取回执缺少完整的 JSON 行"
        );

        let mut positional = Cursor::new(b"[1,true]\n".as_slice());
        assert_eq!(
            read_line::<Ack>(&mut positional, "读取回执").unwrap_err(),
            "读取回执：需要 JSON 对象"
        );
    }

    #[test]
    fn read_line_enforces_exact_max_frame_and_propagates_io_error() {
        let mut at_limit = br#"{"version":1,"written":true}"#.to_vec();
        at_limit.resize(MAX_FRAME - 1, b' ');
        at_limit.push(b'\n');
        let mut cursor = Cursor::new(at_limit.as_slice());
        assert_eq!(
            read_line::<Ack>(&mut cursor, "读取宿主事件").unwrap(),
            Ack {
                version: 1,
                written: true,
            }
        );

        let mut over_limit = br#"{"version":1,"written":true}"#.to_vec();
        over_limit.resize(MAX_FRAME, b' ');
        over_limit.push(b'\n');
        let mut cursor = Cursor::new(over_limit.as_slice());
        assert_eq!(
            read_line::<Ack>(&mut cursor, "读取宿主事件").unwrap_err(),
            format!("读取宿主事件超过 {MAX_FRAME} 字节")
        );

        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
            }
        }
        impl BufRead for Broken {
            fn fill_buf(&mut self) -> io::Result<&[u8]> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
            }
            fn consume(&mut self, _: usize) {}
        }
        let err = read_line::<Ack>(&mut Broken, "读取宿主事件").unwrap_err();
        assert!(err.starts_with("读取宿主事件失败："), "{err}");
    }
}
