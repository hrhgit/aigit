//! `aigit-readfs cow`：写时复制的几条命令。

use crate::{cli_connect, cli_follow, cli_run::run, emit, fail};
use aigit_readfs::{Error, Mount, StopReason, signal};
use clap::Subcommand;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Subcommand)]
pub enum CowCmd {
    /// 叠上层挂出来，在挂载点里跑命令，卸载，输出 JSON（带 lower 与 layer）
    Run {
        /// 只读的下层（比如主干的检出，几个目录共用；不给就用层目录记着的）
        #[arg(long, value_name = "目录")]
        lower: Option<PathBuf>,
        /// 这个目录自己的层：上层的文件和白名单（没有就建）
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
        /// 挂到这个空目录（没有就建，记在层目录里，不依赖 `$TMPDIR`）
        #[arg(long, value_name = "目录")]
        mountpoint: Option<PathBuf>,
        /// JSON 写到这个文件，不写到标准输出
        #[arg(long, value_name = "文件")]
        out: Option<PathBuf>,
        /// 要跑的命令和参数
        #[arg(last = true, required = true, value_name = "命令")]
        command: Vec<String>,
    },
    /// 叠上层挂出来，一直挂着：先打一行 JSON（挂载点），收到 SIGINT/SIGTERM/SIGHUP 再卸载
    Mount {
        /// 工作目录路径（省略 --layer 时按它找已建好的层目录）
        #[arg(value_name = "路径", conflicts_with = "layer")]
        path: Option<PathBuf>,
        #[arg(long, value_name = "目录")]
        lower: Option<PathBuf>,
        #[arg(long, value_name = "目录", conflicts_with = "path")]
        layer: Option<PathBuf>,
        /// 挂到这个空目录（没有就建，记在层目录里，不依赖 `$TMPDIR`）
        #[arg(long, value_name = "目录")]
        mountpoint: Option<PathBuf>,
        #[arg(long, value_name = "目录")]
        repo: Option<PathBuf>,
    },
    /// 一条命令建好并挂好一个能用的写时复制工作目录（类似 aigit connect）
    Connect {
        /// 新建的工作目录路径（同时也是挂载点）
        #[arg(value_name = "路径")]
        path: PathBuf,
        /// 分支名 `aigit/<名字>`（默认用目录名）
        #[arg(long, value_name = "名字")]
        name: Option<String>,
        /// 下层库（默认读 `aigit-readfs.store`，兼容旧 `aigit.cowStore`，再默认 `<数据目录>/cow/lowers`）
        #[arg(long, value_name = "目录")]
        store: Option<PathBuf>,
        /// 层目录（默认放在工作树自己的 git 目录里）
        #[arg(long, value_name = "目录")]
        layer: Option<PathBuf>,
        /// 从哪个提交开始（仅接受当前主干提交；历史提交请改用 `cow init --commit`）
        #[arg(long, value_name = "提交")]
        commit: Option<String>,
        #[arg(long, value_name = "目录")]
        repo: Option<PathBuf>,
    },
    /// 停下并卸载后台挂着的写时复制目录（遇占用默认报 busy 并列出占用者，加 --lazy 才强行懒卸载）
    Unmount {
        /// 工作目录路径（不给 --layer 时按它或当前目录找）
        #[arg(value_name = "路径", conflicts_with = "layer")]
        path: Option<PathBuf>,
        #[arg(long, value_name = "目录", conflicts_with = "path")]
        layer: Option<PathBuf>,
        #[arg(long, value_name = "目录")]
        repo: Option<PathBuf>,
        /// 遇打开文件/mmap/工作目录占用时强行懒卸载（可能令活跃写与脏 mmap 报错丢数据）
        #[arg(long, alias = "force")]
        lazy: bool,
    },
    /// 层里一共改了什么：上层里有的文件、删掉的路径（挂着的时候也能看）
    Status {
        /// 层目录（不给时从当前写时复制工作目录查）
        #[arg(long, value_name = "目录")]
        layer: Option<PathBuf>,
    },
    /// 在下层库里建一个提交的下层（给了 --from 就从那一份硬链接没变的文件）
    Lower {
        /// 下层库（默认读 `aigit-readfs.store`，再默认 `<数据目录>/cow/lowers`）
        #[arg(long, value_name = "目录")]
        store: Option<PathBuf>,
        #[arg(long, value_name = "提交")]
        commit: String,
        #[arg(long, value_name = "提交")]
        from: Option<String>,
        /// 仓库（默认当前目录）
        #[arg(long, value_name = "目录")]
        repo: Option<PathBuf>,
    },
    /// 换下层：挂着时不卸载，只让内核丢掉改到的路径的缓存
    Swap {
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
        /// 新的下层
        #[arg(long, value_name = "目录")]
        lower: PathBuf,
        /// 比对用的旧下层（默认现在的）
        #[arg(long, value_name = "目录")]
        old: Option<PathBuf>,
        /// 两个下层不一样的路径（相对根，可以写多次）
        #[arg(long = "path", value_name = "路径")]
        paths: Vec<PathBuf>,
    },
    /// 配成 aigit.followCommand：从标准输入读 aigit 给的 JSON，建新主干的下层换上
    Follow {
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
        /// 下层库（省略时从工作目录配置 `aigit-readfs.store` 解析）
        #[arg(long, value_name = "目录")]
        store: Option<PathBuf>,
    },
    /// 清理下层库里不再被引用、已过宽限期、且没有活挂载锁着的旧下层
    Prune {
        /// 下层库（默认读 `aigit-readfs.store`，再默认 `<数据目录>/cow/lowers`）
        #[arg(long, value_name = "目录")]
        store: Option<PathBuf>,
        /// 仓库（默认当前目录）
        #[arg(long, value_name = "目录")]
        repo: Option<PathBuf>,
        /// 宽限期（如 `now`、`0`、`1h`、`7d`、`never`；默认读 `aigit-readfs.pruneExpire` 或 7d）
        #[arg(long, value_name = "时长")]
        expire: Option<String>,
        /// 额外要保留其下层的层目录（可写多次，给不经 git 工作树挂的层用）
        #[arg(long = "layer", value_name = "目录")]
        layers: Vec<PathBuf>,
        /// 只看哪些会被删，不真的删
        #[arg(long)]
        dry_run: bool,
        /// 仅在已过宽限期份数超过 `aigit-readfs.autoPrune` 且过冷却期时非阻塞清理
        #[arg(long)]
        auto: bool,
        /// 显式声明此 `--store` 不属于任何 git 仓库（仅对独立下层库跳过主干和工作树引用收集）
        #[arg(long, conflicts_with = "repo")]
        no_repo: bool,
    },
    /// 把层建成仓库的一个工作树（挂载点就是工作树），配好 aigit.followCommand
    Init {
        #[arg(long, value_name = "目录")]
        layer: PathBuf,
        /// 下层库（默认读 `aigit-readfs.store`，再默认 `<数据目录>/cow/lowers`）
        #[arg(long, value_name = "目录")]
        store: Option<PathBuf>,
        /// 从哪个提交开始（默认 refs/aigit/main）
        #[arg(long, value_name = "提交", default_value = "refs/aigit/main")]
        commit: String,
        /// 新建的分支，比如 aigit/<名字>
        #[arg(long, value_name = "分支")]
        branch: String,
        /// 工作树和挂载点的位置（不给就按层路径放到默认槽位，记在层目录里）
        #[arg(long, value_name = "目录")]
        mountpoint: Option<PathBuf>,
        #[arg(long, value_name = "目录")]
        repo: Option<PathBuf>,
    },
}

