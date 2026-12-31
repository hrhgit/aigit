package webkit

import (
	"maps"
	"slices"
	"strings"
)

// Landing 表示一个改动落地到主干的一次提交。
type Landing struct {
	Commit, Agent string
	At, Made      int64
}

// Change 表示一次改动及其版本与落地记录。Machine 为 nil 时归属本机，显式指向空串时归属未知机器。
type Change struct {
	Title               string
	Machine             *string
	Agent               string
	Start, Last         int64
	Open                bool
	Conflict            []string
	Conflicts, Rejected int
	Versions            map[string]int64
	Landings            []Landing
}

// WorkInput 是工作记录整理器的纯内存输入，不发任何外部命令。
type WorkInput struct {
	Now, Since                               int64
	Repo, Decisions                          any
	Errors                                   []Object
	Local                                    *string
	Turns, Titles, Cards, Reported, Machines []Object
	Names                                    Object
	Shared                                   string
	Changes                                  map[string]*Change
	Commits, Distance                        map[string]Object
	Unshared                                 map[string]bool
}

type lane struct {
	machine, agent        string
	dir, title            any
	turns, changes, cards []Object
	claimed               map[int]bool
}

type lanes map[string]*lane

func (lanes lanes) get(machine, agent string) *lane {
	key := machine + "\x00" + agent
	if lanes[key] == nil {
		lanes[key] = &lane{
			machine: machine, agent: agent,
			turns: []Object{}, changes: []Object{}, cards: []Object{},
			claimed: map[int]bool{},
		}
	}
	return lanes[key]
}

func address(row Object) string { return Str(row["agent"]) + "/" + Str(row["session"]) }

func (lanes lanes) addTurn(machine string, raw Object) {
	l := lanes.get(machine, address(raw))
	if raw["dir"] != nil {
		l.dir = raw["dir"]
	}
	t := SelectFields(raw, "start", "end", "state", "last_seen", "text", "reply")
	for _, key := range []string{"text", "reply"} {
		if val, ok := raw[key].(string); ok {
			t[key] = Clip(val, 400)
		} else {
			t[key] = nil
		}
	}
	t["landings"] = []Object{}
	l.turns = append(l.turns, t)
}

func (l *lane) turnAt(at int64) (int, Object) {
	if l != nil {
		for i := len(l.turns) - 1; i >= 0; i-- {
			if n, ok := Integer(l.turns[i]["start"]); ok && n <= at {
				return i, l.turns[i]
			}
		}
	}
	return -1, nil
}

func (in *WorkInput) landingRow(l Landing, c *Change) Object {
	row := SelectFields(in.Commits[l.Commit], "subject", "files", "files_total")
	row["commit"], row["time"], row["shared"] = l.Commit, l.At, nil
	if in.Unshared != nil {
		row["shared"] = !in.Unshared[l.Commit]
	}
	row["conflicts"], row["rejected"] = c.Conflicts, c.Rejected
	return row
}

func (c *Change) machineID(local string) string {
	if c.Machine != nil {
		return *c.Machine
	}
	return local
}

func (c *Change) made() int64 {
	if len(c.Versions) == 0 {
		return c.Start
	}
	var latest int64
	for _, at := range c.Versions {
		latest = max(at, latest)
	}
	return latest
}

func (c *Change) row(id string) Object {
	row := Object{
		"change": id, "title": c.Title, "start": c.Start, "end": c.Last, "open": c.Open,
		"conflict": nil, "landings": []Object{}, "turn": nil,
	}
	if c.Conflict != nil {
		row["conflict"] = c.Conflict
	}
	return row
}

func (in *WorkInput) addChange(lanes lanes, local, id string, c *Change, commits map[string]Object) {
	machine := c.machineID(local)
	loose := []Object{}
	for _, l := range c.Landings {
		row := in.landingRow(l, c)
		if commits[l.Commit] == nil {
			commits[l.Commit] = row
		}
		// 用记录版本的时间归属请求，排队可能把实际落地拖到下一轮。
		_, turn := lanes[machine+"\x00"+l.Agent].turnAt(l.Made)
		if turn != nil {
			turn["landings"] = append(Rows(turn["landings"]), row)
		} else {
			loose = append(loose, row)
		}
	}
	if !c.Open && len(loose) == 0 && len(c.Landings) > 0 {
		return
	}
	l := lanes.get(machine, c.Agent)
	_, turn := l.turnAt(c.made())
	row := c.row(id)
	row["landings"], row["turn"] = loose, turn["start"]
	l.changes = append(l.changes, row)
}

func (lanes lanes) name(machine string, sessions []Object) {
	for _, s := range sessions {
		if l := lanes[machine+"\x00"+address(s)]; l != nil {
			if l.title == nil {
				l.title = s["title"]
			}
			if l.dir == nil {
				l.dir = s["dir"]
			}
		}
	}
}

func (lanes lanes) match(machine string, card Object) *lane {
	if agent := Str(card["agent"]); agent != "" {
		if l := lanes[machine+"\x00"+agent]; l != nil {
			return l
		}
	}
	dir := Str(card["dir"])
	if dir == "" {
		return nil
	}
	var matched *lane
	for _, l := range lanes {
		if l.machine == machine && l.agent != "" && l.dir == dir {
			if matched != nil {
				return nil
			}
			matched = l
		}
	}
	return matched
}

