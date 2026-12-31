//! Replay the Lean journal model against the Native store. Power cuts are
//! controlled header images, not claims about physical disk write ordering.
use aigit_store::{Database, Durability};
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const GOLDEN: &str = include_str!("../../../formal/store-golden.json");
const HEADER: u64 = 4096;
const END: u64 = 8;
const DURABLE: u64 = 16;

fn read_word(path: &Path, offset: u64) -> io::Result<u64> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(u64::from_ne_bytes(bytes))
}

fn number(bytes: Vec<u8>) -> u64 {
    u64::from_be_bytes(bytes.try_into().unwrap())
}

fn event_key(seq: u64) -> Vec<u8> {
    let mut key = vec![b'e'];
    key.extend(seq.to_be_bytes());
    key
}

fn snapshot(db: &Database) -> io::Result<Value> {
    db.read(|view| {
        let (last, water) = view.watermarks()?;
        let root = view.get(b"root")?.map(number);
        let mirror = view.get(b"mirror")?.map(number);
        assert_eq!(mirror, root.map(|v| !v), "partly published transaction");
        let rows = view.scan(b"e"..b"f", false, usize::MAX)?;
        assert_eq!(rows.len() as u64, last);
        let mut events = Vec::new();
        for (index, (key, payload)) in rows.into_iter().enumerate() {
            assert_eq!(key, event_key(index as u64 + 1));
            events.push(number(payload));
        }
        Ok(json!({
            "root": root,
            "events": events,
            "water": water,
            "output": &events[..water as usize],
        }))
    })
}

struct Replay<'a> {
    path: &'a Path,
    // Actual END offsets and event counts at complete transaction boundaries.
    frames: Vec<(u64, u64)>,
    stable: usize,
    saved_water: u64,
}

type Reader<'a> = (&'a Database, usize);