/// 没给 `--lower` 时用层目录记着的。
fn lower_of(lower: Option<PathBuf>, layer: &Path) -> Result<PathBuf, Error> {
    if let Some(lower) = lower {
        return Ok(lower);
    }
    aigit_readfs::read_lower(layer)?.ok_or_else(|| {
        Error::new(
            "usage",
            format!("层目录 {} 没记着下层：要给 --lower", layer.display()),
        )
    })
}

pub fn main(cmd: CowCmd) -> i32 {
    match cmd {
        CowCmd::Run {
            lower,
            layer,
            mountpoint,
            out,
            command,
        } => run(
            |_| {
                let lower = lower_of(lower.clone(), &layer)?;
                match &mountpoint {
                    Some(mp) => Mount::cow_at(lower, &layer, mp),
                    None => Mount::cow(lower, &layer),
                }
            },
            out.as_deref(),
            &command,
        ),
        CowCmd::Mount {
            path,
            lower,
            layer,
            mountpoint,
            repo,
        } => handle_mount(path, lower, layer, mountpoint, repo),
        CowCmd::Connect {
            path,
            name,
            store,
            layer,
            commit,
            repo,
        } => {
            let repo = repo.unwrap_or_else(|| PathBuf::from("."));
            cli_connect::connect(&cli_connect::Connect {
                repo: &repo,
                path: &path,
                name: name.as_deref(),
                store: store.as_deref(),
                layer: layer.as_deref(),
                commit: commit.as_deref(),
            })
        }
        CowCmd::Unmount {
            path,
            layer,
            repo,
            lazy,
        } => {
            let repo = repo.unwrap_or_else(|| PathBuf::from("."));
            cli_connect::unmount(&repo, path.as_deref(), layer.as_deref(), lazy)
        }
        CowCmd::Lower {
            store,
            commit,
            from,
            repo,
        } => {
            let repo = repo.unwrap_or_else(|| PathBuf::from("."));
            cli_follow::build(&repo, store.as_deref(), &commit, from.as_deref())
        }
        CowCmd::Swap {
            layer,
            lower,
            old,
            paths,
        } => cli_follow::swap(&layer, &lower, old.as_deref(), &paths),
        CowCmd::Follow { layer, store } => cli_follow::follow(&layer, store.as_deref()),
        CowCmd::Prune {
            store,
            repo,
            expire,
            layers,
            dry_run,
            auto,
            no_repo,
        } => cli_follow::prune(&cli_follow::Prune {
            store: store.as_deref(),
            repo: repo.as_deref(),
            expire: expire.as_deref(),
            layers: &layers,
            dry_run,
            auto,
            no_repo,
        }),
        CowCmd::Init {
            layer,
            store,
            commit,
            branch,
            mountpoint,
            repo,
        } => {
            let repo = repo.unwrap_or_else(|| PathBuf::from("."));
            cli_follow::init(&cli_follow::Init {
                repo: &repo,
                layer: &layer,
                store: store.as_deref(),
                commit: &commit,
                branch: &branch,
                mountpoint: mountpoint.as_deref(),
            })
        }
        CowCmd::Status { layer } => handle_status(layer),
    }
}

