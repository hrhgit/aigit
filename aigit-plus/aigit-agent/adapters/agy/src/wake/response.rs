//! Minimal loopback HTTP status classifier for the local agy wake endpoint.

use aigit_host_kit::contract::WakeOutcome;
use std::io::{BufRead, BufReader, Read};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_ERROR_BODY: usize = 512;

pub(super) fn read_status<R: Read>(stream: R) -> WakeOutcome {
    let mut reader = BufReader::new(stream);
    let mut budget = MAX_HEADER_BYTES;
    let status_line = match read_line_bounded(&mut reader, &mut budget, "没读到 agy 的回复") {
        Ok(Some(line)) => line,
        Ok(None) => return WakeOutcome::Unconfirmed("agy 关闭了连接，没有返回状态行".into()),
        Err(outcome) => return outcome,
    };
    let Some(code) = parse_status_code(&status_line) else {
        return WakeOutcome::Unconfirmed(format!(
            "看不懂 agy 的 HTTP 状态行：{}",
            truncate_snippet(status_line.trim(), 128)
        ));
    };
    if let Err(outcome) = drain_headers(&mut reader, &mut budget) {
        return outcome;
    }
    if (200..=299).contains(&code) {
        return WakeOutcome::Delivered;
    }
    if (400..=599).contains(&code) {
        let detail = read_error_excerpt(&mut reader);
        return if detail.is_empty() {
            WakeOutcome::Failed(format!("agy 拒绝了叫醒请求（HTTP {code}）"))
        } else {
            WakeOutcome::Failed(format!("agy 拒绝了叫醒请求（HTTP {code}）：{detail}"))
        };
    }
    WakeOutcome::Unconfirmed(format!("agy 返回了无法确认的 HTTP 状态（HTTP {code}）"))
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    budget: &mut usize,
    ctx: &str,
) -> Result<Option<String>, WakeOutcome> {
    if *budget == 0 {
        return Err(WakeOutcome::Unconfirmed(
            "agy 返回的 HTTP 响应头不完整".into(),
        ));
    }
    let mut line = String::new();
    let n = reader
        .by_ref()
        .take(*budget as u64)
        .read_line(&mut line)
        .map_err(|e| WakeOutcome::Unconfirmed(format!("{ctx}：{e}")))?;
    if n == 0 {
        return Ok(None);
    }
    *budget = budget.saturating_sub(n);
    if !line.ends_with('\n') {
        return Err(WakeOutcome::Unconfirmed(
            "agy 返回的 HTTP 响应头不完整".into(),
        ));
    }
    Ok(Some(line))
}

fn drain_headers<R: BufRead>(reader: &mut R, budget: &mut usize) -> Result<(), WakeOutcome> {
    loop {
        match read_line_bounded(reader, budget, "没读完 agy 的回复头")? {
            Some(line) if line.trim_end_matches(['\r', '\n']).is_empty() => return Ok(()),
            Some(_) => continue,
            None => return Err(WakeOutcome::Unconfirmed("agy 的 HTTP 响应头不完整".into())),
        }
    }
}

fn parse_status_code(line: &str) -> Option<u16> {
    let rest = line
        .trim_end_matches(['\r', '\n'])
        .strip_prefix("HTTP/1.")?;
    let mut bytes = rest.bytes();
    if !bytes.next()?.is_ascii_digit() || bytes.next() != Some(b' ') {
        return None;
    }
    let code_str = rest[2..].split(' ').next()?;
    (code_str.len() == 3 && code_str.bytes().all(|b| b.is_ascii_digit()))
        .then(|| code_str.parse().ok())
        .flatten()
}

fn read_error_excerpt<R: Read>(reader: &mut R) -> String {
    let mut buf = Vec::new();
    let _ = reader.take(MAX_ERROR_BODY as u64).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    truncate_snippet(text.trim(), MAX_ERROR_BODY).to_string()
}

fn truncate_snippet(s: &str, max_bytes: usize) -> &str {
    &s[..s.floor_char_boundary(max_bytes)]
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
    fn classifies_2xx_refusals_and_unconfirmed_io() {
        for ok in [
            &b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 204 No Content\r\n\r\n"[..],
            &b"HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\n\r\nnull"[..],
        ] {
            assert_eq!(read_status(ok), WakeOutcome::Delivered);
        }

        assert_eq!(
            read_status(&b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n"[..]),
            WakeOutcome::Failed("agy 拒绝了叫醒请求（HTTP 401）".into())
        );
        assert_eq!(
            read_status(&b"HTTP/1.1 500 Err\r\n\r\nbusy"[..]),
            WakeOutcome::Failed("agy 拒绝了叫醒请求（HTTP 500）：busy".into())
        );

        for kind in [
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::ConnectionReset,
        ] {
            for prefix in [&b""[..], &b"HTTP/1.1 200 OK\r\n"[..]] {
                let r = PrefixThenErr {
                    prefix,
                    offset: 0,
                    err: kind,
                };
                assert!(matches!(read_status(r), WakeOutcome::Unconfirmed(_)));
            }
        }

        for bad in [
            &b""[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n"[..],
            &b"HTTP/1.1 100 Continue\r\n\r\n"[..],
            &b"HTTP/1.1 302 Found\r\n\r\n"[..],
            &b"GARBAGE\r\n\r\n"[..],
        ] {
            assert!(matches!(read_status(bad), WakeOutcome::Unconfirmed(_)));
        }
    }
}
