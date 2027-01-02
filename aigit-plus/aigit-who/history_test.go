package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestHistory(t *testing.T) {
	dir := t.TempDir()
	git := func(args ...string) string {
		cmd := exec.Command("git", args...)
		cmd.Dir = dir
		cmd.Env = append(os.Environ(), "GIT_CONFIG_GLOBAL="+os.DevNull)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("%v %s", err, out)
		}
		return string(out)
	}
	git("init", "-q")
	commit := func() string {
		git("add", ".")
		git("-c", "user.name=t", "-c", "user.email=t@example.org", "commit", "-qm", "edit")
		return git("rev-parse", "HEAD")[:40]
	}
	write := func(name, body string) {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(body), 0600); err != nil {
			t.Fatal(err)
		}
	}
	write("f.txt", "old")
	before := commit()
	write("f.txt", "new")
	write("other", "new")
	after := commit()
	root := t.TempDir()
	fact := record{Session: "claude/a", Before: before, After: after, Paths: []string{"f.txt"}, Reported: true}
	add := func(n uint64) {
		t.Helper()
		if err := index(root, change{Seq: n, Dir: dir, Data: fact}); err != nil {
			t.Fatal(err)
		}
	}
	add(1)
	add(1)
	fact.Before = after
	fact.Session = "codex/b"
	fact.Paths = []string{"other"}
	add(2)
	fact.Paths = []string{"f.txt"}
	add(3)
	if err := os.Remove(filepath.Join(dir, "f.txt")); err != nil {
		t.Fatal(err)
	}
	fact.Reported = false
	fact.Paths = nil
	fact.After = commit()
	add(4)
	rows, err := lookup(root, "f.txt")
	if err != nil || len(rows) != 3 || rows[0]["session"] != "a" || rows[1]["session"] != "b" || rows[1]["before_object"] != rows[0]["after_object"] || rows[1]["after_object"] != rows[1]["before_object"] || rows[1]["after_mode"] == nil || rows[2]["after_object"] != nil || rows[2]["path_source"] != "version_diff" {
		t.Fatalf("%v %+v", err, rows)
	}
	other, err := lookup(root, "other")
	if err != nil || len(other) != 1 || other[0]["session"] != "b" {
		t.Fatalf("%v %+v", err, other)
	}
}

func TestShards(t *testing.T) {
	root := t.TempDir()
	const path = "src/lib.rs"
	const other = "src/file447.rs"
	if shard(path) != "3a.jsonl" || shard(other) != shard(path) {
		t.Fatal(shard(path), shard(other))
	}
	for i, dir := range []string{"b", "a"} {
		folder := filepath.Join(root, dir)
		if err := os.Mkdir(folder, 0700); err != nil {
			t.Fatal(err)
		}
		file := filepath.Join(folder, shard(path))
		if err := appendBatch(file, []row{{"seq": i + 1, "at": i + 1, "path": path, "workdir": dir}, {"seq": i + 1, "path": other}}); err != nil {
			t.Fatal(err)
		}
		f, err := os.OpenFile(file, os.O_APPEND|os.O_WRONLY, 0600)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := f.WriteString(`{"path":"src/lib.rs",`); err != nil {
			t.Fatal(err)
		}
		if err := f.Close(); err != nil {
			t.Fatal(err)
		}
		got, err := lookup(root, path)
		if err != nil || len(got) != 2*i+1 {
			t.Fatal(got, err)
		}
		if err := appendBatch(file, []row{{"seq": i + 3, "at": i + 3, "path": path, "workdir": dir}}); err != nil {
			t.Fatal(err)
		}
	}
	got, err := lookup(root, path)
	if err != nil || len(got) != 4 || got[0]["workdir"] != "b" || got[1]["workdir"] != "a" {
		t.Fatal(got, err)
	}
	old := filepath.Join(root, "old.jsonl")
	if err := os.WriteFile(old, []byte("keep"), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := lookup(root, path); err == nil {
		t.Fatal("接受了旧记录")
	}
	if data, err := os.ReadFile(old); err != nil || string(data) != "keep" {
		t.Fatal(err, string(data))
	}
}