fn handle_mount(
    path: Option<PathBuf>,
    lower: Option<PathBuf>,
    layer: Option<PathBuf>,
    mountpoint: Option<PathBuf>,
    repo: Option<PathBuf>,
) -> i32 {
    let lookup_repo = repo.as_deref().unwrap_or_else(|| Path::new("."));
    let resolved = match (layer, path.as_deref()) {
        (Some(layer), _) => Ok(layer),
        (None, Some(path)) => cli_connect::resolve_layer(lookup_repo, Some(path), None),
        (None, None) => Err(Error::new("usage", "需要给 --layer 或工作目录路径")),
    };
    let ready = resolved.and_then(|l| {
        let low = lower_of(lower, &l)?;
        Ok((low, l))
    });
    match ready {
        Ok((lower, layer)) => mount(&lower, &layer, mountpoint.as_deref(), repo.as_deref()),
        Err(e) => fail(&e, None),
    }
}

fn handle_status(layer: Option<PathBuf>) -> i32 {
    let resolved = match layer {
        Some(layer) => Ok(layer),
        None => cli_connect::resolve_layer(Path::new("."), None, None),
    };
    match resolved.and_then(|layer| Ok((aigit_readfs::changes(&layer)?, layer))) {
        Ok((changes, layer)) => {
            let mountpoint = aigit_readfs::read_mountpoint(&layer)
                .ok()
                .flatten()
                .map(|p| p.display().to_string());
            let lower = aigit_readfs::read_lower(&layer)
                .ok()
                .flatten()
                .map(|p| p.display().to_string());
            let mut res = json!({
                "ok": true,
                "layer": layer.display().to_string(),
                "mountpoint": mountpoint,
                "lower": lower,
            });
            if let (Some(map), serde_json::Value::Object(c)) = (res.as_object_mut(), json!(changes))
            {
                map.extend(c);
            }
            aigit_plugin_kit::out::line(res);
            0
        }
        Err(e) => fail(&e, None),
    }
}

fn mount(lower: &Path, layer: &Path, mountpoint: Option<&Path>, repo: Option<&Path>) -> i32 {
    // 先挡住信号再挂：挂载的线程跟着挡，叫停时由这里卸载，不留残留。
    if let Err(e) = signal::block_stop() {
        return fail(&e, None);
    }
    let start = Instant::now();
    let mount = match Mount::cow_daemon(lower, layer, mountpoint, repo) {
        Ok(mount) => mount,
        Err(e) => return fail(&e, None),
    };
    let ready = json!({
        "ok": true,
        "pid": std::process::id(),
        "mountpoint": mount.mountpoint().display().to_string(),
        "lower": mount.lower().map(|p| p.display().to_string()),
        "layer": mount.layer().map(|p| p.display().to_string()),
        "layer_id": mount.layer_id(),
        "mount_ms": start.elapsed().as_secs_f64() * 1000.0,
    });
    // 统一经 kit 的 `out::line_or` 写就绪行：管道断了先卸载再退出 141（C6）。
    let mut mount = Some(mount);
    aigit_plugin_kit::out::line_or(&ready, || {
        if let Some(m) = mount.take() {
            let _ = m.unmount();
        }
    });
    let mount = mount.expect("mount alive after line_or");
    let reason = match mount.wait_stop() {
        Ok(reason) => reason,
        Err(e) => {
            let _ = mount.unmount();
            return fail(&e, None);
        }
    };
    let (stopped, signal_num) = match reason {
        StopReason::Unmount => ("unmount", None),
        StopReason::Signal(sig) => ("signal", Some(sig)),
    };
    match mount.unmount() {
        Ok(done) => {
            let mut res = json!({
                "ok": true,
                "unmounted": true,
                "stopped": stopped,
                "signal": signal_num,
                "lazy_unmount": done.lazy,
            });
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
