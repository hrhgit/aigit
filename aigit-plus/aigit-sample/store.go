package main

import (
	"database/sql"
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	_ "modernc.org/sqlite"
)

const schema = `
CREATE TABLE samples (
 seq INTEGER PRIMARY KEY,
 id TEXT UNIQUE NOT NULL,
 object TEXT NOT NULL,
 scene TEXT NOT NULL,
 version TEXT NOT NULL,
 machine TEXT NOT NULL,
 platform TEXT NOT NULL,
 at TEXT NOT NULL,
 received TEXT,
 payload BLOB NOT NULL
);
CREATE INDEX history ON samples(object,scene,at,id);
CREATE INDEX comparable ON samples(object,scene,version,machine,platform,at,id);
CREATE INDEX timeline ON samples(at,id);
CREATE INDEX outgoing ON samples(seq) WHERE received IS NULL;
CREATE TABLE documents (path TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(path,id));
CREATE TABLE sources (machine TEXT PRIMARY KEY, oid TEXT NOT NULL);
CREATE TABLE publication (seq INTEGER NOT NULL, oid TEXT NOT NULL);
`

func openDB(file, definition string, create bool) (*sql.DB, error) {
	mode := "rw"
	if create {
		if err := os.MkdirAll(filepath.Dir(file), 0700); err != nil {
			return nil, err
		}
		mode = "rwc"
	}
	path := filepath.ToSlash(file)
	if !strings.HasPrefix(path, "/") {
		path = "/" + path
	}
	uri := url.URL{Scheme: "file", Path: path, RawQuery: "mode=" + mode + "&_pragma=busy_timeout(10000)&_txlock=immediate"}
	db, err := sql.Open("sqlite", uri.String())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	if err = initialize(db, definition, create); err != nil {
		return nil, errors.Join(err, db.Close())
	}
	return db, nil
}

func initialize(db *sql.DB, definition string, create bool) error {
	var version int
	if err := db.QueryRow("PRAGMA user_version").Scan(&version); err != nil {
		return err
	}
	if version == 1 {
		return nil
	}
	if version != 0 || !create {
		return kit.Errorf("format", "采样数据库版本不支持：%d", version)
	}
	tx, err := db.Begin()
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if err = tx.QueryRow("PRAGMA user_version").Scan(&version); err != nil {
		return err
	}
	if version == 1 {
		return tx.Commit()
	}
	var count int
	if err = tx.QueryRow("SELECT count(*) FROM sqlite_schema").Scan(&count); err != nil {
		return err
	}
	if count != 0 || version != 0 {
		return kit.Errorf("format", "采样数据库格式不支持")
	}
	if _, err = tx.Exec(definition + "PRAGMA user_version=1"); err != nil {
		return err
	}
	return tx.Commit()
}

func database(g *kit.Git) string { return filepath.Join(g.DataDir(), "sample", "records.db") }

func catalog(create bool) (*sql.DB, error) {
	root, err := os.UserConfigDir()
	if err != nil {
		return nil, err
	}
	return openDB(filepath.Join(root, "aigit", "sample", "repositories.db"), "CREATE TABLE repositories (path TEXT PRIMARY KEY);", create)
}

func register(file string) error {
	db, err := catalog(true)
	if err != nil {
		return err
	}
	defer func() { _ = db.Close() }()
	_, err = db.Exec("INSERT OR IGNORE INTO repositories VALUES (?)", file)
	return err
}

func repositories() ([]string, error) {
	db, err := catalog(true)
	if err != nil {
		return nil, err
	}
	defer func() { _ = db.Close() }()
	rows, err := db.Query("SELECT path FROM repositories ORDER BY path")
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var files []string
	for rows.Next() {
		var path string
		if err = rows.Scan(&path); err != nil {
			return nil, err
		}
		files = append(files, path)
	}
	return files, rows.Err()
}

func save(tx *sql.Tx, s sample, received *string) error {
	payload, err := encode(s)
	if err != nil {
		return err
	}
	result, err := tx.Exec(`INSERT INTO samples(id,object,scene,version,machine,platform,at,received,payload)
 VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING`, s.ID, s.Object, s.Scene, s.Version, s.Machine, s.Platform, s.At, received, payload)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if n == 0 {
		var same bool
		if err = tx.QueryRow("SELECT payload=? FROM samples WHERE id=?", payload, s.ID).Scan(&same); err != nil {
			return err
		}
		if !same {
			return kit.Errorf("conflict", "采样编号 %s 对应不同内容", s.ID)
		}
		return nil
	}
	for _, docs := range [][]document{s.Scenario.Docs, s.Reports} {
		for _, doc := range docs {
			if _, err = tx.Exec("INSERT OR IGNORE INTO documents VALUES (?,?)", doc.Path, s.ID); err != nil {
				return err
			}
		}
	}
	return nil
}

func record(g *kit.Git, in input) (sample, error) {
	file := database(g)
	db, err := openDB(file, schema, true)
	if err != nil {
		return sample{}, err
	}
	defer func() { _ = db.Close() }()
	if err = register(file); err != nil {
		return sample{}, err
	}
	tx, err := db.Begin()
	if err != nil {
		return sample{}, err
	}
	defer func() { _ = tx.Rollback() }()
	at := time.Now().UTC().Format(timestamp)
	if in.At != "" {
		if at, err = utc(in.At); err != nil {
			return sample{}, err
		}
	}
	in.At = at
	previous, err := lookup(tx, `WHERE object=? AND scene=? AND at<=? ORDER BY at DESC,id DESC LIMIT 1`, in.Object, in.Scene, at)
	if err != nil {
		return sample{}, err
	}
	s, err := in.prepare(g, previous)
	if err != nil {
		return sample{}, err
	}
	if err = save(tx, s, nil); err != nil {
		return sample{}, err
	}
	return s, tx.Commit()
}

type entry struct {
	sample
	Repository string  `json:"repository"`
	Received   *string `json:"received_at"`
}

func readSample(raw []byte) (sample, error) {
	var s sample
	if err := kit.Decode(raw, &s); err != nil {
		return s, err
	}
	return s, s.validate()
}

func lookup(tx *sql.Tx, where string, args ...any) (*sample, error) {
	var raw []byte
	err := tx.QueryRow("SELECT payload FROM samples "+where, args...).Scan(&raw)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	s, err := readSample(raw)
	return &s, err
}

func repoName(file string) string {
	common := filepath.Dir(filepath.Dir(filepath.Dir(file)))
	if filepath.Base(common) == ".git" {
		return filepath.Dir(common)
	}
	return common
}

func query(file string, where string, args ...any) ([]entry, error) {
	if _, err := os.Stat(file); errors.Is(err, os.ErrNotExist) {
		return nil, kit.Errorf("missing", "找不到采样库 %s", file)
	}
	db, err := openDB(file, schema, false)
	if err != nil {
		return nil, fmt.Errorf("%s: %w", file, err)
	}
	defer func() { _ = db.Close() }()
	rows, err := db.Query("SELECT payload,received FROM samples "+where, args...)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var items []entry
	for rows.Next() {
		var raw []byte
		e := entry{Repository: repoName(file)}
		if err = rows.Scan(&raw, &e.Received); err != nil {
			return nil, err
		}
		if e.sample, err = readSample(raw); err != nil {
			return nil, err
		}
		items = append(items, e)
	}
	return items, rows.Err()
}
