package codex

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"fmt"
	"net"
	"path/filepath"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// address 从会话记录的路径认出 CODEX_HOME：<home>/sessions/年/月/日/rollout-….jsonl。
// 不落盘的会话没有这个路径，从外面就找不到它。
func address(transcript string) host.Address {
	for dir := filepath.Dir(transcript); ; {
		up := filepath.Dir(dir)
		if up == dir {
			return nil
		}
		if filepath.Base(dir) == "sessions" {
			return host.Address{"home": up, "transcript": transcript}
		}
		dir = up
	}
}

func control(home string) string {
	return filepath.Join(home, "app-server-control", "app-server-control.sock")
}

// Wake 见接口。codex queue 会等手上的一轮做完，不打断。
func (Host) Wake(ctx context.Context, to host.Target, text string) host.Receipt {
	home := to.Address["home"]
	if home == "" {
		return host.Refuse("这个 Codex 会话没有存会话记录，从外面找不到它")
	}
	// 没在跑的会话也排得进去，会一直留到以后续开，那时多半已经过时。
	if alive, err := kit.LockBusy(filepath.Join(home, "thread-writer-locks", to.Session+".lock")); err != nil || !alive {
		return host.Refuse("这个 Codex 会话没在跑")
	}
	args := []string{"queue", "--thread", to.Session, "--message", text}
	if c, err := net.DialTimeout("unix", control(home), 200*time.Millisecond); err == nil {
		_ = c.Close()
		args = append(args, "--remote", "unix://")
	}
	cmd := kit.Command(to.Dir, "codex", args...)
	cmd.Env = append(cmd.Env, "CODEX_HOME="+home)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	cmd.WaitDelay = 200 * time.Millisecond
	group, err := kit.StartGroup(cmd)
	if err != nil {
		return host.Refuse(fmt.Sprintf("没能运行 codex：%v", err))
	}
	defer group.Close()
	select {
	case <-group.Done():
	case <-ctx.Done():
		_ = group.Finish(0)
		return host.Receipt{Why: "codex queue 超时"}
	}
	state, err := group.Wait()
	switch {
	case err != nil && state == nil, state != nil && state.ExitCode() < 0:
		return host.Receipt{Why: "codex queue 异常退出"}
	case state.Success():
		return host.Receipt{Got: host.Took}
	}
	return host.Refuse(strings.TrimSpace("codex queue 失败：" + stderr.String()))
}

// Trace 见接口。
func (Host) Trace(to host.Target, sent host.Sent, marks []string) (host.Trace, error) {
	path := to.Address["transcript"]
	if path == "" {
		return host.Trace{}, kit.Errorf("no_history", "这个 Codex 会话没有存会话记录")
	}
	t, err := host.Search(path, sent.At, marks, recorded)
	// 附话都在这一轮结束前进记录。排着队的要等轮到它才进，这一轮结束说明不了什么。
	t.Settled = t.Settled && !sent.Outside
	return t, err
}

func recorded(raw []byte) host.Line {
	var row struct {
		At      string `json:"timestamp"`
		Type    string `json:"type"`
		Payload struct {
			Type    string `json:"type"`
			Role    string `json:"role"`
			Content any    `json:"content"`
			Item    struct {
				Type    string `json:"type"`
				Content any    `json:"content"`
			} `json:"item"`
		} `json:"payload"`
	}
	if json.Unmarshal(raw, &row) != nil {
		return host.Line{}
	}
	l := host.Line{At: host.Clock(row.At)}
	p := row.Payload
	switch {
	case row.Type == "response_item" && p.Type == "message" && (p.Role == "user" || p.Role == "developer"):
		l.Heard = host.Texts(p.Content)
	case row.Type == "event_msg" && p.Type == "item_completed" && p.Item.Type == "UserMessage":
		l.Heard = host.Texts(p.Item.Content)
	case row.Type == "event_msg" && (p.Type == "task_complete" || p.Type == "turn_aborted"):
		l.Asked = true
	}
	return l
}
