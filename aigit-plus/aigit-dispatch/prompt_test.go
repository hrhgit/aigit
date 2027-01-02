package main

import (
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func TestPromptListsParts(t *testing.T) {
	var a assignment
	card := `{"id":"c81f03aa","dispatch_revision":"r","execution":"e","generation":0,"dir":"/w","to":"claude",
		"goal":"目标","bounds":["不推送"],"files":["src/"],"alters":[],"tests":[],
		"parts":[{"name":"接口","what":"加参数","state":"open","waited_by":["aaaaaaaa"]},
			{"name":"网页","what":"","state":"open","waited_by":[]},
			{"name":"说明","what":"","state":"ready","waited_by":[]}]}`
	if err := kit.Decode([]byte(card), &a); err != nil {
		t.Fatal(err)
	}
	text := a.prompt("", "", nil)
	for _, want := range []string{
		"- 接口：加参数（有别的任务在等，方便的话先做）\n- 网页\n- 说明（已标记做完）\n",
		"`aigit card done c81f03aa --part <模块名>`",
		"开工前的估计",
	} {
		if !strings.Contains(text, want) {
			t.Errorf("缺少 %q：\n%s", want, text)
		}
	}
	if strings.Contains(text, "--after") {
		t.Error("不应要求做卡的 agent 自己等别的卡")
	}
	if again := a.prompt("session", "没写结果", nil); !strings.Contains(again, "还没标记做完的模块：接口、网页。") || strings.Contains(again, "目标：") {
		t.Error(again)
	}
	// 结果还能用时只说差哪步。会话没拿过这版计划时仍给全文。
	a.Kept = true
	if again := a.prompt("session", "和主干冲突", nil); !strings.Contains(again, "只差收尾：和主干冲突") || strings.Contains(again, "还没完") || strings.Contains(again, "目标：") {
		t.Error(again)
	}
	for session, updated := range map[string]bool{"": false, "session": true} {
		a.Updated = updated
		if again := a.prompt(session, "和主干冲突", nil); !strings.Contains(again, "目标：目标") || strings.Contains(again, "只差收尾") {
			t.Error(again)
		}
	}
	a.Kept, a.Updated = false, false
	a.Parts = nil
	if text := a.prompt("", "", nil); strings.Contains(text, "模块") {
		t.Error(text)
	}
}
