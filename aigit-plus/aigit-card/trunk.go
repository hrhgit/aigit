package main

import (
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type trunk struct {
	Main             *string             `json:"main"`
	Reverted         []string            `json:"reverted"`
	Parks            map[string][]string `json:"active_parks"`
	parked, reverted map[string]bool
	statuses         map[string]string
	relanded         map[string]bool
}

func lastTrailer(msg, key string) string {
	values := kit.Trailers(msg, key)
	if len(values) > 0 {
		return values[len(values)-1]
	}
	return ""
}

func (t *trunk) apply(msg string) {
	t.Reverted = append(t.Reverted, kit.Trailers(msg, "Aigit-Revert")...)
	if id := lastTrailer(msg, "Aigit-Park"); id != "" {
		if commits := kit.Trailers(msg, "Aigit-Parked"); len(commits) > 0 {
			t.Parks[id] = commits
		}
	}
	delete(t.Parks, lastTrailer(msg, "Aigit-Unpark"))
}

func (t *trunk) advance(r repository, main string) bool {
	if t.Main == nil {
		return false
	}
	parent := *t.Main
	out, err := r.gitText("log", "--first-parent", "--reverse", "-z", "--format=%H %P%n%B", parent+".."+main)
	if err != nil {
		return false
	}
	for msg := range strings.SplitSeq(strings.TrimSuffix(out, "\x00"), "\x00") {
		header, body, ok := strings.Cut(msg, "\n")
		id, parents, _ := strings.Cut(header, " ")
		if !ok || parents != parent {
			return false
		}
		t.apply(body)
		parent = id
	}
	return parent == main
}

func (r repository) readTrunk(main string) (*trunk, error) {
	var t trunk
	if main == "" {
		return &t, nil
	}
	if readJSON(r.cache("trunk"), &t) != nil {
		t = trunk{}
	}
	if value(t.Main) != main {
		if !t.advance(r, main) {
			t = trunk{Parks: map[string][]string{}}
			data, err := r.gitText("log", "--topo-order", "--reverse", "-z", "--format=%B", "--extended-regexp", "--grep=^Aigit-(Park|Unpark|Revert): ", main)
			if err != nil {
				return nil, err
			}
			for msg := range strings.SplitSeq(data, "\x00") {
				t.apply(msg)
			}
		}
		t.Main = &main
		r.cacheValue("trunk", t)
	}
	t.reverted = map[string]bool{}
	t.parked = map[string]bool{}
	t.statuses = map[string]string{}
	t.relanded = map[string]bool{}
	for _, id := range t.Reverted {
		t.reverted[id] = true
	}
	for _, list := range t.Parks {
		for _, id := range list {
			t.parked[id] = true
		}
	}
	return &t, nil
}

func (r repository) ancestor(from, to string) bool {
	_, err := r.git.Run(nil, "merge-base", "--is-ancestor", from, to)
	return err == nil
}

func (t *trunk) status(r repository, id string) string {
	if t == nil || t.Main == nil {
		return "waiting"
	}
	if st, ok := t.statuses[id]; ok {
		return st
	}
	if !r.ancestor(id, *t.Main) {
		t.statuses[id] = "waiting"
		return "waiting"
	}
	return t.onTrunk(id)
}

func (t *trunk) onTrunk(id string) string {
	status := "ready"
	switch {
	case t.reverted[id]:
		status = "reverted"
	case t.parked[id]:
		status = "parked"
	}
	t.statuses[id] = status
	return status
}

func (t *trunk) hasRelanding(r repository, version string) bool {
	if t == nil || t.Main == nil {
		return false
	}
	if ok, seen := t.relanded[version]; seen {
		return ok
	}
	data, err := r.gitText("log", "-z", "--format=%H%n%B", "--fixed-strings", "--grep", "Aigit-Version: "+version, *t.Main)
	if err != nil {
		return false
	}
	for entry := range strings.SplitSeq(data, "\x00") {
		id, msg, ok := strings.Cut(entry, "\n")
		if ok &&
			!t.reverted[id] &&
			!t.parked[id] &&
			len(kit.Trailers(msg, "Aigit-Change")) > 0 &&
			slices.Equal(kit.Trailers(msg, "Aigit-Version"), []string{version}) &&
			len(kit.Trailers(msg, "Aigit-Revert")) == 0 &&
			len(kit.Trailers(msg, "Aigit-Rollback")) == 0 &&
			len(kit.Trailers(msg, "Aigit-Rollback-Upto")) == 0 {
			t.relanded[version] = true
			return true
		}
	}
	t.relanded[version] = false
	return false
}
