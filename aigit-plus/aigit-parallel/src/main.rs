use aigit_parallel::{Engine, NAME, PublishFiles};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Error, Global};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use serde_json::Value;
use std::io::{self, BufRead, BufWriter, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Parser)]
#[command(
    name = "aigit-parallel",
    about = "并行状态引擎：按资源接收改动并生成视图"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Init {
        #[arg(long)]
        shards: Option<usize>,
    },
    Claim {
        resource: String,
        #[arg(long)]
        owner: String,
    },
    Release {
        resource: String,
        #[arg(long)]
        owner: String,
    },
    Publish {
        resource: PathBuf,
        #[arg(long, default_value = "shared")]
        owner: String,
    },
    PublishBatch {
        #[arg(required = true)]
        resources: Vec<PathBuf>,
        #[arg(long, default_value = "shared")]
        owner: String,
    },
    PublishStream {
        #[arg(long, default_value = "shared")]
        owner: String,
    },
    ViewStream,
    View,
    Status,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    if let Err(error) = dispatch(&cli) {
        cli.global.fail(NAME, &error, 1);
    }
}

fn dispatch(cli: &Cli) -> aigit_plugin_kit::Result<()> {
    let start = cli.global.start()?;
    let git = Git::discover(&start, false)?;
    let engine = match &cli.command {
        Command::Init { shards } => Engine::init(&git, *shards)?,
        _ => Engine::open(&git)?,
    };
    if let Command::PublishStream { owner } = &cli.command {
        return publish_stream(&engine, &start, owner, cli.global.json);
    }
    if let Command::ViewStream = &cli.command {
        return view_stream(&engine, cli.global.json);
    }
    let value = match &cli.command {
        Command::Init { .. } => {
            serde_json::json!({"ok": true, "initialized": true, "shards": engine.shard_count()})
        }
        Command::Claim { resource, owner } => engine.claim(resource, owner)?,
        Command::Release { resource, owner } => engine.release(resource, owner)?,
        Command::Publish { resource, owner } => {
            engine.publish_file(&start, &resource.to_string_lossy(), owner)?
        }
        Command::PublishBatch { resources, owner } => {
            engine.publish_batch_files(&start, resources, owner)?
        }
        Command::PublishStream { .. } => unreachable!(),
        Command::ViewStream => unreachable!(),
        Command::View => engine.view()?,
        Command::Status => engine.status()?,
    };
    let text = render(&value, &cli.command);
    cli.global.say(value, text);
    Ok(())
}

fn render(value: &Value, command: &Command) -> String {
    match command {
        Command::Init { .. } => "并行引擎已初始化".to_string(),
        Command::Claim { .. } => format!("已占用资源 {}", value["resource"].as_str().unwrap_or("")),
        Command::Release { .. } => {
            format!("已释放资源 {}", value["resource"].as_str().unwrap_or(""))
        }
        Command::Publish { .. } => format!("已接收改动 {}", value["change"].as_str().unwrap_or("")),
        Command::PublishBatch { .. } => format!(
            "已批量接收改动 {} 个资源",
            value["resources"].as_u64().unwrap_or(0)
        ),
        Command::PublishStream { .. } => "批量接收流已结束".to_string(),
        Command::ViewStream => "视图流已结束".to_string(),
        Command::View => format!(
            "视图 {}：{} 个资源，{} 个冲突",
            value["view"].as_str().unwrap_or(""),
            value["resources"],
            value["conflicts"].as_object().map_or(0, |m| m.len())
        ),
        Command::Status => format!("并行视图 {}", value["view"].as_str().unwrap_or("未生成")),
    }
}

#[derive(Debug, Deserialize)]
struct StreamRequest {
    id: Option<String>,
    cwd: Option<PathBuf>,
    owner: Option<String>,
    #[serde(default)]
    resources: Vec<PathBuf>,
    #[serde(default)]
    batches: Vec<StreamBatch>,
}

#[derive(Debug, Deserialize)]
struct StreamBatch {
    id: Option<String>,
    cwd: Option<PathBuf>,
    owner: Option<String>,
    #[serde(default)]
    resources: Vec<PathBuf>,
}

const STREAM_WORKERS: usize = 8;

struct StreamJob {
    sequence: usize,
    request: StreamRequest,
}

fn publish_stream(
    engine: &Engine,
    cwd: &std::path::Path,
    owner: &str,
    json_output: bool,
) -> aigit_plugin_kit::Result<()> {
    if json_output {
        aigit_plugin_kit::out::line(serde_json::json!({"ok": true, "ready": true}));
    } else {
        aigit_plugin_kit::out::line("批量接收流已就绪");
    }
    let output = Arc::new(Mutex::new(BufWriter::new(io::stdout())));
    let (sender, receiver) = sync_channel::<StreamJob>(STREAM_WORKERS);
    let receiver = Arc::new(Mutex::new(receiver));
    let mut workers = Vec::with_capacity(STREAM_WORKERS);
    for _ in 0..STREAM_WORKERS {
        let receiver = Arc::clone(&receiver);
        let engine = engine.clone();
        let default_cwd = cwd.to_path_buf();
        let default_owner = owner.to_string();
        let output = Arc::clone(&output);
        workers.push(thread::spawn(move || {
            stream_worker(
                &receiver,
                &engine,
                &default_cwd,
                &default_owner,
                json_output,
                &output,
            );
        }));
    }
    for (sequence, line) in io::stdin().lock().lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request: StreamRequest = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(error) => {
                write_stream_response(
                    &output,
                    serde_json::json!({
                        "ok": false,
                        "error": "usage",
                        "message": error.to_string(),
                        "data": null,
                    }),
                )?;
                continue;
            }
        };
        sender
            .send(StreamJob { sequence, request })
            .map_err(|_| Error::new("stream", "流式接收工作线程已退出"))?;
    }
    drop(sender);
    for worker in workers {
        worker
            .join()
            .map_err(|_| Error::new("stream", "流式接收线程失败"))?;
    }
    Ok(())
}

