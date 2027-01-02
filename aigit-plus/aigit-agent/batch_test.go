package main

import (
	"fmt"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"os/exec"
	"strings"
	"testing"
)

func TestMessageBatch(t *testing.T) {
	t.Parallel()
	r := newRig(t, "claude")
	r.begin()
	batch := func(op, items string, want []bool) {
		t.Helper()
		cmd := exec.Command(r.exe, op, "--input", "--json")
		cmd.Dir, cmd.Env = r.dir, r.scene.env
		cmd.Stdin = strings.NewReader(`{"items":[` + items + `]}`)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("%s: %v %s", op, err, out)
		}
		var reply struct {
			Protocol int `json:"protocol"`
			Results  []struct {
				Key string `json:"key"`
				OK  bool   `json:"ok"`
			} `json:"results"`
		}
		if err := kit.Decode(out, &reply); err != nil || reply.Protocol != 1 || len(reply.Results) != len(want) {
			t.Fatalf("%v %s", err, out)
		}
		for i, v := range reply.Results {
			if v.OK != want[i] || v.Key != string(rune('a'+i)) {
				t.Fatalf("%s", out)
			}
		}
	}
	batch("say", fmt.Sprintf(`{"from":"board","key":"a","to":%q,"text":"第一条","when":"next"},{"key":"b","to":"claude/absent","text":"第二条"},{"from":"board","key":"c","to":%q,"text":"第三条","when":"next"},{"key":"d","items":[]}`, r.to, r.to), []bool{true, false, true, false})
	var pending struct{ Messages []said }
	r.ask(&pending, "messages")
	if len(pending.Messages) != 2 {
		t.Fatalf("%+v", pending)
	}
	batch("recall", `{"from":"board","key":"a"},{"key":"b"},{"from":"board","key":"c"}`, []bool{true, false, true})
	for _, m := range pending.Messages {
		r.becomes(m.ID, "dropped", "recalled")
	}
}
