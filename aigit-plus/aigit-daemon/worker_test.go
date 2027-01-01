package main

import (
	"os"
	"path/filepath"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestWorkerReuseAndReplacement(t *testing.T) {
	a, b := kittest.New(t), kittest.New(t)
	for _, repo := range []*kittest.Repo{a, b} {
		repo.Git("commit", "--allow-empty", "-qm", repo.Dir)
		repo.Aigit("init")
	}
	t.Setenv("AIGIT_EXE", a.Command(a.Dir, "aigit").Path)
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	t.Setenv("GIT_CONFIG_GLOBAL", filepath.Join(a.Root, "gitconfig"))
	t.Setenv("AIGIT_NO_RUNNER", "1")
	visit := func(w *worker, dir string) {
		t.Helper()
		var row struct {
			Error *string `json:"error"`
		}
		if err := kit.Decode(w.visit(dir), &row); err != nil {
			t.Fatal(err)
		}
		if row.Error != nil {
			t.Fatal(*row.Error)
		}
	}
	first, second := &worker{}, &worker{}
	defer first.close()
	defer second.close()
	dir := filepath.Join(a.Dir, ".git")
	visit(first, dir)
	visit(second, filepath.Join(b.Dir, ".git"))
	old, other := first.stream, second.stream
	visit(first, dir)
	if first.stream != old || other == old || !other.Alive() {
		t.Fatal("worker identity")
	}
	exe := os.Getenv("AIGIT_EXE")
	// 同一份程序换到另一个入口也要重开，另一仓要等它自己的下一轮。
	t.Setenv("AIGIT_EXE", b.Command(b.Dir, "aigit").Path)
	visit(first, dir)
	if first.stream == old || old.Alive() || !other.Alive() {
		t.Fatal("executable change")
	}
	t.Setenv("AIGIT_EXE", exe)
	visit(first, dir)
	old = first.stream
	a.Git("config", "aigit.daemon.missing", "v1")
	if _, err := checkRepo(first.git, first); err == nil || !old.Alive() {
		t.Fatal("changed registration was not read", err)
	}
	a.Git("config", "--unset", "aigit.daemon.missing")
	visit(first, dir)
	if err := os.Rename(a.Dir, filepath.Join(a.Root, "old")); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(b.Dir, a.Dir); err != nil {
		t.Fatal(err)
	}
	visit(first, dir)
	if first.stream == old || old.Alive() || !other.Alive() {
		t.Fatal("replacement did not retire just the old reader")
	}
	old = first.stream
	first.close()
	visit(first, dir)
	if first.stream == old || old.Alive() {
		t.Fatal("restart reused old reader")
	}
}
