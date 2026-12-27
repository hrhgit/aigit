//! 工作记录页共用的 SSE 写入和断线检测。
use std::{
    io::{self, Write},
    net::TcpStream,
    time::Duration,
};

/// 没有东西推时隔多久发一个空行，让断了的连接早点被发现。
pub const KEEPALIVE: Duration = Duration::from_secs(15);

pub fn start(stream: &mut TcpStream) -> io::Result<()> {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\n\
                    Cache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    stream.write_all(b"retry: 2000\n\n")?;
    Ok(())
}

/// 检测 SSE 对端是否已关闭连接（非阻塞 peek：EOF 或错误即已断开）。
pub fn peer_closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let closed = match stream.peek(&mut [0u8; 1]) {
        Ok(0) => true,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
        Err(_) => true,
        Ok(_) => false,
    };
    let _ = stream.set_nonblocking(false);
    closed
}

pub fn write_work(stream: &mut TcpStream, rev: u64) -> io::Result<()> {
    write!(stream, "event: work\ndata: {{\"rev\":{rev}}}\n\n")
}
