package main

import (
	"cmp"
	"maps"
	"path/filepath"
	"reflect"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type directory struct {
	Path *string `json:"path"`
}

type version struct {
	Commit  string `json:"commit"`
	Base    string `json:"base"`
	Created int64  `json:"created"`
	Who     struct {
		Agent *string `json:"agent"`
	} `json:"who"`
}

type landedVersion struct {
	Version    string `json:"version"`
	MainCommit string `json:"main_commit"`
	Live       bool   `json:"live"`
}

type change struct {
	ID       string          `json:"id"`
	Created  int64           `json:"created" kit:"optional"`
	State    string          `json:"state"`
	Dir      *directory      `json:"dir"`
	Versions []version       `json:"versions"`
	Landings []landedVersion `json:"landings" kit:"optional"`
}

func (c change) path() string { return value(value(c.Dir).Path) }

type snapshot struct {
	Main     *string  `json:"main"`
	Last     int64    `json:"last_event"`
	Relevant *int64   `json:"relevant_event"`
	Changes  []change `json:"changes"`
}

func (s snapshot) relevant() int64 { return *first(s.Relevant, &s.Last) }
func (s snapshot) revision() string {
	paths := map[string]*directory{}
	for _, c := range s.Changes {
		if c.State == "open" {
			paths[c.ID] = c.Dir
		}
	}
	return digest(encode([]any{s.Main, paths}))
}

type event struct {
	Kind   string  `json:"kind"`
	Seq    *int64  `json:"seq"`
	Change *string `json:"change"`
	Data   *struct {
		From      *string `json:"from"`
		To        *string `json:"to"`
		Rewritten *bool   `json:"rewritten"`
	} `json:"data"`
}

type eventPage struct {
	Events []event `json:"events"`
	Next   int64   `json:"next"`
}

type probe struct {
	eventPage
	Last    int64   `json:"last_event"`
	Main    *string `json:"main"`
	Changes []struct {
		ID  string     `json:"id"`
		Dir *directory `json:"dir"`
	} `json:"changes"`
}

func (p *probe) paths() map[string]*directory {
	paths := map[string]*directory{}
	for _, row := range p.Changes {
		paths[row.ID] = row.Dir
	}
	return paths
}

const pageSize = 1000

var changeFields = []string{"dir", "versions", "landings"}

func eventsSince(at int64) object {
	return object{"since": at, "kinds": []string{"opened", "version", "closed", "landed", "reverted", "main_advanced"}, "limit": pageSize}
}

func probeRequest(at int64) object {
	return object{"op": "changes", "open": true, "with": []string{"dir"}, "events": eventsSince(at)}
}

type query func(object, any) error

// 只取事件涉及的改动。查询途中主干、游标或返回的改动顺序变了，重新建立快照。
func (s *snapshot) update(ask query) (valid, changed bool, err error) {
	var head probe
	if err = ask(probeRequest(s.Last), &head); err != nil {
		return
	}
	if head.Last < s.Last {
		return
	}
	paths := head.paths()
	ids := map[string]bool{}
	for i := range s.Changes {
		c := &s.Changes[i]
		if c.State != "open" {
			continue
		}
		if dir, ok := paths[c.ID]; ok {
			delete(paths, c.ID)
			if !reflect.DeepEqual(c.Dir, dir) {
				c.Dir = dir
				changed = true
			}
		} else {
			ids[c.ID] = true
		}
	}
	for id := range paths {
		ids[id] = true
	}
	cursor, relevant := s.Last, s.relevant()
	page := head.eventPage
	for cursor < head.Last {
		for _, e := range page.Events {
			relevant = *first(e.Seq, &head.Last)
			if e.Kind == "main_advanced" {
				if e.Data == nil || kit.Says(e.Data.Rewritten) || !equal(e.Data.From, s.Main) {
					return false, false, nil
				}
				s.Main = e.Data.To
			} else if e.Change != nil {
				ids[*e.Change] = true
			}
		}
		if page.Next > head.Last {
			return false, false, nil
		}
		if len(page.Events) < pageSize {
			break
		}
		if page.Next <= cursor {
			return false, false, nil
		}
		cursor = page.Next
		if cursor < head.Last {
			req := eventsSince(cursor)
			req["op"] = "events"
			page = eventPage{}
			if err = ask(req, &page); err != nil {
				return false, false, err
			}
		}
	}
	if !equal(s.Main, head.Main) {
		return false, false, nil
	}
	s.Last, s.Relevant = head.Last, &relevant
	if len(ids) == 0 {
		return true, changed, nil
	}
	s.Changes = slices.DeleteFunc(s.Changes, func(c change) bool { return ids[c.ID] })
	for batch := range slices.Chunk(slices.Sorted(maps.Keys(ids)), pageSize) {
		var part snapshot
		if err = ask(object{"op": "changes", "ids": batch, "with": changeFields}, &part); err != nil {
			return false, false, err
		}
		if part.Last != s.Last || !equal(part.Main, s.Main) || len(part.Changes) != len(batch) {
			return false, false, nil
		}
		for i, c := range part.Changes {
			if c.ID != batch[i] {
				return false, false, nil
			}
		}
		s.Changes = append(s.Changes, part.Changes...)
	}
	slices.SortFunc(s.Changes, func(a, b change) int { return cmp.Or(cmp.Compare(a.Created, b.Created), strings.Compare(a.ID, b.ID)) })
	return true, true, nil
}

func (r repository) cache(name string) string { return filepath.Join(r.root, "cache", name) }
func (r repository) cacheValue(name string, v any) {
	_ = kit.WriteCacheAtomic(r.cache(name), encode(v))
}

func (h *history) snapshot() (*snapshot, error) {
	if h.snap != nil {
		return h.snap, nil
	}
	stream := h.stream
	h.stream = nil
	if stream == nil {
		stream = &kit.Stream{Dir: h.work}
	}
	defer stream.Close()
	var s snapshot
	if readJSON(h.cache("changes"), &s) == nil {
		previous := s.Last
		ask := stream.Ask
		if h.probe != nil && h.start <= s.Last && s.Last <= h.end {
			ask = func(req object, into any) error {
				if req["open"] == true {
					*into.(*probe) = *h.probe
					return nil
				}
				return stream.Ask(req, into)
			}
		}

		valid, changed, err := s.update(ask)
		h.probe = nil
		if err != nil {
			return nil, err
		}
		if valid {
			if changed || previous != s.Last {
				h.cacheValue("changes", s)
			}
			h.snap = &s
			return &s, nil
		}
	}
	s = snapshot{}
	if err := stream.Ask(object{"op": "changes", "all": true, "with": changeFields}, &s); err != nil {
		return nil, err
	}
	h.cacheValue("changes", s)
	h.snap = &s
	return &s, nil
}

func (h *history) invalidate() {
	if h.stream != nil {
		h.stream.Close()
	}
	h.stream = nil
	h.snap = nil
	h.probe = nil
}