fn stream_worker(
    receiver: &Mutex<Receiver<StreamJob>>,
    engine: &Engine,
    default_cwd: &std::path::Path,
    default_owner: &str,
    json_output: bool,
    output: &Arc<Mutex<BufWriter<io::Stdout>>>,
) {
    loop {
        let job = {
            let receiver = match receiver.lock() {
                Ok(receiver) => receiver,
                Err(_) => return,
            };
            receiver.recv()
        };
        let Ok(StreamJob { sequence, request }) = job else {
            return;
        };
        let id = request.id.clone().unwrap_or_else(|| sequence.to_string());
        let request_cwd = request
            .cwd
            .clone()
            .unwrap_or_else(|| default_cwd.to_path_buf());
        let request_owner = request
            .owner
            .clone()
            .unwrap_or_else(|| default_owner.to_string());
        let response = match publish_request(engine, &request, &request_cwd, &request_owner) {
            Ok(value) => {
                if json_output {
                    let mut response = serde_json::json!({"id": id, "result": value});
                    if !request.batches.is_empty() {
                        let results = response["result"]["batch_results"]
                            .as_array()
                            .map(|records| {
                                records
                                    .iter()
                                    .enumerate()
                                    .map(|(index, record)| {
                                        let mut record = record.clone();
                                        if let Some(batch_id) = request
                                            .batches
                                            .get(index)
                                            .and_then(|batch| batch.id.clone())
                                        {
                                            record["id"] = serde_json::json!(batch_id);
                                        }
                                        record
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        response["results"] = serde_json::json!(results);
                    }
                    response
                } else {
                    serde_json::json!({
                        "id": id,
                        "ok": true,
                        "text": format!(
                            "已批量接收改动 {} 个资源",
                            value["resources"].as_u64().unwrap_or(0)
                        )
                    })
                }
            }
            Err(error) => {
                let mut value = error.to_json();
                if let Some(object) = value.as_object_mut() {
                    object.insert("id".to_string(), serde_json::json!(id));
                }
                value
            }
        };
        let _ = write_stream_response(output, response);
    }
}

fn publish_request(
    engine: &Engine,
    request: &StreamRequest,
    request_cwd: &std::path::Path,
    request_owner: &str,
) -> aigit_plugin_kit::Result<Value> {
    if request.batches.is_empty() {
        engine.publish_batch_files(request_cwd, &request.resources, request_owner)
    } else {
        let batches = request
            .batches
            .iter()
            .map(|batch| PublishFiles {
                cwd: batch
                    .cwd
                    .clone()
                    .unwrap_or_else(|| request_cwd.to_path_buf()),
                resources: batch.resources.clone(),
                owner: batch
                    .owner
                    .clone()
                    .unwrap_or_else(|| request_owner.to_string()),
            })
            .collect();
        engine.publish_batch_files_multi(batches)
    }
}

fn write_stream_response(
    output: &Arc<Mutex<BufWriter<io::Stdout>>>,
    response: Value,
) -> aigit_plugin_kit::Result<()> {
    let mut output = output
        .lock()
        .map_err(|_| Error::new("stream", "流式输出锁失败"))?;
    writeln!(output, "{response}")?;
    output.flush()?;
    Ok(())
}

fn view_stream(engine: &Engine, json_output: bool) -> aigit_plugin_kit::Result<()> {
    if json_output {
        aigit_plugin_kit::out::line(serde_json::json!({"ok": true, "ready": true}));
    } else {
        aigit_plugin_kit::out::line("视图流已就绪");
    }
    let stdout = io::stdout();
    let mut output = BufWriter::new(stdout.lock());
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let id = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|value| value.get("id").and_then(Value::as_str).map(str::to_string));
        let response = match engine.view() {
            Ok(value) if json_output => {
                serde_json::json!({"id": id, "result": value})
            }
            Ok(value) => serde_json::json!({
                "id": id,
                "ok": true,
                "text": format!(
                    "视图 {}：{} 个资源，{} 个冲突",
                    value["view"].as_str().unwrap_or(""),
                    value["resources"],
                    value["conflicts"].as_object().map_or(0, |map| map.len())
                )
            }),
            Err(error) => {
                let mut value = error.to_json();
                if let Some(object) = value.as_object_mut() {
                    object.insert("id".to_string(), serde_json::json!(id));
                }
                value
            }
        };
        writeln!(output, "{}", response)?;
        output.flush()?;
    }
    Ok(())
}
