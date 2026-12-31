package main

import (
	"fmt"
	"reflect"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func testSnapshot(t *testing.T) snapshot {
	var s snapshot
	if err := kit.Decode([]byte(`{"main":"base","last_event":12,"changes":[{"id":"earlier","state":"closed","versions":[],"created":1},{"id":"active","state":"open","versions":[],"created":2,"dir":{"path":"old"}}]}`), &s); err != nil {
		t.Fatal(err)
	}
	return s
}

func TestNoWorktree(t *testing.T) {
	var c change
	if err := kit.Decode([]byte(`{"id":"98f021d6","state":"closed","versions":[],"dir":{"attached":false,"gone":true,"machine":"other"}}`), &c); err != nil || c.Dir == nil || c.Dir.Path != nil {
		t.Fatal(err, c)
	}
}

func TestOpenDirectories(t *testing.T) {
	s := testSnapshot(t)
	calls := 0
	for _, want := range []bool{true, false} {
		valid, changed, err := s.update(func(req object, into any) error {
			calls++
			if !reflect.DeepEqual(req, probeRequest(12)) {
				t.Fatal(req)
			}
			return kit.Decode([]byte(`{"main":"base","last_event":12,"next":12,"events":[],"changes":[{"id":"active","dir":{"path":"new"}}]}`), into)
		})
		if err != nil || !valid || changed != want || s.Changes[1].path() != "new" {
			t.Fatal(err, s)
		}
	}
	if calls != 2 {
		t.Fatal(calls)
	}
}

func TestQueueEvents(t *testing.T) {
	s := testSnapshot(t)
	valid, changed, err := s.update(func(_ object, into any) error {
		return kit.Decode([]byte(`{"main":"base","last_event":19,"next":12,"events":[],"changes":[{"id":"active","dir":{"path":"old"}}]}`), into)
	})
	if err != nil || !valid || changed || s.Last != 19 || s.relevant() != 12 {
		t.Fatal(err, s)
	}
}

func TestMixedSnapshots(t *testing.T) {
	for _, last := range []int{15, 16} {
		s := testSnapshot(t)
		calls := 0
		valid, _, err := s.update(func(req object, into any) error {
			calls++
			if req["open"] == true {
				return kit.Decode([]byte(`{"main":"next","last_event":15,"next":15,"changes":[],"events":[{"kind":"landed","change":"active"},{"kind":"closed","change":"active"},{"kind":"main_advanced","data":{"from":"base","to":"next"}}]}`), into)
			}
			if !reflect.DeepEqual(req["ids"], []string{"active"}) {
				t.Fatal(req)
			}
			return kit.Decode([]byte(fmt.Sprintf(`{"main":"next","last_event":%d,"changes":[{"id":"active","state":"closed","versions":[],"created":2}]}`, last)), into)
		})
		if calls != 2 || err != nil || valid != (last == 15) || valid && (s.Changes[0].ID != "earlier" || s.Changes[1].State != "closed") {
			t.Fatal(err, s)
		}
	}
}