func (l *lane) addCard(card Object) {
	if _, ok := Integer(card["start"]); !ok || card["auto"] != false {
		return
	}
	row := maps.Clone(card)
	for _, key := range []string{"machine", "requests", "reply", "turns_available"} {
		delete(row, key)
	}
	if actual, ok := row["actual"].([]any); ok {
		row["actual"] = actual[:min(len(actual), 100)]
	} else if actual, ok := row["actual"].([]string); ok {
		row["actual"] = actual[:min(len(actual), 100)]
	}
	l.cards = append(l.cards, Obj(clipCard(row)))
}

func (in *WorkInput) isLocal(m Object, flag string) bool {
	if in.Local == nil {
		return false
	}
	if here, ok := m[flag].(bool); ok {
		return here
	}
	return m["machine"] == *in.Local
}

func (in *WorkInput) machineRows(local string, reporting map[string]bool, ids []string) []Object {
	list := []Object{}
	listed := map[string]bool{}
	hasLocal := false
	reports := map[string]Object{}
	for _, r := range in.Reported {
		if r == nil {
			continue
		}
		if id := Str(r["machine"]); reports[id] == nil {
			reports[id] = r
		}
	}
	add := func(row Object, here bool) {
		id := Str(row["machine"])
		listed[id] = true
		hasLocal = hasLocal || here
		row["local"], row["turns"], row["sessions"] = here, here || reporting[id], nil
		report := reports[id]
		if sessions, ok := report["sessions"].([]any); ok {
			row["sessions"] = Object{"at": report["sessions_at"], "count": len(sessions)}
		} else if sessions, ok := report["sessions"].([]Object); ok {
			row["sessions"] = Object{"at": report["sessions_at"], "count": len(sessions)}
		}
		list = append(list, row)
	}
	for _, m := range in.Machines {
		if m == nil || m["forgotten"] == true {
			continue
		}
		row := SelectFields(m, "machine", "name", "site", "written", "main")
		far := in.Distance[Str(m["main"])+"\x00"+in.Shared]
		row["ahead"], row["behind"] = far["ahead"], far["behind"]
		add(row, in.isLocal(m, "self"))
	}
	extra := func(id string, here bool) {
		add(Object{"machine": id, "name": in.Names[id], "site": nil, "written": nil, "main": nil, "ahead": nil, "behind": nil}, here)
	}
	if in.Local != nil && !hasLocal {
		extra(local, true)
	}
	for _, id := range ids {
		if machine := in.Changes[id].Machine; machine != nil && !listed[*machine] {
			extra(*machine, false)
		}
	}
	slices.SortStableFunc(list, func(a, b Object) int { return activeFirst(a["local"] == true, b["local"] == true) })
	return list
}

// Build 把传入的请求、改动、落地与任务卡整理为工作记录总表。
func (in *WorkInput) Build() Object {
	local := ""
	if in.Local != nil {
		local = *in.Local
	}
	lanes := lanes{}
	reporting := map[string]bool{}
	for _, t := range in.Turns {
		lanes.addTurn(local, t)
	}
	for _, m := range in.Reported {
		if m == nil || in.isLocal(m, "local") {
			continue
		}
		id := Str(m["machine"])
		if m["turns"] != nil {
			reporting[id] = true
		}
		for _, t := range Rows(m["turns"]) {
			if end, ok := Integer(t["end"]); !ok || end >= in.Since {
				lanes.addTurn(id, t)
			}
		}
	}
	for _, l := range lanes {
		slices.SortStableFunc(l.turns, ByTime("start"))
	}
	commits := map[string]Object{}
	ids := SortedKeys(in.Changes)
	for _, id := range ids {
		in.addChange(lanes, local, id, in.Changes[id], commits)
	}
	for _, l := range lanes {
		for _, t := range l.turns {
			slices.SortStableFunc(Rows(t["landings"]), ByTime("time"))
		}
	}
	lanes.name(local, in.Titles)
	for _, m := range in.Reported {
		if m != nil {
			lanes.name(Str(m["machine"]), Rows(m["sessions"]))
		}
	}
	tasks := in.tasks(lanes, local, ids, commits)
	sessions := make([]Object, 0, len(lanes))
	for _, key := range SortedKeys(lanes) {
		l := lanes[key]
		slices.SortStableFunc(l.cards, ByTime("start"))
		agent, session, _ := strings.Cut(l.agent, "/")
		sessions = append(sessions, Object{
			"machine": l.machine, "agent": agent, "session": session, "dir": l.dir,
			"title": l.title, "turns": l.turns, "changes": l.changes, "cards": l.cards,
		})
	}
	errs := in.Errors
	if errs == nil {
		errs = []Object{}
	}
	return Object{
		"ok": true, "time": in.Now, "since": in.Since, "repo": in.Repo,
		"recording": in.Turns != nil, "has_overview": in.Local != nil,
		"has_conflicts": in.Local != nil,
		"machines":      in.machineRows(local, reporting, ids), "sessions": sessions,
		"tasks": tasks, "decisions": in.Decisions, "errors": errs,
	}
}
