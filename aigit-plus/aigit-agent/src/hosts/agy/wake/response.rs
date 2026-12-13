//! A truncated HTTP response is not evidence of acceptance or refusal.
use crate::contract::WakeOutcome;
use crate::hosts::util::is_io_timeout;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};

const MAX_ERROR_BODY: usize = 512;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;

enum LineRead {
    Line(String),
    Eof,
    Incomplete,
}

enum BodyFraming {
    ContentLength(usize),
    Chunked,
    CloseDelimited,
}

#[derive(Default)]
struct HeaderAcc {
    content_length: Option<usize>,
    chunked: bool,
    is_json: bool,
}

struct ResponseHeaders {
    framing: BodyFraming,
    is_json: bool,
}

pub(super) fn read_status<R: Read>(stream: R) -> WakeOutcome {
    let mut reader = BufReader::new(stream);
    let mut header_budget = MAX_HEADER_BYTES;
    let status_line = match read_http_line(&mut reader, &mut header_budget, "没读到 agy 的回复")
    {
        Ok(LineRead::Line(line)) => line,
        Ok(LineRead::Eof) => {
            return WakeOutcome::Unconfirmed("agy 关闭了连接，没有返回状态行".into());
        }
        Ok(LineRead::Incomplete) => {
            return WakeOutcome::Unconfirmed("agy 返回的 HTTP 状态行不完整".into());
        }
        Err(outcome) => return outcome,
    };
    let Some(code) = parse_status_code(&status_line) else {
        return WakeOutcome::Unconfirmed(format!(
            "看不懂 agy 的 HTTP 状态行：{}",
            truncate_snippet(status_line.trim(), 128)
        ));
    };
    let headers = match read_headers(&mut reader, &mut header_budget) {
        Ok(headers) => headers,
        Err(outcome) => return outcome,
    };
    if code != 200 && !(400..=599).contains(&code) {
        return WakeOutcome::Unconfirmed(format!("agy 返回了无法确认的 HTTP 状态（HTTP {code}）"));
    }
    let body = match read_body(&mut reader, &headers.framing) {
        Ok(body) => body,
        Err(outcome) => return outcome,
    };
    if headers.is_json && !valid_json_response(&body, code, &headers.framing) {
        return WakeOutcome::Unconfirmed("看不懂 agy 的 JSON 响应体".into());
    }
    if code == 200 {
        return WakeOutcome::Delivered;
    }
    let detail = format_error_body(&body);
    if detail.is_empty() {
        WakeOutcome::Failed(format!("agy 拒绝了叫醒请求（HTTP {code}）"))
    } else {
        WakeOutcome::Failed(format!("agy 拒绝了叫醒请求（HTTP {code}）：{detail}"))
    }
}

fn read_http_line<R: BufRead>(
    reader: &mut R,
    budget: &mut usize,
    ctx: &str,
) -> Result<LineRead, WakeOutcome> {
    if *budget == 0 {
        return Ok(LineRead::Incomplete);
    }
    let mut line = String::new();
    let n = match reader.by_ref().take(*budget as u64).read_line(&mut line) {
        Ok(n) => n,
        Err(e) if is_io_timeout(&e) => return Err(WakeOutcome::Uncertain(format!("{ctx}：{e}"))),
        Err(e) => return Err(WakeOutcome::Unconfirmed(format!("{ctx}：{e}"))),
    };
    if n == 0 {
        return Ok(LineRead::Eof);
    }
    *budget = budget.saturating_sub(n);
    Ok(if line.ends_with('\n') {
        LineRead::Line(line)
    } else {
        LineRead::Incomplete
    })
}

fn strip_crlf(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn parse_status_code(line: &str) -> Option<u16> {
    let rest = strip_crlf(line).strip_prefix("HTTP/1.")?;
    let mut bytes = rest.bytes();
    if !bytes.next()?.is_ascii_digit() || bytes.next() != Some(b' ') {
        return None;
    }
    let after_ver = &rest[2..];
    let (code_str, tail) = after_ver.split_once(' ').unwrap_or((after_ver, ""));
    if code_str.len() != 3
        || !code_str.bytes().all(|b| b.is_ascii_digit())
        || tail.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return None;
    }
    let code = code_str.parse::<u16>().ok()?;
    (100..=599).contains(&code).then_some(code)
}

