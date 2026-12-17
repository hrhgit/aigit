//! Compare the same raw records on disk. The CLI comparison lives in bench/store.py.
use aigit_store::{Database, Durability};
use rusqlite::{Connection, TransactionBehavior, params};
use std::hint::black_box;
use std::io;
use std::time::Instant;

const VALUE: [u8; 256] = [42; 256];
const READS: u64 = 1024;

fn measure(op: &str, engine: &str, size: u64, samples: usize, units: u64, mut work: impl FnMut()) {
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        work();
        times.push(start.elapsed().as_secs_f64() * 1e6 / units as f64);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{op},{engine},{size},{samples},{:.3},{:.3},{:.3}",
        times.iter().sum::<f64>() / samples as f64,
        times[samples / 2],
        times[(95 * samples).div_ceil(100) - 1]
    );
}

fn insert_native(db: &Database, start: u64, count: u64, durability: Durability) {
    db.write(durability, |tx| -> io::Result<()> {
        for i in start..start + count {
            tx.put(i.to_be_bytes().to_vec(), VALUE.to_vec());
        }
        Ok(())
    })
    .unwrap();
}

fn insert_sql(db: &mut Connection, start: u64, count: u64) {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    {
        let mut put = tx
            .prepare_cached("INSERT INTO kv(k,v) VALUES(?1,?2)")
            .unwrap();
        for i in start..start + count {
            put.execute(params![i.to_be_bytes(), VALUE]).unwrap();
        }
    }
    tx.commit().unwrap();
}

fn run(size: u64) {
    let tmp = tempfile::tempdir().unwrap();
    let native = Database::open(&tmp.path().join("native"), true).unwrap();
    let mut sql = Connection::open(tmp.path().join("sqlite")).unwrap();
    sql.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA wal_autocheckpoint=512;
         CREATE TABLE kv(k BLOB PRIMARY KEY, v BLOB NOT NULL) WITHOUT ROWID;",
    )
    .unwrap();
    for start in (0..size).step_by(1024) {
        insert_native(&native, start, 1024, Durability::Buffered);
        insert_sql(&mut sql, start, 1024);
    }
    sql.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    native
        .write(Durability::Sync, |tx| -> io::Result<()> {
            tx.put(0u64.to_be_bytes().to_vec(), VALUE.to_vec());
            Ok(())
        })
        .unwrap();

    // A fixed permutation of power-of-two key spaces, in one read snapshot.
    let keys: Vec<_> = (0..READS)
        .map(|i| ((i * 40503) % size).to_be_bytes())
        .collect();
    let lookup = "SELECT v FROM kv WHERE k = ?1";
    for key in &keys {
        let v = sql
            .prepare_cached(lookup)
            .unwrap()
            .query_row([key], |row| row.get::<_, Vec<u8>>(0))
            .unwrap();
        assert_eq!(v, native.get(key).unwrap().unwrap());
    }
    measure("get", "native", size, 128, READS, || {
        native
            .read(|db| -> io::Result<()> {
                for key in &keys {
                    black_box(db.get(key)?.unwrap());
                }
                Ok(())
            })
            .unwrap()
    });
    measure("get", "sqlite", size, 128, READS, || {
        let tx = sql.transaction().unwrap();
        let mut query = tx.prepare_cached(lookup).unwrap();
        for key in &keys {
            black_box(
                query
                    .query_row([key], |row| row.get::<_, Vec<u8>>(0))
                    .unwrap(),
            );
        }
        drop(query);
        tx.commit().unwrap();
    });

    let mut next = size;
    for (name, count, samples, durability) in [
        ("put", 1, 2000, Durability::Buffered),
        ("put128", 128, 128, Durability::Buffered),
        ("sync", 1, 64, Durability::Sync),
        ("sync128", 128, 64, Durability::Sync),
    ] {
        if name == "sync" {
            sql.execute_batch("PRAGMA synchronous=FULL").unwrap();
        }
        let mut key = next;
        measure(name, "native", size, samples, 1, || {
            insert_native(&native, key, count, durability);
            key += count;
        });
        measure(name, "sqlite", size, samples, 1, || {
            insert_sql(&mut sql, next, count);
            next += count;
        });
        assert_eq!(next, key);
        let last = (next - 1).to_be_bytes();
        assert_eq!(native.get(&last).unwrap().unwrap(), VALUE);
        assert_eq!(
            sql.query_row(lookup, [last], |row| row.get::<_, Vec<u8>>(0))
                .unwrap(),
            VALUE
        );
    }
}

fn main() {
    println!("op,engine,initial_rows,samples,mean_us,p50_us,p95_us");
    for size in [4096, 65536] {
        run(size);
    }
}
