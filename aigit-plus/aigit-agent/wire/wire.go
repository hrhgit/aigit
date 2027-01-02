// Package wire 是 hook 程序、命令行和服务之间怎样说话：一行 JSON，hook 的原文接在后面。
// hook 程序每次工具调用都要启动，所以这里只用标准库里轻的部分，不用共用库。
package wire

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"hash/fnv"
	"io"
	"math/rand/v2"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

// Version 是两边说话的版本。不一样就明确拒绝，不转换。
const Version = 1

// maxRaw 是一次 hook 原文的上限。
const maxRaw = 64 << 20

// NewID 给一次请求或一次崩溃编号。只求不重复，不用来保密，所以不带上加密那一套。
func NewID() string { return fmt.Sprintf("%016x", rand.Uint64()) }

// Request 是一次请求。
type Request struct {
	V    int            `json:"v"`
	Op   string         `json:"op"`
	ID   string         `json:"id"`
	Cwd  string         `json:"cwd"` // 发起的一方所在的目录，仓库由服务去找
	Args jsontext.Value `json:"args"`
	Size int            `json:"size"` // 后面跟着多少字节原文
}

// Hook 是 op 为 hook 时的 Args。
type Hook struct {
	Nested bool              `json:"nested"`
	Host   string            `json:"host"`
	Env    map[string]string `json:"env"`
	At     int64             `json:"at"`
	// Tries 是断开后重问过几次，LostMS 是一共断了多久。
	Tries  int   `json:"tries"`
	LostMS int64 `json:"lost_ms"`
	// Crash 是这次没等到回答就放行时，hook 程序记下的崩溃编号。
	Crash string `json:"crash"`
}

// Env 是读各家的 hook 要用的环境变量，由 hook 程序带过来。
var Env = map[string][]string{
	"agy": {"ANTIGRAVITY_SERVER_CSRF_TOKEN", "AIGIT_AGY_WAKE"}, // 从外面发话要用的口令
	"claude": {
		"CLAUDE_PID", // 用来发现会话被强行关掉
		"CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_CONFIG_DIR",
	},
	"codex": {},
	"dsh":   {"DSH_HOME"},
}

// 快路没办成时，用这两个环境变量告诉主程序：这次 hook 的编号，和为什么没办成。
const (
	HookID  = "AIGIT_AGENT_HOOK_ID"
	HookWhy = "AIGIT_AGENT_HOOK_WHY"

	WhyDown   = "down"   // 没连上，还没送出去
	WhyLost   = "lost"   // 送出去后断了
	WhySilent = "silent" // 送出去后没有回音
)

// Silence 是服务多久没回音就去问它还活着没有。
const Silence = 2 * time.Second

// NewHook 准备好一次 hook。没有这家宿主时是 nil。
func NewHook(name string) *Hook {
	keys := Env[name]
	if name == "" {
		return nil
	}
	h := &Hook{Host: name, Env: map[string]string{}, At: time.Now().UnixMilli()}
	for _, pair := range os.Environ() {
		key, value, _ := strings.Cut(pair, "=")
		if strings.HasPrefix(key, "AIGIT_") && strings.HasSuffix(key, "_PARENT") && value != "" {
			h.Nested = true
			break
		}
	}
	for _, key := range keys {
		if value, ok := os.LookupEnv(key); ok {
			h.Env[key] = value
		}
	}
	return h
}

// Reply 是回答。成功时内容在 Data。
type Reply struct {
	OK      bool           `json:"ok"`
	Error   string         `json:"error,omitzero"`
	Message string         `json:"message,omitzero"`
	Data    jsontext.Value `json:"data,omitzero"`
}

// HookReply 是 op 为 hook 时的 Data，Out 原样写给宿主。
type HookReply struct {
	Out string `json:"out"`
	// Ack 表示 Out 里有要保证送到的话，写给宿主以后要回一声。
	Ack bool `json:"ack,omitzero"`
}

// Ack 是 op 为 ack 时的 Args，请求的 ID 就是那次 hook 的编号。
type Ack struct {
	OK bool `json:"ok"` // 写给宿主了没有
}

// ackWait 是回一声最多花多久。宿主在等 hook 程序退出，不能久。
const ackWait = time.Second

