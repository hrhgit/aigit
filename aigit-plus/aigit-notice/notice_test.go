package main

import (
	"encoding/json/v2"
	"fmt"
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

type scene struct {
	*kittest.Repo
	t                   *testing.T
	repo, peer, session string
	n                   uint64
}

func setup(t *testing.T) *scene {
	r := kittest.New(t)
	r.Write(filepath.Join(r.Dir, "f"), "one\ntwo\nthree\n")
	r.Git("add", "f")
	r.Git("commit", "-m", "seed")
	r.Aigit("init")
	dir := filepath.Join(r.Root, "a")
	peer := filepath.Join(r.Root, "b")
	r.Aigit("connect", dir)
	r.Aigit("connect", peer)
	s := &scene{Repo: r, t: t, repo: filepath.Join(r.Dir, ".git"), peer: peer, session: "claude/reader"}
	r.Dir = dir
	s.emit("session.start", fields{}, "")
	return s
}
func (s *scene) emit(kind string, d fields, out string) string {
	s.t.Helper()
	s.n++
	data, err := json.Marshal(d)
	if err != nil {
		s.t.Fatal(err)
	}
	e := event{
		PeerEvent: kit.PeerEvent{
			ID: fmt.Sprint(s.n), Seq: s.n, Type: kind, Session: s.session,
			Repo: s.repo, Dir: s.Dir, Data: data,
		},
		Cwd: s.Dir, Can: []string{"text", "continue"},
	}
	e.With = &struct {
		Output *string `json:"output"`
	}{&out}
	reply, err := handle(&e)
	if err != nil {
		s.t.Fatal(err)
	}
	return reply["text"] + reply["continue"]
}
func (s *scene) tool(kind string, reads []read, writes []string, cmd string, action func() string) string {
	d := fields{"call": "x", "kind": []string{kind}, "reads": reads, "writes": writes, "command": nil, "background": false}
	if cmd != "" {
		d["command"] = cmd
	}
	if text := s.emit("tool.start", d, ""); text != "" {
		s.t.Fatal(text)
	}
	out := action()
	d["ok"] = true
	return s.emit("tool.end", d, out)
}
func (s *scene) read(from, to int, parts ...string) {
	s.t.Helper()
	s.want(s.tool("read", []read{{Path: "f", From: from, To: to}}, []string{}, "", func() string { return "" }), parts...)
}
func (s *scene) write(kind, text string) string {
	return s.tool(kind, nil, []string{"f"}, "", func() string { s.Write(filepath.Join(s.Dir, "f"), text); return "" })
}
func (s *scene) command(cmd, out string) string {
	return s.tool("run", nil, nil, cmd, func() string { return out })
}
func (s *scene) stop() string { return s.emit("turn.end", fields{}, "") }
func (s *scene) land() string {
	dir := s.Dir
	s.Dir = s.peer
	s.Env = []string{"AIGIT_AGENT=claude/other"}
	s.Write(filepath.Join(s.Dir, "f"), "one\npeer\nthree\n")
	s.Aigit("land", "-m", "change middle")
	s.Dir = dir
	s.Env = nil
	s.Aigit("merge")
	return s.Git("rev-parse", "refs/aigit/main")
}
func (s *scene) want(text string, parts ...string) {
	s.t.Helper()
	if len(parts) == 0 && text != "" || strings.Contains(text, "claude/") {
		s.t.Fatalf("多说了 %q", text)
	}
	for _, p := range parts {
		if !strings.Contains(text, p) {
			s.t.Fatalf("缺少 %q，得到 %q", p, text)
		}
	}
}
func TestReadRanges(t *testing.T) {
	for _, mode := range []string{"hit", "outside", "reread", "untouched"} {
		t.Run(mode, func(t *testing.T) {
			s := setup(t)
			if mode == "outside" {
				s.read(1, 1)
			} else {
				s.read(2, 2)
			}
			s.land()
			if mode == "reread" {
				s.read(2, 2, "change middle")
			}
			if mode == "untouched" {
				s.want(s.stop())
				return
			}
			got := s.write("write", "one\npeer\nend\n")
			if mode == "hit" {
				s.want(got, "f", "读过的第 2 行", "change middle")
			} else if mode == "outside" {
				s.want(got)
			} else {
				s.want(got)
			}
		})
	}
}
func TestOverwrite(t *testing.T) {
	for _, mode := range []string{"lost", "same", "read", "restored"} {
		t.Run(mode, func(t *testing.T) {
			s := setup(t)
			id := s.land()
			if mode == "read" {
				s.read(2, 2, "change middle")
			}
			if mode == "same" {
				s.want(s.write("overwrite", "one\npeer\nnew\n"))
				s.want(s.stop())
				return
			}
			got := s.write("overwrite", "one\nnew\nthree\n")
			if mode == "read" {
				s.want(got)
				s.want(s.stop())
				return
			}
			s.want(got, "peer", id[:8], "change middle")
			if mode == "restored" {
				s.write("write", "one\npeer\nthree\n")
				s.want(s.stop())
			} else {
				s.want(s.stop(), "peer", "git show")
			}
			s.want(s.stop())
		})
	}
}
func TestReadSurvivesNextLanding(t *testing.T) {
	s := setup(t)
	s.land()
	s.read(2, 2, "change middle")
	dir := s.Dir
	s.Dir = s.peer
	s.Write(filepath.Join(s.Dir, "f"), "one\npeer\nlast\n")
	s.Aigit("land", "-m", "change last")
	s.Dir = dir
	s.Aigit("merge")
	got := s.write("overwrite", "one\nnew\nthree\n")
	s.want(got, "last", "change last")
	if strings.Contains(got, "peer") {
		t.Fatal(got)
	}
}
func TestPartialRestore(t *testing.T) {
	s := setup(t)
	dir := s.Dir
	s.Dir = s.peer
	s.Write(filepath.Join(s.Dir, "f"), "first\npeer\nthree\n")
	s.Aigit("land", "-m", "two changes")
	s.Dir = dir
	s.Aigit("merge")
	s.want(s.write("overwrite", "new\n"), "first", "peer")
	s.write("write", "first\n")
	got := s.stop()
	s.want(got, "peer")
	if strings.Contains(got, "first") {
		t.Fatal(got)
	}
	s.want(s.stop())
}
func TestVisibleStatus(t *testing.T) {
	s := setup(t)
	s.session = "claude/other"
	s.write("write", "mine\n")
	s.session = "claude/reader"
	s.want(s.command("git status --short -- other", " M other\n"))
	s.want(s.command("git status --short", " M ff\n"))
	s.want(s.command("git status --short", " M f\n"), "f", "来源不明")
	s.want(s.command("git status --short", " M f\n"))
}
func TestClean(t *testing.T) {
	for _, shown := range []bool{false, true} {
		s := setup(t)
		s.write("write", "new\n")
		s.Aigit("land", "-m", "my edit")
		id := s.Git("rev-parse", "refs/aigit/main")
		out := ""
		if shown {
			out = id[:8]
		}
		got := s.command("git status --short", out)
		if shown {
			s.want(got)
		} else {
			s.want(got, id[:8])
		}
		s.want(s.command("git status --short", ""))
	}
}
func TestAigitConflict(t *testing.T) {
	s := setup(t)
	s.write("write", "mine\n")
	s.Aigit("publish")
	dir := s.Dir
	s.Dir = s.peer
	s.Write(filepath.Join(s.Dir, "f"), "theirs\n")
	s.Aigit("land", "-m", "revise lines")
	s.Dir = dir
	got := s.tool("run", nil, nil, "aigit merge", func() string { return s.Run(s.Dir, "aigit", "merge").Stdout })
	s.want(got, "revise lines", "f")
}
func TestMerge(t *testing.T) {
	for _, conflict := range []bool{false, true} {
		s := setup(t)
		s.Git("checkout", "-b", "side")
		s.Write(filepath.Join(s.Dir, "f"), "theirs\n")
		s.Git("commit", "-am", "rename middle")
		s.Git("checkout", "-")
		if conflict {
			s.Write(filepath.Join(s.Dir, "f"), "mine\n")
			s.Git("commit", "-am", "ours")
		}
		got := s.tool("run", nil, nil, "git merge side", func() string { return s.Run(s.Dir, "git", "merge", "side").Stdout })
		if conflict {
			s.want(got, "rename middle", "f")
			s.want(s.command("git status --short", "UU f\n"), "rename middle", "f")
		} else {
			s.want(got)
		}
	}
}
func TestFailures(t *testing.T) {
	s := setup(t)
	id := s.land()
	st := state{Checks: map[string]history{}}
	cmd := "go test -json ./..."
	tree := s.Git("rev-parse", "HEAD^{tree}")
	a := answer{Cause: "unknown", Tree: tree}
	s.want(st.failure(s.Dir, cmd, false, a))
	s.want(st.failure(s.Dir, cmd, true, a))
	s.want(st.failure(s.Dir, cmd+" -v", false, a))
	s.want(st.failure(s.Dir, cmd, false, a), "通过", "失败")
	s.want(st.failure(s.Dir, cmd, false, a))
	a.Cause = "disjoint"
	s.want(st.failure(s.Dir, cmd, false, a), "依赖")
	a.Interface = &location{Commit: id, Path: "f", Line: 2, Name: "Fn"}
	s.want(st.failure(s.Dir, cmd, false, a), "Fn", "f:2", "change middle")
	a.Cause = "unknown"
	s.want(st.failure(s.Dir, cmd, false, a))
}
