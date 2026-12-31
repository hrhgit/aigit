package main

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func testRepo(t *testing.T) repository {
	t.Helper()
	dir := t.TempDir()
	for _, args := range [][]string{
		{"init", "-q", "-b", "main"},
		{"config", "user.name", "test"},
		{"config", "user.email", "test@example.com"},
		{"commit", "--allow-empty", "-qm", "init"},
		{"update-ref", mainRef, "HEAD"},
	} {
		if _, err := kit.GitAt(dir, "git", nil, nil, args...); err != nil {
			t.Fatal(err)
		}
	}
	git, err := kit.Discover(dir)
	if err != nil {
		t.Fatal(err)
	}
	return repository{git, filepath.Join(git.DataDir(), "card"), dir}
}

func TestHandoffLinear(t *testing.T) {
	r := testRepo(t)
	c := dispatched()
	c.Dir = ""
	c.Agent = nil
	var sizes []int
	for i := 1; i <= 16; i++ {
		c.On = nil
		if err := r.pass(c, fmt.Sprintf("%032x", i)); err != nil {
			t.Fatal(err)
		}
		if len(c.Handoff.History) != i {
			t.Fatal(i)
		}
		sizes = append(sizes, len(encode(c.Handoff)))
	}
	if sizes[15] >= sizes[0]*16+128 || sizes[15] >= 2048 {
		t.Fatal(sizes)
	}
}

func TestVerifyBlobs(t *testing.T) {
	r := testRepo(t)
	base, err := r.tree("HEAD")
	if err != nil {
		t.Fatal(err)
	}
	file := "mismatch.txt"
	path := filepath.Join(r.work, file)
	if err := os.WriteFile(path, []byte("expected\n"), 0644); err != nil {
		t.Fatal(err)
	}
	if _, err := kit.GitAt(r.work, "add", nil, nil, "add", file); err != nil {
		t.Fatal(err)
	}
	out, err := kit.GitAt(r.work, "tree", nil, nil, "write-tree")
	if err != nil {
		t.Fatal(err)
	}
	target := strings.TrimSpace(string(out))
	if bad, err := r.verifyBlobs(r.work, base, target); err != nil || len(bad) > 0 {
		t.Fatal(err, bad)
	}
	if err := os.WriteFile(path, []byte("stale\n"), 0644); err != nil {
		t.Fatal(err)
	}
	if bad, err := r.verifyBlobs(r.work, base, target); err != nil || !slices.Equal(bad, []string{file}) {
		t.Fatal(err, bad)
	}
}
