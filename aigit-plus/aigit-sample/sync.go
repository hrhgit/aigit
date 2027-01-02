package main

import (
	"database/sql"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const ref = "refs/aigit/facts/sample"

type bundle struct {
	Format  int      `json:"format"`
	Samples []sample `json:"samples"`
}

type request struct {
	Protocol int               `json:"protocol"`
	Op       string            `json:"op"`
	Sources  map[string]string `json:"sources" kit:"optional"`
}

func publish(g *kit.Git, db *sql.DB) error {
	tx, err := db.Begin()
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	var seq int64
	if err = tx.QueryRow("SELECT coalesce(max(seq),0) FROM samples WHERE received IS NULL").Scan(&seq); err != nil {
		return err
	}
	if seq == 0 {
		return nil
	}
	var old int64
	var oid string
	err = tx.QueryRow("SELECT seq,oid FROM publication").Scan(&old, &oid)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return err
	}
	if old == seq {
		current, err := g.ReadRef(ref)
		if err != nil {
			return err
		}
		if current != nil && *current == oid {
			return nil
		}
	} else {
		rows, err := tx.Query("SELECT payload FROM samples WHERE received IS NULL ORDER BY seq")
		if err != nil {
			return err
		}
		defer func() { _ = rows.Close() }()
		b := bundle{Format: 1}
		for rows.Next() {
			var raw []byte
			if err = rows.Scan(&raw); err != nil {
				return err
			}
			s, err := readSample(raw)
			if err != nil {
				return err
			}
			b.Samples = append(b.Samples, s)
		}
		if err = rows.Err(); err != nil {
			return err
		}
		raw, err := encode(b)
		if err != nil {
			return err
		}
		if oid, err = g.WriteBlob(raw); err != nil {
			return err
		}
	}
	if _, err = g.Run(nil, "update-ref", ref, oid); err != nil {
		return err
	}
	if _, err = tx.Exec("DELETE FROM publication"); err != nil {
		return err
	}
	if _, err = tx.Exec("INSERT INTO publication VALUES (?,?)", seq, oid); err != nil {
		return err
	}
	return tx.Commit()
}

func receive(db *sql.DB, machine, oid string, raw []byte) error {
	if raw == nil {
		return kit.Errorf("missing", "缺少采样数据 %s", oid)
	}
	var b bundle
	if err := kit.Decode(raw, &b); err != nil {
		return err
	}
	if b.Format != 1 {
		return kit.Errorf("format", "采样格式 %d 不支持", b.Format)
	}
	tx, err := db.Begin()
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	now := time.Now().UTC().Format(timestamp)
	for _, s := range b.Samples {
		if err = s.validate(); err != nil {
			return err
		}
		if err = save(tx, s, &now); err != nil {
			return err
		}
	}
	if _, err = tx.Exec("INSERT OR REPLACE INTO sources VALUES (?,?)", machine, oid); err != nil {
		return err
	}
	return tx.Commit()
}

func pending(db *sql.DB, sources map[string]string) ([]string, error) {
	rows, err := db.Query("SELECT machine,oid FROM sources")
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	for rows.Next() {
		var machine, oid string
		if err = rows.Scan(&machine, &oid); err != nil {
			return nil, err
		}
		if sources[machine] == oid {
			delete(sources, machine)
		}
	}
	if err = rows.Err(); err != nil {
		return nil, err
	}
	var names []string
	for machine := range sources {
		names = append(names, machine)
	}
	slices.Sort(names)
	return names, nil
}

func exchange(g *kit.Git, req request) (map[string]any, error) {
	if req.Protocol != 1 {
		return nil, kit.Errorf("protocol", "需要 multi-facts v1")
	}
	result := map[string]any{"ok": true, "protocol": 1, "op": req.Op, "result": map[string]any{}}
	if req.Op != "refresh" && req.Op != "receive" {
		return nil, kit.Errorf("protocol", "需要 refresh 或 receive")
	}
	if req.Op == "receive" && req.Sources == nil {
		return nil, kit.Errorf("json", "缺少 sources")
	}
	if req.Op == "receive" && len(req.Sources) == 0 {
		return result, nil
	}
	file := database(g)
	if req.Op == "refresh" {
		if _, err := os.Stat(file); errors.Is(err, os.ErrNotExist) {
			return result, nil
		}
	}
	db, err := openDB(file, schema, true)
	if err != nil {
		return nil, err
	}
	defer func() { _ = db.Close() }()
	if req.Op == "refresh" {
		return result, publish(g, db)
	}
	names, err := pending(db, req.Sources)
	if err != nil || len(names) == 0 {
		return result, err
	}
	if err = register(file); err != nil {
		return nil, err
	}
	var ids []string
	for _, name := range names {
		ids = append(ids, req.Sources[name])
	}
	blobs, err := g.Objects(ids)
	if err != nil {
		return nil, err
	}
	var problems []map[string]string
	for i, name := range names {
		if err = receive(db, name, ids[i], blobs[i]); err != nil {
			problems = append(problems, map[string]string{"machine": name, "error": kit.AsError(err).Code, "text": fmt.Sprintf("采样：%v", err)})
		}
	}
	if len(problems) > 0 {
		result["result"] = map[string]any{"peer_errors": problems}
	}
	return result, nil
}

func serve(g *kit.Git, app *kit.App) error {
	data, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	var req request
	if err = kit.Decode(data, &req); err != nil {
		return err
	}
	result, err := exchange(g, req)
	if err == nil {
		app.Say(result, "")
	}
	return err
}
