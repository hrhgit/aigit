package main

import (
	"os/exec"
	"slices"
	"strings"
	"testing"
)

// 内核事件原样转成 aigit.*。内核重发的、底座重启后又来的，都只算一次。没交成要报错，内核才会重发。
func TestKernelEvents(t *testing.T) {
	t.Parallel()
	s := newScene(t)
	s.plugin("ear", `{"v":1,"match":{"type":"aigit.*"}}`)
	tell := func(lines string) error {
		cmd := exec.Command(s.exe, "on-event")
		cmd.Dir, cmd.Env, cmd.Stdin = s.dir+"/.git", s.env, strings.NewReader(lines)
		return cmd.Run()
	}
	first := `{"seq":7,"time":1,"kind":"reverted","change":"c1","data":{"landing":"abc","reopened":true}}` + "\n"
	second := `{"seq":8,"time":1,"kind":"landed","change":null,"data":{}}` + "\n"
	for range 2 {
		if err := tell(first + second); err != nil {
			t.Fatal(err)
		}
	}
	s.kill()
	if err := tell(first); err != nil {
		t.Fatal(err)
	}
	s.eventually("插件没听到两条", func() bool {
		return slices.ContainsFunc(s.got("ear"), func(e map[string]any) bool { return e["type"] == "aigit.landed" })
	})
	// 杀的时候插件可能还没答完，会用同一个编号再问，不算多了一条。
	got := slices.CompactFunc(s.got("ear"), func(a, b map[string]any) bool { return a["id"] == b["id"] })
	data, _ := got[0]["data"].(map[string]any)
	if len(got) != 2 || got[0]["type"] != "aigit.reverted" || got[0]["dir"] != s.dir || data["change"] != "c1" || data["landing"] != "abc" || got[1]["type"] != "aigit.landed" {
		t.Errorf("%v", got)
	}
	if tell(`{"kind":"landed"}`+"\n") == nil {
		t.Error("读不懂的应当报错")
	}
}
