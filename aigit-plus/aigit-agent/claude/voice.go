package claude

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/json/v2"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Claude Code 给每个会话开一个收件套接字，地址和口令放在 hook 的环境变量里。
// 闲着时写进去就开一轮。忙时默认插进这一轮，priority 写 now 会先结束这一轮。
// 它收下后不回话，真的收到要看随后的 UserPromptSubmit 或会话记录。

// address 记下从外面找到这个会话要用的。
func address(p *payload, env map[string]string) host.Address {
	a := host.Address{}
	for key, value := range map[string]string{
		"socket": env["CLAUDE_CODE_MESSAGING_SOCKET"], "token": env["CLAUDE_CODE_MESSAGING_TOKEN"],
		"config": env["CLAUDE_CONFIG_DIR"], "transcript": p.Transcript,
	} {
		if value != "" {
			a[key] = value
		}
	}
	return a
}

// registration 是 Claude Code 给每个在跑的进程登记的一份。
type registration struct {
	Session string `json:"sessionId"`
	Socket  string `json:"messagingSocketPath"`
	Status  string `json:"status"`
	Since   int64  `json:"statusUpdatedAt"`
}

// registered 读这个会话此刻的登记。/clear 以后套接字不变，会话换了，所以两样都要对上。
func registered(to host.Target) (*registration, string) {
	socket := to.Address["socket"]
	if socket == "" || to.Address["token"] == "" {
		return nil, "hook 里没有收件地址，这个 Claude Code 收不了外面的话"
	}
	dir := cmp.Or(to.Address["config"], filepath.Join(kit.HomeDir(), ".claude"))
	pid := strings.TrimSuffix(filepath.Base(socket), filepath.Ext(socket))
	data, err := os.ReadFile(filepath.Join(dir, "sessions", pid+".json"))
	if err != nil {
		return nil, fmt.Sprintf("读不到 Claude Code 的会话登记：%v", err)
	}
	var r registration
	if err := json.Unmarshal(data, &r); err != nil {
		return nil, fmt.Sprintf("Claude Code 的会话登记读不出来：%v", err)
	}
	if r.Session != to.Session || r.Socket != socket {
		return nil, "这个进程里已经是另一个会话"
	}
	return &r, ""
}

// Wake 见接口。
func (Host) Wake(ctx context.Context, to host.Target, text string) host.Receipt {
	r, why := registered(to)
	if why == "" && r.Status != "idle" {
		why = "会话不在空闲状态：" + r.Status
	}
	if why != "" {
		return host.Refuse(why)
	}
	return post(ctx, to, text, "")
}

// Interrupt 见接口。正在执行的命令会先跑完，正在生成的当场停下。
func (Host) Interrupt(ctx context.Context, to host.Target, text string) host.Receipt {
	if _, why := registered(to); why != "" {
		return host.Refuse(why)
	}
	return post(ctx, to, text, "now")
}

func post(ctx context.Context, to host.Target, text, priority string) host.Receipt {
	type message struct {
		Role    string `json:"role"`
		Content string `json:"content"`
	}
	auth, err := json.Marshal(map[string]string{"type": "auth", "token": to.Address["token"]}, json.Deterministic(true))
	if err != nil {
		return host.Refuse(err.Error())
	}
	user, err := json.Marshal(struct {
		Type     string  `json:"type"`
		From     string  `json:"from"`
		UUID     string  `json:"uuid"`
		Priority string  `json:"priority,omitzero"`
		Message  message `json:"message"`
	}{"user", "aigit-agent", sameUUID(text), priority, message{"user", text}})
	if err != nil {
		return host.Refuse(err.Error())
	}
	c, err := (&net.Dialer{}).DialContext(ctx, "unix", to.Address["socket"])
	if err != nil {
		return host.Refuse(fmt.Sprintf("连不上 Claude Code 的收件地址：%v", err))
	}
	defer func() { _ = c.Close() }()
	if until, ok := ctx.Deadline(); ok {
		_ = c.SetDeadline(until)
	}
	if n, err := c.Write(append(append(append(auth, '\n'), user...), '\n')); err != nil {
		if n <= len(auth)+1 {
			return host.Refuse(fmt.Sprintf("写不进 Claude Code 的收件地址：%v", err))
		}
		return host.Receipt{Why: fmt.Sprintf("写到一半断了：%v", err)}
	}
	return host.Receipt{Why: "写进去了，Claude Code 不回话"}
}

// sameUUID 由内容算出编号。同一段话万一送了两遍，Claude Code 认得出，只处理一次。
func sameUUID(text string) string {
	sum := sha256.Sum256([]byte(text))
	sum[6], sum[8] = sum[6]&0x0f|0x40, sum[8]&0x3f|0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", sum[:4], sum[4:6], sum[6:8], sum[8:10], sum[10:16])
}

// Trace 见接口。附话、接着做、排队和新一轮的话在记录里各有一种行。从外面送的一收下就有 enqueue。
func (Host) Trace(to host.Target, sent host.Sent, marks []string) (host.Trace, error) {
	path := to.Address["transcript"]
	if path == "" {
		return host.Trace{}, kit.Errorf("no_history", "不知道 Claude Code 的会话记录在哪")
	}
	t, err := host.Search(path, sent.At, marks, recorded)
	if err == nil && !t.Settled {
		// 送之前就闲着，一直没动，说明没有收到。
		r, why := registered(to)
		quiet := time.Since(sent.At) > 3*time.Second
		t.Settled = why == "" && quiet && r.Status == "idle" && r.Since != 0 && time.UnixMilli(r.Since).Before(sent.At)
	}
	return t, err
}

func recorded(raw []byte) host.Line {
	var row struct {
		Type      string `json:"type"`
		Operation string `json:"operation"`
		Content   any    `json:"content"`
		At        string `json:"timestamp"`
		Side      bool   `json:"isSidechain"`
		Message   struct {
			Content any `json:"content"`
		} `json:"message"`
		Attachment struct {
			Type    string `json:"type"`
			Content any    `json:"content"`
			Prompt  any    `json:"prompt"`
		} `json:"attachment"`
	}
	if json.Unmarshal(raw, &row) != nil {
		return host.Line{}
	}
	l := host.Line{At: host.Clock(row.At)}
	switch row.Type {
	case "api-request":
		l.Asked = !row.Side
	case "queue-operation":
		if row.Operation == "enqueue" {
			l.Queued = true
			l.Heard = host.Texts(row.Content)
		}
	case "user":
		// 工具的输出也在 user 行里，是另一种块，没有 text。
		l.Heard = host.Texts(row.Message.Content)
	case "attachment":
		switch row.Attachment.Type {
		case "hook_additional_context":
			l.Heard = host.Texts(row.Attachment.Content)
		case "queued_command":
			l.Heard = host.Texts(row.Attachment.Prompt)
		}
	}
	return l
}
