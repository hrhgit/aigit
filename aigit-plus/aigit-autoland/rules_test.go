package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestCheckScope(t *testing.T) {
	w := work{state: &state{Open: map[string]job{}}}
	w.Dir = t.TempDir()
	for _, line := range []string{"go test ./... | cat", "cargo test || true", "! go test", "cargo test &", "cargo test --help", "exit 0; go test", "echo 'x; go test'", "go test $(echo foo)"} {
		var j job
		w.parseCheck("check", line, &j)
		if len(j.Checks) != 0 {
			t.Errorf("%s %v", line, j.Checks)
		}
	}
	for _, line := range []string{"cargo test -p a && cargo check", "cd x && cargo test"} {
		var j job
		w.parseCheck("check", line, &j)
		if len(j.Checks) == 0 || j.Proven {
			t.Errorf("%s %+v", line, j)
		}
	}
	a := targets("cargo test", []string{"--package=a"}, "")[0]
	b := targets("cargo test", []string{"-p", "a", "--lib"}, "")[0]
	if !covers("cargo test --workspace", a) || covers("cargo test --workspace", b) || covers("cargo test", a) || covers("cargo check --workspace", a) {
		t.Fatal(a, b)
	}
}
func TestReceipts(t *testing.T) {
	s := setup(t)
	s.write("verified")
	s.check("cargo test -p a", false)
	s.check("cargo test -p b", false)
	d := bash("run", "aigit run -- cargo test --workspace", true)
	s.emit("tool.start", d)
	path := statePath(s.repo, s.Dir)
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	st, err := decodeState(path, data)
	if err != nil {
		t.Fatal(err)
	}
	n := runNotice{When: "starting", Directory: s.Dir, Agent: &s.session, ID: "1", Requested: []string{"cargo", "test", "--workspace"}, Command: []string{"cargo", "test", "-p", "b"}}
	if err := n.record(path, st.Open); err != nil {
		t.Fatal(err)
	}
	n.When, n.ExitCode = "finished", new(0)
	if err := n.record(path, st.Open); err != nil {
		t.Fatal(err)
	}
	s.emit("tool.end", d)
	s.want("seed", 0)
	s.check("cargo test -p a", true)
	s.want("verified", 0)
}
func TestLocal(t *testing.T) {
	s := setup(t)
	s.write("local")
	base := s.Git("rev-parse", "HEAD")
	dir := s.Git("rev-parse", "--absolute-git-dir")
	d := bash("local", "aigit test local", true)
	record := func(id string) {
		s.Write(filepath.Join(dir, "aigit-test-local.json"), `{"run_id":"`+id+`","workdir":"`+filepath.ToSlash(s.Dir)+`","base":"`+base+`","executed":true,"plan":false,"passed":true,"units":[{"block":"core","cmd":"go test","passed":true}]}`)
	}
	record("old")
	s.emit("tool.start", d)
	s.emit("tool.end", d)
	s.want("seed", 0)
	s.emit("tool.start", d)
	record("fresh")
	s.emit("tool.end", d)
	s.want("local", 0)
}
func TestBackgroundFailure(t *testing.T) {
	s := setup(t)
	s.write("bg")
	d := bash("c", "go vet ./...", true)
	d["background"] = true
	s.emit("tool.start", d)
	s.emit("tool.end", d)
	s.emit("task.start", fields{"task": "task", "call": "c"})
	s.emit("turn.end", fields{"background": true})
	s.want("seed", 1)
	s.emit("task.end", fields{"task": "task", "call": "c", "outcome": "failed"})
	s.want("seed", 0)
	s.check("go vet ./...", true)
	s.want("bg", 0)
}
func TestBrokenState(t *testing.T) {
	s := setup(t)
	s.edit("saved")
	file := filepath.Join(s.repo, "aigit", "autoland", digest(s.Dir)+".json")
	s.Write(file, "broken")
	s.begin()
	e := fields{"v": 1, "seq": 1, "id": "broken", "type": "turn.end", "actor": nil, "session": s.session, "repo": s.repo, "dir": s.Dir, "data": fields{"background": false}}
	if err := send(s.in, fields{"n": 1, "event": e, "answer": true}); err != nil {
		t.Fatal(err)
	}
	line, err := s.out.ReadString('\n')
	if err != nil || !strings.Contains(line, "\"error\"") {
		t.Fatal(line, err)
	}
	data, err := os.ReadFile(file)
	if err != nil || string(data) != "broken" {
		t.Fatal(err, string(data))
	}
	s.counts(1, 0, 0)
}
func TestQueueDecision(t *testing.T) {
	var st status
	st.Change.State = "open"
	st.Version = &version{Commit: "v"}
	s := snapshot{Main: "main", Status: &st}
	for state, want := range map[string]bool{"canceled": false, "landed": false, "queued": false, "waiting": false, "noop": true, "rejected": false} {
		st.Queue = &entry{observed: observed{State: state, Version: "v"}, Main: &s.Main}
		if s.needsRequest() != want {
			t.Fatal(state)
		}
	}
	st.Queue.State = "rejected"
	st.Queue.Reason = "conflict"
	if !s.needsRequest() {
		t.Fatal("合并规则可以改变")
	}
	st.Queue.Reason = "check"
	old := "old"
	st.Queue.Main = &old
	if !s.needsRequest() {
		t.Fatal("主干已变")
	}
}
func TestVisitor(t *testing.T) {
	s := setup(t)
	here := s.Dir
	peer := filepath.Join(s.Root, "peer")
	s.Dir = filepath.Dir(s.repo)
	s.Aigit("connect", peer)
	s.Dir = here
	d := fields{"call": "patch", "command": nil, "writes": []string{filepath.Join(peer, "f")}, "background": false, "ok": true}
	s.emit("tool.start", d)
	s.want("seed", 0)
	s.Dir = peer
	s.want("seed", 1)
	s.edit("visitor")
	s.Dir = here
	s.emit("tool.end", d)
	s.Dir = peer
	s.want("seed", 0)
	s.counts(1, 0, 0)
	s.stop()
	s.want("visitor", 0)
}
func TestBackfill(t *testing.T) {
	s := setup(t)
	s.edit("backfilled")
	s.Aigit("publish")
	s.stop()
	s.want("backfilled", 0)
	s.counts(1, 1, 1)
}
func TestNoEarlyChildLanding(t *testing.T) {
	s := setup(t)
	s.write("parent")
	s.actor = "child"
	s.emit("actor.start", fields{})
	s.write("child")
	s.emit("actor.end", fields{})
	s.want("seed", 0)
	s.actor = ""
	s.stop()
	s.want("child", 0)
}
