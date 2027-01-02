package main

import (
	"os"
	"path/filepath"
	"slices"
	"testing"
)

// 用测试程序充当 agent，记录每轮实际启动的进程和查询。
func TestMain(m *testing.M) {
	if os.Getenv("AIGIT_CARD_TEST_RECENT") != "1" {
		os.Exit(m.Run())
	}
	if !slices.Equal(os.Args[1:], []string{"agent", "recent", "--input", "--json"}) {
		os.Exit(2)
	}
	var query object
	if input(&query) != nil || os.WriteFile(randomID(8)+".query", encode(query), 0600) != nil {
		os.Exit(3)
	}
	data, err := os.ReadFile("response")
	if err != nil {
		os.Exit(4)
	}
	if _, err := os.Stdout.Write(data); err != nil {
		os.Exit(5)
	}
	os.Exit(0)
}

func TestRecentRelayReadsChangedSessions(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("AIGIT_EXE", exe)
	t.Setenv("AIGIT_CARD_TEST_RECENT", "1")
	dir := t.TempDir()
	r := repository{root: dir, work: dir}
	log := filepath.Join(dir, "log")
	requests := map[string]request{}
	cs := &cards{localCards: &localCards{repository: r}, mail: map[string]mail{"peer": {Requests: requests}}}
	for id, session := range map[string]string{"a": "one", "b": "one", "c": "two", "d": "gone"} {
		cs.items = append(cs.items, &card{ID: id, Agent: ptr("demo/" + session), Log: &log})
		requests[id] = request{Machine: "local", Card: id, Operation: operation{Op: "read", Recent: ptr(5), Log: id == "b"}}
	}
	cs.items = append(cs.items, &card{ID: "gone", Generation: 2})
	requests["moved"] = request{Machine: "local", Card: "gone", Operation: operation{Op: "read", Recent: ptr(5)}}
	round := func(known object, changed bool, logText string, rows ...object) map[string]object {
		t.Helper()
		if err := os.WriteFile(log, []byte(logText), 0600); err != nil {
			t.Fatal(err)
		}
		reply := object{"ok": true, "agent": "demo", "results": rows}
		if err := os.WriteFile(filepath.Join(dir, "response"), encode(reply), 0600); err != nil {
			t.Fatal(err)
		}
		cs.outgoing, err = r.outbox()
		if err != nil {
			t.Fatal(err)
		}
		if _, got, err := cs.receiveRequests("local", &history{repository: r}); err != nil || got != changed {
			t.Fatalf("changed = %v, want %v: %v", got, changed, err)
		}
		files, err := filepath.Glob(filepath.Join(dir, "*.query"))
		if err != nil || len(files) != 1 {
			t.Fatalf("expected a single batch, got %v, %v", files, err)
		}
		want := object{"host": "demo", "last": 5, "sessions": []string{"gone", "one", "two"}, "known": known}
		if got, err := os.ReadFile(files[0]); err != nil || string(got) != string(encode(want)) {
			t.Fatalf("batch %s, want %s: %v", got, encode(want), err)
		}
		if err := os.Remove(files[0]); err != nil {
			t.Fatal(err)
		}
		return cs.outgoing.Answers
	}
	missing := object{"session": "gone", "ok": false, "error": "session_not_found", "message": "gone"}
	first := round(object{}, true, "old", missing,
		object{"session": "one", "ok": true, "recent": []string{"hi"}, "revision": "v1"},
		object{"session": "two", "ok": true, "recent": []string{}, "revision": "v2"})
	if first["d"]["error"] != "recent" || first["moved"]["error"] != "moved" || first["b"]["log_text"] != "old" {
		t.Fatal(first)
	}
	next := round(object{"one": "v1", "two": "v2"}, true, "new", missing,
		object{"session": "one", "ok": true, "revision": "v1", "unchanged": true},
		object{"session": "two", "ok": true, "recent": []string{"update"}, "revision": "v3"})
	for id, want := range map[string]string{"a": "hi", "b": "hi", "c": "update"} {
		if string(encode(next[id]["recent"])) != string(encode([]string{want})) {
			t.Fatal(next)
		}
	}
	if next["b"]["log_text"] != "new" {
		t.Fatal(next)
	}
	// 日志换了版本但最后几条完全一样，只更新本机记录。
	round(object{"one": "v1", "two": "v3"}, false, "new", missing,
		object{"session": "one", "ok": true, "revision": "v1", "unchanged": true},
		object{"session": "two", "ok": true, "recent": []string{"update"}, "revision": "v4"})
	bad := round(object{"one": "v1", "two": "v4"}, true, "new", missing,
		object{"session": "one", "ok": true, "revision": "v2", "unchanged": true},
		object{"session": "wrong", "ok": true, "recent": []string{"wrong"}})
	if bad["a"]["error"] != "recent" || bad["c"]["error"] != "recent" || len(cs.outgoing.RecentVersions) != 0 {
		t.Fatal(bad)
	}
	round(object{}, true, "new", missing,
		object{"session": "one", "ok": true, "recent": []string{"hi"}},
		object{"session": "two", "ok": true, "recent": []string{"update"}, "revision": "v5"})
	clear(requests)
	if _, changed, err := cs.receiveRequests("local", &history{repository: r}); err != nil || !changed {
		t.Fatal(changed, err)
	}
	if box, err := r.outbox(); err != nil || len(box.Answers) != 0 || len(box.RecentVersions) != 0 {
		t.Fatal(box, err)
	}
}

func TestRecentVersionRequiresMatchingRead(t *testing.T) {
	box := outbox{
		mail:           mail{Answers: map[string]object{"key": {"ok": true, "recent": []any{"hello"}}}},
		RecentVersions: map[string]recentVersion{"key": {"demo/one", 5, "first"}},
	}
	for group, want := range map[recentGroup]string{{"demo", 5}: "first", {"demo", 8}: "", {"other", 5}: ""} {
		known, _ := group.previous(&box, map[string][]string{"one": {"key"}, "two": {"key"}})
		if known["two"] != "" || known["one"] != want {
			t.Fatalf("%v: %v", group, known)
		}
	}
}
