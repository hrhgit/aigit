package main

import (
	"strings"
	"testing"
)

func TestEditsTouchOnlyTheirOwnLines(t *testing.T) {
	const text = "---\nstatus: open\narea: disk\nseen: 2026-12-01 a c1\nold: 7\n---\n\n# 清理偶尔失败\n\n**现象：** 多出一圈。\n"
	seen, ok := edit(text, "2026-12-02 b c2", "", "")
	if !ok || seen != strings.Replace(text, "a c1\n", "a c1\nseen: 2026-12-02 b c2\n", 1) {
		t.Fatal(seen)
	}
	done, ok := edit(seen, "", "fixed", "补了锁")
	i, why := parse("x", "x.md", done)
	if !ok || why != "" || i.Status != "fixed" || len(i.Seen) != 2 || i.Old == nil || *i.Old != "7" || !strings.HasPrefix(i.Body, "**现象：** 多出一圈。") || !strings.HasSuffix(i.Body, "**处理：** 补了锁") {
		t.Fatal(i, why)
	}
}
func TestBrokenFilesSayWhatIsMissing(t *testing.T) {
	for _, c := range [][2]string{
		{"# 没有字段\n", "---"},
		{"---\nstatus: done\narea: a\n---\n\n# t\n", "status"},
		{"---\nstatus: open\n---\n\n# t\n", "area"},
		{"---\nstatus: open\nkind: wish\narea: a\n---\n\n# t\n", "kind"},
		{"---\nstatus: open\narea: a\n---\n\n没有标题\n", "标题"},
	} {
		_, why := parse("x", "x.md", c[0])
		if !strings.Contains(why, c[1]) {
			t.Fatal(why)
		}
	}
}
func TestSimilarFindsTheSameThingSaidDifferently(t *testing.T) {
	all := []issue{
		{Name: "a-other", Area: "web", Title: "网页打不开", Status: "open"},
		{Name: "a-flake", Area: "disk", Title: "清理交接的测试偶尔失败", Status: "fixed"},
		{Name: "a-slow", Area: "message", Title: "连续发消息很慢", Status: "open"},
	}
	for _, c := range [][3]string{{"清理测试偶尔失败", "core", "a-flake"}, {"别的事", "message", "a-slow"}, {"毫不相干", "core", ""}} {
		got := similar(all, "x", c[0], c[1])
		if c[2] == "" && len(got) != 0 || c[2] != "" && (len(got) != 1 || got[0].Name != c[2]) {
			t.Fatal(got)
		}
	}
}
func TestDatesAreCalendarDays(t *testing.T) {
	for n, want := range map[int64]string{0: "1970-01-01", 951782400: "2000-02-29", 1798475974: "2026-12-28", 1798761599: "2026-12-31", 1798761600: "2027-01-01"} {
		if got := dateOf(n); got != want {
			t.Fatal(n, got)
		}
	}
}
func TestCodeAndAbsolutePathsAreLeftOut(t *testing.T) {
	text := "在 `/home/me/x/y` 和 C:\\work\\a 里，docs/a.md 也有，1/2 不算。\n```sh\nsecret\n```\n完了"
	if got := strip(text); got != "在 `<路径>` 和 <路径> 里，docs/a.md 也有，1/2 不算。\n（代码已略去）\n完了" {
		t.Fatal(got)
	}
}