impl Replay<'_> {
    fn sync(&mut self, db: &Database, frame: usize) -> io::Result<()> {
        let water = db.watermarks()?.1;
        db.sync_events()?;
        // A pinned reader or a write callback may see a different latest
        // event. Only the committed root it captured is guaranteed here.
        if self.frames[frame].1 > water {
            self.stable = self.stable.max(frame);
        }
        Ok(())
    }

    fn write(&mut self, cmd: &Value) -> io::Result<()> {
        let writer = Database::open(self.path, false)?;
        let peer = Database::open(self.path, false)?;
        let before = snapshot(&peer)?;
        let root = cmd["root"].as_u64().unwrap();
        let commit = cmd["commit"].as_bool().unwrap();
        let mode = if cmd["durable"] == true {
            Durability::Sync
        } else {
            Durability::Buffered
        };
        let result = writer.write(mode, |tx| -> io::Result<()> {
            tx.put(b"root".to_vec(), root.to_be_bytes().to_vec());
            for payload in cmd["payloads"].as_array().unwrap() {
                let seq = tx.next_event();
                tx.put(
                    event_key(seq),
                    payload.as_u64().unwrap().to_be_bytes().to_vec(),
                );
            }
            assert_eq!(snapshot(&peer)?, before);
            tx.put(b"mirror".to_vec(), (!root).to_be_bytes().to_vec());
            if cmd["sync_inside"].as_bool().unwrap() {
                self.sync(tx, self.frames.len() - 1)?;
            }
            if !commit {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
        if commit {
            result?;
            let end = read_word(self.path, END)?;
            self.frames.push((end, peer.watermarks()?.0));
            if cmd["durable"] == true {
                self.stable = self.frames.len() - 1;
            }
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        }
        Ok(())
    }

    fn compact(&mut self) -> io::Result<()> {
        let db = Database::open(self.path, false)?;
        let generation = read_word(self.path, 64)?;
        // Measure one leaf rewrite, then leave less than a frame of room
        // before the threshold. Deletion restores the model's exact keys.
        let pad = |size| {
            db.write(Durability::Buffered, |tx| -> io::Result<()> {
                tx.put(b"padding".to_vec(), vec![0; size]);
                Ok(())
            })
        };
        let start = read_word(self.path, END)?;
        pad(0)?;
        let end = read_word(self.path, END)?;
        pad((512 * 1024 - end - (end - start) - 1) as usize)?;
        db.write(Durability::Buffered, |tx| -> io::Result<()> {
            tx.delete(b"padding".to_vec());
            Ok(())
        })?;
        db.write(Durability::Buffered, |_| -> io::Result<()> { Ok(()) })?;
        assert_eq!(read_word(self.path, 64)?, generation + 1);
        assert_eq!(db.get(b"padding")?, None);
        self.stable = self.frames.len() - 1;
        self.frames[self.stable].0 = read_word(self.path, END)?;
        assert_eq!(read_word(self.path, 24)?, self.frames[self.stable].0);
        self.saved_water = read_word(self.path, DURABLE)?;
        Ok(())
    }

    // No mappings remain open. Keep bytes beyond the selected END so an
    // incorrect reader that accepts the abandoned tail can be detected.
    fn fault(&mut self, cmd: &Value) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).open(self.path)?;
        match cmd["op"].as_str().unwrap() {
            "reboot" => {
                let extra = cmd["extra"].as_u64().unwrap() as usize;
                self.frames.truncate(self.stable + extra + 1);
                file.seek(SeekFrom::Start(END))?;
                file.write_all(&self.frames.last().unwrap().0.to_ne_bytes())?;
                file.write_all(&self.saved_water.to_ne_bytes())?;
            }
            "truncate" => {
                file.set_len(HEADER + read_word(self.path, END)? - 1)?;
                self.frames.pop();
            }
            "stale_end" => {
                file.seek(SeekFrom::Start(END))?;
                file.write_all(&0u64.to_ne_bytes())?;
                file.write_all(&self.saved_water.to_ne_bytes())?;
                self.frames.truncate(self.stable + 1);
            }
            "corrupt" => {
                let index = cmd["index"].as_u64().unwrap() as usize;
                let (start, seq) = self.frames[index];
                let end = self.frames[index + 1].0;
                let key = event_key(seq + 1);
                let mut frame = vec![0; (end - start) as usize];
                let mut source = File::open(self.path)?;
                source.seek(SeekFrom::Start(HEADER + start))?;
                source.read_exact(&mut frame)?;
                let record = frame.windows(key.len()).position(|w| w == key).unwrap();
                let at = record + key.len();
                let value = number(frame[at..at + 8].to_vec());
                file.seek(SeekFrom::Start(HEADER + start + at as u64))?;
                file.write_all(&(value + 1).to_be_bytes())?;
                self.frames.truncate(index + 1);
            }
            "invalid_water" => {
                let past_end = self.frames.last().unwrap().1 + 1;
                file.seek(SeekFrom::Start(DURABLE))?;
                file.write_all(&past_end.to_ne_bytes())?;
            }
            _ => unreachable!(),
        }
        file.sync_all()
    }

    fn check(&self, cmd: &Value, reader: Option<Reader<'_>>) -> io::Result<()> {
        let actual = match Database::open(self.path, false).and_then(|db| snapshot(&db)) {
            Err(err) if err.kind() == io::ErrorKind::InvalidData => Value::Null,
            result => result?,
        };
        assert_eq!(actual, cmd["view"], "fresh snapshot after {cmd}");
        let pinned = match reader {
            Some((view, _)) => snapshot(view)?,
            None => Value::Null,
        };
        assert_eq!(pinned, cmd["reader"], "pinned snapshot after {cmd}");
        Ok(())
    }

    fn play(
        &mut self,
        steps: &mut std::slice::Iter<'_, Value>,
        reader: Option<Reader<'_>>,
    ) -> io::Result<()> {
        while let Some(cmd) = steps.next() {
            match cmd["op"].as_str().unwrap() {
                "write" => self.write(cmd)?,
                "compact" => self.compact()?,
                "sync" if cmd["pinned"].as_bool().unwrap() => {
                    let (db, frame) = reader.unwrap();
                    self.sync(db, frame)?;
                }
                "sync" => self.sync(&Database::open(self.path, false)?, self.frames.len() - 1)?,
                "save_water" => self.saved_water = read_word(self.path, DURABLE)?,
                "reboot" | "truncate" | "invalid_water" | "corrupt" | "stale_end" => {
                    assert!(reader.is_none());
                    self.fault(cmd)?;
                }
                "pin" => {
                    assert!(reader.is_none());
                    let peer = Database::open(self.path, false)?;
                    peer.read(|db| -> io::Result<()> {
                        let pinned = Some((db, self.frames.len() - 1));
                        self.check(cmd, pinned)?;
                        self.play(steps, pinned)
                    })?;
                    continue;
                }
                "release" => {
                    assert!(reader.is_some());
                    return self.check(cmd, None);
                }
                op => panic!("unknown store action {op}"),
            }
            self.check(cmd, reader)?;
        }
        assert!(reader.is_none(), "reader never released");
        Ok(())
    }
}

#[test]
fn journal_traces_match_lean() -> io::Result<()> {
    let cases: Vec<Value> = serde_json::from_str(GOLDEN)?;
    assert!(!cases.is_empty());
    for case in cases {
        eprintln!("replaying {}", case["name"]);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.db");
        drop(Database::open(&path, true)?);
        let mut replay = Replay {
            path: &path,
            frames: vec![(0, 0)],
            stable: 0,
            saved_water: 0,
        };
        let steps = case["steps"].as_array().unwrap();
        assert!(!steps.is_empty());
        replay.play(&mut steps.iter(), None)?;
    }
    Ok(())
}
