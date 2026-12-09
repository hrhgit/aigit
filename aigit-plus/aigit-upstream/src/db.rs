//! 共用的 SQLite 打开方式（读写与严格只读）和 UTF-8 安全截断。
//!
//! 只读查询（`status`、`mail show`/`mail ls`、`machine ls`）一律走 [`open_db_readonly`]：
//! 不建目录、不建文件、不切换 WAL、不跑建表或迁移 DDL，在只读数据目录（如 `chmod 555`）下也能工作。

use crate::Result;
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use std::ffi::OsString;
use std::path::Path;

/// 写事务一律用 `BEGIN IMMEDIATE`：先拿写锁再读，避免 `DEFERRED` 升级锁时绕过
/// `busy_timeout` 直接报 `SQLITE_BUSY`。
pub fn write_tx(db: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(
        db,
        TransactionBehavior::Immediate,
    )?)
}

/// 打开一个 SQLite 库，几个进程同时用时等一等。
/// 显式设 `synchronous = FULL`：取信（`prepare_mail` / `mark_mail_running`）与发请求前记 `sending` 都属于
/// “交到外面的东西交出去之前先落盘”（见 AGENTS.md），不能因断电丢失尾部写入而重复执行或重复排队；
/// 形式化模型里的 `Cfg.dbLoss` 因此只对应手工删库。
pub fn open_db(path: &Path, schema: &str) -> Result<Connection> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA busy_timeout = 10000; PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;",
    )?;
    // 用事务原子建表，避免并发只读打开在建表半途看到“已有前半张表、缺后半张表”。
    db.execute_batch(&format!("BEGIN IMMEDIATE;\n{schema}\nCOMMIT;"))?;
    Ok(db)
}

/// 严格只读地打开已存在的 SQLite 库（全仓唯一只读打开入口）：文件不存在或尚未建出任何表
/// （并发首次初始化半途）时返回 `Ok(None)`，绝不建文件、不切 WAL、不跑 DDL；打不开时说清路径和原因。
pub fn open_db_readonly(path: &Path) -> Result<Option<Connection>> {
    if !path.is_file() {
        return Ok(None);
    }
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let rw = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match probe_readonly(path, ro) {
        Ok(conn) => Ok(conn),
        Err(e) if is_readonly_open_err(&e) => match probe_readonly(path, rw) {
            Ok(conn) => Ok(conn),
            Err(e2) if is_readonly_open_err(&e2) && wal_is_empty(path) => {
                let uri = sqlite_ro_immutable_uri(path);
                let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_URI;
                let conn = Connection::open_with_flags(uri, flags).map_err(|e3| {
                    crate::Error::new(
                        "db",
                        format!(
                            "无法只读打开 {}（immutable 回退失败）：{e3}",
                            path.display()
                        ),
                    )
                })?;
                conn.execute_batch("PRAGMA query_only = ON;")
                    .map_err(|e3| {
                        crate::Error::new(
                            "db",
                            format!("无法为 {} 设置只读模式：{e3}", path.display()),
                        )
                    })?;
                if !has_any_table(&conn)? {
                    return Ok(None);
                }
                Ok(Some(conn))
            }
            Err(e2) if is_readonly_open_err(&e2) => crate::err(
                "db",
                format!(
                    "无法只读打开 {}：所在目录不可写且存在未合并的 -wal 日志（{e2}）",
                    path.display()
                ),
            ),
            Err(e2) => crate::err("db", format!("无法只读打开 {}：{e2}", path.display())),
        },
        Err(e) => crate::err("db", format!("无法只读打开 {}：{e}", path.display())),
    }
}

fn has_any_table(conn: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("SELECT 1 FROM sqlite_master WHERE type='table' LIMIT 1")?;
    let mut rows = stmt.query([])?;
    Ok(rows.next()?.is_some())
}

fn probe_readonly(path: &Path, flags: OpenFlags) -> rusqlite::Result<Option<Connection>> {
    let conn = Connection::open_with_flags(path, flags)?;
    conn.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA query_only = ON;")?;
    if !has_any_table(&conn)? {
        return Ok(None);
    }
    Ok(Some(conn))
}

fn is_readonly_open_err(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly)
    )
}

fn wal_is_empty(path: &Path) -> bool {
    let mut wal = OsString::from(path.as_os_str());
    wal.push("-wal");
    match std::fs::metadata(wal) {
        Ok(m) => m.len() == 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn sqlite_ro_immutable_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 32);
    encoded.push_str("file:");
    if !raw.starts_with('/') {
        encoded.push('/');
    }
    for ch in raw.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            c => encoded.push(c),
        }
    }
    encoded.push_str("?mode=ro&immutable=1");
    encoded
}

/// 检查表 `table` 是否存在（供只读路径兼容缺表旧库）。
pub fn has_table(db: &Connection, table: &str) -> Result<bool> {
    let mut stmt =
        db.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1")?;
    let mut rows = stmt.query([table])?;
    Ok(rows.next()?.is_some())
}