// Ack 告诉底座话写给宿主了没有。底座不在时留个文件，它起来后会读。
func (h Home) Ack(id string, ok bool) {
	args, err := json.Marshal(Ack{ok})
	if err != nil {
		return
	}
	if c, err := h.Dial(ackWait); err == nil {
		defer func() { _ = c.Close() }()
		_ = c.SetDeadline(time.Now().Add(ackWait))
		var reply Reply
		if c.Send(Request{V: Version, Op: "ack", ID: id, Args: args}, nil) == nil && c.Receive(&reply) == nil && reply.OK {
			return
		}
	}
	// 文件名就是全部内容，写一半也读得对。
	name := id + ".no"
	if ok {
		name = id + ".ok"
	}
	if os.MkdirAll(h.Acks(), 0o700) == nil {
		_ = os.WriteFile(filepath.Join(h.Acks(), name), nil, 0o600)
	}
}

// Conn 是一条连接。
type Conn struct {
	net.Conn
	in *bufio.Reader
}

// Wrap 包一条连接。
func Wrap(c net.Conn) *Conn { return &Conn{c, bufio.NewReaderSize(c, 32<<10)} }

// Send 写一行 JSON，后面可以接原文。
func (c *Conn) Send(value any, raw []byte) error {
	line, err := json.Marshal(value)
	if err != nil {
		return err
	}
	_, err = c.Write(append(append(line, '\n'), raw...))
	return err
}

// Line 读一行。
func (c *Conn) Line() ([]byte, error) { return c.in.ReadBytes('\n') }

// Receive 读一行 JSON。
func (c *Conn) Receive(into any) error {
	line, err := c.Line()
	if err != nil {
		return err
	}
	return json.Unmarshal(line, into)
}

// Raw 读跟在后面的原文。
func (c *Conn) Raw(size int) ([]byte, error) {
	if size < 0 || size > maxRaw {
		return nil, fmt.Errorf("原文太大：%d 字节", size)
	}
	raw := make([]byte, size)
	_, err := io.ReadFull(c.in, raw)
	return raw, err
}

// Home 是服务自己的目录。
type Home string

// FindHome 找服务的目录。AIGIT_AGENT_HOME 只给测试用。
func FindHome() (Home, error) {
	if dir := os.Getenv("AIGIT_AGENT_HOME"); dir != "" {
		return Home(dir), nil
	}
	base := os.Getenv("XDG_STATE_HOME")
	if !filepath.IsAbs(base) {
		home := os.Getenv("HOME")
		if home == "" {
			var err error
			if home, err = os.UserHomeDir(); err != nil {
				return "", err
			}
		}
		base = filepath.Join(home, ".local", "state")
	}
	return Home(filepath.Join(base, "aigit", "agent")), nil
}

// Path 是目录里的一个文件。
func (h Home) Path(name string) string { return filepath.Join(string(h), name) }

// Lock 拿着它的那个进程就是服务。
func (h Home) Lock() string { return h.Path("lock") }

// Log 是服务的标准错误，崩溃时的报错原文在这里。
func (h Home) Log() string { return h.Path("serve.log") }

// Missed 放没连上服务时的 hook 原文。
func (h Home) Missed() string { return h.Path("missed") }

// Acks 放没能当面告诉服务的“写给宿主了没有”。
func (h Home) Acks() string { return h.Path("acks") }

// Socket 是连接用的地址。Unix socket 的路径最长约 104 字节，放不下就换到临时目录。
func (h Home) Socket() string {
	path := h.Path("sock")
	if len(path) <= 100 {
		return path
	}
	sum := fnv.New64a()
	_, _ = io.WriteString(sum, path)
	name := "aigit-agent-" + strconv.FormatUint(sum.Sum64(), 36)
	if dir := os.TempDir(); len(dir) <= 60 {
		return filepath.Join(dir, name)
	}
	return filepath.Join("/tmp", name)
}

// Dial 连一次。
func (h Home) Dial(wait time.Duration) (*Conn, error) {
	c, err := net.DialTimeout("unix", h.Socket(), wait)
	if err != nil {
		return nil, err
	}
	return Wrap(c), nil
}
