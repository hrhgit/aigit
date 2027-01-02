package kit

import (
	"bytes"
	"encoding/json/v2"
	"testing"
)

func TestPeerPluginEvents(t *testing.T) {
	type event struct {
		PeerEvent
		Cwd string `json:"cwd"`
	}
	repo := t.TempDir()
	var in, out bytes.Buffer
	write := func(msg any) {
		t.Helper()
		line, err := json.Marshal(msg)
		if err != nil {
			t.Fatal(err)
		}
		in.Write(line)
		in.WriteByte('\n')
	}
	type fields = map[string]any
	write(fields{"hello": fields{"v": 1, "repo": repo}})
	// 先发坏事件，再在同一条连接上发一条只听的和一条要回答的。
	cases := []struct {
		omit   string
		change fields
		bad    bool
		reply  string
	}{
		{omit: "actor", bad: true},
		{omit: "data", bad: true},
		{omit: "cwd", bad: true},
		{change: fields{"v": 2}, bad: true},
		{change: fields{"seq": 0}, bad: true},
		{change: fields{"repo": repo + "-other"}, bad: true},
		{},
		{reply: "x"},
	}
	for i, c := range cases {
		e := fields{"v": 1, "id": "x", "seq": 1, "repo": repo, "dir": repo, "cwd": repo,
			"session": "s", "type": "turn.end", "actor": nil, "data": nil, "inferred": true}
		delete(e, c.omit)
		for k, v := range c.change {
			e[k] = v
		}
		write(fields{"n": i + 1, "answer": c.reply != "", "event": e})
	}
	calls := 0
	plugin := PeerPlugin[event]{Handle: func(p *Peer, e *event) (any, error) {
		calls++
		if !e.Inferred || e.Late || e.Cwd != repo || e.Repo != p.Repo {
			t.Fatalf("事件字段不对 %+v", e)
		}
		return e.ID, nil
	}}
	if err := plugin.Serve(&in, &out); err != nil {
		t.Fatal(err)
	}
	if calls != 2 {
		t.Fatalf("处理了 %d 条事件，预期 2 条", calls)
	}
	for i, c := range cases {
		var got struct {
			N     int    `json:"n"`
			Error string `json:"error" kit:"default"`
			Reply string `json:"reply" kit:"default"`
		}
		line, err := out.ReadBytes('\n')
		if err != nil {
			t.Fatal(err)
		}
		if err := Decode(line, &got); err != nil {
			t.Fatal(err)
		}
		if got.N != i+1 || (got.Error != "") != c.bad || got.Reply != c.reply {
			t.Fatalf("第 %d 条回执不对 %+v", i+1, got)
		}
	}
}
