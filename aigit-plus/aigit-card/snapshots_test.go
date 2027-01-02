package main

import (
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func TestReceivedSnapshotReuse(t *testing.T) {
	r := repository{root: t.TempDir()}
	id := strings.Repeat("a", 32)
	worker := dispatched()
	snapshot := func(rev uint64, goal string) incomingFact {
		t.Helper()
		local := newCard("01234567", plan{Goal: &goal}, nil, "", worker.Main, 1)
		data := encode(facts{Format: 2, Revision: rev, Append: true, Cards: []remoteCard{
			{card: *worker, Running: ptr(true)}, {card: *local},
		}})
		f, err := parseFacts(data, id)
		if err != nil {
			t.Fatal(err)
		}
		return incomingFact{data: data, parsed: f}
	}
	receive := func(batch map[string]incomingFact, code string) *cards {
		t.Helper()
		report, received, err := r.receive(batch)
		if err != nil {
			t.Fatal(err)
		}
		problems := report["peer_errors"].([]object)
		if code == "" && len(problems) != 0 || code != "" && (len(problems) != 1 || problems[0]["error"] != code) {
			t.Fatalf("需要错误码 %q，收到 %v", code, problems)
		}
		cs, err := r.load(false)
		if err != nil {
			t.Fatal(err)
		}
		if err := cs.loadReceived(received); err != nil {
			t.Fatal(err)
		}
		if f, ok := received.verified[id]; ok && (len(cs.items) == 0 || cs.items[0] != &f.Cards[0].card) {
			t.Fatal("已核对的卡被重复读取")
		}
		fresh, err := r.load(true)
		if err != nil || !reflect.DeepEqual(cs, fresh) {
			t.Fatal("同轮收到的卡与重新读盘不一致", err)
		}
		return cs
	}
	path := filepath.Join(r.root, "received", id+".json")
	current := map[string]incomingFact{id: snapshot(2, "当前")}
	receive(current, "")
	before, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	receive(current, "")
	for _, rev := range []uint64{1, 2} {
		cs := receive(map[string]incomingFact{id: snapshot(rev, "过期")}, "stale_snapshot")
		if len(cs.items) != 2 || value(cs.items[1].Goal) != "当前" {
			t.Fatal(cs.items)
		}
	}
	after, err := os.Stat(path)
	if err != nil || !os.SameFile(before, after) {
		t.Fatal("重复或过期快照替换了原文件", err)
	}
	cs := receive(nil, "")
	if len(cs.items) != 1 || !cs.items[0].unavailable || cs.items[0].running != nil || len(cs.mail) != 0 || cs.appendWorkers[id] {
		t.Fatal("离线后应只保留不可用的派工卡", cs)
	}
	cs = receive(map[string]incomingFact{id: snapshot(3, "新")}, "")
	if len(cs.items) != 2 || !value(cs.items[0].running) || value(cs.items[1].Goal) != "新" || !cs.appendWorkers[id] {
		t.Fatal("上线后应使用新快照", cs)
	}
}