/// 检查表 `table` 里有没有列 `col`（供只读路径兼容未迁移旧库）。
pub fn has_column(db: &Connection, table: &str, col: &str) -> Result<bool> {
    let mut stmt = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols.iter().any(|c| c == col))
}

/// 按字节上限在 UTF-8 字符边界截断字符串；返回 `(截断后的切片, 是否发生了截断)`。
pub fn truncate_utf8(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_respects_char_boundaries() {
        assert_eq!(truncate_utf8("hello", 10), ("hello", false));
        assert_eq!(truncate_utf8("hello", 5), ("hello", false));
        assert_eq!(truncate_utf8("hello", 3), ("hel", true));
        // 每个汉字 3 字节。
        assert_eq!(truncate_utf8("你好世界", 7), ("你好", true));
        assert_eq!(truncate_utf8("你好", 2), ("", true));
    }

    #[test]
    fn open_db_readonly_skips_missing_and_reads_rollback_journal_without_wal() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-db-ro-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let db_path = root.join("sub").join("demo.db");
        assert!(open_db_readonly(&db_path).unwrap().is_none());
        assert!(!root.exists(), "只读打开不存在的库不得建目录");

        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let rw = Connection::open(&db_path).unwrap();
        rw.execute_batch(
            "PRAGMA journal_mode = DELETE;
             CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);
             INSERT INTO kv(k, v) VALUES('a', '1');",
        )
        .unwrap();
        drop(rw);

        let ro = open_db_readonly(&db_path).unwrap().expect("打开只读库");
        let val: String = ro
            .query_row("SELECT v FROM kv WHERE k='a'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "1");
        let mode: String = ro
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            mode.to_ascii_lowercase(),
            "delete",
            "只读打开不得把 DELETE 库切到 WAL"
        );
        assert!(
            ro.execute("INSERT INTO kv(k, v) VALUES('b', '2')", [])
                .is_err(),
            "query_only=ON 应禁止写入"
        );
        drop(ro);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn open_db_readonly_wal_missing_shm_observation() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-db-shm-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let db_path = root.join("wal.db");
        let shm_path = root.join("wal.db-shm");
        let wal_path = root.join("wal.db-wal");

        // 情形 1：正常关闭的 WAL 库（目录可写，无 -shm、无 -wal）。
        let rw = open_db(
            &db_path,
            "CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v TEXT NOT NULL);",
        )
        .unwrap();
        rw.execute("INSERT INTO kv(k, v) VALUES('a', '1')", [])
            .unwrap();
        drop(rw);
        assert!(!shm_path.exists(), "正常关闭 WAL 库后不应残留 -shm");

        let ro = open_db_readonly(&db_path)
            .unwrap()
            .expect("打开只读 WAL 库");
        let val: String = ro
            .query_row("SELECT v FROM kv WHERE k='a'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "1");
        let shm_clean_open = shm_path.exists();
        let wal_clean_open = wal_path.exists();
        drop(ro);
        let shm_clean_after = shm_path.exists();

        // 情形 2：带未合并 -wal 但缺 -shm 的 WAL 库（复制 db + -wal 到可写目录，不复制 -shm）。
        let rw2 = Connection::open(&db_path).unwrap();
        rw2.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        rw2.execute("INSERT INTO kv(k, v) VALUES('b', '2')", [])
            .unwrap();
        let snap_dir = root.join("snap");
        std::fs::create_dir_all(&snap_dir).unwrap();
        let snap_db = snap_dir.join("wal.db");
        let snap_wal = snap_dir.join("wal.db-wal");
        let snap_shm = snap_dir.join("wal.db-shm");
        std::fs::copy(&db_path, &snap_db).unwrap();
        std::fs::copy(&wal_path, &snap_wal).unwrap();
        drop(rw2);
        assert!(snap_wal.metadata().unwrap().len() > 0, "应存在非空 -wal");
        assert!(!snap_shm.exists(), "复制目录初始缺少 -shm");

        let ro2 = open_db_readonly(&snap_db)
            .unwrap()
            .expect("打开缺 -shm 的 WAL 库");
        let val2: String = ro2
            .query_row("SELECT v FROM kv WHERE k='b'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(val2, "2");
        let shm_dirty_open = snap_shm.exists();
        drop(ro2);
        let shm_dirty_after = snap_shm.exists();

        eprintln!(
            "open_db_readonly WAL missing -shm: clean(open_shm={shm_clean_open}, open_wal={wal_clean_open}, after_shm={shm_clean_after}); \
             dirty_wal(open_shm={shm_dirty_open}, after_shm={shm_dirty_after})"
        );
        // 核实结果：可写目录里的 WAL 库缺少 -shm 时，open_db_readonly 会回退到
        // SQLITE_OPEN_READ_WRITE + PRAGMA query_only = ON；SQLite 会在读取期间新建 -shm（及 -wal），
        // 且因 query_only=ON 关连接时不 checkpoint，关闭后 -shm 仍留在磁盘上。
        assert!(
            shm_clean_open && shm_clean_after && shm_dirty_open && shm_dirty_after,
            "可写目录缺 -shm 时回退 SQLITE_OPEN_READ_WRITE 会新建并遗留 -shm"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
