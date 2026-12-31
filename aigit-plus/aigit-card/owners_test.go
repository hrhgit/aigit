package main

import (
	"slices"
	"testing"
)

func TestSameSecondAttribution(t *testing.T) {
	const at = 1700000000
	const dir = "work"
	agent := ptr("codex/a")
	for _, tc := range []struct {
		name   string
		who    *string
		before bool
		want   string
	}{
		{"publish_then_open", agent, true, "old"},
		{"open_then_publish", agent, false, "new"},
		{"orphan_then_open", nil, true, ""},
		{"open_then_plain_landing", nil, false, "new"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			h := &history{snap: &snapshot{Main: ptr("base")}}
			base := &trunk{Main: h.snap.Main, statuses: map[string]string{}}
			cs := &cards{trunk: base, localCards: &localCards{}}
			open := func(id string) *card {
				c := newCard(id, plan{Goal: &id}, agent, dir, "base", at)
				c.OpenedAt = h.snap.boundary(c, at)
				cs.items = append(cs.items, c)
				return c
			}
			publish := func() {
				h.snap.Last++
				v := version{Commit: "version", Created: at}
				v.Who.Agent = tc.who
				h.snap.Changes = []change{{ID: "change", State: "open", Dir: &directory{Path: ptr(dir)}, Versions: []version{v}}}
			}
			old := open("old")
			if tc.before && tc.who != nil {
				publish()
			}
			old.recordResult("done", nil, nil)
			if tc.who == nil {
				old.State, old.Reason, old.End = closed, done, ptr(int64(at))
				old.ClosedAt = h.snap.boundary(old, at)
				if tc.before {
					publish()
				}
			}
			open("new")
			if !tc.before {
				publish()
			}
			for _, landed := range []bool{false, true} {
				if landed {
					h.snap.Changes[0].State = "closed"
					h.snap.Changes[0].Landings = []landedVersion{{Version: "version", MainCommit: "landing"}}
				}
				if err := h.changes(cs, true, nil); err != nil {
					t.Fatal(err)
				}
				for _, c := range cs.items {
					want := c.ID == tc.want
					if slices.Contains(c.pending, "change") != (want && !landed) || slices.Contains(c.landed, "landing") != (want && landed) {
						t.Errorf("card %s pending %v landed %v, want owner %q", c.ID, c.pending, c.landed, tc.want)
					}
				}
			}
		})
	}
}
