package host

import (
	"cmp"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Starter 为前台和后台的真实启动设置本次进程专用的参数和环境。
type Starter interface{ Prepare(*exec.Cmd) }

type Speed interface{ SupportsSpeed() }

// Launch 只给适配器宿主自己的会话号。
type Launch struct {
	Env        map[string]string `json:"env"`
	Lock       string            `json:"lock"`
	Log        string            `json:"log"`
	Resume     string            `json:"resume"`
	Host       string            `json:"host"`
	Session    string            `json:"session"`
	Dir        string            `json:"dir"`
	Model      string            `json:"model"`
	Effort     string            `json:"effort"`
	Prompt     string            `json:"prompt"`
	Speed      string            `json:"speed"`
	Unattended bool              `json:"unattended"`
	DryRun     bool              `json:"dry-run"`
	Tags       map[string]string `json:"tags"`
	ID         string            `json:"id"`
}

type Controller interface {
	Plan(Launch) (*exec.Cmd, func(), error)
	// 首帧给出会话号，不能用进程号或上一次的号代替。
	SessionID([]byte) string
	Identify() string
	Models(dir string) (Catalog, error)
	Recent(Target, int) ([]Item, error)
}

type Meter interface {
	Quota(dir, model string) (Quota, error)
}

type Diagnosis interface{ Reason(Target, Selector) Stop }

type Selector struct {
	Turn       string
	Start, End int64
}

type Stop struct {
	Reason  string `json:"reason"`
	ResetAt *int64 `json:"reset_at"`
}

type Catalog struct {
	Agent    string  `json:"agent"`
	Complete bool    `json:"complete"`
	Models   []Model `json:"models"`
}

type Model struct {
	Model   string   `json:"model"`
	Efforts []string `json:"efforts"`
}

func (c *Catalog) Add(name string, efforts []string) {
	if name != "" && !slices.ContainsFunc(c.Models, func(m Model) bool { return m.Model == name }) {
		c.Models = append(c.Models, Model{name, efforts})
	}
}

type Item struct {
	At   int64  `json:"at"`
	Who  string `json:"who"`
	Text string `json:"text,omitzero" kit:"optional"`
	Tool string `json:"tool,omitzero" kit:"optional"`
	Args any    `json:"args,omitzero" kit:"optional"`
}

// Content 读宿主保存的文字块和工具调用，跳过思考和工具返回的原文。
func Content(at int64, who string, content any) (items []Item) {
	if text, ok := content.(string); ok {
		if text != "" {
			items = append(items, Item{At: at, Who: who, Text: text})
		}
		return
	}
	parts, _ := content.([]any)
	for _, part := range parts {
		m, _ := part.(map[string]any)
		switch m["type"] {
		case "text", "input_text", "output_text":
			if text, _ := m["text"].(string); text != "" {
				items = append(items, Item{At: at, Who: who, Text: text})
			}
		case "tool-call", "tool_use":
			if name, _ := m["name"].(string); name != "" {
				args := m["arguments"]
				if args == nil {
					args = m["input"]
				}
				items = append(items, Item{At: at, Who: "tool", Tool: name, Args: args})
			}
		}
	}
	return
}

func Tail(path string, n int, parse func([]byte) []Item) ([]Item, error) {
	if path == "" {
		return nil, kit.Errorf("no_history", "找不到会话记录")
	}
	var items []Item
	err := Backwards(path, func(line []byte) bool {
		row := parse(line)
		slices.Reverse(row)
		items = append(items, row...)
		return len(items) < n
	})
	items = items[:min(n, len(items))]
	slices.Reverse(items)
	return items, err
}

func Seconds(stamp string) int64 {
	if t := Clock(stamp); !t.IsZero() {
		return t.Unix()
	}
	return 0
}

func Home(variable, sub string) string {
	return cmp.Or(os.Getenv(variable), kit.HomeDir()+string(os.PathSeparator)+sub)
}

// Program 在构造命令前按本次启动的路径找程序。等到设置 cmd.Env 时，exec.Command 已经查完了。
func (a Launch) Program(name string) string {
	if filepath.Base(name) != name {
		return name
	}
	for _, dir := range filepath.SplitList(a.Env["PATH"]) {
		if !filepath.IsAbs(dir) {
			continue
		}
		if path, err := exec.LookPath(filepath.Join(dir, name)); err == nil {
			return path
		}
	}
	return name
}

func Native(a Launch, args ...string) *exec.Cmd {
	cmd := exec.Command(a.Program(a.Host), args...)
	cmd.Dir = a.Dir
	return cmd
}

func Options(a Launch, args []string) []string {
	if a.Model != "" {
		args = append(args, "--model="+a.Model)
	}
	if a.Effort != "" {
		args = append(args, "--effort="+a.Effort)
	}
	return args
}

func Output(dir, prog, input string, args ...string) ([]byte, error) {
	cmd := exec.Command(prog, args...)
	cmd.Dir = dir
	cmd.Stdin = strings.NewReader(input)
	return cmd.Output()
}

type Quota struct {
	Agent     string   `json:"agent"`
	Supported bool     `json:"supported"`
	State     string   `json:"state"`
	Source    string   `json:"source"`
	Reason    string   `json:"reason"`
	ReadAt    int64    `json:"read_at"`
	ResetAt   *int64   `json:"reset_at"`
	Complete  bool     `json:"complete"`
	Windows   []Window `json:"windows"`
}

type Window struct {
	Duration  int64    `json:"duration_secs"`
	Remaining *float64 `json:"remaining_percent"`
	ResetAt   *int64   `json:"reset_at"`
}

func Unknown(source, reason string) Quota {
	return Quota{State: "unknown", Source: source, Reason: reason, ReadAt: time.Now().Unix()}
}

func Remaining(used *float64) *float64 {
	if used == nil || *used < 0 {
		return nil
	}
	v := max(0, 100-*used)
	return &v
}

// 一个账号同时受几个窗口约束，取最后解除限制的时间。
func (q *Quota) Evaluate(extra bool) {
	if len(q.Windows) == 0 {
		return
	}
	var reset int64
	blocked, missing := false, false
	for _, w := range q.Windows {
		if w.Duration <= 0 || w.Remaining == nil || *w.Remaining < 0 || *w.Remaining > 100 || w.ResetAt != nil && *w.ResetAt <= time.Now().Unix() {
			return
		}
		if *w.Remaining == 0 {
			blocked = true
			if w.ResetAt == nil {
				missing = true
			} else {
				reset = max(reset, *w.ResetAt)
			}
		}
	}
	q.Complete = true
	q.State, q.Reason = "available", "ok"
	if blocked && !extra {
		q.State, q.Reason = "exhausted", "window_limit"
		if !missing {
			q.ResetAt = &reset
		}
	}
}

func Timestamp(value any) *int64 {
	var at int64
	switch v := value.(type) {
	case float64:
		at = int64(v)
	case string:
		at = Seconds(v)
	}
	if at <= 0 {
		return nil
	}
	return &at
}
