package serve

import (
	"cmp"
	"encoding/json/v2"
	"maps"
	"os"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func whoami(home wire.Home, dir string, _ map[string]any) (any, error) {
	current := map[string]string{}
	name := os.Getenv("AIGIT_AGENT")
	source := "unknown"
	for h, adapter := range Hosts {
		if a, ok := adapter.(host.Controller); ok {
			if id := a.Identify(); id != "" {
				current[h] = id
			}
		}
	}
	if name != "" {
		source = "env"
	} else if len(current) == 1 {
		for h, id := range current {
			name = h + "/" + id
			source = "host"
		}
	} else if len(current) > 1 {
		// 内层宿主可能继承外层会话号，只选当前目录唯一还在做事的那个。
		rows, _, err := store.ReadTable(home.Path(sessionsName))
		if err != nil {
			return nil, err
		}
		for h, id := range current {
			key := h + "/" + id
			var st session.State
			if json.Unmarshal(rows[key], &st) == nil && st.Phase == session.Busy && st.Place.Dir == dir {
				if name != "" {
					name, source = "", "unknown"
					break
				}
				name, source = key, "directory"
			}
		}
	}
	machine, _ := os.Hostname()
	var main struct {
		Machine *string `json:"machine"`
	}
	if git, err := kit.DiscoverLocal(dir); err == nil {
		if label, err := git.Config("aigit.machineName"); err == nil && label != nil && *label != "" {
			machine = *label
		}
		_ = kit.Request(dir, map[string]any{"op": "main", "on_disk": true}, &main)
	}
	var agent, h, id *string
	if name != "" {
		agent = &name
		if kind, key, ok := strings.Cut(name, "/"); ok {
			h, id = &kind, &key
		}
	}
	return map[string]any{"session": id, "agent": agent, "host": h, "source": source, "current_sessions": current, "machine": machine, "machine_id": main.Machine}, nil
}

func models(_ wire.Home, dir string, args map[string]any) (any, error) {
	h, _ := args["host"].(string)
	if h == "" {
		var all []any
		for _, name := range slices.Sorted(maps.Keys(Hosts)) {
			result, err := models("", dir, map[string]any{"host": name})
			if err != nil {
				result = map[string]any{"agent": name, "ok": false, "error": "models_failed", "message": err.Error()}
			}
			all = append(all, result)
		}
		return map[string]any{"hosts": all}, nil
	}
	a, ok := Hosts[h].(host.Controller)
	if !ok {
		return nil, kit.Errorf("unsupported", "没有宿主 %s", h)
	}
	list, err := a.Models(dir)
	if err != nil {
		return nil, kit.Errorf("models_failed", "读不到 %s 的模型列表：%v", h, err)
	}
	if len(list.Models) == 0 {
		return nil, kit.Errorf("models_failed", "%s 没有给出可用的模型", h)
	}
	list.Agent = h
	return list, nil
}

func quota(_ wire.Home, dir string, args map[string]any) (any, error) {
	h, _ := args["host"].(string)
	if Hosts[h] == nil {
		return nil, kit.Errorf("unsupported", "没有宿主 %s", h)
	}
	model, _ := args["model"].(string)
	q := host.Unknown("none", "unsupported")
	if a, ok := Hosts[h].(host.Meter); ok {
		var err error
		q, err = a.Quota(dir, model)
		if err != nil {
			return nil, kit.Errorf("quota_failed", "查不到 %s 的额度：%v", h, err)
		}
		q.Supported = true
	}
	q.Agent = h
	return q, nil
}

func (c *Call) subject() (view, error) {
	name, _ := c.Args["session"].(string)
	h, id, _ := strings.Cut(name, "/")
	if !validID(id) || Hosts[h] == nil {
		return view{}, kit.Errorf("usage", "请给出宿主/会话号")
	}
	if e := c.s.known(name); e != nil {
		return e.look(), nil
	}
	return view{name: name, host: h, target: host.Target{Session: id, Dir: c.req.Cwd}}, nil
}

func recent(c *Call) (any, error) {
	v, err := c.subject()
	if err != nil {
		return nil, err
	}
	a, ok := Hosts[v.host].(host.Controller)
	if !ok {
		return nil, kit.Errorf("unsupported", "读不了这家的记录")
	}
	n, ok := number(c.Args, "last")
	if !ok {
		n = 20
	}
	if n <= 0 {
		return nil, kit.Errorf("usage", "条数要为正")
	}
	items, err := a.Recent(v.target, int(n))
	return map[string]any{"session": v.name, "recent": items}, err
}

func reason(c *Call) (any, error) {
	v, err := c.subject()
	if err != nil {
		return nil, err
	}
	turn, _ := c.Args["turn"].(string)
	start, set := number(c.Args, "start")
	if start < 0 || turn != "" && set {
		return nil, kit.Errorf("usage", "请用回合号或开始秒数")
	}
	sel := host.Selector{Turn: turn, Start: start}
	var stop host.Stop
	if r, err := c.repo(); err == nil {
		var last int64
		if turn == "" && !set {
			last = 1
		}
		rows, err := r.requests.read(v.name, "", start, last)
		if err != nil {
			return nil, err
		}
		var one *requestRow
		for _, row := range rows {
			if turn != "" && row.Turn != turn || set && row.Start != start {
				continue
			}
			if one != nil && (set || turn != "") {
				one = nil
				break
			}
			one = row
		}
		if one != nil {
			sel.Start = one.Start
			if one.End != nil {
				sel.End = *one.End
			}
			if one.Reason != nil {
				switch *one.Reason {
				case "auth", "billing", "quota", "network":
					stop.Reason = *one.Reason
				case "rate_limit", "rate":
					stop.Reason = "rate_limit"
				}
			}
		}
	}
	a, ok := Hosts[v.host].(host.Diagnosis)
	if ok {
		if got := a.Reason(v.target, sel); got.Reason != "" && got.Reason != "unknown" {
			stop = got
		}
	}
	state := "unknown"
	if stop.Reason != "" && stop.Reason != "unknown" {
		state = "known"
	}
	return map[string]any{"agent": v.host, "session": v.name, "supported": ok || state == "known", "reason": cmp.Or(stop.Reason, "unknown"), "reset_at": stop.ResetAt, "state": state}, nil
}

func tasks(c *Call) (any, error) {
	v, err := c.subject()
	if err != nil {
		return nil, err
	}
	e := c.s.known(v.name)
	if e == nil {
		return nil, kit.Errorf("no_session", "找不到会话")
	}
	e.mu.Lock()
	defer e.mu.Unlock()
	return map[string]any{"session": v.name, "tasks": maps.Clone(e.st.Tasks), "tools": maps.Clone(e.st.Tools)}, nil
}

type access struct {
	Session string      `json:"session"`
	Dir     string      `json:"dir"`
	Path    string      `json:"path"`
	Kind    string      `json:"kind"`
	At      int64       `json:"at"`
	Actor   *string     `json:"actor"`
	Turn    *string     `json:"turn"`
	Read    *event.Read `json:"read,omitzero"`
}

func files(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	m, err := condition(c.Args)
	if err != nil {
		return nil, err
	}
	name, _ := c.Args["session"].(string)
	since, _ := number(c.Args, "since")
	live := map[string]bool{}
	if name == "" && c.Args["all"] != true {
		for _, e := range c.s.entries() {
			v := e.look()
			if v.phase != session.Ended && v.place.Repo == r.common {
				live[v.name] = true
			}
		}
	}
	turn, _ := c.Args["turn"].(string)
	var filter match.Match
	if pattern, ok := c.Args["path"].(string); ok {
		selected, err := condition(map[string]any{"match": map[string]string{"path": pattern}})
		if err != nil {
			return nil, err
		}
		filter = *selected
	}
	var out []access
	err = r.log.Visit(uint64(max(0, since)), func(e *event.Event) {
		if e.Type != event.ToolStart || !m.Hits(e) || turn != "" && (e.Turn == nil || *e.Turn != turn) {
			return
		}
		if name != "" && e.Session != name || name == "" && c.Args["all"] != true && !live[e.Session] {
			return
		}
		tool := e.Tool()
		item := access{Session: e.Session, Dir: e.Dir, At: e.At, Actor: e.Actor, Turn: e.Turn}
		for _, read := range tool.Reads {
			if c.Args["wrote"] == true || !filter.PathHits(read.Path) {
				continue
			}
			item.Kind, item.Path, item.Read = "read", read.Path, &read
			out = append(out, item)
		}
		if tool.Writes != nil {
			for _, path := range *tool.Writes {
				if !filter.PathHits(path) {
					continue
				}
				item.Kind, item.Path, item.Read = "write", path, nil
				out = append(out, item)
			}
		}
	})
	return map[string]any{"files": out}, err
}
