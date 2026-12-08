//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! git objects and refs are the facts; SQLite holds what git cannot (order,
//! queue, events) and can always be checked against the history of main.
use crate::error::{Error, Result, err};
use crate::git::{Git, Logged, is_id, trailers};
use crate::queue;
use rusqlite::config::DbConfig;
use rusqlite::types::FromSql;
use rusqlite::{
    Connection, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type ChangedCache = HashMap<(String, String), Vec<(String, bool)>>;

pub struct Store {
    pub git: Git,
    pub dir: PathBuf,
    pub db: Connection,
    refresh_errors: RefCell<Vec<Error>>,
    /// What this process found main was put back from (`dropped.rs`), for
    /// the command to tell whoever runs it.
    dropped: RefCell<Vec<Value>>,
    /// The events up to this sequence number are to be made durable once
    /// the write under way has committed: its answer leaves the center
    /// (`hand_out`).
    hand_out_pending: Cell<i64>,
    /// The merge-rules fingerprint last verified against `meta.merge_rules`
    /// (`merges.rs`). Compared against the active fingerprint so `git.rest()`
    /// automatically re-checks if rules changed during a long wait.
    pub(crate) rules_checked: RefCell<Option<String>>,
    /// Immutable center machine UUID (`meta.machine`), cached for this process.
    machine_id: OnceCell<String>,
    /// In-memory L1 cache for `Store::changed`, checked before SQLite `diffs`.
    diffs: RefCell<ChangedCache>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror.rs` there).
    pub main_branch: String,
}

/// Main. A ref of the center's own and not a branch: git cannot check it
/// out as one, so it never moves under anybody's files. In git commands it
/// can be written `aigit/main`.
pub const MAIN: &str = "refs/aigit/main";

/// Raised only for a change an older program must not read; then the
/// steps in `migrate.rs` go.
const FORMAT: &str = "1";

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS changes(
  id TEXT PRIMARY KEY, title TEXT NOT NULL, name TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'open', created INTEGER NOT NULL,
  closed INTEGER, close_reason TEXT);
CREATE INDEX IF NOT EXISTS changes_state ON changes(state);
CREATE TABLE IF NOT EXISTS versions(
  commit_sha TEXT PRIMARY KEY, change_id TEXT NOT NULL, seq INTEGER NOT NULL,
  tree TEXT NOT NULL, base TEXT NOT NULL, name TEXT NOT NULL, email TEXT NOT NULL,
  title TEXT NOT NULL, labels TEXT NOT NULL, created INTEGER NOT NULL,
  machine TEXT, machine_id TEXT, agent TEXT,
  UNIQUE(change_id, seq));
CREATE TABLE IF NOT EXISTS landings(
  main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  created INTEGER NOT NULL, name TEXT, email TEXT, machine TEXT, machine_id TEXT, agent TEXT);
CREATE INDEX IF NOT EXISTS landings_change ON landings(change_id);
CREATE TABLE IF NOT EXISTS reverted(
  landing TEXT PRIMARY KEY, main_commit TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reverts(entry INTEGER PRIMARY KEY, landing TEXT NOT NULL, who TEXT);
CREATE INDEX IF NOT EXISTS reverts_landing ON reverts(landing);
CREATE TABLE IF NOT EXISTS rollbacks(entry INTEGER PRIMARY KEY, target TEXT NOT NULL, upto TEXT NOT NULL, who TEXT);
CREATE TABLE IF NOT EXISTS dropped(
  landing TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  paths TEXT NOT NULL, main TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS events(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, time INTEGER NOT NULL, kind TEXT NOT NULL,
  change_id TEXT, data TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS events_change ON events(change_id, seq);
CREATE TABLE IF NOT EXISTS conflicts(
  a TEXT NOT NULL, b TEXT NOT NULL, a_version TEXT NOT NULL, b_version TEXT NOT NULL,
  paths TEXT NOT NULL, since INTEGER NOT NULL, PRIMARY KEY(a, b));
CREATE INDEX IF NOT EXISTS conflicts_b ON conflicts(b);
CREATE TABLE IF NOT EXISTS queue(
  id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
  message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
  attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL,
  files INTEGER, alarmed INTEGER, request_id TEXT);
CREATE INDEX IF NOT EXISTS queue_state ON queue(state, id);
CREATE INDEX IF NOT EXISTS queue_change ON queue(change_id, id);
CREATE INDEX IF NOT EXISTS queue_candidate ON queue(candidate) WHERE candidate IS NOT NULL;
CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, digest TEXT NOT NULL, response TEXT NOT NULL, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS merges(
  base TEXT NOT NULL, ours TEXT NOT NULL, theirs TEXT NOT NULL, tree TEXT NOT NULL,
  conflicts TEXT NOT NULL, time INTEGER NOT NULL, PRIMARY KEY(base, ours, theirs));
CREATE TABLE IF NOT EXISTS origins(change_id TEXT PRIMARY KEY, dir TEXT NOT NULL, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS stale(id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS diffs(
  a TEXT NOT NULL, b TEXT NOT NULL, paths TEXT NOT NULL, links TEXT NOT NULL,
  time INTEGER NOT NULL, PRIMARY KEY(a, b));
CREATE INDEX IF NOT EXISTS merges_time ON merges(time);
CREATE INDEX IF NOT EXISTS diffs_time ON diffs(time);
CREATE INDEX IF NOT EXISTS requests_time ON requests(time);
";

/// What `SCHEMA` and the migration steps (`migrate.rs`) together are, in the
/// 31 bits SQLite keeps for it (`user_version`).
pub(crate) fn schema_mark() -> i64 {
    let h = fnv_more(fnv(SCHEMA.as_bytes()), b"\0");
    let h = crate::migrate::hash_steps(h);
    (h & 0x7fff_ffff) as i64
}

/// FNV-1a: a stable hash, the same in every build.
pub(crate) fn fnv(bytes: &[u8]) -> u64 {
    fnv_more(0xcbf2_9ce4_8422_2325u64, bytes)
}

/// Continue an FNV-1a hash with more bytes.
pub(crate) fn fnv_more(h: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(h, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// A column of JSON text, as the value it writes (`null` when it is none).
pub(crate) fn parsed(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

/// A row read as a tuple of its columns (`(A,)` for one).
pub trait Tuple: for<'r> TryFrom<&'r Row<'r>, Error = rusqlite::Error> {}
impl<T> Tuple for T where T: for<'r> TryFrom<&'r Row<'r>, Error = rusqlite::Error> {}

/// The first row `sql` gives, if it gives one.
pub fn row<T: Tuple>(db: &Connection, sql: &str, p: impl Params) -> Result<Option<T>> {
    Ok(db
        .prepare_cached(sql)?
        .query_row(p, |r| T::try_from(r))
        .optional()?)
}

/// The first column of the first row `sql` gives, if it gives one.
pub fn one<T: FromSql>(db: &Connection, sql: &str, p: impl Params) -> Result<Option<T>> {
    Ok(row::<(T,)>(db, sql, p)?.map(|(v,)| v))
}

/// Every row `sql` gives.
pub fn rows<T: Tuple>(db: &Connection, sql: &str, p: impl Params) -> Result<Vec<T>> {
    let mut stmt = db.prepare_cached(sql)?;
    let rows = stmt.query_map(p, |r| T::try_from(r))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The first column of every row `sql` gives.
pub fn column<T: FromSql>(db: &Connection, sql: &str, p: impl Params) -> Result<Vec<T>> {
    Ok(rows::<(T,)>(db, sql, p)?
        .into_iter()
        .map(|(v,)| v)
        .collect())
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Append one event inside a write transaction. Returns its sequence number.
/// Every event about a change carries `who` in `data` (using the version named
/// in `data.version`, or the change's latest version).
pub fn event(db: &Connection, kind: &str, change: Option<&str>, mut data: Value) -> Result<i64> {
    let change = change.filter(|c| !c.is_empty());
    if let Some(change) = change
        && let Some(map) = data.as_object_mut()
        && !map.contains_key("who")
    {
        let version = map
            .get("version")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());
        let who = match version {
            Some(v) => match crate::names::version_who(db, v)? {
                Some(w) => Some(w),
                None => crate::names::change_who(db, change)?,
            },
            None => crate::names::change_who(db, change)?,
        };
        map.insert(
            "who".to_string(),
            who.map(|w| w.to_json()).unwrap_or(Value::Null),
        );
    }
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, ?2, ?3, ?4)",
        params![now(), kind, change, data.to_string()],
    )?;
    Ok(db.last_insert_rowid())
}

pub fn meta_get(db: &Connection, key: &str) -> Result<Option<String>> {
    one(db, "SELECT value FROM meta WHERE key=?1", [key])
}

pub fn meta_set(db: &Connection, key: &str, value: &str) -> Result<()> {
    let sql = "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2";
    db.prepare_cached(sql)?.execute([key, value])?;
    Ok(())
}

/// Set a value where there is none yet. Says whether it did.
pub fn meta_new(db: &Connection, key: &str, value: &str) -> Result<bool> {
    let sql = "INSERT OR IGNORE INTO meta(key, value) VALUES(?1, ?2)";
    Ok(db.execute(sql, [key, value])? > 0)
}

/// Inside `record`: `commit` on main takes `landing` back out. `false`: what
/// it names is not a landing here, or one taken back already, and it counts
/// as a commit from outside.
///
/// The change was done because that landing was in main; it is not any more,
/// so the change is open again. One closed for another reason stays closed.
fn taken_back(
    db: &Connection,
    commit: &str,
    landing: &str,
    undone: &HashSet<String>,
) -> Result<bool> {
    let sql = "SELECT change_id, version FROM landings WHERE main_commit=?1";
    let Some((change, version)) = row::<(String, String)>(db, sql, [landing])? else {
        return Ok(false);
    };
    landed_candidate(db, commit)?;
    let added = db.execute(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
        params![landing, commit, now()],
    )?;
    if added == 0 {
        return Ok(false);
    }
    // Requests to take it back that are still to be carried out are done.
    let asked = column(db, "SELECT entry FROM reverts WHERE landing=?1", [landing])?;
    queue::shift_all(db, &asked, queue::IN_LINE, queue::To::Landed)?;
    if undone.contains(landing) {
        return Ok(true);
    }
    let reopened = db.execute(
        "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
         WHERE id=?1 AND state='closed' AND close_reason='landed'",
        [&change],
    )? > 0;
    let who = match crate::names::landing_who(db, landing)? {
        Some(w) => Some(w),
        None => crate::names::change_who(db, &change)?,
    };
    let data = json!({
        "landing": landing, "version": version, "main": commit, "reopened": reopened,
        "who": who.map(|w| w.to_json()),
    });
    event(db, "reverted", Some(&change), data)?;
    Ok(true)
}

/// The entry whose candidate `commit` is has landed, whatever its state
/// says: it may have been canceled a moment too late.
fn landed_candidate(db: &Connection, commit: &str) -> Result<()> {
    let made = column(db, "SELECT id FROM queue WHERE candidate=?1", [commit])?;
    queue::shift_all(db, &made, queue::NOT_LANDED, queue::To::Landed)?;
    Ok(())
}

/// Inside a write transaction that makes the recorded conflicts out of date:
/// note that they have to be worked out again, for one change or (with an
/// empty id) for all. The note stays until that has been done, so a process
/// that dies in between leaves the work to whoever comes next.
pub fn mark_stale(db: &Connection, change: &str) -> Result<()> {
    db.execute("INSERT INTO stale(change_id) VALUES(?1)", [change])?;
    Ok(())
}

/// A directory as git printed it. Paths travel as text here, so one that text
/// cannot carry (a line break in it, or bytes that are not UTF-8) is refused
/// rather than half understood.
pub fn usable_dir(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text);
    if text.contains('\n') || (text.contains('\u{FFFD}') && !path.is_dir()) {
        let shown = text.escape_debug();
        let text = format!("aigit 现在不支持这样的路径（带换行，或者不是 UTF-8）：{shown}");
        return err("path", text);
    }
    Ok(path)
}

/// A file to take a lock on, made if missing; not taken yet.
pub fn lock_at(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.create(true).write(true).truncate(false).open(path)
}

/// Take a lock if it is free. `false`: someone else holds it.
pub fn try_take(lock: &std::fs::File) -> Result<bool> {
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Test hook: exit abruptly at a named point when `AIGIT_FAILPOINT` names it.
pub fn failpoint(name: &str) {
    if std::env::var("AIGIT_FAILPOINT").is_ok_and(|v| v == name) {
        std::process::exit(86);
    }
}

/// Test hook: stop at a named point until the test says go, so that it can
/// put something of its own between two steps. `AIGIT_TEST_PAUSE` is
/// `<point>=<directory>`: the file `reached` appears there, and `go` is waited
/// for (and taken away, so the same point stops again next time).
pub fn test_pause(point: &str) {
    let Ok(spec) = std::env::var("AIGIT_TEST_PAUSE") else {
        return;
    };
    let Some((name, dir)) = spec.split_once('=') else {
        return;
    };
    if name != point {
        return;
    }
    let dir = Path::new(dir);
    let _ = std::fs::write(dir.join("reached"), "");
    let until = Instant::now() + Duration::from_secs(30);
    while std::fs::remove_file(dir.join("go")).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Main as it is, next to what was recorded of it.
#[derive(Default)]
struct Seen {
    main: String,
    /// The main that was recorded last.
    last: Option<String>,
    /// Main does not continue from `last`: it was reset or rewritten.
    rewritten: bool,
    /// The commits to read: the new ones, or after a rewrite all of them.
    commits: Vec<Logged>,
    /// After a rewrite: the landings main no longer has, and the open
    /// changes that have taken them in.
    lost: Vec<crate::dropped::Lost>,
    carriers: Vec<Value>,
    /// Previously dropped landings now resolved (back in main or GC'd).
    resolved_dropped: Vec<String>,
}

/// Main was found missing: it starts where `branch` is. Git is asked to make
/// the ref only if there is none: of two programs that both find none, one
/// starts it and the other finds it started. (Made without that check, the
/// second could put main back from where a landing had just taken it.)
fn start_main(git: &Git, branch: &str) -> Result<String> {
    test_pause("start_main");
    let Some(tip) = git.ref_commit(&format!("refs/heads/{branch}"))? else {
        // Started by someone else meanwhile, and the branch gone since.
        if let Some(main) = git.ref_commit(MAIN)? {
            return Ok(main);
        }
        let text = format!("主干 {MAIN} 不存在，也没有分支 {branch} 可以让它从那里开始");
        return err("no_main", text);
    };
    let none = "0".repeat(tip.len());
    let made = git.exec(&["update-ref", "--no-deref", MAIN, &tip, &none], &[], None)?;
    // Not made: someone else has just started it, or git could not.
    match git.ref_commit(MAIN)? {
        Some(main) => Ok(main),
        None => {
            let e = Error::new("no_main", format!("没能建立主干 {MAIN}"));
            Err(e.with(json!({"detail": made.stderr.trim()})))
        }
    }
}

impl Store {
    /// The shared git directory of the repository that contains `start`.
    pub fn common_dir(start: &Path) -> Result<PathBuf> {
        Store::common_of(&Git::around(start), start)
    }

    fn common_of(git: &Git, start: &Path) -> Result<PathBuf> {
        if let Some(found) = git.locate() {
            return usable_dir(&found.common);
        }
        let out = git.exec(
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            &[],
            None,
        )?;
        if out.code != 0 {
            return err("not_a_repo", format!("{} 不在 git 仓库里", start.display()));
        }
        usable_dir(out.stdout.trim_end_matches(['\n', '\r']))
    }

    /// Create the data directory, and say which branch main starts from:
    /// `main`, or what was set before, or the branch the directory `from`
    /// is on. Safe to run again: a center that exists is not changed.
    pub fn init(common: &Path, from: &Path, main: Option<&str>) -> Result<Store> {
        let git = Git::new(common);
        let dir = common.join("aigit");
        let set = git.config("aigit.main")?;
        let branch = if git.ref_commit(MAIN)?.is_some() {
            let branch = set.unwrap_or_else(|| "main".to_string());
            if main.is_some_and(|asked| asked != branch) {
                let text = format!(
                    "这个仓库的中心已经建好，主干是从分支 {branch} 开始的；--main 只在建中心时用"
                );
                return err("exists", text);
            }
            branch
        } else {
            // The whole name, not the short one: with a tag of the same
            // name about, git shortens `refs/heads/main` to `heads/main`.
            let head = git
                .at(from)
                .exec(&["symbolic-ref", "--quiet", "HEAD"], &[], None)?;
            let on = head.stdout.trim().strip_prefix("refs/heads/");
            let on = on.filter(|_| head.code == 0).map(str::to_string);
            let Some(branch) = main.map(str::to_string).or(set).or(on.clone()) else {
                let text = "这个目录的 HEAD 不在分支上：用 --main <分支> 说主干从哪个分支开始";
                return err("no_branch", text);
            };
            if git.ref_commit("refs/heads/aigit/main")?.is_some() {
                let text = "已经有一个叫 aigit/main 的分支，它和主干 aigit/main 在 git 里重名。先给它改个名字";
                return err("name", text);
            }
            let branch_ref = format!("refs/heads/{branch}");
            if git.ref_commit(&branch_ref)?.is_none() {
                if on.as_deref() != Some(branch.as_str()) {
                    return err("no_branch", format!("没有分支 {branch}"));
                }
                // HEAD is on it and it has no commit: a new repository. The
                // branch starts from an empty commit, made only if there is
                // still none: a first commit made at this moment stays.
                let tree = git.run_env(&["mktree"], &[], Some(""))?;
                let first = git.commit_tree(&tree, &[], "init\n", &git.ident(), now())?;
                let none = "0".repeat(first.len());
                let make = ["update-ref", "--no-deref", &branch_ref, &first, &none];
                git.exec(&make, &[], None)?;
            }
            git.run(&["config", "aigit.main", &branch])?;
            branch
        };
        std::fs::create_dir_all(dir.join("hooks"))?;
        let db = connect(&dir)?;
        db.execute_batch(SCHEMA)?;
        crate::migrate::columns(&db)?;
        db.execute_batch(&format!("PRAGMA user_version={}", schema_mark()))?;
        meta_new(&db, "format", FORMAT)?;
        let store = Store::with(git, dir, db, branch);
        store.machine_id()?;
        store.reconcile()?; // main starts here, where the branch is
        Ok(store)
    }

    fn with(git: Git, dir: PathBuf, db: Connection, main_branch: String) -> Store {
        Store {
            git,
            dir,
            db,
            refresh_errors: RefCell::default(),
            dropped: RefCell::default(),
            hand_out_pending: Cell::default(),
            rules_checked: RefCell::default(),
            machine_id: OnceCell::new(),
            diffs: RefCell::default(),
            main_branch,
        }
    }

    pub fn open(common: &Path) -> Result<Store> {
        Store::open_with(Git::new(common))
    }

    fn open_with(git: Git) -> Result<Store> {
        let dir = git.common.join("aigit");
        if !dir.join("state.db").is_file() {
            return err(
                "not_initialized",
                "这个仓库还没有 aigit 中心，先运行 aigit init",
            );
        }
        let db = connect(&dir)?;
        let format = meta_get(&db, "format")?;
        if format.as_deref() != Some(FORMAT) {
            let text = format!("数据目录的格式是 {format:?}，这个程序只认 {FORMAT}");
            return err("format", text);
        }
        // A table that only remembers answers may be newer than this center.
        // Looked at only when the center was last brought up to another
        // `SCHEMA` than this one: reading all of it is most of an open.
        let mark: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if mark != schema_mark() {
            db.execute_batch(SCHEMA)?;
            crate::migrate::columns(&db)?;
            db.execute_batch(&format!("PRAGMA user_version={}", schema_mark()))?;
        }
        let main_branch = git.config("aigit.main")?.unwrap_or_else(|| "main".into());
        Ok(Store::with(git, dir, db, main_branch))
    }

    /// Open the center of the repository that contains `start`.
    /// What was found and opened on the way is kept for the work tree's
    /// questions (`Git::found_at`).
    pub fn discover(start: &Path) -> Result<Store> {
        let around = Git::around(start);
        let common = Store::common_of(&around, start)?;
        Store::open_with(around.found_at(&common))
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        meta_get(&self.db, key)
    }

    /// Every value whose key starts with `prefix`, with its key.
    pub fn metas(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let sql = "SELECT key, value FROM meta WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key";
        rows(&self.db, sql, [prefix])
    }

    /// Make sure the events up to `seq` survive a power cut. Commits are not
    /// each waited onto the disk (`synchronous=NORMAL`: as with git, the last
    /// moments before a power cut may be lost). Sequence numbers that leave
    /// the center must not be, or they would be given again to other events
    /// and whoever kept count would pass those by. One wait covers many.
    pub fn durable_to(&self, seq: i64) -> Result<()> {
        self.durable("events_durable", seq)
    }

    /// The events up to this sequence number are on the disk.
    pub fn durable_events(&self) -> Result<i64> {
        self.durable_at("events_durable")
    }

    fn durable_at(&self, key: &str) -> Result<i64> {
        Ok(meta_get(&self.db, key)?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    /// The answer of the write under way leaves the center, and must not be
    /// lost to a power cut: a queue number handed out would be given again
    /// to the next request, a request said to be canceled could land, a
    /// version said to be put in place of another could come back as the
    /// old one. Every such write says it with an event, so this is the same
    /// line as for events (`events_durable`): everything up to the newest
    /// event, made durable once the outermost write has committed. One wait
    /// covers many, and the events read next need no wait of their own.
    pub fn hand_out(&self, db: &Connection) -> Result<()> {
        let newest: i64 =
            db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
        if self.db.is_autocommit() {
            return self.durable_to(newest);
        }
        self.hand_out_pending
            .set(self.hand_out_pending.get().max(newest));
        Ok(())
    }

    /// Everything written up to now is on the disk, and `key` says up to `seq`.
    fn durable(&self, key: &str, seq: i64) -> Result<()> {
        if seq <= 0 || self.durable_at(key)? >= seq {
            return Ok(());
        }
        // The level of waiting is the connection's, taken at commit: an
        // outer write would commit without it.
        debug_assert!(self.db.is_autocommit(), "durable inside a write");
        // Written only this way, so what it says is on the disk, and so is
        // everything written before it.
        self.db.execute_batch("PRAGMA synchronous=FULL")?;
        let written = self.write(|db| meta_set(db, key, &seq.to_string()));
        self.db.execute_batch("PRAGMA synchronous=NORMAL")?;
        written
    }

    /// Run `f` as one write transaction. Nested writes use savepoints.
    pub fn write<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        if self.db.is_autocommit() {
            let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
            let value = f(&tx).and_then(|value| {
                tx.commit()?;
                Ok(value)
            });
            // Numbers of a write that did not commit were never handed out.
            let pending = self.hand_out_pending.replace(0);
            let value = value?;
            self.durable_to(pending)?;
            return Ok(value);
        }
        // SQLite resolves a repeated savepoint name to the innermost one.
        self.db.execute_batch("SAVEPOINT aigit_write")?;
        let result = f(&self.db).and_then(|value| {
            self.db.execute_batch("RELEASE aigit_write")?;
            Ok(value)
        });
        if result.is_err() {
            let _ = self
                .db
                .execute_batch("ROLLBACK TO aigit_write; RELEASE aigit_write");
        }
        result
    }

    /// A file in the data directory to take a lock on (`File::try_lock`).
    pub(crate) fn lock_file(&self, name: &str) -> Result<std::fs::File> {
        Ok(lock_at(&self.dir.join(name))?)
    }

    pub fn new_id(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?)
    }

    /// This machine's random id (`meta` key `"machine"`), created on first use
    /// and cached in-process (immutable once created).
    /// Shared by `Aigit-Machine` trailers and `publish`'s `dir.machine`.
    pub fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.machine_id.get() {
            return Ok(id.clone());
        }
        let id = match self.meta(crate::names::MACHINE_META)? {
            Some(id) => id,
            None => {
                let id = self.new_id()?;
                self.write(|db| meta_new(db, crate::names::MACHINE_META, &id).map(|_| ()))?;
                self.meta(crate::names::MACHINE_META)?.unwrap_or(id)
            }
        };
        let _ = self.machine_id.set(id.clone());
        Ok(id)
    }

    pub fn config_secs(&self, key: &str, default: u64) -> Duration {
        let set = self.git.config(key).ok().flatten();
        Duration::from_secs(set.and_then(|v| v.parse().ok()).unwrap_or(default))
    }

    /// Bring the database in line with main. This is the only recovery path:
    /// a landing commit names the version it came from, so whatever was
    /// interrupted, reading main tells us what has landed. Returns main.
    ///
    /// Main normally only grows, and only the new commits are read. If it does
    /// not continue from what was seen last (someone reset or rewrote it), all
    /// of its history is read again: a landing that is no longer in main is no
    /// longer a landing.
    pub fn reconcile(&self) -> Result<String> {
        let (main, news) = self.record_main()?;
        if news {
            return self.recorded(main);
        }
        crate::conflict::catch_up(self); // a refresh that was cut short
        Ok(main)
    }

    /// `reconcile` without working out the conflicts: main is recorded, and
    /// when it is newer the conflicts are left owed (the `stale` note the
    /// same write leaves), for whoever comes next. For the queue's runner,
    /// which lands one after another holding its lock and works them out
    /// once the batch is done (`queue::run`). Returns main, and whether it
    /// was newer than what was recorded.
    pub(crate) fn record_main(&self) -> Result<(String, bool)> {
        // Main is read before the database is taken, so that nobody waits
        // for git. If someone else records a newer main in between, look
        // again. If that keeps happening, read with the database held:
        // slower for the others, but nobody gets in between, so it ends.
        let tries = if std::env::var_os("AIGIT_TEST_HELD").is_some() {
            0 // test hook: read with the database held straight away
        } else {
            4
        };
        for _ in 0..tries {
            let seen = self.look(true)?;
            if seen.last.as_deref() == Some(seen.main.as_str()) {
                return Ok((seen.main, false));
            }
            if self.write(|db| self.record(db, &seen))? {
                failpoint("after_main");
                return Ok((seen.main, true));
            }
        }
        let (main, news) = self.write(|db| {
            // Skip external `dropped::resolved` merges while holding the global
            // SQLite write lock; `dropped::carried` still checks `main_tree` and
            // the next non-contended `reconcile` prunes resolved rows.
            let seen = self.look(false)?;
            let news = seen.last.as_deref() != Some(seen.main.as_str());
            if news {
                self.record(db, &seen)?;
            }
            Ok((seen.main, news))
        })?;
        if news {
            failpoint("after_main");
        }
        Ok((main, news))
    }

    fn look(&self, check_resolved: bool) -> Result<Seen> {
        // What was recorded is read first and main last. The other way
        // round, a main recorded by someone else in between would be newer
        // than the main read: main would seem to have been put back, and what
        // has landed since would be read again as landing anew.
        let last = self.meta("last_main")?;
        test_pause("main_read");
        let main = match self.git.ref_commit(MAIN)? {
            Some(main) => main,
            // Start `refs/aigit/main` from `main_branch`: used on `init`, manual
            // deletion recovery (`not-doing.md`), and transitional compat for
            // pre-`refs/aigit/main` centers (drop that compat rationale when
            // `FORMAT` is next raised).
            None => start_main(&self.git, &self.main_branch)?,
        };
        let mut seen = Seen {
            main,
            last,
            ..Seen::default()
        };
        let Some(last) = seen.last.clone().filter(|l| *l != seen.main) else {
            return Ok(seen);
        };
        if self.git.rev(&last)?.is_some() {
            seen.commits = self.git.log_first_parent(Some(&last), &seen.main)?;
        }
        // Main continues from what was seen last when that commit is the
        // first parent of the oldest new one. Being reachable some other way
        // (as the second parent of a merge) is not that: landings are the
        // commits on the first-parent line, in the order they have there.
        let continues = seen
            .commits
            .first()
            .is_some_and(|c| c.parent.as_deref() == Some(last.as_str()));
        if !continues {
            seen.rewritten = true;
            seen.commits = self.git.log_first_parent(None, &seen.main)?;
            seen.lost = crate::dropped::find(self, &seen.commits, &seen.main)?;
            seen.carriers = crate::dropped::carriers(self, &seen.lost, &seen.main)?;
        }
        if check_resolved {
            seen.resolved_dropped = crate::dropped::resolved(self, &seen.main)?;
        }
        Ok(seen)
    }

    /// Inside a write transaction: record what `look` saw. `false`: someone
    /// else has recorded something since, and nothing is written.
    fn record(&self, db: &Connection, seen: &Seen) -> Result<bool> {
        if meta_get(db, "last_main")? != seen.last {
            return Ok(false);
        }
        let mut external = 0;
        let mut known: HashSet<(String, String)> = HashSet::new(); // landings already announced
        let mut undone = HashSet::new(); // and landings taken back
        if seen.rewritten {
            known = rows(db, "SELECT change_id, version FROM landings", [])?
                .into_iter()
                .collect();
            undone = column(db, "SELECT landing FROM reverted", [])?
                .into_iter()
                .collect();
            db.execute("DELETE FROM landings", [])?;
            db.execute("DELETE FROM reverted", [])?;
        }
        // Landings taken back by a commit read here. One of them read again
        // (main read anew after a rewrite) is not what was asked for since by
        // a request for the same version: that is not in main.
        let taken: HashSet<String> = seen
            .commits
            .iter()
            .flat_map(|c| trailers(&c.message, "Aigit-Revert"))
            .collect();
        for c in &seen.commits {
            // Main put back to an earlier commit (`queue/rollback.rs`): one commit
            // takes back every landing it names.
            let rollback = !trailers(&c.message, crate::rollback::TRAILER).is_empty();
            if rollback {
                landed_candidate(db, &c.id)?;
            }
            let reverts = trailers(&c.message, "Aigit-Revert");
            if rollback || !reverts.is_empty() {
                let mut any = false;
                for landing in &reverts {
                    any |= taken_back(db, &c.id, landing, &undone)?;
                }
                if !any && !rollback {
                    external += 1;
                }
                continue;
            }
            let change = trailers(&c.message, "Aigit-Change").pop();
            let version = trailers(&c.message, "Aigit-Version").pop();
            let (Some(change), Some(version)) = (change, version) else {
                external += 1;
                continue;
            };
            let who = crate::names::from_commit(&c.author, &c.message);
            let added = db.execute(
                "INSERT OR IGNORE INTO landings(main_commit, change_id, version, created, name, email, machine, machine_id, agent)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![c.id, change, version, now(), who.name, who.email, who.machine, who.machine_id, who.agent],
            )?;
            if added > 0 {
                // Back in main: no longer one it was put back from.
                db.execute("DELETE FROM dropped WHERE landing=?1", [&c.id])?;
                landed_candidate(db, &c.id)?;
                // So has one asking for the same version, landed some other way.
                if !taken.contains(&c.id) {
                    let asked = column(
                        db,
                        "SELECT id FROM queue WHERE change_id=?1 AND version=?2
                         AND id NOT IN (SELECT entry FROM reverts)",
                        [&change, &version],
                    )?;
                    queue::shift_all(db, &asked, queue::IN_LINE, queue::To::Landed)?;
                }
                if !known.contains(&(change.clone(), version.clone())) {
                    let data = json!({"version": version, "main": c.id, "who": who.to_json()});
                    event(db, "landed", Some(&change), data)?;
                }
            }
        }
        if seen.last.is_some() {
            // Not counted when main was read anew.
            let external = (!seen.rewritten).then_some(external);
            let data = json!({"from": seen.last, "to": seen.main, "external": external, "rewritten": seen.rewritten});
            event(db, "main_advanced", None, data)?;
        }
        for landing in &seen.resolved_dropped {
            db.execute("DELETE FROM dropped WHERE landing=?1", [landing])?;
        }
        db.execute(
            "DELETE FROM dropped WHERE created < ?1",
            [now() - 30 * 86400],
        )?;
        if let Some(said) = crate::dropped::record(
            db,
            &seen.lost,
            &seen.carriers,
            seen.last.as_deref(),
            &seen.main,
        )? {
            self.dropped.borrow_mut().push(said);
        }
        db.execute("DELETE FROM merges WHERE time < ?1", [now() - 2 * 86400])?;
        db.execute("DELETE FROM diffs WHERE time < ?1", [now() - 2 * 86400])?;
        meta_set(db, "last_main", &seen.main)?;
        mark_stale(db, "")?;
        Ok(true)
    }

    /// Record an advisory conflict-refresh failure so the caller can report it
    /// without rolling back the committed main/version update.
    pub(crate) fn note_refresh_error(&self, error: Error) {
        self.refresh_errors.borrow_mut().push(error);
    }

    /// A newer main was recorded: the conflicts have to be worked out again.
    /// A failure is noted for the caller to report (`take_refresh_errors`).
    pub(crate) fn recorded(&self, main: String) -> Result<String> {
        if let Err(error) = crate::conflict::refresh(self, None) {
            // The transaction that recorded main already left an all-changes
            // stale note. The refresh only clears it when its results commit.
            self.note_refresh_error(error);
        }
        Ok(main)
    }

    /// Advisory failures after main was recorded, for the caller to report.
    pub fn take_refresh_errors(&self) -> Vec<Error> {
        self.refresh_errors.take()
    }

    /// The `landings_dropped` events this process recorded: main was found
    /// put back with git from landings that others may bring back.
    pub fn take_dropped(&self) -> Vec<Value> {
        self.dropped.take()
    }

    /// What differs between two trees, remembered like merges are: each
    /// path, and whether it is a submodule pointer on either side. Every
    /// conflict check wants this for every open change.
    pub fn changed(&self, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
        if a == b || !(is_id(a) && is_id(b)) {
            return self.git.changed(a, b);
        }
        let key = (a.to_string(), b.to_string());
        if let Some(cached) = self.diffs.borrow().get(&key) {
            return Ok(cached.clone());
        }
        if let Some(found) = self.git.cached_changed(a, b) {
            self.remember_diff(key, found.clone());
            return Ok(found);
        }
        let sql = "SELECT paths, links FROM diffs WHERE a=?1 AND b=?2";
        if let Some((paths, links)) = row::<(String, String)>(&self.db, sql, [a, b])? {
            let paths: Vec<String> = serde_json::from_str(&paths)?;
            let links: HashSet<String> = serde_json::from_str(&links)?;
            let found: Vec<(String, bool)> = paths
                .into_iter()
                .map(|p| {
                    let link = links.contains(&p);
                    (p, link)
                })
                .collect();
            self.remember_diff(key, found.clone());
            return Ok(found);
        }
        let found = self.git.changed(a, b)?;
        let paths: Vec<&str> = found.iter().map(|(p, _)| p.as_str()).collect();
        let links: Vec<&str> = found.iter().filter(|f| f.1).map(|f| f.0.as_str()).collect();
        let (paths, links) = (json!(paths).to_string(), json!(links).to_string());
        self.db
            .prepare_cached(
                "INSERT OR IGNORE INTO diffs(a, b, paths, links, time) VALUES(?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![a, b, paths, links, now()])?;
        self.remember_diff(key, found.clone());
        Ok(found)
    }

    fn remember_diff(&self, key: (String, String), found: Vec<(String, bool)>) {
        let mut cache = self.diffs.borrow_mut();
        if cache.len() >= 10_000 {
            cache.clear();
        }
        cache.insert(key, found);
    }

    /// Paths that differ between two trees.
    pub fn changed_paths(&self, a: &str, b: &str) -> Result<Vec<String>> {
        Ok(self.changed(a, b)?.into_iter().map(|(p, _)| p).collect())
    }
}

/// How long SQLite's log may grow before it is folded into the database.
/// A command writes a few pages; a fold waits on the disk twice.
const LOG_PAGES: u32 = 64;

fn connect(dir: &Path) -> Result<Connection> {
    let db = Connection::open(dir.join("state.db"))?;
    db.busy_timeout(Duration::from_secs(60))?;
    // A command asks the same few questions many times over.
    db.set_prepared_statement_cache_capacity(64);
    let _: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    // Every command is a process of its own. The last one out would fold
    // the log into the database and remove it (three waits on the disk), and
    // the next one in would make the log again (two more). The log stays,
    // and is folded in once it holds `LOG_PAGES` pages. Kept short: the
    // first one in reads all of it to know what is in it.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.execute_batch(&format!("PRAGMA wal_autocheckpoint={LOG_PAGES};"))?;
    Ok(db)
}