fn is_header_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn read_headers<R: BufRead>(
    reader: &mut R,
    budget: &mut usize,
) -> Result<ResponseHeaders, WakeOutcome> {
    let mut acc = HeaderAcc::default();
    loop {
        let line = match read_http_line(reader, budget, "没读完 agy 的响应头")? {
            LineRead::Line(line) => line,
            LineRead::Eof => {
                return Err(WakeOutcome::Unconfirmed(
                    "agy 关闭了连接，响应头不完整".into(),
                ));
            }
            LineRead::Incomplete => {
                return Err(WakeOutcome::Unconfirmed("agy 的响应头不完整".into()));
            }
        };
        let stripped = strip_crlf(&line);
        if stripped.is_empty() {
            break;
        }
        apply_header_line(&mut acc, stripped)?;
    }
    if acc.chunked && acc.content_length.is_some() {
        return Err(WakeOutcome::Unconfirmed(
            "agy 同时返回了 Transfer-Encoding 与 Content-Length 响应头".into(),
        ));
    }
    let framing = if acc.chunked {
        BodyFraming::Chunked
    } else if let Some(len) = acc.content_length {
        if len > MAX_BODY_BYTES {
            return Err(WakeOutcome::Unconfirmed(
                "agy 返回的响应体过大，无法确认结果".into(),
            ));
        }
        BodyFraming::ContentLength(len)
    } else {
        BodyFraming::CloseDelimited
    };
    Ok(ResponseHeaders {
        framing,
        is_json: acc.is_json,
    })
}

fn apply_header_line(acc: &mut HeaderAcc, stripped: &str) -> Result<(), WakeOutcome> {
    let bad = || {
        WakeOutcome::Unconfirmed(format!(
            "看不懂 agy 的 HTTP 响应头：{}",
            truncate_snippet(stripped, 128)
        ))
    };
    let (name, val) = stripped.split_once(':').ok_or_else(bad)?;
    if name.is_empty() || !name.bytes().all(is_header_name_byte) {
        return Err(bad());
    }
    let val = val.trim();
    if name.eq_ignore_ascii_case("content-length") {
        let parsed = (!val.is_empty() && val.bytes().all(|b| b.is_ascii_digit()))
            .then(|| val.parse::<usize>().ok())
            .flatten()
            .ok_or_else(|| {
                WakeOutcome::Unconfirmed(format!("agy 的 Content-Length 响应头格式不对：{val}"))
            })?;
        if acc.content_length.is_some_and(|prev| prev != parsed) {
            return Err(WakeOutcome::Unconfirmed(
                "agy 返回了互相矛盾的 Content-Length 响应头".into(),
            ));
        }
        acc.content_length = Some(parsed);
    } else if name.eq_ignore_ascii_case("transfer-encoding") {
        if acc.chunked || !val.eq_ignore_ascii_case("chunked") {
            return Err(WakeOutcome::Unconfirmed(format!(
                "看不懂 agy 的 Transfer-Encoding 响应头：{val}"
            )));
        }
        acc.chunked = true;
    } else if name.eq_ignore_ascii_case("content-type") {
        let media = val.split(';').next().unwrap_or("").trim();
        acc.is_json = media.eq_ignore_ascii_case("application/json")
            || media.to_ascii_lowercase().ends_with("+json");
    }
    Ok(())
}

fn read_body<R: BufRead>(reader: &mut R, framing: &BodyFraming) -> Result<Vec<u8>, WakeOutcome> {
    let mut body = Vec::new();
    match *framing {
        BodyFraming::ContentLength(len) => read_exact_into(reader, len, &mut body)?,
        BodyFraming::Chunked => return read_chunked_body(reader),
        BodyFraming::CloseDelimited => {
            reader
                .take(MAX_BODY_BYTES as u64 + 1)
                .read_to_end(&mut body)
                .map_err(body_error)?;
            if body.len() > MAX_BODY_BYTES {
                return Err(WakeOutcome::Unconfirmed(
                    "agy 返回的响应体过大，无法确认结果".into(),
                ));
            }
        }
    }
    Ok(body)
}

fn body_error(e: std::io::Error) -> WakeOutcome {
    let why = format!("没读完 agy 的响应体：{e}");
    if is_io_timeout(&e) {
        WakeOutcome::Uncertain(why)
    } else {
        WakeOutcome::Unconfirmed(why)
    }
}

// Both length-framed and chunked readers check MAX_BODY_BYTES before allocation.
fn read_exact_into(
    reader: &mut impl Read,
    len: usize,
    out: &mut Vec<u8>,
) -> Result<(), WakeOutcome> {
    let start = out.len();
    out.resize(start + len, 0);
    reader.read_exact(&mut out[start..]).map_err(body_error)
}

