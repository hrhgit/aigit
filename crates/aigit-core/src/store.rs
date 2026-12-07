//! The data directory: `<git-common-dir>/aigit`. One per repository.
//!
//! git objects and refs are the facts; SQLite holds what git cannot (order,
//! queue, events) and can always be checked against the history of main.
use crate::error::{Error, Result, err};
use crate::git::{Git, Logged, Merge, is_id, trailers};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct Store {
    pub git: Git,
    pub dir: PathBuf,
    pub db: Connection,
    refresh_errors: RefCell<Vec<Error>>,
    /// What this process found main was put back from (`dropped.rs`), for
    /// the command to tell whoever runs it.
    dropped: RefCell<Vec<Value>>,
    /// The highest queue number handed out by the write under way, to be
    /// made durable once it has committed (`durable_entry`).
    entry_pending: Cell<i64>,
    /// The branch main was started from (`aigit.main`). The kernel reads it
    /// when main is started and never moves it. The command keeps the two
    /// level (`mirror.rs` there).
    pub main_branch: String,
}

/// Main. A ref of the center's own and not a branch: git cannot check it
/// out as one, so it never moves under anybody's files. In git commands it
/// can be written `aigit/main`.
pub const MAIN: &str = "refs/aigit/main";

const FORMAT: &str = "1";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS changes(
  id TEXT PRIMARY KEY, title TEXT NOT NULL, name TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'open', created INTEGER NOT NULL,
  closed INTEGER, close_reason TEXT);
CREATE TABLE IF NOT EXISTS versions(
  commit_sha TEXT PRIMARY KEY, change_id TEXT NOT NULL, seq INTEGER NOT NULL,
  tree TEXT NOT NULL, base TEXT NOT NULL, name TEXT NOT NULL, email TEXT NOT NULL,
  title TEXT NOT NULL, labels TEXT NOT NULL, created INTEGER NOT NULL,
  UNIQUE(change_id, seq));
