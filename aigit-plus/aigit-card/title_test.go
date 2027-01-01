package main

import (
	"strings"
	"testing"
)

func TestTitleReplacesTheGoalInLists(t *testing.T) {
	l := newPartLab(t)
	id := l.open("codex/a", l.a, "--title", "短标题", "--file", "x.txt")
	plain := l.open("codex/b", l.b, "--file", "x.txt")
	list := func() string {
		t.Helper()
		l.Env = []string{"AIGIT_AGENT=codex/viewer"}
		out := l.Run(l.b, "aigit", "card", "ls")
		if out.Code != 0 {
			t.Fatal(out.Stderr)
		}
		return out.Stdout
	}
	line := func(id string) string {
		t.Helper()
		for row := range strings.Lines(list()) {
			if strings.HasPrefix(row, id) {
				return row
			}
		}
		t.Fatalf("没有列出 %s", id)
		return ""
	}
	if row := line(id); !strings.Contains(row, "短标题") || strings.Contains(row, "目标") {
		t.Error(row)
	}
	if row := line(plain); !strings.Contains(row, "目标") {
		t.Error(row)
	}
	if c := l.show(id); c["title"] != "短标题" || c["goal"] != "目标" {
		t.Error(string(encode(c)))
	}
	if _, has := l.show(plain)["title"]; has {
		t.Error("没写标题的卡不该多出字段")
	}
	l.as("codex/a", l.a, "card", "edit", id, "--title", "新标题")
	if row := line(id); !strings.Contains(row, "新标题") {
		t.Error(row)
	}
	l.as("codex/a", l.a, "card", "edit", id, "--title", "")
	if row := line(id); !strings.Contains(row, "目标") {
		t.Error(row)
	}
}