fn read_chunked_body<R: BufRead>(reader: &mut R) -> Result<Vec<u8>, WakeOutcome> {
    let mut out = Vec::new();
    let mut meta_budget = MAX_HEADER_BYTES;
    loop {
        let size_line = match read_http_line(reader, &mut meta_budget, "没读完 agy 的分块响应")?
        {
            LineRead::Line(line) => line,
            LineRead::Eof | LineRead::Incomplete => {
                return Err(WakeOutcome::Unconfirmed("agy 的分块响应不完整".into()));
            }
        };
        let size_hex = strip_crlf(&size_line)
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = (!size_hex.is_empty() && size_hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| usize::from_str_radix(size_hex, 16).ok())
            .flatten()
            .ok_or_else(|| WakeOutcome::Unconfirmed("看不懂 agy 的分块响应大小".into()))?;
        if chunk_len == 0 {
            loop {
                match read_http_line(reader, &mut meta_budget, "没读完 agy 的分块尾头")? {
                    LineRead::Line(line) if strip_crlf(&line).is_empty() => return Ok(out),
                    LineRead::Line(_) => continue,
                    LineRead::Eof | LineRead::Incomplete => {
                        return Err(WakeOutcome::Unconfirmed(
                            "agy 的分块响应缺少结束标记".into(),
                        ));
                    }
                }
            }
        }
        if out.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err(WakeOutcome::Unconfirmed(
                "agy 返回的响应体过大，无法确认结果".into(),
            ));
        }
        read_exact_into(reader, chunk_len, &mut out)?;
        match read_http_line(reader, &mut meta_budget, "没读完 agy 的分块结尾")? {
            LineRead::Line(line) if strip_crlf(&line).is_empty() => {}
            _ => {
                return Err(WakeOutcome::Unconfirmed(
                    "agy 的分块响应结尾格式不对".into(),
                ));
            }
        }
    }
}

fn valid_json_response(body: &[u8], code: u16, framing: &BodyFraming) -> bool {
    if code != 200 && body.is_empty() && !matches!(framing, BodyFraming::CloseDelimited) {
        return true;
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(val) => code != 200 || val.is_object(),
        Err(_) => false,
    }
}

fn truncate_snippet(s: &str, max_bytes: usize) -> &str {
    &s[..s.floor_char_boundary(max_bytes)]
}

fn format_error_body(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    truncate_snippet(text.trim(), MAX_ERROR_BODY).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    struct PrefixThenErr {
        prefix: &'static [u8],
        offset: usize,
        err: std::io::ErrorKind,
    }

    impl Read for PrefixThenErr {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.offset < self.prefix.len() {
                let n = (self.prefix.len() - self.offset).min(buf.len());
                buf[..n].copy_from_slice(&self.prefix[self.offset..self.offset + n]);
                self.offset += n;
                return Ok(n);
            }
            Err(std::io::Error::new(self.err, "injected"))
        }
    }

    #[test]
    fn read_status_classifies_io_errors_framing_and_refusals() {
        assert_eq!(
            read_status(&b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"[..]),
            WakeOutcome::Delivered
        );
        assert_eq!(
            read_status(
                &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"[..]
            ),
            WakeOutcome::Delivered
        );
        assert_eq!(
            read_status(&b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 0\r\n\r\n"[..]),
            WakeOutcome::Failed("agy 拒绝了叫醒请求（HTTP 401）".into())
        );

        for kind in [std::io::ErrorKind::TimedOut, std::io::ErrorKind::WouldBlock] {
            for prefix in [
                &b""[..],
                &b"HTTP/1.1 200 OK\r\n"[..],
                &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{"[..],
            ] {
                let r = PrefixThenErr {
                    prefix,
                    offset: 0,
                    err: kind,
                };
                assert!(matches!(read_status(r), WakeOutcome::Uncertain(_)));
            }
        }
        for prefix in [
            &b""[..],
            &b"HTTP/1.1 200 OK\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n{"[..],
        ] {
            let r = PrefixThenErr {
                prefix,
                offset: 0,
                err: std::io::ErrorKind::ConnectionReset,
            };
            assert!(matches!(read_status(r), WakeOutcome::Unconfirmed(_)));
        }

        for bad in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 5\r\n\r\n{}"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 2\r\n\r\n{}"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: bogus\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"[..],
            &b"HTTP/1.1 100 Continue\r\n\r\n"[..],
            &b"HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4\r\n\r\nnull"[..],
        ] {
            assert!(
                matches!(read_status(bad), WakeOutcome::Unconfirmed(_)),
                "expected Unconfirmed for {:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }
}
