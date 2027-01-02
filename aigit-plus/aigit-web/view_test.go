package main

import (
	"slices"
	"testing"
	"testing/synctest"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 唤醒可以合并，已经排好的每条消息仍按原顺序送出。
func TestCoalescedViewerWakeKeepsEveryFrame(t *testing.T) {
	h := newHub(source{ctx: t.Context()}, 0)
	client := &viewer{wake: kit.NewWake()}
	h.clients[client] = true
	want := []string{"first", "second", "second", "third"}
	for _, frame := range want {
		h.broadcast(frame)
	}
	if len(client.wake) != 1 || !slices.Equal(client.pending, want) {
		t.Fatalf("唤醒 %d 次，消息 %v", len(client.wake), client.pending)
	}
	<-client.wake
	client.pending = nil
	h.broadcast("next")
	if len(client.wake) != 1 || !slices.Equal(client.pending, []string{"next"}) {
		t.Fatalf("交接时的新消息没有唤醒 %v", client.pending)
	}
}

func TestPokeAroundSubscription(t *testing.T) {
	for _, before := range []bool{true, false} {
		h := newHub(source{ctx: t.Context()}, 0)
		h.demand = false
		v := &viewer{}
		if before {
			h.poke()
		}
		h.requestRefresh()
		h.clients[v] = true
		if !before {
			h.poke()
			delete(h.clients, v)
			h.current(false)
		}
		if !h.demand {
			t.Fatal("丢了刷新请求", before)
		}
		if full, run := h.nextRound(time.Time{}); !full || !run {
			t.Fatal(full, run)
		}
	}
}

func TestSnapshotIntervalIncludesCollection(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		h := newHub(source{ctx: t.Context(), cfg: config{refresh: 5 * time.Second}}, 0)
		h.clients[&viewer{}] = true
		h.demand = false
		pollAt := time.Now().Add(time.Second)
		time.Sleep(750 * time.Millisecond)
		full, run := h.nextRound(pollAt)
		if !run || full || !time.Now().Equal(pollAt) {
			t.Fatal("采集后应只等到下一次快照核对", full, run, time.Now(), pollAt)
		}
	})
}

func sampleRaw() *raw {
	local := "m-local"
	makeChange := func(id, machine, path, other string, n int) object {
		var conflicts []object
		if other != "" {
			conflicts = []object{{"with": other, "paths": []string{"f.txt"}, "since": 5}}
		}
		return object{"id": id, "state": "open", "title": "t-" + id, "name": "aigit",
			"dir": object{"machine": machine, "path": path, "gone": false}, "latest": object{"base": "base", "commit": "v" + id, "created": 100},
			"conflict_count": len(conflicts), "conflicts": conflicts, "version_count": n, "landing_count": 0}
	}
	r := &raw{machine: &local, plugins: plugins{"crosscheck": {}}, changes: map[string]object{},
		open:     []object{makeChange("a", local, "/w/a", "b", 2), makeChange("b", local, "/w/b", "a", 3), makeChange("r", "m-far", "/far/r", "", 1)},
		dirs:     []object{{"dir": "/w/a", "change": "a"}, {"dir": "/w/b", "change": "b"}, {"dir": "/w/c", "change": nil}},
		landings: []object{{"commit": "m2", "change": "a", "time": 9}, {"commit": "m1", "time": 8, "note": "tests: fail\n- all"}},
		files:    map[string]files{"va": {[]string{"f.txt"}, 1}}, queue: object{"entries": []object{}},
	}
	for _, c := range r.open {
		r.changes[str(c["id"])] = c
	}
	return r
}

func TestView(t *testing.T) {
	v := sampleRaw().view(1000)
	machines := rows(v["machines"])
	if len(machines) != 2 || machines[0]["local"] != true {
		t.Fatal(machines)
	}
	dirs := rows(machines[0]["dirs"])
	if len(dirs) != 3 || !slices.Equal(stringsOf(dirs[0]["files"]), []string{"f.txt"}) || dirs[0]["versions"] != 2 || dirs[2]["change"] != nil {
		t.Error(dirs)
	}
	main := obj(v["main"])
	tests := obj(main["tests"])
	if len(rows(v["conflicts"])) != 1 || v["crosscheck"] != nil || main["commit"] != "m2" || tests["source"] != "note" || tests["state"] != "fail" || len(rows(v["errors"])) != 0 {
		t.Error(v)
	}
}

func TestBlockedHistoryAndRepoAlarms(t *testing.T) {
	r := sampleRaw()
	held := []object{{"dir": "/w/c", "key": "k", "todo": true, "reason": "waiting", "since": 40}}
	agent := object{"held": held, "alarms": []object{{"kind": "session_ended", "dir": "/w/b", "since": 50}, {"kind": "corrupt_state", "since": 60}},
		"dirs": []object{
			{"dir": "/w/a", "session": "s1", "idle": 980, "blocked": 5},
			{"dir": "/w/b", "session": "s2", "alarms": []object{{"kind": "session_ended", "since": 50}}},
			{"dir": "/w/c", "session": "s3", "idle": 980, "held": held},
		}}
	r.plugins["agent"] = plugin{result: result{value: agent}}
	v := r.view(1000)
	dirs := rows(rows(v["machines"])[0]["dirs"])
	if dirs[0]["state"] != "idle" || dirs[1]["state"] != "stuck" || dirs[2]["state"] != "stuck" {
		t.Error(dirs)
	}
	alarms := rows(v["alarms"])
	if len(alarms) != 2 {
		t.Fatal(alarms)
	}
	found := map[string]object{}
	for _, a := range alarms {
		found[str(a["kind"])] = a
	}
	_, hasDir := found["corrupt_state"]["dir"]
	if hasDir || found["corrupt_state"] == nil || found["session_ended"]["dir"] != "/w/b" {
		t.Error(alarms)
	}
}

func TestClosedLandingAndWho(t *testing.T) {
	who := object{"name": "alice", "machine": "laptop", "agent": nil}
	if whoText(nil, "aigit") != "aigit" || whoText(who, "x") != "alice@laptop" {
		t.Fatal(who)
	}
	who["agent"] = "claude/5f3a9b"
	const want = "alice@laptop/claude#5f3a"
	if whoText(who, "x") != want {
		t.Fatal(who)
	}
	r := sampleRaw()
	r.landings = []object{{"change": "closed", "commit": "m2", "subject": "closed landing", "who": who}}
	r.plugins["crosscheck"] = plugin{result: result{value: object{"hits": []object{
		{"change": "a", "other": nil, "other_landed": true, "active": true},
		{"change": "b", "other": "closed", "other_landing": "m2", "other_landed": true, "active": true},
	}}}}
	hits := rows(r.view(1000)["crosscheck"])
	if len(hits) != 2 || hits[0]["b"] != nil {
		t.Fatal(hits)
	}
	other := obj(hits[1]["b"])
	if other["change"] != "closed" || other["title"] != "closed landing" || other["who_text"] != want {
		t.Error(other)
	}
}

func TestBlockedHistoryIsOnlyAStatisticWhileConflictMarksStuck(t *testing.T) {
	row := object{"dir": "a"}
	dir := object{"session": "s1", "idle": 95, "blocked": 3, "held": []object{{"todo": false}}}
	addAgent(row, dir)
	if row["state"] != "idle" || obj(row["agent"])["blocked"] != 3 {
		t.Fatal(row)
	}
	dir["main_conflict"] = object{"count": 1}
	addAgent(row, dir)
	if row["state"] != "stuck" {
		t.Fatal(row)
	}
}
