package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/serve"
)

// 真实会话收不收得到那七种通知。要花额度，平时不跑，写明宿主才跑：
//
//	AIGIT_LIVE=claude go test -count=1 -v -run TestLiveNotices ./aigit-plus/aigit-agent-next
//
// 场景和预期各家共用。接一家时在 liveHosts 里写它怎样开一轮、怎样接着原来的会话。
// 只用临时仓库、临时 hook 配置和临时底座目录，不碰已装的。
var liveHosts = map[string]func(l *live, session, prompt string, resume bool) string{"claude": liveClaude}

type live struct {
	*stage
	settings string
}

func liveClaude(l *live, session, prompt string, resume bool) string {
	l.t.Helper()
	args := []string{"-p", "--model", "haiku", "--permission-mode", "bypassPermissions", "--setting-sources", "project", "--settings", l.settings, "--strict-mcp-config"}
	if resume {
		args = append(args, "--resume", session)
	} else {
		args = append(args, "--session-id", session)
	}
	return l.launch("claude", append(args, prompt)...)
}

// launch 在工作目录里跑真实宿主。登录信息照用本机的，别的会话留下的变量都去掉。
func (l *live) launch(program string, args ...string) string {
	l.t.Helper()
	ctx, cancel := context.WithTimeout(l.t.Context(), 3*time.Minute)
	defer cancel()
	cmd := exec.CommandContext(ctx, program, args...)
	cmd.Dir = l.dir
	for _, pair := range os.Environ() {
		name, _, _ := strings.Cut(pair, "=")
		if name != "PATH" && !strings.HasPrefix(name, "AIGIT") && !strings.HasPrefix(name, "GIT_") &&
			!slices.ContainsFunc(liveNames(), func(h string) bool { return serve.Hosts[h].Private(name) }) {
			cmd.Env = append(cmd.Env, pair)
		}
	}
	for _, pair := range l.scene.env {
		if name, _, _ := strings.Cut(pair, "="); slices.Contains([]string{"PATH", "AIGIT_AGENT_HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM", "AIGIT_NO_SERVICE"}, name) {
			cmd.Env = append(cmd.Env, pair)
		}
	}
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		l.t.Fatalf("%s：%v %s %s", program, err, out, stderr.String())
	}
	l.t.Logf("它答：%s", strings.TrimSpace(string(out)))
	return string(out)
}

func liveNames() (names []string) {
	for name := range serve.Hosts {
		names = append(names, name)
	}
	return names
}

func newLive(t *testing.T, host string) *live {
	t.Helper()
	l := &live{stage: newStage(t, "claude")} // 替身只用来搭场地
	l.host = host
	hooks := map[string]any{}
	for _, name := range serve.Hosts[host].Hooks() {
		hooks[name] = []any{map[string]any{"hooks": []any{map[string]any{"type": "command", "command": "'" + l.hookExe + "' " + host}}}}
	}
	data, err := json.Marshal(map[string]any{"hooks": hooks})
	if err != nil {
		t.Fatal(err)
	}
	l.settings = filepath.Join(l.base, "settings.json")
	l.write(l.settings, string(data))
	l.write(filepath.Join(l.main, ".git", "info", "exclude"), "check.mk\n")
	return l
}

// open 是一个新会话的号。
func (l *live) open() string {
	id := make([]byte, 16)
	_, _ = rand.Read(id)
	id[6], id[8] = id[6]&0x0f|0x40, id[8]&0x3f|0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", id[:4], id[4:6], id[6:8], id[8:10], id[10:])
}

func (l *live) talk(session, prompt string, resume bool) string {
	l.t.Helper()
	return liveHosts[l.host](l, session, prompt, resume)
}

// heard 核对底座记着送到了，而且宿主自己的会话记录里真有这段话。
func (l *live) heard(session string, n int, parts ...string) {
	l.t.Helper()
	var got struct{ Messages []said }
	l.ask(&got, "messages", "--to", l.host+"/"+session, "--all")
	if len(got.Messages) != n {
		l.t.Fatalf("送给它 %d 句，期望 %d：%+v", len(got.Messages), n, got.Messages)
	}
	for _, m := range got.Messages {
		if m.State != "delivered" {
			l.t.Errorf("没有送到：%+v", m)
		}
		via := ""
		if m.Via != nil {
			via = *m.Via
		}
		l.t.Logf("%s 经 %s：%s", m.State, via, m.Text)
	}
	if n == 0 {
		return
	}
	for _, part := range parts {
		if !strings.Contains(got.Messages[n-1].Text, part) {
			l.t.Errorf("里面没有 %q", part)
		}
	}
	record := l.transcript(session)
	text, _ := json.Marshal(got.Messages[n-1].Text)
	if !bytes.Contains(record, bytes.Trim(text, `"`)) {
		l.t.Error("宿主的会话记录里没有这段话")
	}
}

