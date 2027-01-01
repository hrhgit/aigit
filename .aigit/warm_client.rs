//! Short-lived worker shared by Cargo and the Go tool hook.
//! Keep the compiler in Cargo's process tree, with its jobserver and stdio.
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::time::Instant;

unsafe extern "C" {
    fn getppid() -> i32;
    fn fcntl(fd: i32, command: i32, ...) -> i32;
}

/// The filesystem and digest calls of this system.
#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use std::ffi::CString;

    unsafe extern "C" {
        fn clonefile(from: *const i8, to: *const i8, flags: u32) -> i32;
        fn CC_SHA256(data: *const u8, len: u32, out: *mut u8) -> *mut u8;
    }

    pub fn fetch(from: &Path, to: &Path) -> Option<()> {
        let input = CString::new(from.as_os_str().as_bytes()).ok()?;
        let target = CString::new(to.as_os_str().as_bytes()).ok()?;
        // SAFETY: both paths are valid C strings. clonefile requires a new file.
        (unsafe { clonefile(input.as_ptr(), target.as_ptr(), 0) } == 0).then_some(())
    }

    pub fn digest(bytes: &[u8]) -> Option<String> {
        let mut sum = [0u8; 32];
        let len = u32::try_from(bytes.len()).ok()?;
        // SAFETY: CommonCrypto reads exactly len bytes and writes a SHA-256 digest.
        if unsafe { CC_SHA256(bytes.as_ptr(), len, sum.as_mut_ptr()) }.is_null() {
            return None;
        }
        Some(sum.iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    use super::*;

    pub fn fetch(from: &Path, to: &Path) -> Option<()> {
        // copy_file_range: a clone where the filesystem can, else a copy.
        fs::copy(from, to).ok().map(|_| ())
    }

    pub fn digest(bytes: &[u8]) -> Option<String> {
        // No crates here. The system's tool uses the CPU's instructions.
        let mut child = Command::new("sha256sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .ok()?;
        let sent = child.stdin.take()?.write_all(bytes);
        let output = child.wait_with_output().ok()?;
        (sent.is_ok() && output.status.success()).then_some(())?;
        Some(String::from_utf8(output.stdout).ok()?.get(..64)?.to_owned())
    }
}
use system::{digest, fetch};

/// Update just the final number of the marker written by warm.marker. Hold
/// the original handle through the clone so a replacement keeps its own count.
fn record_hit(mut tag: File) -> io::Result<()> {
    const PREFIX: &str = "Signature: 8a477f597d28d172789f06886806bc55\n{\"version\":1,\"cost_ns\":";
    tag.lock()?;
    let mut data = String::new();
    tag.read_to_string(&mut data)?;
    let Some((cost, hits)) = data
        .strip_prefix(PREFIX)
        .and_then(|s| s.strip_suffix("}\n"))
        .and_then(|s| s.split_once(",\"lock\":\"self\",\"hits\":"))
    else {
        return Ok(());
    };
    if cost != "null" && cost.parse::<u64>().is_err() {
        return Ok(());
    }
    if let Ok(count) = hits.parse::<u64>() {
        let next = format!("{}}}\n", count.saturating_add(1));
        let offset = data.len() - hits.len() - 2;
        tag.write_all_at(next.as_bytes(), offset as u64)?;
    }
    Ok(())
}

/// Read an already-published single executable. A miss, an unsupported file
/// system or damage always sends the caller through the ordinary locked path.
fn restore(directory: &Path, output: &Path) -> Option<()> {
    // An old entry needs the worker's full inventory check before tagging.
    #[cfg(target_os = "macos")]
    const TAG_FLAGS: i32 = 0x100 | 0x4; // O_NOFOLLOW | O_NONBLOCK
    #[cfg(target_os = "linux")]
    const TAG_FLAGS: i32 = 0o400000 | 0o4000; // O_NOFOLLOW | O_NONBLOCK
    let tag = File::options()
        .read(true)
        .write(true)
        .custom_flags(TAG_FLAGS)
        .open(directory.join("CACHEDIR.TAG"))
        .ok()?;
    let info = tag.metadata().ok()?;
    if !info.is_file() || info.nlink() != 1 {
        return None;
    }
    let expected = fs::read_to_string(directory.join("checksum")).ok()?;
    fetch(&directory.join("program"), output)?;
    let executable = fs::metadata(output).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
    if executable
        && fs::read(output).ok().and_then(|b| digest(&b)).as_deref() == Some(expected.trim())
    {
        let _ = record_hit(tag);
        return Some(());
    }
    let _ = fs::remove_file(output);
    None
}

fn go_entry(args: &[OsString]) -> Option<PathBuf> {
    // Serialize the same JSON string as warm.key. Go's ID alphabet needs
    // no escapes. Only IDs validated by the Go worker can have an entry.
    let mut ids = args
        .iter()
        .filter(|arg| arg.as_bytes().starts_with(b"-buildid="));
    let id = ids.next()?.to_str()?;
    if ids.next().is_some()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/=_-".contains(&b))
    {
        return None;
    }
    let hash = digest(format!("\"{id}\"").as_bytes())?;
    let common = env::var_os("AIGIT_WARM_COMMON")?;
    Some(Path::new(&common).join("aigit-build-cache/v1/go-link").join(hash))
}

fn go_turn(directory: &Path, trace: bool) -> io::Result<File> {
    fs::create_dir_all(directory.parent().unwrap())?;
    let file = File::options()
        .append(true)
        .create(true)
        .open(directory.with_extension("lock"))?;
    let start = Instant::now();
    if file.try_lock().is_err() {
        file.lock()?;
        if trace {
            eprintln!("aigit warm: wait_ns={}", start.elapsed().as_nanos());
        }
    }
    Ok(file)
}

fn go_tool(args: &[OsString], build: bool) -> io::Result<()> {
    let tool = Path::new(&args[0]);
    let package = build
        && tool.ends_with("compile")
        && env::var_os("TOOLEXEC_IMPORTPATH")
            .is_some_and(|name| name.as_bytes().starts_with(b"github.com/hrhgit/aigit/"));
    if args.len() < 3 || args[1] != "-o" || (!package && !tool.ends_with("link")) {
        return Err(Command::new(&args[0]).args(&args[1..]).exec());
    }
    let root = env::var_os("AIGIT_WARM_WORKSPACE").unwrap_or_default();
    let mut worker = Command::new("python3");
    worker
        .arg("-SB")
        .arg(Path::new(&root).join(".aigit/warm_go.py"))
        .args(args);
    if package {
        return Err(worker.exec());
    }
    let Some(directory) = go_entry(args) else {
        return Err(worker.exec());
    };
    // Go only exposes this private file after writing its final build ID.
    let trace = env::var("AIGIT_WARM_TRACE").as_deref() == Ok("1");
    let output = Path::new(&args[2]);
    if restore(&directory, output).is_none() {
        // Take the same flock as the Python worker *before* starting it.
        // A waiting client can now take the finished copy on its own.
        let Ok(lock) = go_turn(&directory, trace) else {
            return Err(worker.exec());
        };
        if restore(&directory, output).is_none() {
            let fd = lock.as_raw_fd();
            const F_SETFD: i32 = 2;
            // SAFETY: a valid file descriptor and the integer F_SETFD argument.
            if unsafe { fcntl(fd, F_SETFD, 0i32) } == 0 {
                worker.env("AIGIT_WARM_GO_TURN", fd.to_string());
            }
            return Err(worker.exec());
        }
    }
    if trace {
        eprintln!("aigit warm: Go hit program");
    }
    Ok(())
}

fn field(buf: &mut Vec<u8>, value: impl AsRef<OsStr>) {
    buf.extend_from_slice(value.as_ref().as_bytes());
    buf.push(0);
}

fn send(socket: &mut UnixStream, data: &[u8]) -> io::Result<()> {
    socket.write_all(&(data.len() as u64).to_be_bytes())?;
    socket.write_all(data)
}

fn request(address: &OsStr, args: &[OsString]) -> io::Result<(UnixStream, Vec<u8>)> {
    let mut data = Vec::new();
    field(&mut data, env::current_dir()?);
    // SAFETY: getppid has no arguments or preconditions. A nested Cargo
    // invocation can inherit this socket but has a different parent ID.
    field(&mut data, unsafe { getppid() }.to_string());
    field(&mut data, args.len().to_string());
    for arg in args {
        field(&mut data, arg);
    }
    for (name, value) in env::vars_os() {
        data.extend_from_slice(name.as_bytes());
        data.push(b'=');
        field(&mut data, value);
    }
    let mut socket = UnixStream::connect(address)?;
    send(&mut socket, &data)?;
    let mut size = [0; 8];
    socket.read_exact(&mut size)?;
    data.resize(u64::from_be_bytes(size) as usize, 0);
    socket.read_exact(&mut data)?;
    Ok((socket, data))
}

fn link(address: &OsStr, args: &[OsString]) -> io::Result<()> {
    let (_, reply) = request(address, args)?;
    let mut bytes = &reply[..];
    let mut status = [0];
    let mut length = [0; 8];
    bytes.read_exact(&mut status)?;
    bytes.read_exact(&mut length)?;
    let (out, err) = bytes
        .split_at_checked(u64::from_be_bytes(length) as usize)
        .ok_or(io::ErrorKind::UnexpectedEof)?;
    io::stdout().write_all(out)?;
    io::stderr().write_all(err)?;
    if status[0] != 0 {
        process::exit(status[0].into());
    }
    Ok(())
}

fn compile(mut socket: UnixStream, command: &[u8]) -> io::Result<()> {
    let mut args = command.split(|&b| b == 0).map(OsStr::from_bytes);
    let start = Instant::now();
    let mut child = Command::new(args.next().unwrap())
        .args(args)
        .env_remove("AIGIT_WARM_CARGO_RUN")
        .stderr(Stdio::piped())
        .spawn()?;
    let mut messages = vec![0; 8];
    let mut stderr = child.stderr.take().unwrap();
    let mut buf = [0; 8192];
    loop {
        let n = stderr.read(&mut buf)?;
        if n == 0 {
            break;
        }
        // Cargo can schedule dependents as soon as it sees an rmeta.
        io::stderr().write_all(&buf[..n])?;
        messages.extend_from_slice(&buf[..n]);
    }
    let status = child.wait()?;
    if !status.success() {
        let code = status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
        process::exit(code);
    }
    // The compiler has already succeeded. A failed cache write must never
    // launch it a second time. Wait for publication before releasing Cargo.
    // Send the tool's own duration, excluding the coordinator's other jobs.
    let elapsed = start.elapsed().as_nanos() as u64;
    messages[..8].copy_from_slice(&elapsed.to_be_bytes());
    if send(&mut socket, &messages).is_ok() {
        let _ = socket.read_to_end(&mut Vec::new());
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() >= 2 && (args[0] == "go-tool" || args[0] == "go-build") {
        return go_tool(&args[1..], args[0] == "go-build");
    }
    if args.len() == 2 && args[0] == "share" {
        // The tool succeeded. Only sharing the completed file is optional.
        if let Some(address) = env::var_os("AIGIT_WARM_SOCKET") {
            let _ = request(&address, &args);
        }
        return Ok(());
    }
    if args.len() >= 2 && args[0] == "rust-link" {
        return link(&args[1], &args[2..]);
    }
    let compile_request = args.iter().any(|arg| arg == "--out-dir");
    let version = args.len() == 2 && (args[1] == "-vV" || args[1] == "-Vv");
    if let Some(address) = env::var_os("AIGIT_WARM_SOCKET").filter(|_| compile_request || version) {
        while let Ok((socket, reply)) = request(&address, &args) {
            match reply.split_first() {
                Some((b'H', messages)) => return io::stderr().write_all(messages),
                Some((b'V', version)) => return io::stdout().write_all(version),
                Some((b'C', command)) => return compile(socket, command),
                Some((b'W', path)) => {
                    // Wait outside the coordinator, then drop the shared lock
                    // before resubmitting. Recheck all inputs even on success.
                    drop(socket);
                    let Ok(file) = File::open(OsStr::from_bytes(path)) else {
                        break;
                    };
                    let start = Instant::now();
                    if file.lock_shared().is_err() {
                        break;
                    }
                    drop(file);
                    if env::var("AIGIT_WARM_TRACE").as_deref() == Ok("1") {
                        eprintln!("aigit warm: wait_ns={}", start.elapsed().as_nanos());
                    }
                }
                _ => break,
            }
        }
    }
    if compile_request {
        // A stopped parent or failed request goes through the ordinary worker.
        if let Some(worker) = env::var_os("AIGIT_WARM_WORKER") {
            return Err(Command::new(worker).args(args).exec());
        }
    }
    Err(Command::new(&args[0]).args(&args[1..]).exec())
}
