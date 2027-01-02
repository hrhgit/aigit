package main

import (
	"fmt"
	"path/filepath"
	"strings"
	"testing"
)

func TestOriginAfterLanding(t *testing.T) {
	s := setup(t)
	reader := s.Dir
	s.Dir = s.peer
	for n := 1; n <= 14; n++ {
		s.Write(filepath.Join(s.Dir, fmt.Sprintf("file-%02d", n)), "peer\n")
	}
	s.Aigit("land", "-m", "fourteen files")
	commit := s.Git("rev-parse", "refs/aigit/main")
	s.Dir = reader
	s.Aigit("merge")
	for _, path := range []string{"file-01", "file-14"} {
		readFile := func() string {
			return s.tool("read", []read{{Path: path}}, nil, "", func() string {
				if got, ok := content(s.Dir, path); !ok || got != "peer\n" {
					t.Fatalf("%s: %q", path, got)
				}
				return ""
			})
		}
		note := readFile()
		s.want(note, path, commit[:12], "fourteen files")
		other := "file-01"
		if path == other {
			other = "file-14"
		}
		if strings.Contains(note, other) {
			t.Fatal(note)
		}
		s.want(readFile())
	}
}

func TestOriginDuringWork(t *testing.T) {
	s := setup(t)
	s.emit("turn.start", fields{}, "")
	s.session = "claude/writer"
	s.tool("write", nil, []string{"peer.txt"}, "", func() string {
		s.Write(filepath.Join(s.Dir, "peer.txt"), "peer\n")
		return ""
	})
	s.session = "claude/reader"
	got := s.tool("run", nil, nil, "git status --short", func() string {
		out := s.Git("status", "--short")
		if !strings.Contains(out, "?? peer.txt") {
			t.Fatal(out)
		}
		return out
	})
	s.want(got, "peer.txt", "来源不明")
}

func TestOriginDuringConflict(t *testing.T) {
	s := setup(t)
	s.Write(filepath.Join(s.Dir, "api.txt"), "base\n")
	s.Aigit("land", "-m", "base API")
	dir := s.Dir
	s.Write(filepath.Join(dir, "api.txt"), "mine\n")
	s.Aigit("publish")
	s.Dir = s.peer
	s.Aigit("merge")
	s.Write(filepath.Join(s.Dir, "api.txt"), "theirs\n")
	s.Write(filepath.Join(s.Dir, "other.txt"), "comes ashore\n")
	s.Aigit("land", "-m", "peer API and other")
	commit := s.Git("rev-parse", "refs/aigit/main")
	s.Dir = dir
	s.want(s.tool("run", nil, nil, "aigit merge", func() string {
		return s.Run(s.Dir, "aigit", "merge").Stdout
	}), "api.txt", commit[:12])
	got := s.tool("run", nil, nil, "git status --short -- other.txt", func() string {
		out := s.Git("status", "--short", "--", "other.txt")
		if out != "?? other.txt" && out != "A  other.txt" {
			t.Fatal(out)
		}
		if got, ok := content(s.Dir, "other.txt"); !ok || got != "comes ashore\n" {
			t.Fatalf("合并时带进的内容是 %q", got)
		}
		return out
	})
	s.want(got, "other.txt", commit[:12])
	if strings.Contains(got, "api.txt") {
		t.Fatal(got)
	}
}
