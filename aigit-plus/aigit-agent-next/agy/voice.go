package agy

import (
	"bytes"
	"cmp"
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// agy 在本机开一个 HTTP 服务，端口随机，只写在自己的日志里。发话要带启动时设的口令。
// 这不是公开接口，宿主改了就只丢叫醒这一项，话留到下一轮开始时送。

const endpoint = "/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage"

func address(p *payload, env map[string]string) host.Address {
	a := host.Address{}
	if token := cmp.Or(env["ANTIGRAVITY_SERVER_CSRF_TOKEN"], env[wakeEnv]); token != "" {
		a["token"] = token
	}
	if p.Transcript != nil && *p.Transcript != "" {
		a["transcript"] = *p.Transcript
	}
	for _, path := range []*string{p.Artifacts, p.Transcript} {
		if path == nil {
			continue
		}
		if head, _, ok := strings.Cut(filepath.ToSlash(*path), "/brain/"); ok && head != "" {
			a["app"] = filepath.FromSlash(head)
			break
		}
	}
	return a
}

// Wake 见接口。会话忙时 agy 自己排到它闲下来。
func (Host) Wake(ctx context.Context, to host.Target, text string) host.Receipt {
	token := to.Address["token"]
	if token == "" {
		return host.Refuse("没有本次启动的叫醒口令，请用 aigit agent start agy 启动")
	}
	port, err := findPort(to)
	if err != nil {
		return host.Refuse(err.Error())
	}
	body, err := json.Marshal(map[string]any{
		"cascadeId": to.Session, "items": []any{map[string]string{"text": text}},
		"deliveryStrategy": "DELIVERY_STRATEGY_WHEN_IDLE",
	}, json.Deterministic(true))
	if err != nil {
		return host.Refuse(err.Error())
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://127.0.0.1:"+port+endpoint, bytes.NewReader(body))
	if err != nil {
		return host.Refuse(err.Error())
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("x-antigravity-csrf-token", token)
	// 不走代理，也不自动重发：重发可能让它做两遍。
	client := http.Client{Transport: &http.Transport{DisableKeepAlives: true}}
	got, err := client.Do(req)
	if err != nil {
		if dial, ok := errors.AsType[*net.OpError](err); ok && dial.Op == "dial" {
			return host.Refuse(fmt.Sprintf("连不上 agy 的端口 %s", port))
		}
		return host.Receipt{Why: "agy 没有回音"}
	}
	defer func() { _ = got.Body.Close() }()
	switch {
	case got.StatusCode/100 == 2:
		return host.Receipt{Got: host.Took}
	case got.StatusCode >= 400:
		return host.Refuse(fmt.Sprintf("agy 拒绝了（HTTP %d）", got.StatusCode))
	}
	return host.Receipt{Why: fmt.Sprintf("看不懂 agy 的回复（HTTP %d）", got.StatusCode)}
}

const (
	maxLogs = 50
	// 端口写在日志开头，会话号可能在后面任何地方。
	headSize = 128 << 10
	tailSize = 1 << 20
)

var listening = regexp.MustCompile(`listening on random port at (\d+) for HTTP\b`)

// findPort 找最新的、提到这个会话的那份日志，取它的 HTTP 端口。
func findPort(to host.Target) (string, error) {
	app := cmp.Or(to.Address["app"], filepath.Join(kit.HomeDir(), ".gemini", "antigravity-cli"))
	pattern := "*.log"
	if filepath.Base(app) == "antigravity-cli" {
		pattern = "cli-*.log"
	}
	files, err := filepath.Glob(filepath.Join(app, "log", pattern))
	if err != nil {
		return "", err
	}
	type log struct {
		path string
		at   time.Time
	}
	var logs []log
	for _, path := range files {
		if info, err := os.Stat(path); err == nil {
			logs = append(logs, log{path, info.ModTime()})
		}
	}
	slices.SortFunc(logs, func(a, b log) int {
		return cmp.Or(b.at.Compare(a.at), strings.Compare(b.path, a.path))
	})
	for _, l := range logs[:min(len(logs), maxLogs)] {
		text, err := ends(l.path)
		if err != nil || !strings.Contains(text, to.Session) {
			continue
		}
		if m := listening.FindStringSubmatch(text); m != nil {
			return m[1], nil
		}
	}
	return "", errors.New("agy 的日志里找不到这个会话的端口")
}

// ends 读一份日志的开头和末尾。
func ends(path string) (string, error) {
	f, err := os.Open(path)
	if err != nil {
		return "", err
	}
	defer func() { _ = f.Close() }()
	head, err := io.ReadAll(io.LimitReader(f, headSize))
	if err != nil {
		return "", err
	}
	info, err := f.Stat()
	if err != nil || info.Size() <= headSize {
		return string(head), err
	}
	from := max(headSize, info.Size()-tailSize)
	tail, err := io.ReadAll(io.NewSectionReader(f, from, info.Size()-from))
	return string(head) + string(tail), err
}

// Trace 见接口。
func (Host) Trace(to host.Target, sent host.Sent, marks []string) (host.Trace, error) {
	path := to.Address["transcript"]
	if path == "" {
		return host.Trace{}, kit.Errorf("no_history", "不知道 agy 的会话记录在哪")
	}
	t, err := host.Search(path, sent.At, marks, recorded)
	// 从外面送的可能还在 agy 那里排着，没进记录不说明没收下。
	t.Settled = t.Settled && !sent.Outside
	return t, err
}

func recorded(raw []byte) host.Line {
	var row struct {
		Type    string `json:"type"`
		Status  string `json:"status"`
		At      string `json:"created_at"`
		Content string `json:"content"`
		Calls   []any  `json:"tool_calls"`
	}
	if json.Unmarshal(raw, &row) != nil {
		return host.Line{}
	}
	l := host.Line{At: host.Clock(row.At)}
	switch row.Type {
	case "USER_INPUT", "SYSTEM_MESSAGE":
		l.Heard = []string{row.Content}
	case "PLANNER_RESPONSE":
		// 不再调工具的一段回答，说明之前附的话都已经给过模型。
		l.Asked = row.Status == "DONE" && len(row.Calls) == 0
	}
	return l
}
