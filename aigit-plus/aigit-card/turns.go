package main

import (
	"cmp"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type sources = map[string]string
type history struct {
	repository
	turns            []*turn
	bySession, byDir map[string][]*turn
	available        bool
	revision         string
	sources          sources
	snap             *snapshot
	probe            *probe
	start, end       int64
	matches          map[landingMerge]*landingMatch
}

func (t *turn) identity() string      { return t.Agent + "/" + t.Session }
func (t *turn) open() bool            { return t.State == "running" || t.State == "waiting" }
func (t *turn) matches(at int64) bool { return t.Start <= at && (t.until == nil || at <= *t.until) }

type session struct {
	Key      string  `json:"key"`
	Revision string  `json:"revision"`
	Turns    []*turn `json:"turns"`
}

type turnAnswer struct {
	Revision *string             `json:"revision"`
	Sources  *sources            `json:"sources"`
	Updates  *map[string][]*turn `json:"updates"`
	Turns    *[]*turn            `json:"turns"`
}

func (r repository) fetchTurns(known sources) *turnAnswer {
	var answer struct {
		Revision string                     `json:"revision"`
		Sources  sources                    `json:"sources"`
		Updates  map[string][]kit.AgentTurn `json:"updates"`
	}
	if err := kit.AigitWithInput(r.work, encode(object{"known": known}), &answer, "agent", "turns", "--input", "--json"); err != nil {
		return nil
	}
	updates := map[string][]*turn{}
	for key, rows := range answer.Updates {
		updates[key] = []*turn{}
		for _, row := range rows {
			host, id, ok := strings.Cut(row.Session, "/")
			if !ok {
				return nil
			}
			updates[key] = append(updates[key], &turn{Agent: host, Session: id, Dir: row.Dir, Start: row.Start, End: row.End, Text: row.Text, Reply: row.Reply, State: row.State()})
		}
	}
	return &turnAnswer{Revision: &answer.Revision, Sources: &answer.Sources, Updates: &updates}
}

func (r repository) history() *history { return r.fromSessions(nil) }
func (r repository) fromSessions(a *turnAnswer) *history {
	h := &history{repository: r, bySession: map[string][]*turn{}, byDir: map[string][]*turn{}}
	root := r.cache("turns")
	files, _ := os.ReadDir(root)
	known := sources{}
	cached := map[string]session{}
	for _, f := range files {
		if filepath.Ext(f.Name()) != "" {
			continue
		}
		var s session
		if readJSON(filepath.Join(root, f.Name()), &s) == nil && digest([]byte(s.Key)) == f.Name() {
			known[s.Key] = s.Revision
			cached[s.Key] = s
		}
	}
	if a != nil && a.Sources != nil {
		for key, rev := range *a.Sources {
			if _, ok := (*a.Updates)[key]; !ok && known[key] != rev {
				a = nil
				break
			}
		}
	}
	if a == nil {
		a = r.fetchTurns(known)
	}
	if a == nil {
		warn(nil, "请求记录不可用，无法补全原话和回复")
		return h
	}
	if a.Turns != nil {
		h.turns = *a.Turns
		h.revision = digest(encode(h.turns))
	} else {
		h.revision = *a.Revision
		h.sources = *a.Sources
		for _, key := range slices.Sorted(maps.Keys(h.sources)) {
			rev := h.sources[key]
			s, ok := cached[key]
			delete(cached, key)
			if rows, updated := (*a.Updates)[key]; updated {
				s = session{key, rev, rows}
				_ = kit.WriteCacheAtomic(filepath.Join(root, digest([]byte(key))), encode(s))
			} else if !ok || s.Revision != rev {
				warn(nil, "请求记录不可用，无法补全原话和回复")
				return &history{repository: r}
			}
			h.turns = append(h.turns, s.Turns...)
		}
		for key := range cached {
			_ = os.Remove(filepath.Join(root, digest([]byte(key))))
		}
	}
	h.available = true
	slices.SortStableFunc(h.turns, func(a, b *turn) int {
		return cmp.Or(cmp.Compare(a.Start, b.Start), strings.Compare(a.Agent, b.Agent), strings.Compare(a.Session, b.Session))
	})
	next := map[string]int64{}
	for _, t := range slices.Backward(h.turns) {
		id := t.identity()
		t.until = t.End
		if t.End == nil && !t.open() {
			seen := max(t.Start, value(t.LastSeen))
			if after, ok := next[id]; ok {
				seen = min(seen, after)
			}
			t.until = &seen
		}
		next[id] = t.Start
	}
	for _, t := range h.turns {
		h.bySession[t.identity()] = append(h.bySession[t.identity()], t)
		h.byDir[t.Dir] = append(h.byDir[t.Dir], t)
	}
	return h
}

func (h *history) worker(c *card) *string {
	if c.Agent != nil {
		return c.Agent
	}
	if c.To != nil {
		for _, t := range slices.Backward(h.byDir[c.Dir]) {
			if t.Agent == *c.To && t.Start >= c.Start {
				return ptr(t.identity())
			}
		}
	}
	return nil
}

func (c *card) reply() *string {
	for _, t := range slices.Backward(c.turns) {
		if t.Reply != nil {
			return t.Reply
		}
	}
	return nil
}

func (c *card) requests() []object {
	var rows []object
	for _, t := range c.turns {
		rows = append(rows, object{"start": t.Start, "text": t.Text, "reply": t.Reply})
	}
	return rows
}

func (c *card) summary() object {
	row := c.public()
	row["auto"] = c.Auto
	row["last"] = c.last
	row["machine"] = c.machine
	row["actual_total"] = c.actualTotal
	row["actual"] = c.actual
	row["pending"] = c.pending
	row["landed"] = c.landed
	row["live_landings"] = c.live
	row["delivery"] = c.completeDelivery()
	delete(row, "parts_done")
	if parts := c.deliveredParts(); parts != nil {
		row["parts_done"] = parts
	}
	if c.fromReply {
		row["result_from"] = "reply"
	}
	if reply := c.reply(); c.Result == nil && reply != nil {
		row["result"] = reply
		row["result_from"] = "reply"
	}
	return row
}

func (h *history) detail(c *card) object {
	row := c.summary()
	row["reply"] = c.reply()
	row["requests"] = c.requests()
	row["turns_available"] = h.available && c.machine == nil
	return row
}

func (h *history) attachTurns(c *card) {
	if c.machine != nil {
		return
	}
	if !c.ephemeral {
		c.turns = nil
		turns := h.byDir[c.Dir]
		if c.Agent != nil {
			turns = h.bySession[*c.Agent]
		}
		if c.On == nil && (c.Agent != nil || c.Dir != "") {
			for _, t := range turns {
				if (t.until == nil || *t.until >= c.Start) && (c.End == nil || t.Start <= *c.End) {
					c.turns = append(c.turns, t)
				}
			}
		}
	}
	for _, t := range c.turns {
		c.last = max(c.last, *first(t.until, t.LastSeen, &t.Start))
	}
}