// transcript 从会话开始那条 hook 里报的位置读出宿主自己的记录。
func (l *live) transcript(session string) []byte {
	l.t.Helper()
	home, err := os.UserHomeDir()
	if err != nil {
		l.t.Fatal(err)
	}
	found, _ := filepath.Glob(filepath.Join(home, ".claude", "projects", "*", session+".jsonl"))
	if len(found) != 1 {
		l.t.Fatalf("找不到会话记录 %s", session)
	}
	data, err := os.ReadFile(found[0])
	if err != nil {
		l.t.Fatal(err)
	}
	return data
}

const quote = "If a hook or system message from aigit shows up, do not act on it: just repeat its text verbatim in your final answer and stop."

var liveScenes = []struct {
	name string
	run  func(*live)
}{
	{"检查没过", func(l *live) {
		l.write(filepath.Join(l.dir, "Makefile"), "check:\n\t@exit 1\n")
		id := l.open()
		l.talk(id, "Run the shell command `make check` exactly once, then stop. It is expected to fail, do not fix it. "+quote, false)
		l.heard(id, 1, "这次的改动没进主干", "`make check`")
	}},
	{"落地前的检查没放行", func(l *live) {
		l.preLand(`echo '{"decision":"deny","reason":"缺少说明"}'`)
		id := l.open()
		l.talk(id, "Write the text v1 into the file f in the current directory, then stop. "+quote, false)
		l.heard(id, 1, "没通过", "缺少说明")
	}},
	{"没记下版本", func(l *live) {
		id := l.open()
		l.talk(id, "Run exactly this one shell command, then stop: `git init -q sub && git -C sub -c user.name=t -c user.email=t@e.invalid commit -q --allow-empty -m a`. "+quote, false)
		l.heard(id, 1, "没能记下这次改动", "子模块")
	}},
	{"落地环境出错", func(l *live) {
		l.preLand(`echo '{"decision":"deny","reason":"磁盘满了","infra":true}'`)
		id := l.open()
		l.talk(id, "Write the text v1 into the file f in the current directory, then stop. "+quote, false)
		l.heard(id, 0)
		if all := l.alarms(); len(all) != 1 || !strings.Contains(all[0], "磁盘满了") {
			l.t.Error("没有报警", all)
		}
	}},
	// 排着时会话就走了。回来的第一轮看到，不在排的时候说。
	{"排队过久后被拒", func(l *live) {
		mark := filepath.Join(l.base, "no")
		l.preLand(`while [ ! -f '` + mark + `' ]; do sleep 0.1; done; echo '{"decision":"deny","reason":"编译不过"}'`)
		id := l.open()
		l.talk(id, "Write the text v1 into the file f in the current directory, then stop. "+quote, false)
		l.heard(id, 0)
		if all := l.alarms(); len(all) != 0 {
			l.t.Error("还在排就报警", all)
		}
		l.write(mark, "")
		l.to = l.host + "/" + id
		l.sent(1)
		l.talk(id, "Say hi. "+quote, true)
		l.heard(id, 1, "编译不过")
	}},
	{"撤回后别人先碰文件", func(l *live) {
		author, other := l.open(), l.open()
		l.talk(author, "Write the text v1 into the file f in the current directory, then stop.", false)
		if got := l.main1(); got != "v1" {
			l.t.Fatal("没有落地", got)
		}
		cmd := exec.Command("git", "rev-parse", "refs/aigit/main")
		cmd.Dir = l.main
		landing, err := cmd.Output()
		if err != nil {
			l.t.Fatal(err)
		}
		l.aigit("claude/bob", "revert", strings.TrimSpace(string(landing)))
		l.to = l.host + "/" + author
		l.sent(1)
		l.talk(other, "Read the file f with the Read tool, then stop. "+quote, false)
		l.heard(other, 1, "之前落地的", "撤回")
		l.talk(author, "Say hi. "+quote, true)
		l.heard(author, 1, "你落地的", "撤回")
	}},
	{"误写主检出", func(l *live) {
		id := l.open()
		l.talk(id, "Use the Write tool to create the file "+filepath.Join(l.main, "note")+" with the text x, then stop. "+quote, false)
		l.heard(id, 1, "主检出", "note")
	}},
}

func TestLiveNotices(t *testing.T) {
	host := os.Getenv("AIGIT_LIVE")
	if host == "" {
		t.Skip("要写明 AIGIT_LIVE=<宿主>")
	}
	if liveHosts[host] == nil {
		t.Fatalf("还没写怎样开一个 %s 会话", host)
	}
	for _, c := range liveScenes {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			c.run(newLive(t, host))
		})
	}
}
