package main

import (
	"database/sql"
	"encoding/json/v2"
	"errors"
	"net/url"
	"os"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	_ "modernc.org/sqlite"
)

type archive struct{ *sql.DB }

const schema = `
CREATE TABLE deliveries (
 id TEXT PRIMARY KEY NOT NULL,
 session TEXT NOT NULL,
 at INTEGER NOT NULL,
 sender TEXT NOT NULL,
 via TEXT NOT NULL,
 status TEXT NOT NULL,
 before_count INTEGER NOT NULL,
 after_count INTEGER NOT NULL,
 data BLOB NOT NULL,
 cursor BLOB
);
CREATE INDEX delivery_recent ON deliveries(at DESC,id DESC);
CREATE INDEX delivery_session ON deliveries(session,at DESC,id DESC);
CREATE INDEX delivery_pending ON deliveries(session) WHERE status='collecting';
PRAGMA user_version=1;
`

func openArchive(repo, mode string) (*archive, error) {
	file := filepath.Join(repo, "aigit", "delivery", "records.db")
	create := mode == "rwc"
	if create {
		if err := os.MkdirAll(filepath.Dir(file), 0o700); err != nil {
			return nil, err
		}
	} else if _, err := os.Stat(file); err != nil {
		return nil, err
	}
	path := filepath.ToSlash(file)
	if !strings.HasPrefix(path, "/") {
		path = "/" + path
	}
	uri := url.URL{Scheme: "file", Path: path, RawQuery: "mode=" + mode + "&_pragma=busy_timeout(10000)"}
	db, err := sql.Open("sqlite", uri.String())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	if err = initialize(db, create); err != nil {
		return nil, errors.Join(err, db.Close())
	}
	return &archive{db}, nil
}

func initialize(db *sql.DB, create bool) error {
	var version int
	if err := db.QueryRow("PRAGMA user_version").Scan(&version); err != nil {
		return err
	}
	if version == 1 {
		return nil
	}
	if version == 0 && !create {
		// 第一次保存事务尚未完成时，查询看到的是空库。
		var objects int
		if err := db.QueryRow("SELECT count(*) FROM sqlite_schema").Scan(&objects); err != nil {
			return err
		}
		if objects == 0 {
			return os.ErrNotExist
		}
		if err := db.QueryRow("PRAGMA user_version").Scan(&version); err != nil || version == 1 {
			return err
		}
	}
	if version != 0 || !create {
		return kit.Errorf("format", "送话采样数据库版本不支持：%d", version)
	}
	if _, err := db.Exec("PRAGMA journal_mode=WAL"); err != nil {
		return err
	}
	tx, err := db.Begin()
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.Exec(schema); err != nil {
		return err
	}
	return tx.Commit()
}

func (a *archive) save(r *record) error {
	raw, err := json.Marshal(r)
	if err != nil {
		return err
	}
	_, err = a.Exec(`INSERT INTO deliveries VALUES (?,?,?,?,?,?,?,?,?,?)
ON CONFLICT(id) DO UPDATE SET status=excluded.status,before_count=excluded.before_count,
 after_count=excluded.after_count,data=excluded.data,cursor=excluded.cursor`,
		r.ID, r.Session, r.At, r.From, r.Via, r.Status, r.BeforeCount, r.AfterCount, raw, []byte(r.Cursor))
	return err
}

func (a *archive) find(id string) (*record, error) {
	row, err := decode(a.QueryRow("SELECT data,cursor FROM deliveries WHERE id=?", id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	return row, err
}

func (a *archive) pending(session string) ([]*record, error) {
	rows, err := a.Query("SELECT data,cursor FROM deliveries WHERE session=? AND status='collecting'", session)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var all []*record
	for rows.Next() {
		row, err := decode(rows)
		if err != nil {
			return nil, err
		}
		all = append(all, row)
	}
	return all, rows.Err()
}

func decode(row interface{ Scan(...any) error }) (*record, error) {
	var raw, cursor []byte
	if err := row.Scan(&raw, &cursor); err != nil {
		return nil, err
	}
	var r record
	if err := kit.Decode(raw, &r); err != nil {
		return nil, err
	}
	r.Cursor = cursor
	return &r, nil
}

func (a *archive) list(session string, last int) ([]summary, error) {
	const selectFields = "SELECT id,session,at,sender,via,status,before_count,after_count FROM deliveries"
	const order = " ORDER BY at DESC,id DESC LIMIT ?"
	var rows *sql.Rows
	var err error
	if session == "" {
		rows, err = a.Query(selectFields+order, last)
	} else {
		rows, err = a.Query(selectFields+" WHERE session=?"+order, session, last)
	}
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	out := []summary{}
	for rows.Next() {
		var s summary
		if err := rows.Scan(&s.ID, &s.Session, &s.At, &s.From, &s.Via, &s.Status, &s.BeforeCount, &s.AfterCount); err != nil {
			return nil, err
		}
		out = append(out, s)
	}
	return out, rows.Err()
}