CREATE TABLE IF NOT EXISTS landings(
  main_commit TEXT PRIMARY KEY, change_id TEXT NOT NULL, version TEXT NOT NULL,
  created INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS landings_change ON landings(change_id);
CREATE TABLE IF NOT EXISTS reverted(
  landing TEXT PRIMARY KEY, main_commit TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reverts(entry INTEGER PRIMARY KEY, landing TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS rollbacks(entry INTEGER PRIMARY KEY, target TEXT NOT NULL, upto TEXT NOT NULL);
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
CREATE TABLE IF NOT EXISTS queue(
  id INTEGER PRIMARY KEY AUTOINCREMENT, change_id TEXT NOT NULL, version TEXT NOT NULL,
  message TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT 'null', candidate TEXT, main_at TEXT,
  attempts INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS queue_state ON queue(state, id);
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

pub(crate) fn ensure_request_digest(db: &Connection) -> Result<()> {
    let has_digest = |db: &Connection| -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('requests') WHERE name='digest')",
            [],
            |r| r.get(0),
        )?)
    };
    if !has_digest(db)? {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        if !has_digest(&tx)? {
            tx.execute(
                "ALTER TABLE requests ADD COLUMN digest TEXT NOT NULL DEFAULT ''",
                [],
            )?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Append one event inside a write transaction. Returns its sequence number.
pub fn event(db: &Connection, kind: &str, change: Option<&str>, data: Value) -> Result<i64> {
    db.execute(
        "INSERT INTO events(time, kind, change_id, data) VALUES(?1, ?2, ?3, ?4)",
        params![now(), kind, change, data.to_string()],
    )?;
    Ok(db.last_insert_rowid())
}

pub fn meta_get(db: &Connection, key: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?)
}

pub fn meta_set(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2",
        [key, value],
    )?;
    Ok(())
}

/// Set a value where there is none yet. Says whether it did.
pub fn meta_new(db: &Connection, key: &str, value: &str) -> Result<bool> {
    let added = db.execute(
        "INSERT OR IGNORE INTO meta(key, value) VALUES(?1, ?2)",
        [key, value],
    )?;
    Ok(added > 0)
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
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT change_id, version FROM landings WHERE main_commit=?1",
            [landing],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((change, version)) = row else {
        return Ok(false);
    };
    db.execute(
        "UPDATE queue SET state='landed', updated=?1 WHERE candidate=?2 AND state<>'landed'",
        params![now(), commit],
    )?;
    let added = db.execute(
        "INSERT OR IGNORE INTO reverted(landing, main_commit, created) VALUES(?1, ?2, ?3)",
        params![landing, commit, now()],
    )?;
    if added == 0 {
        return Ok(false);
    }
    // Requests to take it back that are still to be carried out are done.
    db.execute(
        "UPDATE queue SET state='landed', updated=?1 WHERE state IN ('queued', 'asking', 'waiting')
         AND id IN (SELECT entry FROM reverts WHERE landing=?2)",
        params![now(), landing],
    )?;
    if undone.contains(landing) {
        return Ok(true);
    }
    let reopened = db.execute(
        "UPDATE changes SET state='open', closed=NULL, close_reason=NULL
         WHERE id=?1 AND state='closed' AND close_reason='landed'",
        [&change],
    )? > 0;
    let data =
        json!({"landing": landing, "version": version, "main": commit, "reopened": reopened});
    event(db, "reverted", Some(&change), data)?;
    Ok(true)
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
        return err(
            "path",
            format!(
                "aigit 现在不支持这样的路径（带换行，或者不是 UTF-8）：{}",
                text.escape_debug()
            ),
        );
    }
    Ok(path)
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
        let git = Git::around(start);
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
        if meta_get(&db, "format")?.is_none() {
            meta_set(&db, "format", FORMAT)?;
        }
        let store = Store {
            git,
            dir,
            db,
            refresh_errors: RefCell::new(Vec::new()),
            dropped: RefCell::new(Vec::new()),
            entry_pending: Cell::new(0),
            main_branch: branch,
        };
        store.reconcile()?; // main starts here, where the branch is
        Ok(store)
    }

    pub fn open(common: &Path) -> Result<Store> {
        let dir = common.join("aigit");
        if !dir.join("state.db").is_file() {
            return err(
                "not_initialized",
                "这个仓库还没有 aigit 中心，先运行 aigit init",
            );
        }
        let git = Git::new(common);
        let db = connect(&dir)?;
        match meta_get(&db, "format")?.as_deref() {
            Some(FORMAT) => {}
            other => {
                return err(
                    "format",
                    format!("数据目录的格式是 {other:?}，这个程序只认 {FORMAT}"),
                );
            }
        }
        // A table that only remembers answers may be newer than this center.
        db.execute_batch(SCHEMA)?;
        let main_branch = git
            .config("aigit.main")?
            .unwrap_or_else(|| "main".to_string());
        Ok(Store {
            git,
            dir,
            db,
            refresh_errors: RefCell::new(Vec::new()),
            dropped: RefCell::new(Vec::new()),
            entry_pending: Cell::new(0),
            main_branch,
        })
    }

    /// Open the center of the repository that contains `start`.
    pub fn discover(start: &Path) -> Result<Store> {
        Store::open(&Store::common_dir(start)?)
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        meta_get(&self.db, key)
    }

    /// Every value whose key starts with `prefix`, with its key.
    pub fn metas(&self, prefix: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self.db.prepare(
            "SELECT key, value FROM meta WHERE substr(key, 1, length(?1)) = ?1 ORDER BY key",
        )?;
        let rows = stmt.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Make sure the events up to `seq` survive a power cut. Commits are not
    /// each waited onto the disk (`synchronous=NORMAL`: as with git, the last
    /// moments before a power cut may be lost). Sequence numbers that leave
    /// the center must not be, or they would be given again to other events
    /// and whoever kept count would pass those by. One wait covers many.
    pub fn durable_to(&self, seq: i64) -> Result<()> {
        self.durable("events_durable", seq)
    }

    /// The same for a queue number, which leaves the center in the answer
    /// to whoever asked: an entry lost to a power cut would leave its number
    /// to the next one, and the one told it would be speaking of another.
    /// Inside a write it is done once the outermost write has committed.
    pub fn durable_entry(&self, id: i64) -> Result<()> {
        if self.db.is_autocommit() {
            return self.durable("queue_durable", id);
        }
        self.entry_pending.set(self.entry_pending.get().max(id));
        Ok(())
    }

    /// Everything written up to now is on the disk, and `key` says up to `seq`.
    fn durable(&self, key: &str, seq: i64) -> Result<()> {
        if seq <= 0 {
            return Ok(());
        }
        let done = meta_get(&self.db, key)?.and_then(|v| v.parse::<i64>().ok());
        if done.is_some_and(|done| done >= seq) {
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
            let pending = self.entry_pending.replace(0);
            let value = value?;
            self.durable("queue_durable", pending)?;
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

    pub fn new_id(&self) -> Result<String> {
        Ok(self
            .db
            .query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?)
    }

    pub fn config_secs(&self, key: &str, default: u64) -> Duration {
        let secs = self
            .git
            .config(key)
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default);
        Duration::from_secs(secs)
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
            let seen = self.look()?;
            if seen.last.as_deref() == Some(seen.main.as_str()) {
                crate::conflict::catch_up(self); // a refresh that was cut short
                return Ok(seen.main);
            }
            if self.write(|db| self.record(db, &seen))? {
                return self.recorded(seen.main);
            }
        }
        let (main, news) = self.write(|db| {
            let seen = self.look()?;
            let news = seen.last.as_deref() != Some(seen.main.as_str());
            if news {
                self.record(db, &seen)?;
            }
            Ok((seen.main, news))
        })?;
        if news {
            return self.recorded(main);
        }
        crate::conflict::catch_up(self);
        Ok(main)
    }

    fn look(&self) -> Result<Seen> {
        // What was recorded is read first and main last. The other way
        // round, a main recorded by someone else in between would be newer
        // than the main read: main would seem to have been put back, and what
        // has landed since would be read again as landing anew.
        let last = self.meta("last_main")?;
        test_pause("main_read");
        let main = match self.git.ref_commit(MAIN)? {
            Some(main) => main,
            // A new center, or one made before main had a ref of its own.
            None => start_main(&self.git, &self.main_branch)?,
        };
        let mut seen = Seen {
            main,
            last,
            rewritten: false,
            commits: vec![],
            lost: vec![],
            carriers: vec![],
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
        Ok(seen)
    }

    /// Inside a write transaction: record what `look` saw. `false`: someone
    /// else has recorded something since, and nothing is written.
    fn record(&self, db: &Connection, seen: &Seen) -> Result<bool> {
        if meta_get(db, "last_main")? != seen.last {
            return Ok(false);
        }
        let mut external = 0;
        let mut known = HashSet::new(); // landings already announced
        let mut undone = HashSet::new(); // and landings taken back
        if seen.rewritten {
            let mut stmt = db.prepare("SELECT change_id, version FROM landings")?;
            known = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            let mut stmt = db.prepare("SELECT landing FROM reverted")?;
            undone = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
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
            // Main put back to an earlier commit (`rollback.rs`): one commit
            // takes back every landing it names.
            let rollback = !trailers(&c.message, crate::rollback::TRAILER).is_empty();
            if rollback {
                db.execute(
                    "UPDATE queue SET state='landed', updated=?1 WHERE candidate=?2 AND state<>'landed'",
                    params![now(), c.id],
                )?;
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
            let added = db.execute(
                "INSERT OR IGNORE INTO landings(main_commit, change_id, version, created) VALUES(?1, ?2, ?3, ?4)",
                params![c.id, change, version, now()],
            )?;
            if added > 0 {
                // Back in main: no longer one it was put back from.
                db.execute("DELETE FROM dropped WHERE landing=?1", [&c.id])?;
                // The entry whose candidate this commit is has landed, whatever its
                // state says: it may have been canceled a moment too late.
                db.execute(
                    "UPDATE queue SET state='landed', updated=?1 WHERE state<>'landed' AND candidate=?2",
                    params![now(), c.id],
                )?;
                // So has one asking for the same version, landed some other way.
                if !taken.contains(&c.id) {
                    db.execute(
                        "UPDATE queue SET state='landed', updated=?1 WHERE change_id=?2 AND version=?3
                         AND state IN ('queued', 'asking', 'landing', 'waiting')
                         AND id NOT IN (SELECT entry FROM reverts)",
                        params![now(), change, version],
                    )?;
                }
                if !known.contains(&(change.clone(), version.clone())) {
                    event(
                        db,
                        "landed",
                        Some(&change),
                        json!({"version": version, "main": c.id}),
                    )?;
                }
            }
        }
        if seen.last.is_some() {
            let external = if seen.rewritten {
                Value::Null
            } else {
                json!(external)
            };
            let data = json!({"from": seen.last, "to": seen.main, "external": external, "rewritten": seen.rewritten});
            event(db, "main_advanced", None, data)?;
        }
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

    /// A newer main was recorded: the conflicts have to be worked out again.
    fn recorded(&self, main: String) -> Result<String> {
        failpoint("after_main");
        if let Err(error) = crate::conflict::refresh(self, None) {
            // The transaction that recorded main already left an all-changes
            // stale note. The refresh only clears it when its results commit.
            self.refresh_errors.borrow_mut().push(error);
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

    /// The kernel's single merge, remembered: the same three trees always give the same answer.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        if base == ours || ours == theirs {
            return Ok(Merge {
                tree: theirs.to_string(),
                conflicts: vec![],
            });
        }
        if base == theirs {
            return Ok(Merge {
                tree: ours.to_string(),
                conflicts: vec![],
            });
        }
        let known: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT tree, conflicts FROM merges WHERE base=?1 AND ours=?2 AND theirs=?3",
                [base, ours, theirs],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((tree, conflicts)) = known {
            return Ok(Merge {
                tree,
                conflicts: serde_json::from_str(&conflicts)?,
            });
        }
        let merged = self.git.merge3(base, ours, theirs)?;
        self.db.execute(
            "INSERT OR IGNORE INTO merges(base, ours, theirs, tree, conflicts, time) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![base, ours, theirs, merged.tree, serde_json::to_string(&merged.conflicts)?, now()],
        )?;
        Ok(merged)
    }

    /// What differs between two trees, remembered like merges are: each
    /// path, and whether it is a submodule pointer on either side. Every
    /// conflict check wants this for every open change.
    pub fn changed(&self, a: &str, b: &str) -> Result<Vec<(String, bool)>> {
        if a == b || !(is_id(a) && is_id(b)) {
            return self.git.changed(a, b);
        }
        let known: Option<(String, String)> = self
            .db
            .query_row(
                "SELECT paths, links FROM diffs WHERE a=?1 AND b=?2",
                [a, b],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((paths, links)) = known {
            let paths: Vec<String> = serde_json::from_str(&paths)?;
            let links: HashSet<String> = serde_json::from_str(&links)?;
            return Ok(paths
                .into_iter()
                .map(|p| {
                    let link = links.contains(&p);
                    (p, link)
                })
                .collect());
        }
        let found = self.git.changed(a, b)?;
        let paths: Vec<&str> = found.iter().map(|(p, _)| p.as_str()).collect();
        let links: Vec<&str> = found
            .iter()
            .filter_map(|(p, link)| link.then_some(p.as_str()))
            .collect();
        self.db.execute(
            "INSERT OR IGNORE INTO diffs(a, b, paths, links, time) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![
                a,
                b,
                serde_json::to_string(&paths)?,
                serde_json::to_string(&links)?,
                now()
            ],
        )?;
        Ok(found)
    }

    /// Paths that differ between two trees.
    pub fn changed_paths(&self, a: &str, b: &str) -> Result<Vec<String>> {
        Ok(self.changed(a, b)?.into_iter().map(|(p, _)| p).collect())
    }
}

fn connect(dir: &Path) -> Result<Connection> {
    let db = Connection::open(dir.join("state.db"))?;
    db.busy_timeout(Duration::from_secs(60))?;
    let _: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA synchronous=NORMAL;")?;
    Ok(db)
}
