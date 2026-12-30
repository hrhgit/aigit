package main

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func repo(t *testing.T) *kittest.Repo {
	t.Helper()
	r := kittest.New(t)
	r.Install("aigit-logs", kittest.Program(t, "aigit-logs", "aigit-plus/aigit-logs"))
	r.Git("commit", "--allow-empty", "-qm", "initial")
	return r
}

func ask(r *kittest.Repo, args ...string) kittest.Out {
	return r.Run(r.Dir, "aigit", append([]string{"logs", "--json"}, args...)...)
}

func expect(t *testing.T, out kittest.Out, want ...string) {
	t.Helper()
	rows, ok := out.JSON["rows"].([]any)
	if out.Code != 0 || !ok {
		t.Fatalf("没有日志结果：%+v", out)
	}
	got := []string{}
	for _, row := range rows {
		got = append(got, row.(map[string]any)["text"].(string))
	}
	if !slices.Equal(got, want) {
		t.Errorf("得到 %q，应当是 %q", got, want)
	}
}

func expectError(t *testing.T, out kittest.Out, code string) {
	t.Helper()
	if out.Code != 1 || out.Error() != code {
		t.Errorf("应当报 %s：%+v", code, out)
	}
}

// row 是 minutes 分钟以前的一行。
func row(program, level, code, text string, minutes int) string {
	at := time.Now().Add(-time.Duration(minutes) * time.Minute).UnixMilli()
	return fmt.Sprintf(`{"time_ms":%d,"level":%q,"program":%q,"code":%q,"text":%q,"dir":"/w1","agent":"claude/s1"}`+"\n",
		at, level, program, code, text)
}

func TestRowsOfAllProgramsComeInOrderAndCanBeNarrowed(t *testing.T) {
	t.Parallel()
	r := repo(t)
	r.Aigit("init")
	data := filepath.Join(r.Dir, ".git", "aigit")
	expect(t, ask(r))
	if _, err := os.Stat(filepath.Join(data, "log")); err == nil {
		t.Error("看日志不该建目录")
	}
	write := func(name string, rows ...string) { r.Write(filepath.Join(data, name), strings.Join(rows, "")) }
	write("log/aigit-agent-claude.jsonl",
		row("aigit-agent-claude", "warn", "io", "写不了", 50), row("aigit-agent-claude", "info", "held", "没落地", 5))
	write("log/aigit-multi.jsonl", row("aigit-multi", "error", "timeout", "超时", 90))
	write("queue.log.1", row("aigit", "info", "done", "处理了 1 个请求", 1), "旧的纯文字\n")
	write("plugin.log.1", row("aigit-x", "warn", "subscriber_stderr", "别家说的", 10))
	write("queue.log", row("aigit", "info", "done", "新队列", 0))
	write("plugin.log", row("aigit-x", "info", "done", "新事件", 0))

	expect(t, ask(r), "超时", "写不了", "别家说的")
	expect(t, ask(r, "--level", "info"), "超时", "写不了", "别家说的", "没落地", "处理了 1 个请求", "新队列", "新事件")
	expect(t, ask(r, "--level", "error"), "超时")
	expect(t, ask(r, "--since", "1h"), "写不了", "别家说的")
	expect(t, ask(r, "agent"), "写不了")
	expect(t, ask(r, "aigit-multi", "x"), "超时", "别家说的")
	expect(t, ask(r, "--code", "io"), "写不了")
	expect(t, ask(r, "--grep", "claude/s1"), "超时", "写不了", "别家说的")
	expect(t, ask(r, "--grep", "没有的话"))

	last := ask(r, "-n", "1")
	expect(t, last, "别家说的")
	if last.JSON["earlier"] != 2.0 {
		t.Errorf("没列出的条数不对：%v", last.JSON)
	}
	if said := r.Run(r.Dir, "aigit", "logs", "multi"); !strings.Contains(said.Stdout, "错误 aigit-multi [timeout]") {
		t.Error(said.Stdout)
	}
}

func TestARepositoryWithoutACenterIsRefused(t *testing.T) {
	t.Parallel()
	r := repo(t)
	expectError(t, ask(r), "not_aigit")
	for _, name := range []string{"aigit", "aigit-log"} {
		if _, err := os.Stat(filepath.Join(r.Dir, ".git", name)); err == nil {
			t.Errorf("不该建 .git/%s", name)
		}
	}
	expectError(t, r.Run(r.Root, "aigit-logs", "--json"), "not_a_repo")
}

func TestOnlyUnexpectedFailuresAreLogged(t *testing.T) {
	t.Parallel()
	r := repo(t)
	r.Aigit("init")
	expectError(t, ask(r, "--on", "other"), "no_multi")
	expect(t, ask(r)) // 没装多机很平常，不记
	if out := r.Run(r.Dir, "aigit-logs", "multi-facts", "--json"); out.Code != 1 || out.Error() != "json" {
		t.Errorf("没有输入应当报错：%+v", out)
	}
	rows := ask(r, "logs", "--code", "json")
	if len(rows.JSON["rows"].([]any)) != 1 {
		t.Errorf("出错应当记一条：%+v", rows)
	}
	if out := r.Run(r.Dir, "aigit-logs", "--since", "3x", "--json"); out.Code != 2 || out.Error() != "usage" {
		t.Errorf("写错的选项应当以 2 退出：%+v", out)
	}
	if out := r.Run(r.Dir, "aigit-logs", "--enable-remote", "agent"); out.Code != 2 {
		t.Errorf("不能一起用的选项应当以 2 退出：%+v", out)
	}
}

func TestDurationsNeedANumberAndAUnit(t *testing.T) {
	t.Parallel()
	for text, want := range map[string]duration{"30m": 1_800_000, "3d": 259_200_000, "0s": 0} {
		if got, err := parseDuration(text); err != nil || got != want {
			t.Errorf("%q 得到 %d，%v", text, uint64(got), err)
		}
	}
	for _, wrong := range []string{"", "m", "30", "-1h", "+1h", "三天", "99999999999999999999d", "18446744073709551615d"} {
		if _, err := parseDuration(wrong); err == nil {
			t.Errorf("%q 应当读不懂", wrong)
		}
	}
}
