//! `aigit-readfs cow`：写时复制的几条命令。

use crate::{emit, fail, run};
use aigit_readfs::{Error, Mount};
use clap::Subcommand;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Subcommand)]
pub enum CowCmd {
    /// 叠上层挂出来，在挂载点里跑命令，卸载，输出 JSON（和 run 一样，多一个 lower）
    Run {
        /// 只读的下层（比如主干的检出，几个目录共用）
        #[arg(long, value_name = "目录")]
        lower: PathBuf,
        /// 这个目录自己的层：上层的文件和白名单（没有就建）
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
        /// JSON 写到这个文件，不写到标准输出
        #[arg(long, value_name = "文件")]
        out: Option<PathBuf>,
        /// 要跑的命令和参数
        #[arg(last = true, required = true, value_name = "命令")]
        command: Vec<String>,
    },
    /// 叠上层挂出来，一直挂着：先打一行 JSON（挂载点），收到 SIGINT/SIGTERM/SIGHUP 再卸载
    Mount {
        #[arg(long, value_name = "目录")]
        lower: PathBuf,
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
    },
    /// 层里一共改了什么：上层里有的文件、删掉的路径（挂着的时候也能看）
    Status {
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
    },
}

pub fn main(cmd: CowCmd) -> i32 {
    match cmd {
        CowCmd::Run {
            lower,
            layer,
            out,
            command,
        } => run(|_| Mount::cow(&lower, &layer), out.as_deref(), &command),
        CowCmd::Mount { lower, layer } => mount(&lower, &layer),
        CowCmd::Status { layer } => match aigit_readfs::changes(&layer) {
            Ok(changes) => {
                let mut res = json!({"ok": true, "layer": layer.display().to_string()});
                if let (Some(map), serde_json::Value::Object(c)) =
                    (res.as_object_mut(), json!(changes))
                {
                    map.extend(c);
                }
                aigit_plugin_kit::out::line(res);
                0
            }
            Err(e) => fail(&e, None),
        },
    }
}

fn mount(lower: &Path, layer: &Path) -> i32 {
    // 先挡住信号再挂：挂载的线程跟着挡，叫停时由这里卸载，不留残留。
    if let Err(e) = aigit_readfs::block_stop_signals() {
        return fail(&e, None);
    }
    let start = Instant::now();
    let mount = match Mount::cow(lower, layer) {
        Ok(mount) => mount,
        Err(e) => return fail(&e, None),
    };
    let ready = json!({
        "ok": true,
        "mountpoint": mount.mountpoint().display().to_string(),
        "lower": mount.lower().map(|p| p.display().to_string()),
        "layer": mount.source().display().to_string(),
        "mount_ms": start.elapsed().as_secs_f64() * 1000.0,
    });
    // 已经挂上之后再输出就绪行：不能直接调 `out::line`（BrokenPipe 会直接 exit 跳过卸载）。
    let wrote = {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{ready}").and_then(|()| out.flush())
    };
    if let Err(e) = wrote {
        let _ = mount.unmount();
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return aigit_plugin_kit::out::BROKEN_PIPE;
        }
        return fail(&Error::new("io", format!("标准输出：{e}")), None);
    }
    let signal = match aigit_readfs::wait_stop_signal() {
        Ok(sig) => sig,
        Err(e) => {
            let _ = mount.unmount();
            return fail(&e, None);
        }
    };
    match mount.unmount() {
        Ok(done) => {
            let mut res = json!({"ok": true, "unmounted": true, "signal": signal,
                "lazy_unmount": done.lazy});
            if let (Some(map), serde_json::Value::Object(rec)) =
                (res.as_object_mut(), json!(done.record))
            {
                map.extend(rec);
            }
            match emit(&res, None) {
                Ok(()) => 0,
                Err(e) => fail(&e, None),
            }
        }
        Err(e) => fail(&e, None),
    }
}
