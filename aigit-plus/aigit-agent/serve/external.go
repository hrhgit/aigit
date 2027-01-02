package serve

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 登记随仓库走。不同仓库可能用同名的不同程序，不能放进全局的 Hosts。
type external struct{ dir, name, program string }

func adapterAt(dir, name string) host.Host {
	if h := Hosts[name]; h != nil {
		return h
	}
	if name == "" || strings.ContainsAny(name, "./\\\n") {
		return nil
	}
	g, err := kit.DiscoverLocal(dir)
	if err != nil {
		return nil
	}
	path, err := g.Config("aigit-agent.host." + name + ".path")
	if err == nil && path == nil {
		path, err = g.Config("aigit-agent.host." + name)
	}
	if err != nil || path == nil || !filepath.IsAbs(*path) {
		return nil
	}
	return external{dir, name, *path}
}
func (h external) Name() string        { return h.name }
func (h external) Private(string) bool { return false }
func (h external) Hooks() []string     { return nil }
func (h external) Scrub([]byte) ([]byte, error) {
	return nil, kit.Errorf("unsupported", "外接宿主需要自行去掉原文")
}
func (h external) call(query map[string]any, into any) error {
	query["v"], query["host"] = 1, h.name
	input, err := json.Marshal(query)
	if err != nil {
		return err
	}
	cmd := kit.Command(h.dir, h.program, "agent-host")
	cmd.Stdin = bytes.NewReader(append(input, '\n'))
	out, err := cmd.Output()
	if err != nil {
		return err
	}
	return kit.Decode(out, into)
}
func (h external) Read(raw []byte, _ map[string]string) (*host.Report, error) {
	var reply struct {
		V       int              `json:"v"`
		Session string           `json:"session"`
		Hook    string           `json:"hook"`
		Events  []jsontext.Value `json:"events"`
		Prompt  *string          `json:"prompt"`
		Reply   *string          `json:"reply"`
	}
	if err := h.call(map[string]any{"op": "read", "input": jsontext.Value(raw)}, &reply); err != nil {
		return nil, err
	}
	if reply.V != 1 || !validID(reply.Session) {
		return nil, kit.Errorf("protocol", "宿主版本或会话号无效")
	}
	r := &host.Report{Session: reply.Session, Hook: reply.Hook, Cwd: h.dir, Big: event.Big{Prompt: reply.Prompt, Reply: reply.Reply}}
	for _, data := range reply.Events {
		e, err := event.Decode(data)
		if err != nil {
			return nil, err
		}
		if !event.Known(e.Type) {
			return nil, kit.Errorf("protocol", "未定义的事件 %s", e.Type)
		}
		r.Events = append(r.Events, e)
	}
	return r, nil
}
func (h external) Write(r *host.Report, a host.Answer) ([]byte, error) {
	var reply struct {
		V   int    `json:"v"`
		Out string `json:"out"`
	}
	if err := h.call(map[string]any{"op": "write", "session": r.Session, "hook": r.Hook, "text": a.Text, "deny": a.Deny, "continue": a.Continue}, &reply); err != nil {
		return nil, err
	}
	if reply.V != 1 {
		return nil, kit.Errorf("protocol", "宿主回答版本无效")
	}
	return []byte(reply.Out), nil
}

// 外接程序按请求提供启动命令和历史。启动后的程序先报会话号。
func (h external) Plan(a host.Launch) (*exec.Cmd, func(), error) {
	var plan struct {
		V       int      `json:"v"`
		Program string   `json:"program"`
		Args    []string `json:"args"`
	}
	err := h.call(map[string]any{"op": "plan", "launch": a}, &plan)
	if err != nil {
		return nil, nil, err
	}
	if plan.V != 1 || plan.Program == "" {
		return nil, nil, kit.Errorf("protocol", "启动计划无效")
	}
	return kit.Command(a.Dir, a.Program(plan.Program), plan.Args...), nil, nil
}
func (external) SessionID(line []byte) string {
	var row struct {
		Session string `json:"session"`
	}
	if json.Unmarshal(line, &row) != nil {
		return ""
	}
	return row.Session
}
func (external) Identify() string { return "" }
func (external) SupportsSpeed()   {}
func (h external) Models(dir string) (host.Catalog, error) {
	var reply struct {
		V        int          `json:"v"`
		Complete bool         `json:"complete"`
		Models   []host.Model `json:"models"`
	}
	err := h.call(map[string]any{"op": "models", "dir": dir}, &reply)
	if err == nil && reply.V != 1 {
		err = kit.Errorf("protocol", "模型列表版本无效")
	}
	return host.Catalog{Agent: h.name, Models: reply.Models, Complete: reply.Complete}, err
}
func (h external) Recent(target host.Target, last int) ([]host.Item, error) {
	var reply struct {
		V     int         `json:"v"`
		Items []host.Item `json:"recent"`
	}
	err := h.call(map[string]any{"op": "recent", "session": target.Session, "last": last}, &reply)
	if err == nil && reply.V != 1 {
		err = kit.Errorf("protocol", "会话记录版本无效")
	}
	return reply.Items, err
}
