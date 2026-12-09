//! 子进程 stderr 尾缓冲：后台线程持续排空 stderr 管道防止子进程阻塞，
//! 保留最后 [`STDERR_TAIL_CAP`]（4 KiB）字节并在断流或出错时拼入诊断信息。

use std::io::Read;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 子进程 stderr 尾缓冲上限（4 KiB），排空管道防阻塞并在断流时保留崩溃诊断。
pub const STDERR_TAIL_CAP: usize = 4096;

#[derive(Default)]
struct StderrState {
    bytes: Vec<u8>,
    done: bool,
}

/// 后台排空子进程 stderr 管道并保留最后 4 KiB 诊断文本的复用缓冲。
#[derive(Clone)]
pub struct StderrTail {
    shared: Arc<(Mutex<StderrState>, Condvar)>,
}

impl StderrTail {
    /// 创建一个已完成（空）的缓冲（用于没有接 stderr 管道的情形）。
    pub fn empty() -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(StderrState {
                    bytes: Vec::new(),
                    done: true,
                }),
                Condvar::new(),
            )),
        }
    }

    /// 起后台线程排空 `reader`，保留最后 [`STDERR_TAIL_CAP`] 字节，读到 EOF 或错误时唤醒等待者。
    pub fn spawn(reader: impl Read + Send + 'static) -> Self {
        Self::spawn_with_cap(reader, STDERR_TAIL_CAP)
    }

    /// 同 [`spawn`](Self::spawn)，允许指定保留上限字节数。
    pub fn spawn_with_cap(mut reader: impl Read + Send + 'static, cap: usize) -> Self {
        let shared = Arc::new((Mutex::new(StderrState::default()), Condvar::new()));
        let bg = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut st = bg.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.bytes.extend_from_slice(&chunk[..n]);
                        if st.bytes.len() > cap {
                            let drop_n = st.bytes.len() - cap;
                            st.bytes.drain(..drop_n);
                        }
                    }
                }
            }
            let mut st = bg.0.lock().unwrap_or_else(|e| e.into_inner());
            st.done = true;
            bg.1.notify_all();
        });
        Self { shared }
    }

    /// 最多等 50ms 让后台读完已写出的 stderr，再返回去掉首尾空白的 UTF-8 诊断文本。
    pub fn hint(&self) -> String {
        let (lock, cvar) = &*self.shared;
        let deadline = Instant::now() + Duration::from_millis(50);
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !st.done {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (guard, res) = cvar
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if res.timed_out() {
                break;
            }
        }
        String::from_utf8_lossy(&st.bytes).trim().to_string()
    }

    /// 有捕获到 stderr 时拼成 `"{base}：{hint}"`，否则原样返回 `base`。
    pub fn attach(&self, base: String) -> String {
        let hint = self.hint();
        if hint.is_empty() {
            base
        } else {
            format!("{base}：{hint}")
        }
    }
}
