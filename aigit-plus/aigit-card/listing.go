package main

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type previous struct {
	Revision string  `json:"revision"`
	Files    string  `json:"files"`
	Event    int64   `json:"event"`
	Relevant int64   `json:"relevant"`
	Changes  string  `json:"changes"`
	Turns    string  `json:"turns"`
	Sources  sources `json:"sources"`
}

func (r repository) fileRevision() string {
	inputs := map[string]kit.FileStamp{}
	for _, dir := range []string{r.root, filepath.Join(r.root, "received")} {
		entries, err := os.ReadDir(dir)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return ""
		}
		for _, f := range entries {
			name := f.Name()
			if strings.HasSuffix(name, ".json") || name == "present" || name == "relay" {
				path := filepath.Join(dir, name)
				stamp, err := kit.Stamp(path)
				if err != nil {
					return ""
				}
				inputs[path] = stamp
			}
		}
	}
	return digest(encode(inputs))
}

func (r repository) refresh(name, stamp string, token *string) (*history, error) {
	var p previous
	if stamp == "" || token == nil || readJSON(r.cache(name), &p) != nil || p.Revision != *token || p.Files != stamp {
		return r.history(), nil
	}
	answer := r.fetchTurns(p.Sources)
	if answer == nil {
		warn(nil, "请求记录不可用，无法补全原话和回复")
		return &history{repository: r}, nil
	}
	if value(answer.Revision) != p.Turns || answer.Updates == nil || len(*answer.Updates) > 0 {
		return r.fromSessions(answer), nil
	}
	stream := &kit.Stream{Dir: r.work}
	var head probe
	if err := stream.Ask(probeRequest(p.Event), &head); err != nil {
		stream.Close()
		return nil, err
	}
	if head.Last >= p.Event && len(head.Events) == 0 && digest(encode([]any{head.Main, head.paths()})) == p.Changes {
		stream.Close()
		if p.Event != head.Last {
			p.Event = head.Last
			r.cacheValue(name, p)
		}
		return nil, nil
	}
	h := r.fromSessions(answer)
	h.stream = stream
	h.probe = &head
	h.start = p.Relevant
	h.end = p.Event
	return h, nil
}

func (cs *cards) revision(h *history, summary bool, s *snapshot) string {
	var remote []any
	for _, c := range cs.items {
		if c.machine != nil {
			remote = append(remote, []any{c.machine, c.unavailable, c.running, c.last, c.Auto, c.actual, c.actualTotal, c.landed, c.live, c.pending, c.fromReply})
		}
	}
	return digest(encode([]any{3, summary, s.relevant(), s.revision(), h.revision, h.available, cs.items, remote, cs.mail, cs.outgoing, cs.problems}))
}

func (r repository) list(app *kit.App, all, summary bool, token *string) error {
	name := "list-v3"
	if summary {
		name = "list-summary-v3"
	}
	stamp := ""
	if all {
		stamp = r.fileRevision()
	}
	h, err := r.refresh(name, stamp, token)
	if err != nil {
		return err
	}
	if h == nil {
		app.Say(object{"ok": true, "errors": []string{}, "turns_available": true, "revision": token, "unchanged": true}, "任务卡没有变化")
		return nil
	}
	defer h.invalidate()
	cs, err := r.checked(h, true)
	if err != nil {
		return err
	}
	answer := object{"ok": true, "errors": cs.problems, "turns_available": h.available}
	if all {
		s, err := h.snapshot()
		if err != nil {
			return err
		}
		rev := cs.revision(h, summary, s)
		answer["revision"] = rev
		answer["unchanged"] = equal(token, &rev)
		if stamp != "" &&
			h.available &&
			len(cs.problems) == 0 &&
			!slices.ContainsFunc(cs.items, func(c *card) bool {
				return c.awaiting() || c.machine == nil &&
					c.State == waiting &&
					len(c.After) > 0
			}) {
			r.cacheValue(name, previous{rev, stamp, s.Last, s.relevant(), s.revision(), h.revision, h.sources})
		}
		if equal(token, &rev) {
			app.Say(answer, "任务卡没有变化")
			return nil
		}
	}
	if err = h.collect(cs); err != nil {
		return err
	}
	if err = cs.prepare(h); err != nil {
		return err
	}
	var rows []object
	var lines []string
	at := now()
	for _, c := range cs.items {
		if !all && c.State == closed || !cs.visible(c) {
			continue
		}
		lines = append(lines, fmt.Sprintf("%s %s %s %s%s%s%s", c.ID, c.label(), *first(c.Agent, c.To, ptr("会话未知")), headline(c.Goal, c.Auto), cs.effectiveWait(c).tag(at), c.leftTag(), location(c.machine)))
		var row object
		if summary {
			row = c.summary()
		} else {
			row = h.detail(c)
		}
		cs.observe(c, row)
		rows = append(rows, row)
	}
	answer["cards"] = rows
	app.Say(answer, strings.Join(lines, "\n"))
	return nil
}
